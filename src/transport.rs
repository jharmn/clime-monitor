//! How the app reaches the MQTT broker: through the embedded tailnet node, or the OS network.

use std::{net::Ipv4Addr, time::Duration};

use tokio::io::{AsyncRead, AsyncWrite};

use crate::config::Config;
#[cfg(feature = "tailscale")]
use crate::tailnet::{Tailnet, TailnetError};

/// A connected byte stream to a service.
pub trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}
pub type BoxStream = Box<dyn Stream>;

#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[cfg(feature = "tailscale")]
    #[error(transparent)]
    Tailnet(#[from] TailnetError),
    #[error("connect to {target}: {source}")]
    Connect { target: String, source: std::io::Error },
    #[error("connect to {0}: timed out")]
    Timeout(String),
    #[error("invalid address {0}")]
    Address(String),
}

pub enum Transport {
    /// Embedded tailscale-rs node; nothing dials OS sockets.
    #[cfg(feature = "tailscale")]
    Tailnet(Tailnet),
    /// Plain OS sockets (host already on the tailnet via `tailscaled`, or a trusted LAN).
    Os,
}

impl Transport {
    /// Bring up the configured transport. Joining a tailnet can fail transiently; callers that
    /// must not give up should use [`Transport::connect_with_retry`].
    pub async fn connect(config: &Config) -> Result<Self, TransportError> {
        match &config.tailscale {
            #[cfg(feature = "tailscale")]
            Some(ts) => Ok(Self::Tailnet(Tailnet::connect(ts).await?)),
            // Rejected at config validation; kept so this compiles without the feature.
            #[cfg(not(feature = "tailscale"))]
            Some(_) => Err(TransportError::Address("tailscale support not compiled in".into())),
            None => {
                tracing::info!("using the OS network (no [tailscale] section)");
                Ok(Self::Os)
            }
        }
    }

    /// Retry with exponential backoff forever: an appliance with no network should keep trying,
    /// not exit.
    pub async fn connect_with_retry(config: &Config) -> Self {
        const MIN: Duration = Duration::from_secs(5);
        const MAX: Duration = Duration::from_secs(300);
        let mut delay = MIN;
        loop {
            match Self::connect(config).await {
                Ok(t) => return t,
                Err(e) => {
                    tracing::error!(error = %e, retry_in_secs = delay.as_secs(), "network setup failed");
                    tokio::time::sleep(delay).await;
                    delay = (delay * 2).min(MAX);
                }
            }
        }
    }

    pub async fn tcp_connect(&self, host: &str, port: u16, timeout: Duration) -> Result<BoxStream, TransportError> {
        let target = format!("{host}:{port}");
        match self {
            #[cfg(feature = "tailscale")]
            Self::Tailnet(net) => {
                let ip = host
                    .parse()
                    .map_err(|_| TransportError::Address(format!("{host} (tailnet mode needs an IP)")))?;
                let stream = net.tcp_connect(std::net::SocketAddr::new(ip, port), timeout).await?;
                Ok(Box::new(stream))
            }
            Self::Os => {
                let stream = tokio::time::timeout(timeout, tokio::net::TcpStream::connect((host, port)))
                    .await
                    .map_err(|_| TransportError::Timeout(target.clone()))?
                    .map_err(|source| TransportError::Connect { target, source })?;
                let _ = stream.set_nodelay(true);
                Ok(Box::new(stream))
            }
        }
    }

    /// Our tailnet address, when running the embedded node.
    pub fn tailnet_ip(&self) -> Option<Ipv4Addr> {
        match self {
            #[cfg(feature = "tailscale")]
            Self::Tailnet(net) => Some(net.ipv4()),
            Self::Os => None,
        }
    }

    pub async fn shutdown(self) {
        match self {
            #[cfg(feature = "tailscale")]
            Self::Tailnet(net) => net.shutdown().await,
            Self::Os => {}
        }
    }
}
