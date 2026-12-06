//! Minimal MQTT 3.1.1 subscriber.
//!
//! `rumqttc::EventLoop` can only dial OS sockets, so (as in climed) we run rumqttc's v4 packet
//! codec over any byte stream; in production a TCP stream from the embedded tailnet node. Only
//! what a read-only monitor needs is implemented: CONNECT, SUBSCRIBE (QoS 0), receiving PUBLISH
//! and PINGREQ. Any I/O or protocol error poisons the session; the caller drops it and
//! reconnects.

use std::time::Duration;

use bytes::BytesMut;
use rumqttc::mqttbytes::{
    Error as CodecError, QoS,
    v4::{
        ConnAck, Connect, ConnectReturnCode, Login, Packet, PubAck, Publish, SubAck, Subscribe, SubscribeFilter,
        SubscribeReasonCode,
    },
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    time::{Instant, timeout, timeout_at},
};

const MAX_PACKET: usize = 64 * 1024;
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, thiserror::Error)]
pub enum MqttError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("codec: {0}")]
    Codec(CodecError),
    #[error("broker refused connection: {0:?}")]
    Refused(ConnectReturnCode),
    #[error("broker refused subscription to {0}")]
    SubscribeRefused(String),
    #[error("broker closed the connection")]
    Closed,
    #[error("timed out waiting for {0}")]
    Timeout(&'static str),
    #[error("unexpected packet from broker: {0}")]
    Unexpected(String),
}

impl From<CodecError> for MqttError {
    fn from(e: CodecError) -> Self {
        match e {
            CodecError::Io(io) => Self::Io(io),
            other => Self::Codec(other),
        }
    }
}

pub struct MqttOptions {
    pub client_id: String,
    pub keep_alive: Duration,
    pub username: Option<String>,
    pub password: Option<String>,
}

pub struct MqttSession<S> {
    stream: S,
    rx: BytesMut,
    tx: BytesMut,
    keep_alive: Duration,
    last_sent: Instant,
    /// When our outstanding PINGREQ was sent, if any.
    ping_sent: Option<Instant>,
    /// Messages that arrived while waiting for a SUBACK.
    pending: Vec<Publish>,
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send> MqttSession<S> {
    pub async fn connect(stream: S, opts: &MqttOptions) -> Result<Self, MqttError> {
        let mut session = Self {
            stream,
            rx: BytesMut::with_capacity(1024),
            tx: BytesMut::with_capacity(256),
            keep_alive: opts.keep_alive,
            last_sent: Instant::now(),
            ping_sent: None,
            pending: Vec::new(),
        };

        let mut connect = Connect::new(opts.client_id.clone());
        connect.keep_alive = u16::try_from(opts.keep_alive.as_secs()).unwrap_or(u16::MAX);
        connect.clean_session = true;
        if let Some(user) = &opts.username {
            connect.login = Some(Login::new(user.clone(), opts.password.clone().unwrap_or_default()));
        }
        session.send(Packet::Connect(connect)).await?;

        match session.recv_timeout("CONNACK").await? {
            Packet::ConnAck(ConnAck {
                code: ConnectReturnCode::Success,
                ..
            }) => Ok(session),
            Packet::ConnAck(ConnAck { code, .. }) => Err(MqttError::Refused(code)),
            other => Err(MqttError::Unexpected(format!("{other:?}"))),
        }
    }

    /// Subscribe to `filters` at QoS 0 and wait for the SUBACK. A display only cares about the
    /// latest value, so there's no point in the broker queueing or redelivering.
    pub async fn subscribe(&mut self, filters: &[String]) -> Result<(), MqttError> {
        const PKID: u16 = 1;
        let mut sub = Subscribe::new_many(filters.iter().map(|f| SubscribeFilter::new(f.clone(), QoS::AtMostOnce)));
        sub.pkid = PKID;
        self.send(Packet::Subscribe(sub)).await?;

        loop {
            match self.recv_timeout("SUBACK").await? {
                Packet::SubAck(SubAck { pkid, return_codes }) if pkid == PKID => {
                    if let Some(i) = return_codes.iter().position(|c| *c == SubscribeReasonCode::Failure) {
                        let filter = filters.get(i).cloned().unwrap_or_default();
                        return Err(MqttError::SubscribeRefused(filter));
                    }
                    return Ok(());
                }
                // Brokers may start delivering (e.g. retained messages) before the SUBACK.
                Packet::Publish(p) => self.pending.push(p),
                other => tracing::debug!(packet = ?other, "ignoring packet while waiting for SUBACK"),
            }
        }
    }

    /// Wait for the next PUBLISH, sending keep-alive pings while idle. Errors if the broker stops
    /// answering pings.
    pub async fn next_publish(&mut self) -> Result<Publish, MqttError> {
        if !self.pending.is_empty() {
            return Ok(self.pending.remove(0));
        }
        loop {
            let deadline = match self.ping_sent {
                Some(sent) => sent + RESPONSE_TIMEOUT,
                None => self.last_sent + self.keep_alive / 2,
            };
            // `recv` is cancel-safe: partial packets stay in `self.rx`.
            match timeout_at(deadline, self.recv()).await {
                Ok(Ok(Packet::Publish(p))) => {
                    if p.qos != QoS::AtMostOnce {
                        // We asked for QoS 0, but acknowledge anything else so the broker doesn't
                        // keep redelivering.
                        self.send(Packet::PubAck(PubAck::new(p.pkid))).await?;
                    }
                    return Ok(p);
                }
                Ok(Ok(Packet::PingResp)) => self.ping_sent = None,
                Ok(Ok(other)) => tracing::debug!(packet = ?other, "ignoring unexpected MQTT packet"),
                Ok(Err(e)) => return Err(e),
                Err(_) if self.ping_sent.is_some() => return Err(MqttError::Timeout("PINGRESP")),
                Err(_) => {
                    self.send(Packet::PingReq).await?;
                    self.ping_sent = Some(Instant::now());
                }
            }
        }
    }

    async fn send(&mut self, packet: Packet) -> Result<(), MqttError> {
        self.tx.clear();
        packet.write(&mut self.tx, MAX_PACKET)?;
        timeout(RESPONSE_TIMEOUT, async {
            self.stream.write_all(&self.tx).await?;
            self.stream.flush().await
        })
        .await
        .map_err(|_| MqttError::Timeout("write"))??;
        self.last_sent = Instant::now();
        Ok(())
    }

    async fn recv_timeout(&mut self, what: &'static str) -> Result<Packet, MqttError> {
        timeout(RESPONSE_TIMEOUT, self.recv())
            .await
            .map_err(|_| MqttError::Timeout(what))?
    }

    async fn recv(&mut self) -> Result<Packet, MqttError> {
        loop {
            match Packet::read(&mut self.rx, MAX_PACKET) {
                Ok(packet) => return Ok(packet),
                Err(CodecError::InsufficientBytes(_)) => {
                    if self.stream.read_buf(&mut self.rx).await? == 0 {
                        return Err(MqttError::Closed);
                    }
                }
                Err(e) => return Err(e.into()),
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use tokio::io::DuplexStream;

    use super::*;

    async fn broker_recv(s: &mut DuplexStream, buf: &mut BytesMut) -> Packet {
        loop {
            match Packet::read(buf, MAX_PACKET) {
                Ok(p) => return p,
                Err(CodecError::InsufficientBytes(_)) => {
                    assert!(s.read_buf(buf).await.unwrap() > 0, "client hung up");
                }
                Err(e) => panic!("{e}"),
            }
        }
    }

    async fn broker_send(s: &mut DuplexStream, p: Packet) {
        let mut b = BytesMut::new();
        p.write(&mut b, MAX_PACKET).unwrap();
        s.write_all(&b).await.unwrap();
    }

    fn opts() -> MqttOptions {
        MqttOptions {
            client_id: "mon".into(),
            keep_alive: Duration::from_secs(10),
            username: None,
            password: None,
        }
    }

    async fn accept(broker: &mut DuplexStream, buf: &mut BytesMut) {
        assert!(matches!(broker_recv(broker, buf).await, Packet::Connect(_)));
        broker_send(broker, Packet::ConnAck(ConnAck::new(ConnectReturnCode::Success, false))).await;
    }

    #[tokio::test]
    async fn subscribe_and_receive() {
        let (client, mut broker) = tokio::io::duplex(4096);
        let broker_task = tokio::spawn(async move {
            let mut buf = BytesMut::new();
            accept(&mut broker, &mut buf).await;
            let Packet::Subscribe(sub) = broker_recv(&mut broker, &mut buf).await else {
                panic!("expected SUBSCRIBE");
            };
            assert_eq!(sub.filters.len(), 2);
            assert_eq!(sub.filters[0].path, "climed/gh/telemetry");
            let codes = vec![SubscribeReasonCode::Success(QoS::AtMostOnce); 2];
            broker_send(&mut broker, Packet::SubAck(SubAck::new(sub.pkid, codes))).await;

            let mut p = Publish::new("climed/gh/telemetry", QoS::AtLeastOnce, b"{}".to_vec());
            p.pkid = 7;
            broker_send(&mut broker, Packet::Publish(p)).await;
            // QoS 1 deliveries must be acknowledged.
            assert!(matches!(
                broker_recv(&mut broker, &mut buf).await,
                Packet::PubAck(PubAck { pkid: 7 })
            ));
        });

        let mut s = MqttSession::connect(client, &opts()).await.unwrap();
        s.subscribe(&["climed/gh/telemetry".into(), "climed/gh/alert/#".into()])
            .await
            .unwrap();
        let p = s.next_publish().await.unwrap();
        assert_eq!(p.topic, "climed/gh/telemetry");
        broker_task.await.unwrap();
    }

    #[tokio::test]
    async fn refused_subscription_is_an_error() {
        let (client, mut broker) = tokio::io::duplex(4096);
        tokio::spawn(async move {
            let mut buf = BytesMut::new();
            accept(&mut broker, &mut buf).await;
            let Packet::Subscribe(sub) = broker_recv(&mut broker, &mut buf).await else {
                panic!("expected SUBSCRIBE");
            };
            let codes = vec![
                SubscribeReasonCode::Success(QoS::AtMostOnce),
                SubscribeReasonCode::Failure,
            ];
            broker_send(&mut broker, Packet::SubAck(SubAck::new(sub.pkid, codes))).await;
        });
        let mut s = MqttSession::connect(client, &opts()).await.unwrap();
        match s.subscribe(&["a".into(), "b".into()]).await {
            Err(MqttError::SubscribeRefused(f)) => assert_eq!(f, "b"),
            other => panic!("unexpected {:?}", other.err()),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn pings_when_idle_and_fails_without_pong() {
        let (client, mut broker) = tokio::io::duplex(4096);
        let broker_task = tokio::spawn(async move {
            let mut buf = BytesMut::new();
            accept(&mut broker, &mut buf).await;
            // First ping is answered, second isn't.
            assert!(matches!(broker_recv(&mut broker, &mut buf).await, Packet::PingReq));
            broker_send(&mut broker, Packet::PingResp).await;
            assert!(matches!(broker_recv(&mut broker, &mut buf).await, Packet::PingReq));
            broker // keep the stream open
        });
        let mut s = MqttSession::connect(client, &opts()).await.unwrap();
        match s.next_publish().await {
            Err(MqttError::Timeout("PINGRESP")) => {}
            other => panic!("unexpected {:?}", other.map(|p| p.topic)),
        }
        drop(broker_task.await.unwrap());
    }
}
