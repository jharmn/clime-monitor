//! Configuration, read from a TOML file (default `/etc/clime-monitor/config.toml`).

use std::{
    net::IpAddr,
    path::{Path, PathBuf},
    time::Duration,
};

use serde::Deserialize;

pub const DEFAULT_CONFIG_PATH: &str = "/etc/clime-monitor/config.toml";

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("reading {path}: {source}")]
    Read { path: PathBuf, source: std::io::Error },
    #[error("parsing {path}: {source}")]
    Parse { path: PathBuf, source: toml::de::Error },
    #[error("invalid config: {0}")]
    Invalid(String),
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub monitor: MonitorConfig,
    /// Present: join the tailnet in-process with tailscale-rs. Absent: use the OS network.
    pub tailscale: Option<TailscaleConfig>,
    pub mqtt: MqttConfig,
    #[serde(default)]
    pub display: DisplayConfig,
    #[serde(default)]
    pub thresholds: Thresholds,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct MonitorConfig {
    /// This monitor's name: tailnet hostname and MQTT client id.
    pub name: String,
}

impl Default for MonitorConfig {
    fn default() -> Self {
        Self {
            name: "clime-monitor".into(),
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TailscaleConfig {
    /// Tailscale auth key (`tskey-auth-...`). Only used to register the node the first time, or
    /// if the stored identity is no longer authorized.
    pub auth_key: Option<String>,
    /// Where the node's keys are persisted. Defaults to `tailscale_state.json` next to the config.
    #[serde(default)]
    pub state_file: PathBuf,
    /// Hostname requested on the tailnet. Defaults to `monitor.name`.
    #[serde(default)]
    pub hostname: String,
    /// ACL tags to request, e.g. `["tag:display"]`. Must be permitted by the auth key.
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub ephemeral: bool,
    /// Alternate control server (e.g. headscale).
    pub control_url: Option<String>,
}

// Hand-written so the auth key never ends up in logs.
impl std::fmt::Debug for TailscaleConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TailscaleConfig")
            .field("auth_key", &self.auth_key.as_ref().map(|_| "<redacted>"))
            .field("state_file", &self.state_file)
            .field("hostname", &self.hostname)
            .field("tags", &self.tags)
            .field("ephemeral", &self.ephemeral)
            .field("control_url", &self.control_url)
            .finish()
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MqttConfig {
    /// Broker host. With `[tailscale]` this must be a tailnet IP (tailscale-rs has no MagicDNS).
    pub broker_address: String,
    #[serde(default = "default_mqtt_port")]
    pub port: u16,
    /// The climed device's topic prefix, `climed/<device name>`. We subscribe to
    /// `<prefix>/telemetry`, `<prefix>/status` and `<prefix>/alert/#`.
    pub topic_prefix: String,
    /// Defaults to `monitor.name`.
    #[serde(default)]
    pub client_id: String,
    pub username: Option<String>,
    pub password: Option<String>,
    #[serde(default = "default_keep_alive")]
    pub keep_alive_secs: u64,
}

impl std::fmt::Debug for MqttConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MqttConfig")
            .field("broker_address", &self.broker_address)
            .field("port", &self.port)
            .field("topic_prefix", &self.topic_prefix)
            .field("client_id", &self.client_id)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("keep_alive_secs", &self.keep_alive_secs)
            .finish()
    }
}

impl MqttConfig {
    pub fn topic(&self, suffix: &str) -> String {
        format!("{}/{suffix}", self.topic_prefix)
    }

    /// The climed device name: the last segment of the prefix.
    pub fn source_name(&self) -> &str {
        self.topic_prefix.rsplit('/').next().unwrap_or(&self.topic_prefix)
    }
}

fn default_mqtt_port() -> u16 {
    1883
}

fn default_keep_alive() -> u64 {
    60
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct DisplayConfig {
    /// I2C bus (`/dev/i2c-N`). The Omega2's expansion header is bus 0.
    pub i2c_bus: u8,
    /// The OLED Expansion's SSD1306 is at 0x3C.
    pub i2c_address: u8,
    /// Brightness, 0-255.
    pub contrast: u8,
    /// Rotate 180° (e.g. if the dock is mounted upside down).
    pub rotate_180: bool,
    /// Show the reading as stale once it's this old. climed publishes every `interval_secs`
    /// (default 60), so a few intervals is a good value.
    pub stale_after_secs: u64,
    /// Temperature unit on screen. climed always reports °C; this only changes the display.
    pub units: Units,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Units {
    #[default]
    #[serde(alias = "c")]
    Celsius,
    #[serde(alias = "f")]
    Fahrenheit,
}

impl Units {
    /// Convert a Celsius value to this unit.
    pub fn convert(self, c: f64) -> f64 {
        match self {
            Self::Celsius => c,
            Self::Fahrenheit => c * 9.0 / 5.0 + 32.0,
        }
    }

    pub fn symbol(self) -> &'static str {
        match self {
            Self::Celsius => "°C",
            Self::Fahrenheit => "°F",
        }
    }
}

pub fn fahrenheit_to_celsius(f: f64) -> f64 {
    (f - 32.0) * 5.0 / 9.0
}

impl Default for DisplayConfig {
    fn default() -> Self {
        Self {
            i2c_bus: 0,
            i2c_address: 0x3c,
            contrast: 0x8f,
            rotate_180: false,
            stale_after_secs: 300,
            units: Units::Celsius,
        }
    }
}

impl DisplayConfig {
    pub fn stale_after(&self) -> Duration {
        Duration::from_secs(self.stale_after_secs)
    }
}

/// Local temperature limits. Optional: climed's own `temp_high`/`temp_low` alerts are always
/// shown too, but they aren't retained, so after a restart the monitor only learns of an
/// ongoing alert at climed's next reminder. Local limits take effect from the first reading.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Thresholds {
    pub temp_max_c: Option<f64>,
    pub temp_min_c: Option<f64>,
    /// The same limits in °F, as an alternative to `temp_max_c`/`temp_min_c`. Converted to °C
    /// when the config is loaded.
    pub temp_max_f: Option<f64>,
    pub temp_min_f: Option<f64>,
    /// How far back inside a limit the temperature must return before the alert clears, in °C
    /// (0.5 °C ≈ 0.9 °F).
    pub hysteresis_c: f64,
    /// Also show climed's own `temp_high`/`temp_low` alerts, which use climed's thresholds.
    /// Set to false to alert only on the limits above.
    pub climed_alerts: bool,
}

impl Default for Thresholds {
    fn default() -> Self {
        Self {
            temp_max_c: None,
            temp_min_c: None,
            temp_max_f: None,
            temp_min_f: None,
            hysteresis_c: 0.5,
            climed_alerts: true,
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_owned(),
            source,
        })?;
        let mut config: Config = toml::from_str(&text).map_err(|source| ConfigError::Parse {
            path: path.to_owned(),
            source,
        })?;
        if let Some(ts) = &mut config.tailscale
            && ts.state_file.as_os_str().is_empty()
        {
            let dir = path.parent().unwrap_or(Path::new("."));
            ts.state_file = dir.join("tailscale_state.json");
        }
        config.fill_defaults().map_err(ConfigError::Invalid)?;
        config.validate().map_err(ConfigError::Invalid)?;
        Ok(config)
    }

    fn fill_defaults(&mut self) -> Result<(), String> {
        let name = &self.monitor.name;
        if self.mqtt.client_id.is_empty() {
            self.mqtt.client_id = name.clone();
        }
        if let Some(ts) = &mut self.tailscale
            && ts.hostname.is_empty()
        {
            ts.hostname = name.clone();
        }
        self.mqtt.topic_prefix = self.mqtt.topic_prefix.trim_end_matches('/').to_owned();

        let t = &mut self.thresholds;
        for (c, f, name) in [
            (&mut t.temp_max_c, t.temp_max_f.take(), "temp_max"),
            (&mut t.temp_min_c, t.temp_min_f.take(), "temp_min"),
        ] {
            if let Some(f) = f {
                if c.is_some() {
                    return Err(format!("set thresholds.{name}_c or {name}_f, not both"));
                }
                *c = Some(fahrenheit_to_celsius(f));
            }
        }
        Ok(())
    }

    fn validate(&self) -> Result<(), String> {
        let name = &self.monitor.name;
        let name_ok = !name.is_empty()
            && name.len() <= 63
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && !name.starts_with('-')
            && !name.ends_with('-');
        if !name_ok {
            return Err(format!(
                "monitor.name {name:?} must be 1-63 lowercase letters, digits or '-' (not at either end)"
            ));
        }

        let m = &self.mqtt;
        if m.topic_prefix.is_empty() || m.topic_prefix.contains(['+', '#']) {
            return Err(format!(
                "mqtt.topic_prefix {:?} must be a climed device prefix like \"climed/greenhouse\" (no wildcards)",
                m.topic_prefix
            ));
        }
        if m.broker_address.is_empty() {
            return Err("mqtt.broker_address must be set".into());
        }
        if m.password.is_some() && m.username.is_none() {
            return Err("mqtt.password requires mqtt.username".into());
        }
        if m.keep_alive_secs < 5 || m.keep_alive_secs > u64::from(u16::MAX) {
            return Err("mqtt.keep_alive_secs must be between 5 and 65535".into());
        }

        if self.tailscale.is_some() {
            if !cfg!(feature = "tailscale") {
                return Err("[tailscale] is configured but this build has no tailscale support".into());
            }
            if m.broker_address.parse::<IpAddr>().is_err() {
                return Err(format!(
                    "mqtt.broker_address {:?} must be a tailnet IP when using [tailscale] (no MagicDNS support yet)",
                    m.broker_address
                ));
            }
        }

        let t = &self.thresholds;
        if let (Some(lo), Some(hi)) = (t.temp_min_c, t.temp_max_c)
            && lo >= hi
        {
            return Err("the low temperature threshold must be below the high one".into());
        }
        if t.hysteresis_c < 0.0 {
            return Err("thresholds.hysteresis_c must not be negative".into());
        }
        if self.display.stale_after_secs == 0 {
            return Err("display.stale_after_secs must be > 0".into());
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Config, String> {
        let mut c: Config = toml::from_str(text).map_err(|e| e.to_string())?;
        c.fill_defaults()?;
        c.validate()?;
        Ok(c)
    }

    const MINIMAL: &str = "[mqtt]\nbroker_address = \"100.64.0.1\"\ntopic_prefix = \"climed/greenhouse/\"\n";

    #[test]
    fn minimal_config_gets_defaults() {
        let c = parse(MINIMAL).unwrap();
        assert_eq!(c.mqtt.topic("telemetry"), "climed/greenhouse/telemetry");
        assert_eq!(c.mqtt.source_name(), "greenhouse");
        assert_eq!(c.mqtt.client_id, "clime-monitor");
        assert_eq!(c.display.i2c_bus, 0);
        assert_eq!(c.display.i2c_address, 0x3c);
        assert!(c.thresholds.temp_max_c.is_none());
    }

    #[test]
    fn rejects_wildcards_and_bad_thresholds() {
        let wild = MINIMAL.replace("climed/greenhouse/", "climed/+");
        assert!(parse(&wild).is_err());
        let bad = format!("{MINIMAL}[thresholds]\ntemp_min_c = 30.0\ntemp_max_c = 20.0\n");
        assert!(parse(&bad).is_err());
    }

    #[test]
    fn fahrenheit_thresholds_and_units() {
        let c = parse(&format!(
            "{MINIMAL}[display]\nunits = \"f\"\n[thresholds]\ntemp_min_f = 50.0\ntemp_max_f = 100.0\n"
        ))
        .unwrap();
        assert_eq!(c.display.units, Units::Fahrenheit);
        assert!((c.thresholds.temp_min_c.unwrap() - 10.0).abs() < 1e-9);
        assert!((c.thresholds.temp_max_c.unwrap() - 37.777_777).abs() < 1e-5);
        assert!((Units::Fahrenheit.convert(37.777_777_8) - 100.0).abs() < 1e-6);

        let both = format!("{MINIMAL}[thresholds]\ntemp_max_c = 30.0\ntemp_max_f = 90.0\n");
        assert!(parse(&both).is_err());
    }

    #[cfg(feature = "tailscale")]
    #[test]
    fn tailnet_mode_needs_ip() {
        let c = format!(
            "{}[tailscale]\nauth_key = \"k\"\n",
            MINIMAL.replace("100.64.0.1", "broker.lan")
        );
        assert!(parse(&c).is_err());
    }
}
