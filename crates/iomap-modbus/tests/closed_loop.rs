//! Closed-loop Modbus integration tests:
//! - high-rate PID output coalescing (zero FIFO lag / zero queue overflow)
//! - FC16 contiguous multi-register batching + automatic fallback to FC06
//! - automatic span-split recovery when a strict slave rejects gap registers
//! - bit-packed register read-modify-write preserving sibling bits

use std::sync::{Arc, Mutex};
use std::time::Duration;

use iocore::{ChannelValue, IoDevice};
use iomap_modbus::{probe_modbus, run_demo_slave, DemoSlave, ModbusDevice};
use project::{
    ModbusAccess, ModbusChannel, ModbusChannelKind, ModbusConfig, ModbusDataType, ModbusScaling,
    ModbusTcpParams, ModbusTransport, ModbusWordOrder,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn ch(name: &str, address: u16) -> ModbusChannel {
    ModbusChannel {
        name: name.into(),
        kind: ModbusChannelKind::HoldingRegister,
        address,
        data_type: ModbusDataType::U16,
        word_order: ModbusWordOrder::HiLo,
        access: ModbusAccess::Write,
        scale: None,
        bit: None,
        deadband: None,
        failsafe: None,
    }
}

fn cfg(port: u16, channels: Vec<ModbusChannel>) -> ModbusConfig {
    ModbusConfig {
        transport: ModbusTransport::Tcp(ModbusTcpParams {
            host: "127.0.0.1".into(),
            port,
        }),
        slave_id: 1,
        poll_interval_ms: 20,
        timeout_ms: Some(1_000),
        reconnect_backoff_ms: Some(100),
        inter_frame_delay_ms: None,
        max_span_gap: None,
        unhealthy_after_failures: Some(2),
        output_refresh_ms: None,
        channels,
    }
}

/// Strict loopback slave:
/// - rejects FC03 reads that touch address 1 (an unmapped hole between 0 and 2)
///   with IllegalDataAddress (0x02), forcing auto-span-split recovery;
/// - records every FC06 and FC16 write function code it receives.
async fn strict_hole_slave(
    reject_fc16: bool,
    slow_trace: Option<tokio::sync::mpsc::UnboundedSender<u8>>,
) -> (
    u16,
    Arc<Mutex<Vec<u8>>>,
    Arc<Mutex<Vec<u16>>>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let write_fcs = Arc::new(Mutex::new(Vec::<u8>::new()));
    let regs = Arc::new(Mutex::new(vec![0u16; 32]));
    regs.lock().unwrap()[0] = 111;
    regs.lock().unwrap()[2] = 222;
    let fcs_bg = write_fcs.clone();
    let regs_bg = regs.clone();
    let handle = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let fcs = fcs_bg.clone();
            let trace = slow_trace.clone();
            let regs = regs_bg.clone();
            tokio::spawn(async move {
                loop {
                    let mut mbap = [0u8; 7];
                    if stream.read_exact(&mut mbap).await.is_err() {
                        break;
                    }
                    let len = u16::from_be_bytes([mbap[4], mbap[5]]) as usize;
                    let mut pdu = vec![0u8; len - 1];
                    if stream.read_exact(&mut pdu).await.is_err() {
                        break;
                    }
                    if let Some(trace) = &trace {
                        let _ = trace.send(pdu[0]);
                        // Sustained overload: each read takes six poll periods.
                        if pdu[0] == 3 {
                            tokio::time::sleep(Duration::from_millis(30)).await;
                        }
                    }
                    let resp = match pdu[0] {
                        // FC03 Read Holding Registers
                        3 => {
                            let start = u16::from_be_bytes([pdu[1], pdu[2]]) as usize;
                            let count = u16::from_be_bytes([pdu[3], pdu[4]]) as usize;
                            // Address 1 is an illegal unmapped gap register!
                            if start <= 1 && start + count > 1 {
                                vec![0x83, 0x02]
                            } else {
                                let r = regs.lock().unwrap();
                                let mut out = Vec::with_capacity(2 + count * 2);
                                out.push(3);
                                out.push((count * 2) as u8);
                                for i in 0..count {
                                    out.extend_from_slice(&r[start + i].to_be_bytes());
                                }
                                out
                            }
                        }
                        // FC06 Write Single Register
                        6 => {
                            fcs.lock().unwrap().push(6);
                            let addr = u16::from_be_bytes([pdu[1], pdu[2]]) as usize;
                            let val = u16::from_be_bytes([pdu[3], pdu[4]]);
                            regs.lock().unwrap()[addr] = val;
                            pdu
                        }
                        // FC16 Write Multiple Registers
                        16 => {
                            fcs.lock().unwrap().push(16);
                            if reject_fc16 {
                                vec![0x90, 0x01] // Illegal Function
                            } else {
                                let start = u16::from_be_bytes([pdu[1], pdu[2]]) as usize;
                                let count = u16::from_be_bytes([pdu[3], pdu[4]]) as usize;
                                let mut r = regs.lock().unwrap();
                                for i in 0..count {
                                    let hi = pdu[6 + i * 2];
                                    let lo = pdu[7 + i * 2];
                                    r[start + i] = u16::from_be_bytes([hi, lo]);
                                }
                                pdu[..5].to_vec()
                            }
                        }
                        fc => {
                            fcs.lock().unwrap().push(fc);
                            vec![fc | 0x80, 0x01]
                        }
                    };
                    mbap[4..6].copy_from_slice(&((resp.len() + 1) as u16).to_be_bytes());
                    if stream.write_all(&mbap).await.is_err()
                        || stream.write_all(&resp).await.is_err()
                    {
                        break;
                    }
                }
            });
        }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    (port, write_fcs, regs, handle)
}

#[tokio::test]
async fn strict_gap_auto_splits_and_contiguous_outputs_coalesce_via_fc16() {
    let (port, write_fcs, regs, peer) = strict_hole_slave(false, None).await;
    let channels = vec![
        ch("pv_a", 0), // gap at 1 is illegal -> must auto-split!
        ch("pv_b", 2),
        ch("ao0", 10),
        ch("ao1", 11),
        ch("ao2", 12),
    ];
    let mut dev = ModbusDevice::connect("strict".into(), &cfg(port, channels))
        .await
        .expect("connect must survive unmapped gap register via auto-split");

    assert_eq!(
        dev.read_channel("pv_a").await.unwrap(),
        ChannelValue::U16(111)
    );
    assert_eq!(
        dev.read_channel("pv_b").await.unwrap(),
        ChannelValue::U16(222)
    );

    assert_eq!(
        dev.modbus_diagnostics().unwrap().span_count,
        3,
        "split gaps but keep the dense bank together"
    );

    // Queue 3 contiguous analog outputs before yielding -> flushed in a single FC16!
    dev.write_channel("ao0", ChannelValue::U16(100))
        .await
        .unwrap();
    dev.write_channel("ao1", ChannelValue::U16(200))
        .await
        .unwrap();
    dev.write_channel("ao2", ChannelValue::U16(300))
        .await
        .unwrap();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let ready = {
            let r = regs.lock().unwrap();
            r[10] == 100 && r[11] == 200 && r[12] == 300
        };
        if ready {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        write_fcs.lock().unwrap().contains(&16),
        "contiguous outputs should coalesce via FC16: {:?}",
        *write_fcs.lock().unwrap()
    );

    dev.shutdown().await.unwrap();
    peer.abort();
}

#[tokio::test]
async fn fc16_rejection_falls_back_cleanly_to_fc06() {
    let (port, write_fcs, regs, peer) = strict_hole_slave(true, None).await;
    let channels = vec![ch("ao0", 10), ch("ao1", 11)];
    let mut dev = ModbusDevice::connect("fc06only".into(), &cfg(port, channels))
        .await
        .unwrap();
    dev.write_channel("ao0", ChannelValue::U16(42))
        .await
        .unwrap();
    dev.write_channel("ao1", ChannelValue::U16(84))
        .await
        .unwrap();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let ready = {
            let r = regs.lock().unwrap();
            r[10] == 42 && r[11] == 84
        };
        if ready {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(write_fcs.lock().unwrap().contains(&6));
    dev.shutdown().await.unwrap();
    peer.abort();
}

#[tokio::test]
async fn high_rate_pid_writes_and_bit_packed_outputs_converge_without_lag() {
    let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    let slave = DemoSlave::new();
    let s = slave.clone();
    tokio::spawn(async move {
        let _ = run_demo_slave(format!("127.0.0.1:{port}").parse().unwrap(), s).await;
    });
    tokio::time::sleep(Duration::from_millis(100)).await;

    let mut valve = ch("valve_pct", 193);
    valve.scale = Some(ModbusScaling {
        raw_min: 0.0,
        raw_max: 32000.0,
        eng_min: 0.0,
        eng_max: 100.0,
        clamp: true,
    });
    let mut do0 = ch("do0", 192);
    do0.bit = Some(0);
    let mut do2 = ch("do2", 192);
    do2.bit = Some(2);

    let mut channels = vec![valve, do0, do2];
    for i in 0..32 {
        let mut coil = ch(&format!("coil{i}"), i);
        coil.kind = ModbusChannelKind::Coil;
        channels.push(coil);
    }
    let mut dev = ModbusDevice::connect("nx6".into(), &cfg(port, channels))
        .await
        .unwrap();

    // A sibling bit changes on the device AFTER connect's initial poll.
    slave.holding_registers().lock().unwrap()[192] = 0x8000;

    // Blast 200 rapid closed-loop PID setpoint updates -> zero errors, final
    // value (75.0% = 24000 counts) lands promptly!
    for i in 0..=200 {
        let pct = (i as f32) * 75.0 / 200.0;
        dev.write_channel("valve_pct", ChannelValue::Real(pct))
            .await
            .unwrap();
    }
    // Set two independent bits on the SAME holding register 192 -> both bits stick!
    dev.write_channel("do0", ChannelValue::Bool(true))
        .await
        .unwrap();
    dev.write_channel("do2", ChannelValue::Bool(true))
        .await
        .unwrap();

    for i in 0..32 {
        dev.write_channel(&format!("coil{i}"), ChannelValue::Bool(true))
            .await
            .unwrap();
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let ready = {
            let regs = slave.holding_registers();
            let r = regs.lock().unwrap();
            r[193] == 24000
                && r[192] == 0x8005
                && slave.coils().lock().unwrap()[..32].iter().all(|v| *v)
                && dev.modbus_diagnostics().unwrap().write_count == 3
        };
        if ready {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "observed word {:#06X}, expected 0x8005",
            slave.holding_registers().lock().unwrap()[192]
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let diag = dev.modbus_diagnostics().unwrap();
    assert!(diag.coalesced_writes > 0, "rapid writes should coalesce");
    assert_eq!(diag.write_count, 3, "one FC06, one FC15, one FC22");
    dev.enter_failsafe().await.unwrap();
    assert_eq!(slave.holding_registers().lock().unwrap()[192], 0x8000);
    dev.shutdown().await.unwrap();
}

/// Exercise the scheduler through actual TCP frames. A command queued
/// during a slow read must get a turn before the next overdue read.
#[tokio::test]
async fn overloaded_link_alternates_reads_and_pending_outputs() {
    let (tx, mut trace) = tokio::sync::mpsc::unbounded_channel();
    let (port, _, regs, peer) = strict_hole_slave(false, Some(tx)).await;
    let mut config = cfg(port, vec![ch("sp", 10)]);
    config.poll_interval_ms = 5;
    let mut dev = ModbusDevice::connect("slow".into(), &config).await.unwrap();
    let mut frames = Vec::new();
    tokio::time::timeout(Duration::from_secs(3), async {
        assert_eq!(trace.recv().await, Some(3)); // seed
        for target in 1..=10 {
            assert_eq!(trace.recv().await, Some(3)); // read now in flight
            frames.push(3);
            for value in 0..=target {
                dev.write_channel("sp", ChannelValue::U16(value))
                    .await
                    .unwrap();
            }
            frames.push(trace.recv().await.unwrap());
            if frames.last() != Some(&6) {
                while frames.len() < 11 {
                    frames.push(trace.recv().await.unwrap());
                }
                panic!("outputs starved; received FCs: {frames:?}");
            }
        }
        assert_eq!(trace.recv().await, Some(3));
    })
    .await
    .expect("read/write traffic stopped");
    assert_eq!(regs.lock().unwrap()[10], 10);
    let d = dev.modbus_diagnostics().unwrap();
    assert!(d.poll_overruns >= 10);
    assert_eq!(d.write_count, 10);
    eprintln!(
        "slow TCP frames: {frames:?}, {} superseded writes",
        d.coalesced_writes
    );
    dev.shutdown().await.unwrap();
    peer.abort();
}

/// The fallback must preserve changes that occurred after the seed and
/// must not guess a word when the underlying read is rejected.
#[tokio::test]
async fn legacy_bit_write_re_reads_and_preserves_unrelated_bits() {
    let (port, frames, regs, peer) = strict_hole_slave(false, None).await;
    let mut bit = ch("enable", 10);
    bit.bit = Some(1);
    let mut config = cfg(port, vec![bit]);
    config.poll_interval_ms = 5_000;
    let mut dev = ModbusDevice::connect("legacy".into(), &config)
        .await
        .unwrap();
    regs.lock().unwrap()[10] = 0x8001;
    dev.write_channel("enable", ChannelValue::Bool(true))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while dev.modbus_diagnostics().unwrap().write_count == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(regs.lock().unwrap()[10], 0x8003);
    regs.lock().unwrap()[10] = 0x4003;
    dev.enter_failsafe().await.unwrap();
    assert_eq!(regs.lock().unwrap()[10], 0x4001);
    assert_eq!(
        *frames.lock().unwrap(),
        [22, 6, 6],
        "cache unsupported mask writes for this connection"
    );
    dev.shutdown().await.unwrap();
    peer.abort();
}

#[tokio::test]
async fn commissioning_reads_a_bank_once_and_returns_config_order() {
    let (tx, mut trace) = tokio::sync::mpsc::unbounded_channel();
    let (port, _, regs, peer) = strict_hole_slave(false, Some(tx)).await;
    let channels = (2..26).rev().map(|i| ch(&format!("ch{i}"), i)).collect();
    regs.lock().unwrap()[25] = 0x1234;
    let result = probe_modbus(&cfg(port, channels), &Default::default()).await;
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(result.channels.len(), 24);
    assert_eq!(result.channels[0].raw_hex, "0x1234");
    assert_eq!(result.channels[23].decoded, "222");
    assert_eq!(trace.try_recv().unwrap(), 3);
    assert!(trace.try_recv().is_err(), "expected a single FC03");
    peer.abort();
}

/// Check exact PDUs on a live socket and optionally cut the link before
/// the acknowledgement. No sleeps or mocked adapter state.
async fn exchange(stream: &mut tokio::net::TcpStream, expected: &[u8], reply: &[u8]) {
    let mut header = [0; 7];
    stream.read_exact(&mut header).await.unwrap();
    let mut pdu = vec![0; usize::from(u16::from_be_bytes([header[4], header[5]])) - 1];
    stream.read_exact(&mut pdu).await.unwrap();
    assert_eq!(pdu, expected);
    if !reply.is_empty() {
        header[4..6].copy_from_slice(&(1 + reply.len() as u16).to_be_bytes());
        let mut frame = header.to_vec();
        frame.extend_from_slice(reply);
        stream.write_all(&frame).await.unwrap();
    }
}

#[tokio::test]
async fn lost_ack_preserves_unsent_tail_and_failed_poll_retains_complete_image() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut config = cfg(
        listener.local_addr().unwrap().port(),
        vec![ch("a", 10), ch("b", 12)],
    );
    config.max_span_gap = Some(0);
    config.unhealthy_after_failures = Some(1);
    config.poll_interval_ms = 100;
    let peer = tokio::spawn(async move {
        let (mut link, _) = listener.accept().await.unwrap();
        let a = [3, 0, 10, 0, 1];
        let b = [3, 0, 12, 0, 1];
        exchange(&mut link, &a, &[3, 2, 0, 1]).await;
        exchange(&mut link, &b, &[3, 2, 0, 2]).await;
        // This refresh has one new value and one rejected value.
        exchange(&mut link, &a, &[3, 2, 0, 3]).await;
        exchange(&mut link, &b, &[0x83, 2]).await;
        exchange(&mut link, &[6, 0, 10, 0, 90], &[]).await;
        drop(link);
        let (mut link, _) = listener.accept().await.unwrap();
        exchange(&mut link, &a, &[3, 2, 0, 90]).await;
        exchange(&mut link, &b, &[3, 2, 0, 2]).await;
        let tail = [6, 0, 12, 0, 91];
        exchange(&mut link, &tail, &tail).await;
        // Next request must be a poll, not a replay of the ambiguous a.
        exchange(&mut link, &a, &[3, 2, 0, 90]).await;
        exchange(&mut link, &b, &[3, 2, 0, 91]).await;
    });
    let mut dev = ModbusDevice::connect("disconnect".into(), &config)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(4), async {
        while dev.is_healthy() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(dev.read_channel("a").await.unwrap(), ChannelValue::U16(1));
        assert_eq!(dev.read_channel("b").await.unwrap(), ChannelValue::U16(2));
        dev.write_channel("a", ChannelValue::U16(90)).await.unwrap();
        dev.write_channel("b", ChannelValue::U16(91)).await.unwrap();
        peer.await.unwrap();
        while dev.read_channel("b").await.unwrap() != ChannelValue::U16(91) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let diag = dev.modbus_diagnostics().unwrap();
    assert_eq!(diag.write_count, 1);
    assert_eq!(diag.protocol_errors, 1);
    assert!(diag.transport_errors >= 1);
    dev.shutdown().await.unwrap();
}

#[tokio::test]
async fn stop_during_turnaround_fences_the_pending_output_and_keeps_the_gap() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut config = cfg(listener.local_addr().unwrap().port(), vec![ch("a", 10)]);
    config.poll_interval_ms = 5_000;
    config.inter_frame_delay_ms = Some(100);
    let peer = tokio::spawn(async move {
        let (mut link, _) = listener.accept().await.unwrap();
        let before = tokio::time::Instant::now();
        exchange(&mut link, &[3, 0, 10, 0, 1], &[3, 2, 0, 1]).await;
        let safe = [6, 0, 10, 0, 0];
        exchange(&mut link, &safe, &safe).await;
        assert!(before.elapsed() >= Duration::from_millis(100));
    });
    let mut dev = ModbusDevice::connect("settle".into(), &config)
        .await
        .unwrap();
    dev.write_channel("a", ChannelValue::U16(90)).await.unwrap();
    tokio::task::yield_now().await;
    dev.enter_failsafe().await.unwrap();
    peer.await.unwrap();
    assert_eq!(dev.modbus_diagnostics().unwrap().write_count, 0);
    dev.shutdown().await.unwrap();
}

#[tokio::test]
async fn legacy_coils_split_after_rejection_and_invalid_bit_read_never_writes_zero() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut a = ch("a", 1);
    let mut b = ch("b", 2);
    a.kind = ModbusChannelKind::Coil;
    b.kind = ModbusChannelKind::Coil;
    let mut bit = ch("packed", 12);
    bit.bit = Some(1);
    let mut config = cfg(listener.local_addr().unwrap().port(), vec![a, b, bit]);
    config.poll_interval_ms = 5_000;
    let peer = tokio::spawn(async move {
        let (mut link, _) = listener.accept().await.unwrap();
        exchange(&mut link, &[1, 0, 1, 0, 2], &[1, 1, 0]).await;
        let read = [3, 0, 12, 0, 1];
        exchange(&mut link, &read, &[3, 2, 0x80, 0x01]).await;
        exchange(&mut link, &[15, 0, 1, 0, 2, 1, 3], &[0x8f, 1]).await;
        for i in [1, 2] {
            let single = [5, 0, i, 0xff, 0];
            exchange(&mut link, &single, &single).await;
        }
        exchange(&mut link, &[22, 0, 12, 0xff, 0xfd, 0, 2], &[0x96, 1]).await;
        exchange(&mut link, &read, &[0x83, 2]).await;
        // No guessed FC06. A stop after the failed write must close the socket.
        let mut byte = [0];
        assert_eq!(link.read(&mut byte).await.unwrap(), 0);
    });
    let mut dev = ModbusDevice::connect("legacy".into(), &config)
        .await
        .unwrap();
    for name in ["a", "b", "packed"] {
        dev.write_channel(name, ChannelValue::Bool(true))
            .await
            .unwrap();
    }
    tokio::time::timeout(Duration::from_secs(2), async {
        while dev.modbus_diagnostics().unwrap().protocol_errors == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(dev.modbus_diagnostics().unwrap().write_count, 2);
    dev.shutdown().await.unwrap();
    peer.await.unwrap();
}
