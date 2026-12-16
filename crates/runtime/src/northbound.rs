//! Northbound MQTT publisher — edge runtime → plant platform (supOS /
//! Tier0).
//!
//! MQTT only, by design: the platform ingests MQTT natively, and the
//! northbound link is a *data* path. Southbound control stays on the
//! device layer (OPC UA → DCS, EtherCAT, Modbus).
//!
//! Topics (prefix defaults to `ia2/<project>`):
//!   - `<prefix>/status`    retained `online` / `offline`, with an MQTT
//!     Last-Will so the platform sees crashes too, not just clean exits.
//!   - `<prefix>/snapshot`  every `publish_interval_ms`:
//!     `{"ts_us":…,"scan":…,"values":{"FT0202":12.7,"alarm_h":true,…}}`
//!     Values are JSON numbers and booleans where representable.
//!     Large integers use typed literals to preserve every bit.
//!   - `<prefix>/write`     subscribed only when `allow_write = true`:
//!     `{"name":"sp_flow","value":12.5}` → one-shot variable write,
//!     same semantics as POST /write (the program can overwrite next
//!     scan; use program logic to latch setpoints).

mod snapshot;
mod write;
use snapshot::snapshot_json;
use write::handle_write;

use std::sync::Arc;
use std::time::Duration;

use ia2_engine::{ProgramHandle, VarSnapshot};
use parking_lot::Mutex;
use project::MqttNorthbound;
use rumqttc::{AsyncClient, Event, LastWill, MqttOptions, Packet, QoS};

pub struct NorthboundCtx {
    pub config: MqttNorthbound,
    pub project_name: String,
    pub latest: Arc<Mutex<Option<crate::SnapshotFrame>>>,
    pub handle: ProgramHandle,
    /// Write-audit ring shared with the HTTP handlers — northbound
    /// writes are recorded with origin `mqtt` (ADR-0002 attribution).
    pub audit: crate::commands::AuditLog,
    /// The task that keeps `latest` current. When alarm evaluation is lost,
    /// `latest` is frozen, so publishing it would hand the platform an old
    /// value every interval, with a retained `online` beside it.
    pub tap: Arc<crate::tap::TapStatus>,
}

/// What the publisher is telling the platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Feed {
    /// Snapshots are current; the retained status is `online`.
    Live,
    /// The runtime is up but cannot supply a live snapshot (see
    /// `supervisor::assess`): `latest` is frozen. No snapshot is published,
    /// and the retained status is `degraded`, so an absent snapshot is a
    /// stated condition and not just silence.
    Degraded,
}

impl Feed {
    pub(crate) fn status_text(self) -> &'static str {
        match self {
            Feed::Live => "online",
            Feed::Degraded => "degraded",
        }
    }
}

/// One publisher tick's decision, pure so every transition is testable.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct FeedStep {
    pub next: Feed,
    /// The retained status to publish now: only on a change, and never a stale
    /// `online`.
    pub status: Option<&'static str>,
    /// Whether this tick's snapshot may be published.
    pub publish_snapshot: bool,
}

pub(crate) fn feed_step(prev: Feed, lost: bool) -> FeedStep {
    let next = if lost { Feed::Degraded } else { Feed::Live };
    FeedStep {
        next,
        status: (next != prev).then(|| next.status_text()),
        publish_snapshot: next == Feed::Live,
    }
}

/// Spawn the northbound task without an explicit shutdown signal (tests).
#[cfg(test)]
pub fn spawn(ctx: NorthboundCtx) -> tokio::task::JoinHandle<()> {
    tokio::spawn(run(ctx, None))
}

/// Spawn the northbound task with a shutdown watch receiver. When `shutdown`
/// flips to `true`, the client attempts a brief
/// retained `"offline"` publish + clean MQTT `DISCONNECT`.
pub fn spawn_with_shutdown(
    ctx: NorthboundCtx,
    shutdown: tokio::sync::watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(run(ctx, Some(shutdown)))
}

impl FeedStep {
    /// Always announce the current state on connection or reconnection.
    fn announcement(&self, connected: bool) -> Option<&'static str> {
        if connected {
            Some(self.next.status_text())
        } else {
            self.status
        }
    }
}

fn qos_of(q: u8) -> QoS {
    match q {
        0 => QoS::AtMostOnce,
        _ => QoS::AtLeastOnce,
    }
}

const MAX_INCOMING_PACKET_BYTES: usize = 64 * 1024;
const MAX_OUTGOING_PACKET_BYTES: usize = 1024 * 1024;
const MAX_SNAPSHOT_PAYLOAD_BYTES: usize = MAX_OUTGOING_PACKET_BYTES - 4096;

type Shutdown = Option<tokio::sync::watch::Receiver<bool>>;
type Writes = tokio::sync::mpsc::Sender<axum::body::Bytes>;

async fn stopping(shutdown: &mut Shutdown) {
    match shutdown {
        Some(rx) => {
            let _ = rx.wait_for(|v| *v).await;
        }
        None => std::future::pending::<()>().await,
    }
}

/// The scan, broker and a single FIFO write consumer have different rates.
/// Keep the transport moving while a command waits for its scan receipt.
/// Dropping the top-level task drops both halves, including the TCP socket.
async fn run(ctx: NorthboundCtx, shutdown: Shutdown) {
    let link = Link::new(&ctx);
    tracing::info!(broker = %ctx.config.broker_host, port = ctx.config.broker_port,
        topic = %link.snapshot, allow_write = ctx.config.allow_write, "northbound MQTT starting");
    if ctx.config.allow_write {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<axum::body::Bytes>(64);
        let writer = async {
            while let Some(payload) = rx.recv().await {
                if rx.is_closed() || shutdown.as_ref().is_some_and(|s| *s.borrow()) {
                    write::refused_packet(&ctx, &payload, "runtime is stopping");
                } else {
                    handle_write(&ctx, &payload).await;
                }
            }
        };
        tokio::join!(link.serve(shutdown.clone(), Some(tx)), writer);
    } else {
        link.serve(shutdown, None).await;
    }
}

struct Link<'a> {
    ctx: &'a NorthboundCtx,
    options: MqttOptions,
    qos: QoS,
    interval: Duration,
    status: String,
    snapshot: String,
    write: String,
}

impl<'a> Link<'a> {
    fn new(ctx: &'a NorthboundCtx) -> Self {
        let cfg = &ctx.config;
        let client_id = if cfg.client_id.is_empty() {
            format!("ia2-{}", ctx.project_name)
        } else {
            cfg.client_id.clone()
        };
        let prefix = if cfg.topic_prefix.is_empty() {
            format!("ia2/{}", ctx.project_name)
        } else {
            cfg.topic_prefix.trim_end_matches('/').to_string()
        };
        let status = format!("{prefix}/status");
        let qos = qos_of(cfg.qos);
        let mut options = MqttOptions::new(client_id, &cfg.broker_host, cfg.broker_port);
        options.set_keep_alive(Duration::from_secs(15));
        options.set_max_packet_size(MAX_INCOMING_PACKET_BYTES, MAX_OUTGOING_PACKET_BYTES);
        options.set_last_will(LastWill::new(status.clone(), "offline", qos, true));
        if !cfg.username.is_empty() {
            options.set_credentials(&cfg.username, &cfg.password);
        }
        Self {
            ctx,
            options,
            qos,
            status,
            interval: Duration::from_millis(cfg.publish_interval_ms.max(100) as u64),
            snapshot: format!("{prefix}/snapshot"),
            write: format!("{prefix}/write"),
        }
    }

    async fn serve(&self, mut shutdown: Shutdown, writes: Option<Writes>) {
        loop {
            // Each connection starts empty. Neither QoS retransmissions nor
            // a queue of snapshots from the last connection represents now.
            let (client, mut events) = AsyncClient::new(self.options.clone(), 4);
            let connected = tokio::select! {
                biased;
                _ = stopping(&mut shutdown) => return,
                event = events.poll() => match event {
                    Ok(Event::Incoming(Packet::ConnAck(_))) => true,
                    other => {
                        tracing::warn!(?other, "MQTT connection failed");
                        false
                    }
                }
            };
            if connected {
                let pump = self.pump(&mut events, writes.as_ref());
                tokio::pin!(pump);
                tokio::select! {
                    biased;
                    _ = stopping(&mut shutdown) => {
                        // Keep driving the very same poll future while sending
                        // offline. Never cancel an in-progress packet flush.
                        let goodbye = async {
                            if client.publish(&self.status, self.qos, true, "offline").await.is_ok() {
                                let _ = client.disconnect().await;
                            }
                        };
                        let _ = tokio::time::timeout(Duration::from_millis(300), async {
                            tokio::select! {
                                _ = &mut pump => {}
                                _ = goodbye => { pump.await; }
                            }
                        }).await;
                        return;
                    }
                    _ = &mut pump => {}
                    result = self.publish(&client) => {
                        if let Err(e) = result { tracing::warn!(%e, "MQTT publish failed"); }
                    }
                }
            }
            tokio::select! {
                _ = stopping(&mut shutdown) => return,
                _ = tokio::time::sleep(Duration::from_secs(3)) => {}
            }
        }
    }

    async fn pump(&self, events: &mut rumqttc::EventLoop, writes: Option<&Writes>) {
        loop {
            match events.poll().await {
                Ok(Event::Incoming(Packet::Publish(p))) if p.topic == self.write => {
                    let Some(tx) = writes else { continue };
                    // MQTT 3.1.1 §3.3.1.3 marks retained replays on subscribe.
                    if p.retain {
                        write::refused_packet(self.ctx, &p.payload, "retained MQTT write replay");
                    } else if let Err(e) = tx.try_send(p.payload) {
                        write::refused_packet(
                            self.ctx,
                            &e.into_inner(),
                            "MQTT write queue unavailable",
                        );
                    }
                }
                Ok(Event::Incoming(Packet::SubAck(ack)))
                    if ack
                        .return_codes
                        .iter()
                        .any(|v| matches!(v, rumqttc::SubscribeReasonCode::Failure)) =>
                {
                    tracing::warn!(topic = self.write, "broker refused MQTT write subscription");
                }
                Ok(Event::Outgoing(rumqttc::Outgoing::Disconnect)) => return,
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!(%e, "MQTT transport interrupted");
                    return;
                }
            }
        }
    }

    async fn publish(&self, client: &AsyncClient) -> Result<(), rumqttc::ClientError> {
        if self.ctx.config.allow_write {
            client.subscribe(&self.write, self.qos).await?;
        }
        let mut fault = self.ctx.handle.fault_watch();
        let mut failed = fault.borrow_and_update().is_some();
        let mut tick = tokio::time::interval(self.interval);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut previous = None;
        loop {
            tokio::select! {
                biased;
                _ = fault.changed(), if !failed => failed = true,
                _ = tick.tick() => {}
            }
            let lost = failed || crate::supervisor::assess(&self.ctx.tap.health()).is_some();
            let frame = if lost {
                None
            } else {
                self.ctx.latest.lock().clone()
            };
            let (mut payload, mut degraded) = (None, lost);
            if let Some(frame) = frame {
                match ia2_engine::background::run(move || snapshot_json(&frame)).await {
                    Ok(Ok(data)) => payload = Some(data),
                    error => {
                        if previous != Some(Feed::Degraded) {
                            tracing::warn!(?error, "northbound snapshot unavailable");
                        }
                        degraded = true;
                    }
                }
            }
            // A VM trap during serialization invalidates this publication.
            failed |= fault.borrow().is_some();
            let step = feed_step(previous.unwrap_or(Feed::Live), failed || degraded);
            if let Some(status) = step.announcement(previous.is_none()) {
                client.publish(&self.status, self.qos, true, status).await?;
                tracing::info!(status, "MQTT feed status");
            }
            previous = Some(step.next);
            if step.publish_snapshot && !failed {
                if let Some(data) = payload {
                    if client
                        .try_publish(&self.snapshot, self.qos, false, data)
                        .is_err()
                    {
                        tracing::debug!("northbound publish queue busy; dropped snapshot");
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ia2_engine::VarValue;

    fn var(name: &str, type_name: &str, value: &str, bits: u64) -> VarValue {
        VarValue {
            name: name.into(),
            type_name: type_name.to_owned().into(),
            value: value.into(),
            bits,
            numeric: None,
            access: None,
            input: None,
        }
    }

    #[test]
    fn snapshot_publishes_typed_values_from_bits() {
        let snap = VarSnapshot {
            instances: None,
            run_id: None,
            sequence: None,
            changes: None,
            timestamp_us: 42,
            scan_count: 7,
            device_health: None,
            vars: vec![
                var("run", "BOOL", "TRUE", 1),
                var("flow", "REAL", "12.5", 12.5f32.to_bits() as u64),
                var("mask", "WORD", "16#1637", 0x1637),
                var("delta", "DINT", "-42", (-42i32) as u32 as u64),
                var("label", "STRING", "'hello'", 0),
            ]
            .into_iter()
            .map(Arc::new)
            .collect(),
        };
        let json: serde_json::Value =
            serde_json::from_slice(&snapshot_json(&snap).unwrap()).unwrap();
        assert_eq!(json["ts_us"], 42);
        assert_eq!(json["scan"], 7);
        assert_eq!(json["values"]["run"], serde_json::json!(true));
        assert_eq!(json["values"]["flow"], serde_json::json!(12.5));
        assert_eq!(json["values"]["mask"], serde_json::json!(0x1637));
        assert_eq!(json["values"]["delta"], serde_json::json!(-42));
        assert_eq!(json["values"]["label"], serde_json::json!("'hello'"));
    }

    /// Every transition of the publisher's decision. A lost snapshot task
    /// freezes `latest`; publishing it would give the platform the same old
    /// value every interval next to a retained `online`.
    #[test]
    fn the_feed_announces_degraded_once_stops_snapshots_and_announces_recovery() {
        use super::{feed_step, Feed, FeedStep};

        assert_eq!(
            feed_step(Feed::Live, false),
            FeedStep {
                next: Feed::Live,
                status: None,
                publish_snapshot: true
            },
            "a healthy feed publishes and says nothing new"
        );
        assert_eq!(
            feed_step(Feed::Live, true),
            FeedStep {
                next: Feed::Degraded,
                status: Some("degraded"),
                publish_snapshot: false
            },
            "losing it is announced once, and the stale snapshot is not published"
        );
        assert_eq!(
            feed_step(Feed::Degraded, true),
            FeedStep {
                next: Feed::Degraded,
                status: None,
                publish_snapshot: false
            },
            "while it stays lost: no repeat announcement and still no snapshot"
        );
        assert_eq!(
            feed_step(Feed::Degraded, false),
            FeedStep {
                next: Feed::Live,
                status: Some("online"),
                publish_snapshot: true
            },
            "recovery says online again and resumes publishing"
        );
        assert_eq!(Feed::Live.status_text(), "online");
        assert_eq!(Feed::Degraded.status_text(), "degraded");
    }

    /// A new connection announces even an unchanged feed state.
    #[test]
    fn the_status_asserted_on_connect_is_the_current_one() {
        assert_eq!(
            super::feed_step(super::Feed::Live, false).announcement(true),
            Some("online")
        );
        assert_eq!(
            super::feed_step(super::Feed::Degraded, true).announcement(true),
            Some("degraded"),
            "a reconnect while the feed is lost must not re-assert online"
        );
    }

    #[test]
    fn snapshot_preserves_last_value_and_marks_its_field_quality() {
        let mut input = var("flow", "REAL", "12.5", 12.5f32.to_bits() as u64);
        input.input = Some(ia2_engine::InputQuality {
            device: "meter".into(),
            channel: "flow".into(),
            stale: true,
        });
        let snap = VarSnapshot {
            instances: None,
            run_id: None,
            sequence: None,
            changes: None,
            timestamp_us: 42,
            scan_count: 7,
            vars: vec![Arc::new(input)],
            device_health: Some(vec![ia2_engine::DeviceHealth {
                cycle: None,
                modbus: None,
                name: "meter".into(),
                healthy: false,
            }]),
        };
        let json: serde_json::Value =
            serde_json::from_slice(&snapshot_json(&snap).unwrap()).unwrap();
        assert_eq!(json["values"]["flow"], 12.5);
        assert_eq!(json["inputs"]["flow"]["stale"], true);
        assert_eq!(json["inputs"]["flow"]["device"], "meter");
        assert_eq!(json["device_health"][0]["healthy"], false);
    }
}

#[cfg(test)]
mod governance_roundtrip_tests {
    use super::*;
    use ia2_engine::VarValue;
    use project::{WriteGovernance, WriteMode, WriteRule};
    use std::collections::HashMap;

    /// Spawn an embedded rumqttd v4 broker on a kernel-assigned port.
    /// The broker thread is leaked on purpose — the test process exits
    /// right after, same pattern as the iomap-modbus DemoSlave tests.
    fn broker_on_free_port() -> u16 {
        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        let cfg = rumqttd::Config {
            id: 0,
            router: rumqttd::RouterConfig {
                max_connections: 32,
                max_outgoing_packet_count: 200,
                max_segment_size: 1024 * 1024,
                max_segment_count: 10,
                custom_segment: None,
                initialized_filters: None,
                shared_subscriptions_strategy: Default::default(),
            },
            v4: Some(HashMap::from([(
                "v4".to_string(),
                rumqttd::ServerSettings {
                    name: "v4".into(),
                    listen: format!("127.0.0.1:{port}").parse().unwrap(),
                    tls: None,
                    next_connection_delay_ms: 1,
                    connections: rumqttd::ConnectionSettings {
                        connection_timeout_ms: 5000,
                        max_payload_size: 20480,
                        max_inflight_count: 100,
                        auth: None,
                        external_auth: None,
                        // Without this, rumqttd rejects subscriptions
                        // to filters that were not pre-initialized.
                        dynamic_filters: true,
                    },
                },
            )])),
            v5: None,
            ws: None,
            cluster: None,
            console: None,
            bridge: None,
            prometheus: None,
            metrics: None,
        };
        let mut broker = rumqttd::Broker::new(cfg);
        std::thread::spawn(move || {
            broker.start().expect("embedded MQTT broker failed");
        });
        // AsyncClient does not connect until its event loop is polled. The
        // observer stops on a connection error, so do not race broker startup.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if std::net::TcpStream::connect_timeout(
                &format!("127.0.0.1:{port}").parse().unwrap(),
                std::time::Duration::from_millis(100),
            )
            .is_ok()
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "MQTT broker did not start"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        port
    }

    fn f32_bits(v: f32) -> i32 {
        v.to_bits() as i32
    }

    /// When the runtime's snapshot task is lost, `latest` is frozen. The
    /// platform must be told (retained status `degraded`) and must stop being
    /// fed that old snapshot as if it were live; before this it kept getting the
    /// same values every interval next to a retained `online`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_lost_snapshot_task_is_announced_degraded_and_the_stale_snapshots_stop() {
        let port = broker_on_free_port();
        let handle = ia2_engine::spawn_units(
            vec![ia2_engine::ProgramUnit {
                instance: "main".into(),
                task_name: "t".into(),
                interval_ms: 10,
                priority: 1,
                compiled: ia2_engine::compile(
                    "PROGRAM main\nVAR tick : INT := 0; END_VAR\ntick := tick + 1;\nEND_PROGRAM",
                )
                .expect("test program compiles"),
            }],
            Vec::new(),
            Vec::new(),
            None,
            project::WriteGovernance::default(),
        );
        let latest = Arc::new(Mutex::new(Some(crate::SnapshotFrame::new(
            Arc::new(VarSnapshot {
                instances: None,
                run_id: None,
                sequence: None,
                changes: None,
                timestamp_us: 1,
                scan_count: 1,
                device_health: None,
                vars: vec![Arc::new(VarValue {
                    name: "tick".into(),
                    type_name: "INT".into(),
                    value: "1".into(),
                    bits: 1,
                    numeric: Some(1.0),
                    access: None,
                    input: None,
                })],
            }),
            None,
        ))));

        // A real snapshot task, so that aborting it is how the tap is lost.
        let tap = crate::tap::TapStatus::new();
        let (_tx, rx) = tokio::sync::broadcast::channel::<Arc<VarSnapshot>>(4);
        let tap_task = tokio::spawn(crate::tap::run(rx, vec![], tap.clone()));

        let _nb = spawn(NorthboundCtx {
            config: MqttNorthbound {
                enabled: true,
                broker_host: "127.0.0.1".into(),
                broker_port: port,
                client_id: String::new(),
                username: String::new(),
                password: String::new(),
                topic_prefix: String::new(),
                publish_interval_ms: 100,
                qos: 0,
                allow_write: false,
            },
            project_name: "nbdeg".into(),
            latest,
            handle: handle.clone(),
            audit: Arc::new(Mutex::new(std::collections::VecDeque::new())),
            tap,
        });

        let mut opts = MqttOptions::new("nbdeg-probe", "127.0.0.1", port);
        opts.set_keep_alive(Duration::from_secs(5));
        let (client, mut eventloop) = AsyncClient::new(opts, 16);
        let seen: SeenMessages = Arc::new(Mutex::new(Vec::new()));
        let seen_task = Arc::clone(&seen);
        tokio::spawn(async move {
            while let Ok(ev) = eventloop.poll().await {
                if let Event::Incoming(Packet::Publish(p)) = ev {
                    seen_task.lock().push((p.topic.clone(), p.payload.to_vec()));
                }
            }
        });
        client
            .subscribe("ia2/nbdeg/#", QoS::AtLeastOnce)
            .await
            .expect("subscribe");

        let count = |topic: &str, payload: Option<&[u8]>| {
            seen.lock()
                .iter()
                .filter(|(t, p)| t == topic && payload.is_none_or(|want| p.as_slice() == want))
                .count()
        };
        let wait_for = |what: &'static str, mut done: Box<dyn FnMut() -> bool>| async move {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
            while !done() {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "timed out waiting for {what}"
                );
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };

        // Live: online, and snapshots flow.
        let seen_a = Arc::clone(&seen);
        wait_for(
            "online plus snapshots",
            Box::new(move || {
                let g = seen_a.lock();
                g.iter()
                    .any(|(t, p)| t == "ia2/nbdeg/status" && p == b"online")
                    && g.iter().filter(|(t, _)| t == "ia2/nbdeg/snapshot").count() >= 2
            }),
        )
        .await;
        assert_eq!(
            count("ia2/nbdeg/status", Some(b"degraded")),
            0,
            "not degraded yet"
        );

        // Lose the snapshot task.
        tap_task.abort();
        let _ = tap_task.await;
        let seen_b = Arc::clone(&seen);
        wait_for(
            "the degraded status",
            Box::new(move || {
                seen_b
                    .lock()
                    .iter()
                    .any(|(t, p)| t == "ia2/nbdeg/status" && p == b"degraded")
            }),
        )
        .await;

        // From here on no snapshot is published, however long it stays lost.
        tokio::time::sleep(Duration::from_millis(300)).await; // in-flight ones land
        let before = count("ia2/nbdeg/snapshot", None);
        tokio::time::sleep(Duration::from_millis(800)).await; // 8 intervals
        assert_eq!(
            count("ia2/nbdeg/snapshot", None),
            before,
            "stale snapshots must not be published while the feed is degraded"
        );
        assert_eq!(
            count("ia2/nbdeg/status", Some(b"degraded")),
            1,
            "degraded is announced once, not every interval"
        );

        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("shutdown");
    }

    type SeenMessages = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

    /// The whole MQTT write path against REAL governance: an unlisted
    /// variable is denied, an out-of-range write is clamped, an
    /// in-range write applies — each recorded in the audit ring with
    /// origin "mqtt", requested and applied — and the platform gets NO
    /// reply on any topic (northbound is a data path; the audit entry
    /// is the only record). This is the one governed write path that
    /// had no automated proof (bench had no broker).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn governed_writes_over_mqtt_deny_clamp_apply_and_stay_silent() {
        let port = broker_on_free_port();

        let compiled = ia2_engine::compile(
            "PROGRAM main\n\
                VAR sp : REAL := 0.0; jog : REAL := 0.0; tick : INT := 0; END_VAR\n\
                tick := tick + 1;\n\
            END_PROGRAM",
        )
        .expect("test program compiles");
        let unit = ia2_engine::ProgramUnit {
            instance: "main".into(),
            task_name: "t".into(),
            interval_ms: 10,
            priority: 1,
            compiled,
        };
        let governance = WriteGovernance {
            write_mode: WriteMode::Allowlist,
            rules: vec![WriteRule {
                variable: "sp".into(),
                min: Some((0.0).into()),
                max: Some((10.0).into()),
            }],
        };
        let handle = ia2_engine::spawn_units(vec![unit], Vec::new(), Vec::new(), None, governance);

        // Seed a snapshot independently of the scan command stream.
        let mk = |name: &str, tn: &str| VarValue {
            name: name.into(),
            type_name: tn.to_owned().into(),
            value: "0".into(),
            bits: 0,
            numeric: Some(0.0),
            access: None,
            input: None,
        };
        let latest = Arc::new(Mutex::new(Some(crate::SnapshotFrame::new(
            Arc::new(VarSnapshot {
                instances: None,
                run_id: None,
                sequence: None,
                changes: None,
                timestamp_us: 0,
                scan_count: 0,
                device_health: None,
                vars: vec![mk("sp", "REAL"), mk("jog", "REAL")]
                    .into_iter()
                    .map(std::sync::Arc::new)
                    .collect(),
            }),
            None,
        ))));

        let audit: crate::commands::AuditLog =
            Arc::new(Mutex::new(std::collections::VecDeque::new()));
        let ctx = NorthboundCtx {
            config: MqttNorthbound {
                enabled: true,
                broker_host: "127.0.0.1".into(),
                broker_port: port,
                client_id: String::new(),
                username: String::new(),
                password: String::new(),
                topic_prefix: String::new(),
                // Long interval: keep the snapshot topic quiet so the
                // no-reply assertion below is meaningful.
                publish_interval_ms: 120_000,
                qos: 0,
                allow_write: true,
            },
            project_name: "nbtest".into(),
            latest,
            handle: handle.clone(),
            audit: Arc::clone(&audit),
            tap: crate::tap::TapStatus::new(),
        };
        let _nb = spawn(ctx);

        // Independent test client subscribed to EVERYTHING under the
        // project prefix; its collected messages drive both the sync
        // (retained online status = northbound is up) and the
        // no-reply assertion.
        let mut opts = MqttOptions::new("nbtest-probe", "127.0.0.1", port);
        opts.set_keep_alive(Duration::from_secs(5));
        let (client, mut eventloop) = AsyncClient::new(opts, 16);
        let seen: SeenMessages = Arc::new(Mutex::new(Vec::new()));
        let seen_task = Arc::clone(&seen);
        tokio::spawn(async move {
            loop {
                match eventloop.poll().await {
                    Ok(Event::Incoming(Packet::Publish(p))) => {
                        seen_task.lock().push((p.topic.clone(), p.payload.to_vec()));
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
        });
        client
            .subscribe("ia2/nbtest/#", QoS::AtLeastOnce)
            .await
            .expect("subscribe");

        // Wait for northbound's retained "online" status.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let online = seen
                .lock()
                .iter()
                .any(|(t, p)| t == "ia2/nbtest/status" && p.as_slice() == b"online");
            if online {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "northbound never announced itself on the status topic"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        for payload in [
            r#"{"name":"jog","value":1.0}"#, // unlisted -> denied
            r#"{"name":"sp","value":50.0}"#, // out of range -> clamped to 10.0
            r#"{"name":"sp","value":5.0}"#,  // in range -> applied
        ] {
            client
                .publish("ia2/nbtest/write", QoS::AtLeastOnce, false, payload)
                .await
                .expect("publish");
        }

        // The audit ring is the contract: poll until all three land.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            if audit.lock().len() >= 3 {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "northbound writes never reached the audit ring"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let entries: Vec<crate::commands::AuditEntry> = audit.lock().iter().cloned().collect();
        assert_eq!(entries.len(), 3, "{entries:?}");
        for e in &entries {
            assert_eq!(e.origin, "mqtt", "{e:?}");
            assert_eq!(e.op, "write", "{e:?}");
        }
        assert_eq!(entries[0].name, "jog");
        assert!(
            entries[0].result.contains("rejected by project governance"),
            "unlisted write must be denied: {:?}",
            entries[0]
        );
        assert_eq!(
            entries[0].applied, None,
            "denied write has no applied value"
        );
        assert_eq!(entries[1].name, "sp");
        assert_eq!(entries[1].requested, Some(f32_bits(50.0).into()));
        assert_eq!(
            entries[1].applied,
            Some(f32_bits(10.0).into()),
            "out-of-range write must clamp to the rule max"
        );
        assert_eq!(entries[1].result, "clamped");
        assert_eq!(entries[2].name, "sp");
        assert_eq!(entries[2].applied, Some(f32_bits(5.0).into()));
        assert_eq!(entries[2].result, "ok");

        // No reply, ever: beyond the data-path topics (retained status,
        // the periodic snapshot — one fires on connect) and the echo of
        // our own write publishes, NOTHING was published: no error
        // topic, no per-write result topic.
        tokio::time::sleep(Duration::from_millis(500)).await;
        let stray: Vec<String> = seen
            .lock()
            .iter()
            .map(|(t, _)| t.clone())
            .filter(|t| {
                t != "ia2/nbtest/status" && t != "ia2/nbtest/snapshot" && t != "ia2/nbtest/write"
            })
            .collect();
        assert!(
            stray.is_empty(),
            "northbound must publish no reply/error topics for writes: {stray:?}"
        );

        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("shutdown");
    }

    #[tokio::test]
    async fn handle_write_rejects_non_finite_real_and_i32_overflow_with_audit() {
        let compiled = ia2_engine::compile(
            "PROGRAM main\nVAR sp : REAL := 0.0; cnt : DINT := 0; END_VAR\nEND_PROGRAM",
        )
        .unwrap();
        let handle = ia2_engine::spawn_units(
            vec![ia2_engine::ProgramUnit {
                instance: "main".into(),
                task_name: "t".into(),
                interval_ms: 10,
                priority: 1,
                compiled,
            }],
            vec![],
            vec![],
            None,
            WriteGovernance::default(),
        );
        let latest = Arc::new(Mutex::new(Some(crate::SnapshotFrame::new(
            Arc::new(VarSnapshot {
                instances: None,
                run_id: None,
                sequence: None,
                changes: None,
                timestamp_us: 1,
                scan_count: 1,
                device_health: None,
                vars: vec![
                    VarValue {
                        name: "sp".into(),
                        type_name: "REAL".into(),
                        value: "0.0".into(),
                        bits: 0,
                        numeric: Some(0.0),
                        access: None,
                        input: None,
                    },
                    VarValue {
                        name: "cnt".into(),
                        type_name: "DINT".into(),
                        value: "0".into(),
                        bits: 0,
                        numeric: Some(0.0),
                        access: None,
                        input: None,
                    },
                ]
                .into_iter()
                .map(Arc::new)
                .collect(),
            }),
            None,
        ))));
        let audit: crate::commands::AuditLog =
            Arc::new(Mutex::new(std::collections::VecDeque::new()));
        let ctx = NorthboundCtx {
            config: MqttNorthbound {
                enabled: true,
                broker_host: "127.0.0.1".into(),
                broker_port: 1883,
                client_id: String::new(),
                username: String::new(),
                password: String::new(),
                topic_prefix: String::new(),
                publish_interval_ms: 1000,
                qos: 0,
                allow_write: true,
            },
            project_name: "overflow".into(),
            latest,
            handle: handle.clone(),
            audit: Arc::clone(&audit),
            tap: crate::tap::TapStatus::new(),
        };

        handle_write(&ctx, br#"{"name":"sp","value":1e300}"#).await;
        handle_write(&ctx, br#"{"name":"cnt","value":5000000000}"#).await;

        let entries: Vec<_> = audit.lock().iter().cloned().collect();
        assert_eq!(entries.len(), 2, "{entries:?}");
        assert!(entries[0].result.contains("overflows finite f32"));
        assert_eq!(entries[0].applied, None);
        assert!(entries[1].result.contains("32-bit range"));
        assert_eq!(entries[1].applied, None);

        handle.shutdown().await;
    }
}
