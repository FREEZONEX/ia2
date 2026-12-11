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
//!     Values are decoded JSON numbers/bools (not the IDE's display
//!     strings), so platform-side JSON-path mapping is one hop.
//!   - `<prefix>/write`     subscribed only when `allow_write = true`:
//!     `{"name":"sp_flow","value":12.5}` → one-shot variable write,
//!     same semantics as POST /write (the program can overwrite next
//!     scan; use program logic to latch setpoints).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use ironplc_bridge::{ProgramHandle, VarSnapshot};
use parking_lot::Mutex;
use project::MqttNorthbound;
use rumqttc::{AsyncClient, Event, LastWill, MqttOptions, Packet, QoS};

pub struct NorthboundCtx {
    pub config: MqttNorthbound,
    pub project_name: String,
    pub latest: Arc<Mutex<Option<VarSnapshot>>>,
    pub handle: ProgramHandle,
    /// Write-audit ring shared with the HTTP handlers — northbound
    /// writes are recorded with origin `mqtt` (ADR-0002 attribution).
    pub audit: crate::AuditLog,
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
    /// The runtime is up but its snapshot task is lost (see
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
/// flips to `true`, child tasks are aborted and the client attempts a brief
/// retained `"offline"` publish + clean MQTT `DISCONNECT`.
pub fn spawn_with_shutdown(
    ctx: NorthboundCtx,
    shutdown: tokio::sync::watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(run(ctx, Some(shutdown)))
}

/// The retained status to assert on connect and on every RE-connect: what the
/// feed is now. A hard-coded `online` here would announce a lost snapshot task
/// as healthy again the moment the broker connection blips.
pub(crate) fn status_now(degraded: &AtomicBool) -> &'static str {
    feed_of(degraded).status_text()
}

fn feed_of(degraded: &AtomicBool) -> Feed {
    if degraded.load(Ordering::Relaxed) {
        Feed::Degraded
    } else {
        Feed::Live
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

async fn wait_shutdown_signal(shutdown: &mut Option<tokio::sync::watch::Receiver<bool>>) {
    if let Some(rx) = shutdown.as_mut() {
        loop {
            if *rx.borrow() {
                return;
            }
            if rx.changed().await.is_err() {
                break;
            }
        }
        *shutdown = None;
    }
    std::future::pending::<()>().await;
}

async fn run(ctx: NorthboundCtx, mut shutdown: Option<tokio::sync::watch::Receiver<bool>>) {
    let ctx = Arc::new(ctx);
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
    let qos = qos_of(cfg.qos);

    let mut options = MqttOptions::new(client_id, &cfg.broker_host, cfg.broker_port);
    options.set_keep_alive(Duration::from_secs(15));
    options.set_max_packet_size(MAX_INCOMING_PACKET_BYTES, MAX_OUTGOING_PACKET_BYTES);
    options.set_last_will(LastWill::new(
        format!("{prefix}/status"),
        "offline",
        qos,
        true,
    ));
    if !cfg.username.is_empty() {
        options.set_credentials(&cfg.username, &cfg.password);
    }

    let (client, mut event_loop) = AsyncClient::new(options, 32);
    // Shared by the publisher and the reconnect handler below, so a broker
    // reconnect while degraded re-asserts `degraded`, not a false `online`.
    let degraded = Arc::new(AtomicBool::new(false));
    // Set when a Live <-> Degraded transition could not be queued (queue full
    // or disconnected), so the next tick retries until delivered or a ConnAck
    // birth message supersedes it.
    let status_dirty = Arc::new(AtomicBool::new(false));
    // Track live broker connectivity so the periodic publisher never fills
    // rumqttc's bounded request channel while disconnected (which would
    // deadlock any `.await` publish made on reconnect).
    let connected = Arc::new(AtomicBool::new(false));

    // Publisher half — periodic snapshot + retained status transitions.
    let publisher_task = {
        let client = client.clone();
        let prefix = prefix.clone();
        let latest = ctx.latest.clone();
        let tap = ctx.tap.clone();
        let degraded = degraded.clone();
        let status_dirty = status_dirty.clone();
        let connected = connected.clone();
        let interval = Duration::from_millis(cfg.publish_interval_ms.max(100) as u64);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(interval);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut warned_oversized = false;
            loop {
                tick.tick().await;
                let lost = crate::supervisor::assess(&tap.health()).is_some();
                let prev = feed_of(&degraded);
                let step = feed_step(prev, lost);
                if let Some(status) = step.status {
                    degraded.store(step.next == Feed::Degraded, Ordering::Release);
                    tracing::warn!(
                        status,
                        "northbound feed is now {status}: {}",
                        if lost {
                            "the runtime's snapshot task is lost, so no snapshot is published \
                             (the last one is stale)"
                        } else {
                            "snapshots are current again"
                        }
                    );
                    if connected.load(Ordering::Acquire) {
                        if client
                            .try_publish(format!("{prefix}/status"), qos, true, status)
                            .is_err()
                        {
                            status_dirty.store(true, Ordering::Release);
                        } else {
                            status_dirty.store(false, Ordering::Release);
                        }
                    } else {
                        status_dirty.store(true, Ordering::Release);
                    }
                } else if status_dirty.load(Ordering::Acquire) && connected.load(Ordering::Acquire)
                {
                    let status = status_now(&degraded);
                    if client
                        .try_publish(format!("{prefix}/status"), qos, true, status)
                        .is_ok()
                    {
                        status_dirty.store(false, Ordering::Release);
                    }
                }
                if !step.publish_snapshot || !connected.load(Ordering::Acquire) {
                    continue;
                }
                let snap = latest.lock().clone();
                let Some(snap) = snap else { continue };
                let payload = snapshot_json(&snap);
                if payload.len() > MAX_SNAPSHOT_PAYLOAD_BYTES {
                    if !warned_oversized {
                        tracing::warn!(
                            bytes = payload.len(),
                            max_bytes = MAX_SNAPSHOT_PAYLOAD_BYTES,
                            "northbound snapshot exceeds MQTT max packet size; skipping"
                        );
                        warned_oversized = true;
                    }
                    continue;
                }
                warned_oversized = false;
                if let Err(e) =
                    client.try_publish(format!("{prefix}/snapshot"), qos, false, payload)
                {
                    tracing::debug!(%e, "northbound publish queue busy; dropping stale snapshot");
                }
            }
        })
    };

    let allow_write = cfg.allow_write;
    let write_topic = format!("{prefix}/write");
    // Process inbound writes in strict FIFO order on a dedicated task so a
    // slow PLC scan never stalls MQTT keepalive/event_loop polling while
    // preserving causal command ordering (e.g., setpoint then start).
    let (write_tx, write_task) = if allow_write {
        tracing::info!(topic = %write_topic, "northbound write topic enabled");
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(64);
        let write_ctx = ctx.clone();
        let task = tokio::spawn(async move {
            while let Some(payload) = rx.recv().await {
                handle_write(&write_ctx, &payload).await;
            }
        });
        (Some(tx), Some(task))
    } else {
        (None, None)
    };

    tracing::info!(
        broker = %format!("{}:{}", cfg.broker_host, cfg.broker_port),
        prefix = %prefix,
        interval_ms = cfg.publish_interval_ms,
        allow_write,
        "northbound mqtt starting"
    );

    // Event loop half — drives the connection; handles inbound writes.
    // Never `.await` client publishes/subscribes directly inside this task:
    // rumqttc's request channel is only drained by `event_loop.poll()`, so
    // awaiting a full channel here self-deadlocks the connection.
    loop {
        if shutdown.as_ref().is_some_and(|rx| *rx.borrow()) {
            break;
        }
        tokio::select! {
            _ = wait_shutdown_signal(&mut shutdown) => {
                break;
            }
            ev = event_loop.poll() => {
                match ev {
                    Ok(Event::Incoming(Packet::Publish(p))) => {
                        if let Some(tx) = &write_tx {
                            if p.topic == write_topic && tx.try_send(p.payload.to_vec()).is_err() {
                                tracing::warn!(topic = %write_topic, "northbound write queue full; dropping inbound command");
                            }
                        }
                    }
                    Ok(Event::Incoming(Packet::ConnAck(_))) => {
                        connected.store(true, Ordering::Release);
                        tracing::info!("northbound mqtt connected");
                        // Subscribe before announcing status so observers waiting on
                        // the retained birth status can immediately publish writes.
                        // Re-read `degraded` right before publishing so a transition
                        // that raced with `subscribe` is reflected faithfully.
                        let client = client.clone();
                        let status_topic = format!("{prefix}/status");
                        let degraded = degraded.clone();
                        let status_dirty = status_dirty.clone();
                        let sub_topic = allow_write.then(|| write_topic.clone());
                        tokio::spawn(async move {
                            if let Some(topic) = sub_topic {
                                if let Err(e) = client.subscribe(topic, qos).await {
                                    tracing::warn!(%e, "northbound write-topic subscribe failed");
                                }
                            }
                            let status_text = status_now(&degraded);
                            match client.publish(status_topic, qos, true, status_text).await {
                                Ok(()) => status_dirty.store(false, Ordering::Release),
                                Err(e) => {
                                    status_dirty.store(true, Ordering::Release);
                                    tracing::debug!(%e, "northbound status publish failed after connect");
                                }
                            }
                        });
                    }
                    Ok(_) => {}
                    Err(e) => {
                        connected.store(false, Ordering::Release);
                        tracing::warn!(%e, "northbound mqtt connection error; retrying");
                        tokio::select! {
                            _ = wait_shutdown_signal(&mut shutdown) => {
                                break;
                            }
                            _ = tokio::time::sleep(Duration::from_secs(3)) => {}
                        }
                    }
                }
            }
        }
    }

    publisher_task.abort();
    if let Some(task) = write_task {
        task.abort();
    }
    drop(write_tx);

    // Best-effort graceful disconnect: publish retained "offline" and send
    // DISCONNECT while pumping the event loop briefly so the broker sees it.
    if connected.load(Ordering::Acquire) {
        let _ = client.try_publish(format!("{prefix}/status"), qos, true, "offline");
        let _ = client.try_disconnect();
        let _ = tokio::time::timeout(Duration::from_millis(300), async {
            while event_loop.poll().await.is_ok() {}
        })
        .await;
    }
}

/// `{"name": "...", "value": 12.5}` → one-shot variable write. The
/// variable's IEC type comes from the latest snapshot (REAL values are
/// encoded as IEEE-754 bits for the VM, matching /write semantics).
async fn handle_write(ctx: &NorthboundCtx, payload: &[u8]) {
    #[derive(serde::Deserialize)]
    struct WriteReq {
        name: String,
        value: serde_json::Value,
    }
    let req: WriteReq = match serde_json::from_slice(payload) {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(%e, "northbound write: bad payload");
            return;
        }
    };
    let type_name = ctx
        .latest
        .lock()
        .as_ref()
        .and_then(|s| s.vars.iter().find(|v| v.name == req.name))
        .map(|v| v.type_name.clone());
    let Some(type_name) = type_name else {
        tracing::warn!(name = %req.name, "northbound write: unknown variable");
        return;
    };
    let is_real = type_name.eq_ignore_ascii_case("REAL");
    let bits = if is_real {
        let Some(f) = req.value.as_f64() else {
            let reason = "rejected: REAL needs a finite JSON number";
            crate::record_audit(&ctx.audit, "mqtt", "write", &req.name, None, None, reason);
            tracing::warn!(name = %req.name, "northbound write: REAL needs a number");
            return;
        };
        let f32_val = f as f32;
        if !f.is_finite() || !f32_val.is_finite() {
            let reason = "rejected: REAL value overflows finite f32 range";
            crate::record_audit(&ctx.audit, "mqtt", "write", &req.name, None, None, reason);
            tracing::warn!(name = %req.name, value = %req.value, "northbound write: non-finite REAL rejected");
            return;
        }
        f32_val.to_bits() as i32
    } else {
        match &req.value {
            serde_json::Value::Bool(b) => *b as i32,
            v => match v.as_i64().and_then(|i| i32::try_from(i).ok()) {
                Some(i) => i,
                None => {
                    let reason = "rejected: expected bool or integer within 32-bit range";
                    crate::record_audit(&ctx.audit, "mqtt", "write", &req.name, None, None, reason);
                    tracing::warn!(name = %req.name, value = %req.value, "northbound write: expected int32/bool");
                    return;
                }
            },
        }
    };
    let result = ctx.handle.write_variable(&req.name, bits).await;
    // The broker gets no result topic (northbound is a data path), so
    // the audit entry is the ONLY record of what the platform asked
    // versus what governance applied — record both sides.
    let (applied, outcome) = crate::write_audit_outcome(bits, &result);
    crate::record_audit(
        &ctx.audit,
        "mqtt",
        "write",
        &req.name,
        Some(bits),
        applied,
        &outcome,
    );
    match result {
        Ok(_) => {
            tracing::info!(name = %req.name, value = %req.value, outcome = %outcome, "northbound write applied");
        }
        Err(e) => {
            tracing::warn!(name = %req.name, %e, "northbound write failed");
        }
    }
}

/// VarSnapshot → compact JSON with typed values, decoded from the raw
/// VM slot bits by the shared monitor decoder (`monitor::typed_value`)
/// — the platform gets numbers/bools straight from the source of
/// truth, with the display string only as the STRING-type fallback.
fn snapshot_json(snap: &VarSnapshot) -> String {
    let mut values = serde_json::Map::with_capacity(snap.vars.len());
    let mut inputs = serde_json::Map::new();
    for v in &snap.vars {
        values.insert(
            v.name.clone(),
            ironplc_bridge::monitor::typed_value(&v.type_name, v.bits, &v.value),
        );
        if let Some(input) = &v.input {
            inputs.insert(v.name.clone(), serde_json::json!(input));
        }
    }
    serde_json::json!({
        "ts_us": snap.timestamp_us,
        "scan": snap.scan_count,
        "values": values,
        "inputs": inputs,
        "device_health": snap.device_health,
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironplc_bridge::VarValue;

    fn var(name: &str, type_name: &str, value: &str, bits: u64) -> VarValue {
        VarValue {
            name: name.into(),
            type_name: type_name.into(),
            value: value.into(),
            bits,
            input: None,
        }
    }

    #[test]
    fn snapshot_publishes_typed_values_from_bits() {
        let snap = VarSnapshot {
            timestamp_us: 42,
            scan_count: 7,
            device_health: None,
            vars: vec![
                var("run", "BOOL", "TRUE", 1),
                var("flow", "REAL", "12.5", 12.5f32.to_bits() as u64),
                var("mask", "WORD", "16#1637", 0x1637),
                var("delta", "DINT", "-42", (-42i32) as u32 as u64),
                var("label", "STRING", "'hello'", 0),
            ],
        };
        let json: serde_json::Value = serde_json::from_str(&snapshot_json(&snap)).unwrap();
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

    /// What is asserted on connect and re-connect follows the shared flag.
    #[test]
    fn the_status_asserted_on_connect_is_the_current_one() {
        use super::status_now;
        use std::sync::atomic::{AtomicBool, Ordering};
        let degraded = AtomicBool::new(false);
        assert_eq!(status_now(&degraded), "online");
        degraded.store(true, Ordering::Relaxed);
        assert_eq!(
            status_now(&degraded),
            "degraded",
            "a reconnect while the feed is lost must not re-assert online"
        );
    }

    #[test]
    fn snapshot_preserves_last_value_and_marks_its_field_quality() {
        let mut input = var("flow", "REAL", "12.5", 12.5f32.to_bits() as u64);
        input.input = Some(ironplc_bridge::InputQuality {
            device: "meter".into(),
            channel: "flow".into(),
            stale: true,
        });
        let snap = VarSnapshot {
            timestamp_us: 42,
            scan_count: 7,
            vars: vec![input],
            device_health: Some(vec![ironplc_bridge::DeviceHealth {
                cycle: None,
                modbus: None,
                name: "meter".into(),
                healthy: false,
            }]),
        };
        let json: serde_json::Value = serde_json::from_str(&snapshot_json(&snap)).unwrap();
        assert_eq!(json["values"]["flow"], 12.5);
        assert_eq!(json["inputs"]["flow"]["stale"], true);
        assert_eq!(json["inputs"]["flow"]["device"], "meter");
        assert_eq!(json["device_health"][0]["healthy"], false);
    }
}

#[cfg(test)]
mod governance_roundtrip_tests {
    use super::*;
    use ironplc_bridge::VarValue;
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
        let handle = ironplc_bridge::spawn_units(
            vec![ironplc_bridge::ProgramUnit {
                instance: "main".into(),
                task_name: "t".into(),
                interval_ms: 10,
                priority: 1,
                container: ironplc_bridge::compile(
                    "PROGRAM main\nVAR tick : INT := 0; END_VAR\ntick := tick + 1;\nEND_PROGRAM",
                )
                .expect("test program compiles"),
                retain_vars: Vec::new(),
            }],
            Vec::new(),
            Vec::new(),
            None,
            project::WriteGovernance::default(),
        );
        let latest = Arc::new(Mutex::new(Some(VarSnapshot {
            timestamp_us: 1,
            scan_count: 1,
            device_health: None,
            vars: vec![VarValue {
                name: "tick".into(),
                type_name: "INT".into(),
                value: "1".into(),
                bits: 1,
                input: None,
            }],
        })));

        // A real snapshot task, so that aborting it is how the tap is lost.
        let tap = crate::tap::TapStatus::new();
        let (_tx, rx) = tokio::sync::broadcast::channel::<VarSnapshot>(4);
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

        let container = ironplc_bridge::compile(
            "PROGRAM main\n\
                VAR sp : REAL := 0.0; jog : REAL := 0.0; tick : INT := 0; END_VAR\n\
                tick := tick + 1;\n\
            END_PROGRAM",
        )
        .expect("test program compiles");
        let unit = ironplc_bridge::ProgramUnit {
            instance: "main".into(),
            task_name: "t".into(),
            interval_ms: 10,
            priority: 1,
            container,
            retain_vars: Vec::new(),
        };
        let governance = WriteGovernance {
            write_mode: WriteMode::Allowlist,
            rules: vec![WriteRule {
                variable: "sp".into(),
                min: Some(0.0),
                max: Some(10.0),
            }],
        };
        let handle =
            ironplc_bridge::spawn_units(vec![unit], Vec::new(), Vec::new(), None, governance);

        // Hand-built latest snapshot: northbound only consults it for
        // the variable's type (same construction as snapshot tests).
        let mk = |name: &str, tn: &str| VarValue {
            name: name.into(),
            type_name: tn.into(),
            value: "0".into(),
            bits: 0,
            input: None,
        };
        let latest = Arc::new(Mutex::new(Some(VarSnapshot {
            timestamp_us: 0,
            scan_count: 0,
            device_health: None,
            vars: vec![mk("sp", "REAL"), mk("jog", "REAL")],
        })));

        let audit: crate::AuditLog = Arc::new(Mutex::new(std::collections::VecDeque::new()));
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
        let entries: Vec<crate::AuditEntry> = audit.lock().iter().cloned().collect();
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
        assert_eq!(entries[1].requested, Some(f32_bits(50.0)));
        assert_eq!(
            entries[1].applied,
            Some(f32_bits(10.0)),
            "out-of-range write must clamp to the rule max"
        );
        assert_eq!(entries[1].result, "clamped");
        assert_eq!(entries[2].name, "sp");
        assert_eq!(entries[2].applied, Some(f32_bits(5.0)));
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
        let container = ironplc_bridge::compile(
            "PROGRAM main\nVAR sp : REAL := 0.0; cnt : DINT := 0; END_VAR\nEND_PROGRAM",
        )
        .unwrap();
        let handle = ironplc_bridge::spawn_units(
            vec![ironplc_bridge::ProgramUnit {
                instance: "main".into(),
                task_name: "t".into(),
                interval_ms: 10,
                priority: 1,
                container,
                retain_vars: vec![],
            }],
            vec![],
            vec![],
            None,
            WriteGovernance::default(),
        );
        let latest = Arc::new(Mutex::new(Some(VarSnapshot {
            timestamp_us: 1,
            scan_count: 1,
            device_health: None,
            vars: vec![
                VarValue {
                    name: "sp".into(),
                    type_name: "REAL".into(),
                    value: "0.0".into(),
                    bits: 0,
                    input: None,
                },
                VarValue {
                    name: "cnt".into(),
                    type_name: "DINT".into(),
                    value: "0".into(),
                    bits: 0,
                    input: None,
                },
            ],
        })));
        let audit: crate::AuditLog = Arc::new(Mutex::new(std::collections::VecDeque::new()));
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
