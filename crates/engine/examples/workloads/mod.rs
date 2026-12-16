//! The same monitor workload can be linked against each revision.
use super::measure;
use ia2_engine::{
    monitor::{AlarmEngine, Historian},
    VarSnapshot, VarValue,
};
use project::{AlarmCondition, AlarmDef, AlarmSeverity};

pub fn monitors() {
    for (size, count, batch) in [(256, 128, 100), (8192, 8, 50), (8192, 1024, 10)] {
        let mut snapshot = VarSnapshot {
            instances: None,
            run_id: None,
            sequence: None,
            changes: None,
            timestamp_us: 0,
            scan_count: 0,
            device_health: None,
            vars: (0..size)
                .map(|i| VarValue {
                    name: format!("sensor_{i}"),
                    type_name: "REAL".into(),
                    bits: (i as f32).to_bits().into(),
                    value: i.to_string(),
                    numeric: Some(i as f64),
                    access: None,
                    input: None,
                })
                .map(std::sync::Arc::new)
                .collect(),
        };
        let mut alarms = AlarmEngine::new(
            (0..count)
                .map(|i| AlarmDef {
                    id: format!("limit_{i}"),
                    variable: format!("sensor_{}", size - 1 - i),
                    condition: AlarmCondition::Gt,
                    limit: Some(((size - count / 2 - 1) as f64).into()),
                    deadband: 0.0.into(),
                    delay_ms: 0,
                    severity: AlarmSeverity::Warn,
                    message: "High signal".into(),
                })
                .collect(),
        );
        measure(&format!("alarms/{count}-of-{size}"), batch, || {
            snapshot.timestamp_us += 100_000;
            snapshot.scan_count += 1;
            alarms.note_snapshot(std::hint::black_box(&snapshot), snapshot.timestamp_us)
        });
        assert_eq!(alarms.standing_count(), count / 2);
        if count == 1024 {
            let label = format!("alarms/{count}-of-{size}");
            for (case, changed, reverse) in [
                ("one-change", 1, false),
                ("all-change", count, false),
                ("all-transition", count, true),
            ] {
                alternating(
                    &format!("{label}/{case}"),
                    &mut snapshot,
                    changed,
                    reverse,
                    batch,
                    |s| {
                        let transitioned = alarms.note_snapshot(s, s.timestamp_us);
                        assert_eq!(transitioned, reverse);
                        transitioned
                    },
                );
                // After a transition, cleared but unacknowledged rules still stand.
                assert_eq!(
                    alarms.standing_count(),
                    if reverse { count } else { count / 2 }
                );
                assert_eq!(
                    alarms.states().iter().filter(|state| state.active).count(),
                    count / 2
                );
            }
        }
        if count == 8 {
            for (case, changed) in [("one-change", 1), ("all-change", size)] {
                let history = Historian::in_memory();
                alternating(
                    &format!("history/{size}/{case}"),
                    &mut snapshot,
                    changed,
                    false,
                    1,
                    |s| history.note_snapshot(s),
                );
                let series = history
                    .query(&[format!("sensor_{}", size - 1)], 0, 0, 1000)
                    .unwrap();
                let points = &series.series[0].points;
                assert_eq!(points.len(), 106);
                for (i, point) in points.iter().enumerate() {
                    let offset = if i % 2 == 0 { 0.25 } else { 0.0 };
                    assert_eq!(point.v, (size - 1) as f64 - offset);
                }
            }
        }
        // A reordered snapshot must still match each tag by name.
        snapshot.vars.reverse();
        alarms.note_snapshot(&snapshot, snapshot.timestamp_us);
        assert_eq!(
            alarms.states().iter().filter(|a| a.active).count(),
            count / 2
        );
        if count == 8 {
            let history = Historian::in_memory();
            measure(&format!("history/{size}"), 1, || {
                snapshot.timestamp_us += 1_000_000;
                history.note_snapshot(std::hint::black_box(&snapshot));
            });
            let series = history.query(&["sensor_4095".into()], 0, 0, 1000).unwrap();
            assert_eq!(series.series[0].points.len(), 106);
            assert_eq!(series.series[0].points[0].v, 4095.0);
        }
    }
}

// Build both frames outside the timed loop. The sampled rows alternate
// between their two immutable values. The last frame restores the input.
fn alternating<T>(
    label: &str,
    frame: &mut VarSnapshot,
    changed: usize,
    reverse: bool,
    batch: usize,
    mut observe: impl FnMut(&VarSnapshot) -> T,
) {
    let size = frame.vars.len();
    let mut frames = [frame.clone(), frame.clone()];
    let first = size - changed;
    for i in first..size {
        let row = std::sync::Arc::make_mut(&mut frames[1].vars[i]);
        let value = if reverse {
            (first + size - 1 - i) as f32
        } else {
            i as f32 - 0.25
        };
        row.bits = value.to_bits() as u64;
        row.numeric = Some(value as f64);
        row.value = value.to_string();
    }
    for sample in &mut frames {
        sample.changes = Some((first as u32..size as u32).collect());
    }
    let mut n = 0;
    measure(label, batch, || {
        n += 1;
        let current = &mut frames[n % 2];
        current.scan_count = frame.scan_count + n as u64;
        current.timestamp_us = frame.timestamp_us + n as u64 * 1_000_000;
        current.sequence = Some(current.scan_count);
        observe(std::hint::black_box(current))
    });
    assert_eq!(n % 2, 0);
    frame.timestamp_us = frames[0].timestamp_us;
    frame.scan_count = frames[0].scan_count;
}
