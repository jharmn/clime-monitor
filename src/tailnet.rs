//! Embedded Tailscale node (tailscale-rs, userspace). In tailnet mode every byte the app sends to a
//! service goes through TCP streams opened here; nothing in the app dials an OS socket.
//! (tailscale-rs itself necessarily uses the OS network to reach the control plane, DERP
//! relays and peers' WireGuard endpoints.)

use std::{
    net::{Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use tailscale::{AuthState, Device, keys::PersistState, netstack::TcpStream};

use crate::config::TailscaleConfig;

const AUTH_TIMEOUT: Duration = Duration::from_secs(60);
const IP_TIMEOUT: Duration = Duration::from_secs(30);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, thiserror::Error)]
pub enum TailnetError {
    #[error("tailscale: {0}")]
    Tailscale(#[from] tailscale::Error),
    #[error("timed out {0}")]
    Timeout(&'static str),
    #[error("node is not authorized; set tailscale.auth_key or approve the node at {0}")]
    NeedsAuth(String),
    #[error("state file {path}: {msg}")]
    State { path: PathBuf, msg: String },
    #[error("invalid control_url: {0}")]
    ControlUrl(String),
    #[error("tcp connect to {addr}: {source}")]
    Connect { addr: SocketAddr, source: tailscale::Error },
}

/// On-disk identity. We manage this file ourselves rather than via
/// `tailscale::Config::default_with_key_file`, because that insists on `0600` permissions which
/// the FAT boot partition can't represent, and because we also track whether registration
/// succeeded (so a single-use auth key is only presented once).
#[derive(Serialize, Deserialize, Default)]
struct StateFile {
    key_state: PersistState,
    #[serde(default)]
    registered: bool,
}

pub struct Tailnet {
    device: Device,
    ipv4: Ipv4Addr,
}

impl Tailnet {
    /// Bring up the tailnet node: load (or create) the identity, register if needed, and wait
    /// until we have a tailnet address.
    pub async fn connect(cfg: &TailscaleConfig) -> Result<Self, TailnetError> {
        let mut state = load_or_create_state(&cfg.state_file).await?;

        // Present the auth key only until registration succeeds; after that the persisted node
        // key is the credential. If the stored identity has expired we fall back to the key.
        let first_key = if state.registered { None } else { cfg.auth_key.clone() };
        let device = match Self::start(cfg, &state, first_key.clone()).await {
            Err(TailnetError::NeedsAuth(_)) if first_key.is_none() && cfg.auth_key.is_some() => {
                tracing::warn!("stored tailnet identity no longer authorized; re-registering with auth key");
                Self::start(cfg, &state, cfg.auth_key.clone()).await?
            }
            other => other?,
        };

        if !state.registered {
            state.registered = true;
            if let Err(e) = save_state(&cfg.state_file, &state).await {
                tracing::error!(
                    error = %e,
                    "could not persist tailnet identity; this device will register as a new node next boot"
                );
            }
        }

        let ipv4 = tokio::time::timeout(IP_TIMEOUT, async {
            loop {
                match device.ipv4_addr().await {
                    Ok(ip) => return ip,
                    Err(e) => {
                        tracing::debug!(error = %e, "waiting for tailnet address");
                        tokio::time::sleep(Duration::from_millis(500)).await;
                    }
                }
            }
        })
        .await
        .map_err(|_| TailnetError::Timeout("waiting for tailnet IPv4 address"))?;

        tracing::info!(%ipv4, hostname = %cfg.hostname, "joined tailnet");
        Ok(Self { device, ipv4 })
    }

    async fn start(cfg: &TailscaleConfig, state: &StateFile, auth_key: Option<String>) -> Result<Device, TailnetError> {
        let mut ts = tailscale::Config::from(state.key_state.clone());
        ts.client_name = Some(env!("CARGO_PKG_NAME").to_owned());
        ts.requested_hostname = Some(cfg.hostname.clone());
        ts.requested_tags = cfg.tags.clone();
        ts.ephemeral = cfg.ephemeral;
        if let Some(u) = &cfg.control_url {
            ts.control_server_url = u
                .parse()
                .map_err(|e: url::ParseError| TailnetError::ControlUrl(e.to_string()))?;
        }

        let device = Device::new(&ts, auth_key).await?;
        let auth = tokio::time::timeout(AUTH_TIMEOUT, device.is_authorized()).await;
        match auth {
            Ok(Ok(AuthState::Authorized)) => Ok(device),
            Ok(Ok(AuthState::NotAuthorized(url))) => {
                device.shutdown(Some(SHUTDOWN_TIMEOUT)).await;
                Err(TailnetError::NeedsAuth(url.to_string()))
            }
            Ok(Err(e)) => {
                device.shutdown(Some(SHUTDOWN_TIMEOUT)).await;
                Err(e.into())
            }
            Err(_) => {
                device.shutdown(Some(SHUTDOWN_TIMEOUT)).await;
                Err(TailnetError::Timeout("contacting tailscale control server"))
            }
        }
    }

    pub fn ipv4(&self) -> Ipv4Addr {
        self.ipv4
    }

    /// Open a TCP connection to a tailnet address through the userspace stack.
    pub async fn tcp_connect(&self, addr: SocketAddr, timeout: Duration) -> Result<TcpStream, TailnetError> {
        match tokio::time::timeout(timeout, self.device.tcp_connect(addr)).await {
            Ok(Ok(s)) => Ok(s),
            Ok(Err(source)) => Err(TailnetError::Connect { addr, source }),
            Err(_) => Err(TailnetError::Timeout("opening tailnet TCP connection")),
        }
    }

    pub async fn shutdown(self) {
        if !self.device.shutdown(Some(SHUTDOWN_TIMEOUT)).await {
            tracing::warn!("tailscale runtime did not stop cleanly");
        }
    }
}

async fn load_or_create_state(path: &Path) -> Result<StateFile, TailnetError> {
    let err = |msg: String| TailnetError::State {
        path: path.to_owned(),
        msg,
    };
    match tokio::fs::read(path).await {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| err(format!("corrupt: {e}"))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let state = StateFile::default();
            if let Err(e) = save_state(path, &state).await {
                tracing::error!(error = %e, "could not write new tailnet identity");
            }
            tracing::info!(path = %path.display(), "created new tailnet identity");
            Ok(state)
        }
        Err(e) => Err(err(e.to_string())),
    }
}

/// Write atomically (temp file + rename) so power loss can't leave a truncated identity.
async fn save_state(path: &Path, state: &StateFile) -> Result<(), TailnetError> {
    let err = |msg: String| TailnetError::State {
        path: path.to_owned(),
        msg,
    };
    let json = serde_json::to_vec_pretty(state).map_err(|e| err(e.to_string()))?;
    let tmp = path.with_extension("json.tmp");

    let mut opts = tokio::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    opts.mode(0o600); // honoured on ext4; ignored on FAT, which has no per-file permissions
    let mut f = opts.open(&tmp).await.map_err(|e| err(e.to_string()))?;

    use tokio::io::AsyncWriteExt;
    f.write_all(&json).await.map_err(|e| err(e.to_string()))?;
    f.sync_all().await.map_err(|e| err(e.to_string()))?;
    drop(f);
    tokio::fs::rename(&tmp, path).await.map_err(|e| err(e.to_string()))?;
    Ok(())
}
