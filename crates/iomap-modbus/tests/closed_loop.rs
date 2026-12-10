//! Closed-loop Modbus integration tests:
//! - high-rate PID output coalescing (zero FIFO lag / zero queue overflow)
//! - FC16 contiguous multi-register batching + automatic fallback to FC06
//! - automatic span-split recovery when a strict slave rejects gap registers
//! - bit-packed register read-modify-write preserving sibling bits

use std::sync::{Arc, Mutex};
use std::time::Duration;

use iocore::{ChannelValue, IoDevice};
use iomap_modbus::{run_demo_slave, DemoSlave, ModbusDevice};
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
                        fc => vec![fc | 0x80, 0x01],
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
    let (port, write_fcs, regs, peer) = strict_hole_slave(false).await;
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
    let (port, write_fcs, regs, peer) = strict_hole_slave(true).await;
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

    let mut dev = ModbusDevice::connect("nx6".into(), &cfg(port, vec![valve, do0, do2]))
        .await
        .unwrap();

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

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let ready = {
            let regs = slave.holding_registers();
            let r = regs.lock().unwrap();
            r[193] == 24000 && r[192] == 0b0101
        };
        if ready {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let diag = dev.modbus_diagnostics().unwrap();
    assert!(diag.coalesced_writes > 0, "rapid writes should coalesce");
    dev.shutdown().await.unwrap();
}
