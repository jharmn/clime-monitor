//! Wiring: a network task feeds MQTT messages into a [`Snapshot`] (a `watch` channel), and a
//! display thread renders the latest snapshot every frame.

use std::{
    future::Future,
    pin::pin,
    thread,
    time::{Duration, Instant},
};

use tokio::sync::watch;

use crate::{
    config::{Config, Thresholds},
    display::{Frame, Screen},
    mqtt::{MqttOptions, MqttSession},
    state::{Link, Message, ParseError, Snapshot},
    transport::Transport,
    ui,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const SCREEN_RETRY: Duration = Duration::from_secs(5);

/// Opens the output device. Called again after an I/O error, so a loose expansion board
/// recovers without a restart.
pub type ScreenFactory = Box<dyn FnMut() -> Result<Box<dyn Screen>, String> + Send>;

pub async fn run(config: Config, screen: ScreenFactory, shutdown: impl Future<Output = ()>) {
    let mut snapshot = Snapshot::new(config.mqtt.source_name().to_owned(), config.thresholds.clone());
    snapshot.units = config.display.units;
    let (tx, rx) = watch::channel(snapshot);
    let display = spawn_display(screen, rx, config.display.stale_after());

    let mut shutdown = pin!(shutdown);
    tokio::select! {
        transport = Transport::connect_with_retry(&config) => {
            if let Some(ip) = transport.tailnet_ip() {
                tracing::info!(%ip, "on the tailnet");
            }
            tokio::select! {
                () = subscribe_forever(&config, &transport, &tx) => {}
                () = &mut shutdown => {}
            }
            transport.shutdown().await;
        }
        () = &mut shutdown => {}
    }

    tracing::info!("shutting down");
    drop(tx); // tells the display thread to blank the panel and exit
    let _ = tokio::task::spawn_blocking(move || display.join()).await;
}

/// Development mode: no network, a simulated climate that drifts through the normal range and
/// both alert states.
pub async fn demo(screen: ScreenFactory, shutdown: impl Future<Output = ()>) {
    let thresholds = Thresholds {
        temp_max_c: Some(30.0),
        temp_min_c: Some(5.0),
        hysteresis_c: 0.5,
        ..Thresholds::default()
    };
    let mut snapshot = Snapshot::new("demo".into(), thresholds);
    snapshot.set_link(Link::Connected);
    let (tx, rx) = watch::channel(snapshot);
    let display = spawn_display(screen, rx, Duration::from_secs(300));

    let feed = async {
        let start = Instant::now();
        let mut interval = tokio::time::interval(Duration::from_secs(2));
        loop {
            interval.tick().await;
            // One cycle a minute between -2 °C and 38 °C.
            let t = start.elapsed().as_secs_f64();
            let temp = 18.0 + 20.0 * (t * std::f64::consts::TAU / 60.0).sin();
            let hum = 50.0 + 15.0 * (t * std::f64::consts::TAU / 47.0).cos();
            tx.send_modify(|s| {
                s.apply(
                    Message::Telemetry {
                        temperature_c: (temp * 100.0).round() / 100.0,
                        humidity_pct: Some((hum * 10.0).round() / 10.0),
                    },
                    Instant::now(),
                );
            });
        }
    };
    tokio::select! {
        () = feed => {}
        () = shutdown => {}
    }
    drop(tx);
    let _ = tokio::task::spawn_blocking(move || display.join()).await;
}

/// Keep an MQTT subscription to the climed topics up, forever, feeding messages into `tx`.
async fn subscribe_forever(config: &Config, transport: &Transport, tx: &watch::Sender<Snapshot>) {
    const MIN: Duration = Duration::from_secs(2);
    const MAX: Duration = Duration::from_secs(60);
    let mut delay = MIN;
    loop {
        let result = subscribe_once(config, transport, tx, &mut delay).await;
        tx.send_modify(|s| s.set_link(Link::Down));
        if let Err(e) = result {
            tracing::warn!(error = %e, retry_in_secs = delay.as_secs(), "MQTT connection lost");
        }
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(MAX);
    }
}

#[derive(Debug, thiserror::Error)]
enum SessionError {
    #[error(transparent)]
    Transport(#[from] crate::transport::TransportError),
    #[error(transparent)]
    Mqtt(#[from] crate::mqtt::MqttError),
}

async fn subscribe_once(
    config: &Config,
    transport: &Transport,
    tx: &watch::Sender<Snapshot>,
    delay: &mut Duration,
) -> Result<(), SessionError> {
    let m = &config.mqtt;
    let stream = transport
        .tcp_connect(&m.broker_address, m.port, CONNECT_TIMEOUT)
        .await?;
    let opts = MqttOptions {
        client_id: m.client_id.clone(),
        keep_alive: Duration::from_secs(m.keep_alive_secs),
        username: m.username.clone(),
        password: m.password.clone(),
    };
    let mut session = MqttSession::connect(stream, &opts).await?;
    let filters = [m.topic("telemetry"), m.topic("status"), m.topic("alert/#")];
    session.subscribe(&filters).await?;

    tracing::info!(broker = %m.broker_address, prefix = %m.topic_prefix, "subscribed");
    tx.send_modify(|s| s.set_link(Link::Connected));
    *delay = Duration::from_secs(2);

    loop {
        let p = session.next_publish().await?;
        match Message::parse(&m.topic_prefix, &p.topic, &p.payload) {
            Ok(msg) => {
                tracing::debug!(topic = %p.topic, ?msg, "message");
                tx.send_modify(|s| s.apply(msg, Instant::now()));
            }
            Err(ParseError::Ignored) => {}
            Err(e) => tracing::warn!(topic = %p.topic, error = %e, "ignoring malformed message"),
        }
    }
}

/// The display runs on its own thread: I2C writes block, and a frame every 200 ms shouldn't
/// compete with the async runtime. It exits (blanking the panel) when the sender is dropped.
fn spawn_display(
    mut open: ScreenFactory,
    rx: watch::Receiver<Snapshot>,
    stale_after: Duration,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut screen: Option<Box<dyn Screen>> = None;
        let mut retry_at = Instant::now();
        let mut last: Option<Frame> = None;
        let mut reported = false;
        let mut tick: u64 = 0;

        while rx.has_changed().is_ok() {
            let now = Instant::now();
            if screen.is_none() && now >= retry_at {
                match open() {
                    Ok(s) => {
                        tracing::info!("display ready");
                        screen = Some(s);
                        last = None;
                        reported = false;
                    }
                    Err(e) => {
                        if !reported {
                            tracing::error!(error = %e, "cannot open display; retrying");
                            reported = true;
                        }
                        retry_at = now + SCREEN_RETRY;
                    }
                }
            }

            let snapshot = rx.borrow().clone();
            let frame = ui::render(&snapshot, now, tick, stale_after);
            if let Some(s) = &mut screen
                && last.as_ref() != Some(&frame)
            {
                match s.show(&frame) {
                    Ok(()) => last = Some(frame),
                    Err(e) => {
                        tracing::error!(error = %e, "display write failed; reopening");
                        screen = None;
                        retry_at = now + SCREEN_RETRY;
                    }
                }
            }

            tick = tick.wrapping_add(1);
            thread::sleep(ui::FRAME_INTERVAL.saturating_sub(now.elapsed()));
        }

        if let Some(mut s) = screen {
            s.off();
        }
    })
}
