//! What the display shows: the latest climed reading, connection state and alert state, updated
//! from MQTT messages.

use std::time::Instant;

use serde::Deserialize;

use crate::config::{Thresholds, Units};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Link {
    /// Joining the tailnet / dialing the broker.
    Connecting,
    /// Subscribed and receiving.
    Connected,
    /// Lost the broker; retrying.
    Down,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TempAlert {
    High,
    Low,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Reading {
    pub temperature_c: f64,
    /// `None` when climed's sensor has no humidity sensor (BMP280).
    pub humidity_pct: Option<f64>,
    pub received: Instant,
}

/// One snapshot of everything on screen. Cheap to clone; the display thread takes a copy per frame.
#[derive(Debug, Clone)]
pub struct Snapshot {
    /// The climed device we're watching.
    pub source: String,
    pub link: Link,
    pub reading: Option<Reading>,
    /// The temperature before `reading`, for the trend arrow.
    pub previous_temp_c: Option<f64>,
    /// climed's retained status: `Some(false)` when it has gone offline.
    pub source_online: Option<bool>,
    /// Alert from our own thresholds.
    pub local_alert: Option<TempAlert>,
    /// Alerts raised by climed and not yet cleared.
    pub remote_high: Option<Raised>,
    pub remote_low: Option<Raised>,
    pub thresholds: Thresholds,
    /// Display unit for temperatures. All values above are kept in °C.
    pub units: Units,
}

/// A message on one of the climed topics we subscribe to.
#[derive(Debug, PartialEq)]
pub enum Message {
    Telemetry {
        temperature_c: f64,
        humidity_pct: Option<f64>,
    },
    Status {
        online: bool,
    },
    Alert {
        alert: TempAlert,
        raised: bool,
        /// The climed threshold that was crossed, °C.
        limit_c: Option<f64>,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum ParseError {
    #[error("not a topic we handle")]
    Ignored,
    #[error("bad payload: {0}")]
    Payload(#[from] serde_json::Error),
}

#[derive(Deserialize)]
struct TelemetryPayload {
    temperature_c: f64,
    /// climed omits this with a BMP280.
    #[serde(default)]
    humidity_pct: Option<f64>,
}

#[derive(Deserialize)]
struct AlertPayload {
    limit: Option<f64>,
}

/// An alert climed has raised and not yet cleared.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Raised {
    /// climed's threshold, °C.
    pub limit_c: Option<f64>,
}

#[derive(Deserialize)]
struct StatusPayload {
    state: String,
}

impl Message {
    /// Parse a message on `<prefix>/telemetry`, `<prefix>/status` or
    /// `<prefix>/alert/<condition>/<raised|cleared>`.
    pub fn parse(prefix: &str, topic: &str, payload: &[u8]) -> Result<Self, ParseError> {
        let suffix = topic
            .strip_prefix(prefix)
            .and_then(|s| s.strip_prefix('/'))
            .ok_or(ParseError::Ignored)?;
        let parts: Vec<&str> = suffix.split('/').collect();
        match parts.as_slice() {
            ["telemetry"] => {
                let t: TelemetryPayload = serde_json::from_slice(payload)?;
                Ok(Self::Telemetry {
                    temperature_c: t.temperature_c,
                    humidity_pct: t.humidity_pct,
                })
            }
            ["status"] => {
                let s: StatusPayload = serde_json::from_slice(payload)?;
                Ok(Self::Status {
                    online: s.state == "online",
                })
            }
            ["alert", condition, state] => {
                let alert = match *condition {
                    "temp_high" => TempAlert::High,
                    "temp_low" => TempAlert::Low,
                    _ => return Err(ParseError::Ignored),
                };
                let raised = match *state {
                    "raised" => true,
                    "cleared" => false,
                    _ => return Err(ParseError::Ignored),
                };
                // The limit is informational; don't drop the alert if the payload is odd.
                let limit_c = serde_json::from_slice::<AlertPayload>(payload)
                    .ok()
                    .and_then(|p| p.limit);
                Ok(Self::Alert { alert, raised, limit_c })
            }
            _ => Err(ParseError::Ignored),
        }
    }
}

impl Snapshot {
    pub fn new(source: String, thresholds: Thresholds) -> Self {
        Self {
            source,
            link: Link::Connecting,
            reading: None,
            previous_temp_c: None,
            source_online: None,
            local_alert: None,
            remote_high: None,
            remote_low: None,
            thresholds,
            units: Units::Celsius,
        }
    }

    /// The alert to show, if any. A high alert wins if (implausibly) both are active.
    pub fn alert(&self) -> Option<TempAlert> {
        let high = self.local_alert == Some(TempAlert::High) || self.remote_high.is_some();
        let low = self.local_alert == Some(TempAlert::Low) || self.remote_low.is_some();
        match (high, low) {
            (true, _) => Some(TempAlert::High),
            (_, true) => Some(TempAlert::Low),
            _ => None,
        }
    }

    /// The limit (°C) behind the current alert, and whether it is climed's rather than ours.
    /// Our own limit wins when both apply.
    pub fn alert_limit(&self) -> Option<(f64, bool)> {
        let alert = self.alert()?;
        if self.local_alert == Some(alert) {
            let limit = match alert {
                TempAlert::High => self.thresholds.temp_max_c,
                TempAlert::Low => self.thresholds.temp_min_c,
            };
            return limit.map(|l| (l, false));
        }
        let remote = match alert {
            TempAlert::High => self.remote_high,
            TempAlert::Low => self.remote_low,
        };
        remote.and_then(|r| r.limit_c).map(|l| (l, true))
    }

    pub fn set_link(&mut self, link: Link) {
        self.link = link;
        if link != Link::Connected {
            // climed's "cleared" messages aren't retained, so while disconnected we can't know
            // whether its alerts are still active. Forget them; local thresholds still apply, and
            // climed re-sends reminders for ongoing alerts.
            self.remote_high = None;
            self.remote_low = None;
        }
    }

    pub fn apply(&mut self, msg: Message, now: Instant) {
        match msg {
            Message::Telemetry {
                temperature_c,
                humidity_pct,
            } => {
                self.previous_temp_c = self.reading.map(|r| r.temperature_c);
                self.reading = Some(Reading {
                    temperature_c,
                    humidity_pct,
                    received: now,
                });
                self.local_alert = evaluate(&self.thresholds, self.local_alert, temperature_c);
                // A fresh reading means the sensor is up, whatever the last status said.
                self.source_online = Some(true);
            }
            Message::Status { online } => self.source_online = Some(online),
            Message::Alert { .. } if !self.thresholds.climed_alerts => {}
            Message::Alert { alert, raised, limit_c } => {
                let state = raised.then_some(Raised { limit_c });
                match alert {
                    TempAlert::High => self.remote_high = state,
                    TempAlert::Low => self.remote_low = state,
                }
            }
        }
    }
}

/// Threshold check with hysteresis: once raised, an alert holds until the temperature is back
/// inside the limit by `hysteresis_c`.
fn evaluate(t: &Thresholds, current: Option<TempAlert>, temp: f64) -> Option<TempAlert> {
    let h = t.hysteresis_c;
    if let Some(max) = t.temp_max_c {
        let limit = if current == Some(TempAlert::High) { max - h } else { max };
        if temp > limit {
            return Some(TempAlert::High);
        }
    }
    if let Some(min) = t.temp_min_c {
        let limit = if current == Some(TempAlert::Low) { min + h } else { min };
        if temp < limit {
            return Some(TempAlert::Low);
        }
    }
    None
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const P: &str = "climed/gh";

    fn thresholds() -> Thresholds {
        Thresholds {
            temp_max_c: Some(30.0),
            temp_min_c: Some(5.0),
            hysteresis_c: 0.5,
            ..Thresholds::default()
        }
    }

    #[test]
    fn parses_climed_payloads() {
        let t = br#"{"temperature_c":21.47,"humidity_pct":48.3,"pressure_hpa":1012.6,"device":"gh","ts":1}"#;
        assert_eq!(
            Message::parse(P, "climed/gh/telemetry", t).unwrap(),
            Message::Telemetry {
                temperature_c: 21.47,
                humidity_pct: Some(48.3)
            }
        );
        // A BMP280 has no humidity sensor, so climed leaves the field out.
        let t = br#"{"temperature_c":21.47,"pressure_hpa":1012.6,"device":"gh","ts":1}"#;
        assert_eq!(
            Message::parse(P, "climed/gh/telemetry", t).unwrap(),
            Message::Telemetry {
                temperature_c: 21.47,
                humidity_pct: None
            }
        );
        let s = br#"{"state":"offline","version":"0.1.0","tailnet_ip":null}"#;
        assert_eq!(
            Message::parse(P, "climed/gh/status", s).unwrap(),
            Message::Status { online: false }
        );
        let a = br#"{"condition":"temp_high","state":"raised","reminder":false,"value":31.2,"limit":30.0}"#;
        assert_eq!(
            Message::parse(P, "climed/gh/alert/temp_high/raised", a).unwrap(),
            Message::Alert {
                alert: TempAlert::High,
                raised: true,
                limit_c: Some(30.0),
            }
        );
    }

    #[test]
    fn ignores_other_topics() {
        for topic in [
            "climed/gh/status/log",
            "climed/gh/alert/humidity_low/raised",
            "climed/other/telemetry",
            "climed/ghx/telemetry",
        ] {
            assert!(
                matches!(Message::parse(P, topic, b"{}"), Err(ParseError::Ignored)),
                "{topic}"
            );
        }
        assert!(matches!(
            Message::parse(P, "climed/gh/telemetry", b"nope"),
            Err(ParseError::Payload(_))
        ));
    }

    #[test]
    fn hysteresis() {
        let t = thresholds();
        assert_eq!(evaluate(&t, None, 30.0), None);
        assert_eq!(evaluate(&t, None, 30.1), Some(TempAlert::High));
        assert_eq!(evaluate(&t, Some(TempAlert::High), 29.6), Some(TempAlert::High));
        assert_eq!(evaluate(&t, Some(TempAlert::High), 29.5), None);
        assert_eq!(evaluate(&t, None, 4.9), Some(TempAlert::Low));
        assert_eq!(evaluate(&t, Some(TempAlert::Low), 5.4), Some(TempAlert::Low));
        assert_eq!(evaluate(&t, Some(TempAlert::Low), 5.5), None);
        assert_eq!(evaluate(&Thresholds::default(), None, 99.0), None);
    }

    #[test]
    fn remote_alerts_combine_and_reset_on_disconnect() {
        let now = Instant::now();
        let mut s = Snapshot::new("gh".into(), Thresholds::default());
        s.set_link(Link::Connected);
        s.apply(
            Message::Alert {
                alert: TempAlert::Low,
                raised: true,
                limit_c: None,
            },
            now,
        );
        assert_eq!(s.alert(), Some(TempAlert::Low));
        s.set_link(Link::Down);
        assert_eq!(s.alert(), None);
    }

    /// Local limits of 50-100 °F, climed's own limit 30 °C, reading 88.8 °F (31.6 °C): the alert
    /// is climed's, and must quote climed's limit, not ours. With `climed_alerts = false` there
    /// is no alert at all.
    #[test]
    fn climed_alert_quotes_climed_limit_and_can_be_ignored() {
        let now = Instant::now();
        let local = Thresholds {
            temp_min_c: Some(10.0),
            temp_max_c: Some(37.78),
            ..Thresholds::default()
        };
        let feed = |s: &mut Snapshot| {
            s.set_link(Link::Connected);
            s.apply(
                Message::Telemetry {
                    temperature_c: 31.6,
                    humidity_pct: Some(40.0),
                },
                now,
            );
            s.apply(
                Message::Alert {
                    alert: TempAlert::High,
                    raised: true,
                    limit_c: Some(30.0),
                },
                now,
            );
        };

        let mut s = Snapshot::new("gh".into(), local.clone());
        feed(&mut s);
        assert_eq!(s.alert(), Some(TempAlert::High));
        assert_eq!(s.alert_limit(), Some((30.0, true)));

        let mut s = Snapshot::new(
            "gh".into(),
            Thresholds {
                climed_alerts: false,
                ..local
            },
        );
        feed(&mut s);
        assert_eq!(s.alert(), None);
    }

    #[test]
    fn telemetry_updates_reading_trend_and_local_alert() {
        let now = Instant::now();
        let mut s = Snapshot::new("gh".into(), thresholds());
        let tel = |t| Message::Telemetry {
            temperature_c: t,
            humidity_pct: Some(50.0),
        };
        s.apply(tel(25.0), now);
        assert_eq!(s.alert(), None);
        s.apply(tel(31.0), now);
        assert_eq!(s.previous_temp_c, Some(25.0));
        assert_eq!(s.alert(), Some(TempAlert::High));
        assert_eq!(s.source_online, Some(true));
    }
}
