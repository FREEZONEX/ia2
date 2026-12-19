//! Alarm engine — evaluates `alarms.toml` definitions against sampled
//! snapshots and keeps the ISA-18.2-shaped state machine + journal.
//!
//! States per alarm (the four that matter on a small panel):
//!   Normal ──cond holds `delay_ms`──▶ Active/unacked
//!   Active/unacked ──ack──▶ Active/acked
//!   Active/acked ──cond clears (deadband)──▶ Normal        (+ `returned`)
//!   Active/unacked ──cond clears──▶ Cleared/unacked        (+ `returned`)
//!   Cleared/unacked ──ack──▶ Normal
//!
//! "Cleared but unacknowledged" is deliberately kept: an alarm that
//! fired at 03:00 and self-cleared must still be visible until a human
//! acknowledges it happened.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use serde::Serialize;
use ts_rs::TS;

use crate::runtime::{DeviceHealth, VarSnapshot};
use project::NumericValue;
use project::{AlarmCondition, AlarmDef, AlarmSeverity};

/// Bounded journal length — oldest entries drop first. Enough for a
/// shift's worth of events on a busy line without unbounded memory.
const JOURNAL_CAP: usize = 1000;
/// Suppress short reconnect blips, but report sustained loss without setup.
const DEVICE_LOSS_DELAY_MS: u32 = 1000;

/// Live state of one alarm definition, as served by GET /alarms.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct AlarmState {
    pub id: String,
    pub severity: AlarmSeverity,
    pub message: String,
    pub variable: String,
    /// Condition currently true (post-deadband).
    pub active: bool,
    /// Acknowledged by an operator since it last raised.
    pub acked: bool,
    /// Micros timestamp of the most recent raise; 0 = never raised.
    pub raised_at_us: u64,
    /// Variable value at the most recent raise.
    pub value_at_raise: NumericValue,
    /// How many times this alarm has raised since the engine started.
    pub count: u32,
}

impl AlarmState {
    /// Needs operator attention: active, or cleared-but-unacked.
    pub fn standing(&self) -> bool {
        self.active || !self.acked
    }
}

/// One journal line. `event` is `raised` / `acked` / `returned`.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct AlarmJournalEntry {
    pub t_us: u64,
    pub id: String,
    pub event: String,
    pub severity: AlarmSeverity,
    pub message: String,
    /// Variable value when the event happened (0 for `acked`).
    pub value: NumericValue,
}

/// The two independent bits describe all four operator-visible states.
/// A return clears the condition, never an outstanding acknowledgement.
#[derive(Debug, Default)]
struct AlarmRuntime {
    pending_since_us: Option<u64>,
    active: bool,
    unacked: bool,
    raised_at_us: u64,
    value_at_raise: NumericValue,
    count: u32,
}

#[derive(Debug)]
struct Alarm {
    def: AlarmDef,
    state: AlarmRuntime,
}

impl Alarm {
    fn state(&self) -> AlarmState {
        let Self { def, state } = self;
        AlarmState {
            id: def.id.clone(),
            severity: def.severity,
            message: def.message.clone(),
            variable: def.variable.clone(),
            active: state.active,
            acked: !state.unacked,
            raised_at_us: state.raised_at_us,
            value_at_raise: state.value_at_raise,
            count: state.count,
        }
    }

    fn sample(
        &mut self,
        value: Option<NumericValue>,
        device: Option<&DeviceHealth>,
        scan_us: u64,
        wall_us: u64,
        journal: &mut VecDeque<AlarmJournalEntry>,
    ) -> bool {
        let st = &mut self.state;
        let Some(value) = value else {
            // Stale, missing or NaN data establishes neither a raise nor
            // a return. Break any pending debounce across the gap.
            st.pending_since_us = None;
            return false;
        };
        let raw = eval_condition(&self.def, value, st.active);
        if raw && !st.active && self.def.delay_ms > 0 {
            let since = st.pending_since_us.get_or_insert(scan_us);
            if scan_us < *since {
                *since = scan_us;
            }
            if scan_us - *since < u64::from(self.def.delay_ms) * 1000 {
                return false;
            }
        }
        st.pending_since_us = None;
        if raw && !st.active {
            if let Some(row) = device {
                // Freeze the cause when the alarm actually raises. Keep it
                // through return and acknowledgement, including in the journal.
                self.def.message = device_message(row);
            }
        }
        self.transition(raw, value, wall_us, journal)
    }

    /// Supervision and process alarms share the same lifecycle. The
    /// supervisor has already timed its own debounce before calling this.
    fn transition(
        &mut self,
        active: bool,
        value: NumericValue,
        wall_us: u64,
        journal: &mut VecDeque<AlarmJournalEntry>,
    ) -> bool {
        let st = &mut self.state;
        if st.active == active {
            return false;
        }
        st.active = active;
        // Infinities can trip alarms. Keep JSON journal entries finite.
        let recorded = if value.is_finite() {
            value
        } else if value > NumericValue::ZERO {
            f64::MAX.into()
        } else {
            f64::MIN.into()
        };
        let event = if active {
            st.unacked = true;
            st.raised_at_us = wall_us;
            st.value_at_raise = recorded;
            st.count = st.count.saturating_add(1);
            "raised"
        } else {
            "returned"
        };
        push_journal(journal, journal_entry(&self.def, wall_us, event, recorded));
        true
    }
}

#[derive(Debug)]
struct DeviceAlarm {
    index: usize,
    row: Option<usize>,
}

fn device_message(row: &DeviceHealth) -> String {
    let name = &row.name;
    if let Some(bus) = &row.modbus {
        if let Some(error) = &bus.output_error {
            let link = if bus.connected { "" } else { "disconnected, " };
            return format!("Device '{name}' — {link}output unconfirmed ({error})");
        }
        if !bus.connected {
            if bus.poll_count == 0 {
                return format!(
                    "Device '{name}' — Modbus startup failed before the first poll completed"
                );
            }
            return format!("Device '{name}' — Modbus disconnected");
        }
        if bus.consecutive_failures != 0 {
            return format!("Device '{name}' — Modbus input refresh failed");
        }
    }
    format!("Device '{name}' — check I/O diagnostics")
}

#[derive(Debug)]
struct Sample {
    position: usize,
    last_bits: u64,
    settled: Option<Arc<crate::VarValue>>,
}

/// Process definitions occupy the first `slots.len()` entries in
/// declaration order. Dynamic device and supervision alarms only append.
/// Snapshot evaluation never has to resolve a process alarm by id.
#[derive(Debug, Default)]
pub struct AlarmEngine {
    alarms: Vec<Alarm>,
    ids: HashMap<String, usize>,
    slots: Vec<Sample>,
    // Simultaneous device transitions retain registration order, including
    // when several entries compete for the last available journal slot.
    devices: indexmap::IndexMap<String, DeviceAlarm>,
    retain_owner: Option<u64>,
    journal: VecDeque<AlarmJournalEntry>,
}

impl AlarmEngine {
    pub fn new(defs: Vec<AlarmDef>) -> Self {
        let mut engine = Self {
            alarms: Vec::with_capacity(defs.len()),
            ids: HashMap::with_capacity(defs.len()),
            ..Self::default()
        };
        for def in defs {
            if def.id.starts_with(project::SUPERVISION_ALARM_PREFIX)
                || def.id.starts_with(project::DEVICE_ALARM_PREFIX)
                || engine.ids.contains_key(&def.id)
            {
                tracing::warn!(id = %def.id, "reserved or duplicate process alarm id ignored");
                continue;
            }
            engine.register(def);
        }
        engine.slots.resize_with(engine.alarms.len(), || Sample {
            position: usize::MAX,
            last_bits: 0,
            settled: None,
        });
        engine
    }

    fn register(&mut self, def: AlarmDef) -> usize {
        let index = self.alarms.len();
        self.ids.insert(def.id.clone(), index);
        self.alarms.push(Alarm {
            def,
            state: AlarmRuntime::default(),
        });
        index
    }

    /// Private, device-free simulations can bind columns once and
    /// observe every completed task release without formatting snapshots.
    pub(crate) fn process_tags(&self) -> impl Iterator<Item = &str> {
        self.alarms
            .iter()
            .take(self.slots.len())
            .map(|a| a.def.variable.as_str())
    }

    pub(crate) fn process_index(&self, id: &str) -> Option<usize> {
        self.ids.get(id).copied().filter(|&i| i < self.slots.len())
    }

    pub(crate) fn sample_local(&mut self, index: usize, value: Option<NumericValue>, time_us: u64) {
        self.alarms[index].sample(value, None, time_us, time_us, &mut self.journal);
    }

    pub(crate) fn active(&self, index: usize) -> bool {
        self.alarms[index].state.active
    }

    pub fn is_empty(&self) -> bool {
        self.alarms.is_empty()
    }

    /// Raise or return the built-in alarm for "alarm evaluation is lost", the
    /// one condition no definition in `alarms.toml` can express: the engine
    /// cannot evaluate a condition about its own feed. Driven by the runtime's
    /// supervisor, not by a snapshot, so it still works when snapshots have
    /// stopped. `lost` is why (`Some`) or healthy (`None`).
    ///
    /// Same lifecycle as every other alarm: raises at once (the supervisor has
    /// already waited out the blips), returns when evaluation is back, stays
    /// standing after returning until an operator acknowledges it, and shows in
    /// `GET /alarms`, the journal and `alarms_standing`. A quiet alarm list is
    /// otherwise indistinguishable from "all clear". Returns whether it
    /// changed. Idempotent: the same state twice is no change.
    pub fn note_supervision(&mut self, lost: Option<&str>, wall_now_us: u64) -> bool {
        let message = lost.map(|why| format!("Alarm evaluation is lost: {why}. Process alarms are not being evaluated, so a quiet alarm list is not an all-clear; treat the alarm list and live values as stale"));
        self.note_builtin(
            project::SUPERVISION_ALARM_ID,
            "snapshot_tap",
            message,
            AlarmSeverity::Critical,
            wall_now_us,
        )
    }

    pub fn set_retain_owner(&mut self, owner: u64) {
        self.retain_owner = Some(owner);
    }

    pub fn note_retain(&mut self, owner: u64, problem: Option<&str>, wall_now_us: u64) -> bool {
        if self.retain_owner != Some(owner) {
            return false;
        }
        self.note_builtin(
            "__supervision/retain",
            "retain",
            problem.map(|p| format!("RETAIN: {p}")),
            AlarmSeverity::High,
            wall_now_us,
        )
    }

    fn note_builtin(
        &mut self,
        id: &str,
        variable: &str,
        message: Option<String>,
        severity: AlarmSeverity,
        wall_now_us: u64,
    ) -> bool {
        let active = message.is_some();
        let index = match self.ids.get(id) {
            Some(&i) => {
                if self.alarms[i].state.active == active {
                    return false;
                }
                if let Some(message) = message {
                    self.alarms[i].def.message = message;
                }
                i
            }
            None => {
                let Some(message) = message else { return false };
                self.register(AlarmDef {
                    id: id.to_owned(),
                    variable: variable.to_owned(),
                    condition: AlarmCondition::IsFalse,
                    limit: None,
                    deadband: NumericValue::ZERO,
                    delay_ms: 0,
                    severity,
                    message,
                })
            }
        };
        self.alarms[index].transition(active, NumericValue::ZERO, wall_now_us, &mut self.journal)
    }

    fn note_device(&mut self, name: &str, row: usize) {
        if let Some(alarm) = self.devices.get_mut(name) {
            alarm.row = Some(row);
            return;
        }
        let index = self.register(AlarmDef {
            id: format!("{}{name}", project::DEVICE_ALARM_PREFIX),
            variable: format!("device:{name}"),
            condition: AlarmCondition::IsFalse,
            limit: None,
            deadband: NumericValue::ZERO,
            delay_ms: DEVICE_LOSS_DELAY_MS,
            severity: AlarmSeverity::High,
            message: format!("Device '{name}' — check I/O diagnostics"),
        });
        self.devices.insert(
            name.to_owned(),
            DeviceAlarm {
                index,
                row: Some(row),
            },
        );
    }

    /// Evaluate every definition against a sampled snapshot. Returns
    /// true when any alarm changed state (callers use it to invalidate
    /// UI caches / publish events).
    ///
    /// Two time bases, deliberately: the STATE MACHINE (delay debounce)
    /// runs on `snap.timestamp_us` — monotonic, scan-derived — while
    /// the HUMAN-facing stamps (`raised_at_us`, journal `t_us`) take
    /// `wall_now_us`, so "when did it fire" survives restarts and
    /// aligns with the operator's clock.
    pub fn note_snapshot(&mut self, snap: &VarSnapshot, wall_now_us: u64) -> bool {
        // A sequenced frame without a delta requires a full refresh.
        // When many inputs changed, evaluating directly also avoids
        // retaining and releasing a large set of short-lived values.
        // Change counts guide only the cost of caching.
        let dense = snap
            .changes
            .as_ref()
            .map_or(snap.sequence.is_some(), |delta| {
                delta.len() >= self.slots.len().div_ceil(2)
            });
        let now_us = snap.timestamp_us;
        let mut changed = if dense {
            self.sample_process::<false>(snap, wall_now_us)
        } else {
            self.sample_process::<true>(snap, wall_now_us)
        };
        let rows = snap.device_health.as_deref().unwrap_or_default();
        for (row, health) in rows.iter().enumerate() {
            self.note_device(&health.name, row);
        }
        for device in self.devices.values_mut() {
            // An absent row breaks debounce. Never cache indices across snapshots.
            let row = device.row.take().map(|i| &rows[i]);
            let value = row.map(|d| NumericValue::from(u64::from(d.healthy)));
            changed |= self.alarms[device.index].sample(
                value,
                row,
                now_us,
                wall_now_us,
                &mut self.journal,
            );
        }
        changed
    }

    fn sample_process<const TRACK: bool>(&mut self, snap: &VarSnapshot, wall_now_us: u64) -> bool {
        let now_us = snap.timestamp_us;
        let mut changed = false;
        let mut positions = None;
        for (sample, alarm) in self.slots.iter_mut().zip(&mut self.alarms) {
            let mut item = snap.vars.get(sample.position);
            // Shared values are immutable, including type and quality.
            // This also works after a skipped or reordered publication.
            if TRACK {
                if let (Some(last), Some(current)) = (&sample.settled, item) {
                    if Arc::ptr_eq(last, current) {
                        continue;
                    }
                }
            }
            let name = &alarm.def.variable;
            if item.is_none_or(|v| v.name != *name) {
                // Rebuild once if any position changes. Read the type
                // from this sample even if the tag name is unchanged.
                let positions = positions.get_or_insert_with(|| {
                    let mut map = HashMap::with_capacity(snap.vars.len());
                    for (i, v) in snap.vars.iter().enumerate() {
                        map.entry(v.name.as_str()).or_insert(i);
                    }
                    map
                });
                sample.position = positions.get(name.as_str()).copied().unwrap_or(usize::MAX);
                item = snap.vars.get(sample.position);
            }
            let value = item
                .filter(|v| !v.input.as_ref().is_some_and(|q| q.stale))
                .and_then(|v| reading(v));
            let transition = alarm.sample(value, None, now_us, wall_now_us, &mut self.journal);
            changed |= transition;
            if !TRACK {
                sample.settled = None;
                continue;
            }
            // Avoid retaining a new Arc on every scan for a moving signal.
            // Repeated bits are only a hint to keep the input. A pending
            // delay must still sample scan time even with identical inputs.
            let bits = item.map_or(0, |v| v.bits);
            sample.settled = if bits == sample.last_bits
                && !transition
                && alarm.state.pending_since_us.is_none()
            {
                item.cloned()
            } else {
                None
            };
            sample.last_bits = bits;
        }

        changed
    }
    /// Operator acknowledgement. Unknown id → Err. Idempotent on an
    /// already-acked alarm.
    pub fn ack(&mut self, id: &str, now_us: u64) -> Result<AlarmState, String> {
        let &idx = self.ids.get(id).ok_or_else(|| format!("no alarm '{id}'"))?;
        let alarm = &mut self.alarms[idx];
        if alarm.state.unacked {
            alarm.state.unacked = false;
            push_journal(
                &mut self.journal,
                journal_entry(&alarm.def, now_us, "acked", NumericValue::ZERO),
            );
        }
        Ok(alarm.state())
    }

    /// Standing alarms come first, then severity and most recent raise.
    pub fn states(&self) -> Vec<AlarmState> {
        let mut out: Vec<_> = self.alarms.iter().map(Alarm::state).collect();
        out.sort_by_key(|s| std::cmp::Reverse((s.standing(), s.severity, s.raised_at_us)));
        out
    }

    pub fn standing_count(&self) -> usize {
        self.alarms
            .iter()
            .filter(|a| a.state.active || a.state.unacked)
            .count()
    }

    /// Most-recent-first journal slice.
    pub fn journal(&self, limit: usize) -> Vec<AlarmJournalEntry> {
        self.journal.iter().rev().take(limit).cloned().collect()
    }
}

fn journal_entry(def: &AlarmDef, t_us: u64, event: &str, value: NumericValue) -> AlarmJournalEntry {
    AlarmJournalEntry {
        t_us,
        id: def.id.clone(),
        event: event.to_string(),
        severity: def.severity,
        message: def.message.clone(),
        value,
    }
}

fn push_journal(journal: &mut VecDeque<AlarmJournalEntry>, entry: AlarmJournalEntry) {
    if journal.len() >= JOURNAL_CAP {
        journal.pop_front();
    }
    journal.push_back(entry);
}

fn reading(var: &crate::VarValue) -> Option<NumericValue> {
    numeric_reading(ia2_st::Scalar::from_name(&var.type_name)?, var.bits)
}

/// Exact IEC readings for alarm and scenario predicates. NaN has no
/// ordering. A scenario additionally requires finite observations.
pub fn numeric_reading(ty: ia2_st::Scalar, bits: u64) -> Option<NumericValue> {
    use ia2_st::ScalarValue::*;
    Some(match ty.decode(bits)? {
        Bool(b) => u64::from(b).into(),
        Signed(n) => n.into(),
        Unsigned(n) => n.into(),
        Float(n) if n.is_nan() => return None,
        Float(n) => n.into(),
    })
}

/// Hysteresis moves only the return threshold of an ordered comparison.
/// Equality and Boolean alarms have the same threshold in either state.
fn eval_condition(def: &AlarmDef, value: NumericValue, active: bool) -> bool {
    use AlarmCondition::*;
    match def.condition {
        IsTrue => return value != NumericValue::ZERO,
        IsFalse => return value == NumericValue::ZERO,
        _ => {}
    }
    let Some(limit) = def.limit else { return false };
    let order = if active && def.deadband > NumericValue::ZERO && !matches!(def.condition, Eq | Ne)
    {
        value.cmp_offset(limit, def.deadband, matches!(def.condition, Gt | Ge))
    } else {
        value.partial_cmp(&limit)
    };
    let Some(order) = order else { return false };
    match def.condition {
        Gt => order.is_gt(),
        Ge => order.is_ge(),
        Lt => order.is_lt(),
        Le => order.is_le(),
        Eq => order.is_eq(),
        Ne => order.is_ne(),
        IsTrue | IsFalse => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{VarSnapshot, VarValue};

    fn snap(t_us: u64, level: f32) -> VarSnapshot {
        VarSnapshot {
            instances: None,
            run_id: None,
            sequence: None,
            changes: None,
            timestamp_us: t_us,
            scan_count: t_us,
            device_health: None,
            vars: vec![std::sync::Arc::new(VarValue {
                name: "level".into(),
                type_name: "REAL".into(),
                value: format!("{level}"),
                bits: level.to_bits() as u64,
                numeric: Some(level.into()),
                access: None,
                input: None,
            })],
        }
    }

    fn high_alarm(deadband: f64, delay_ms: u32) -> AlarmEngine {
        AlarmEngine::new(vec![AlarmDef {
            id: "level_high".into(),
            variable: "level".into(),
            condition: AlarmCondition::Gt,
            limit: Some(90.0.into()),
            deadband: deadband.into(),
            delay_ms,
            severity: AlarmSeverity::High,
            message: "Tank level high".into(),
        }])
    }

    #[test]
    fn raises_acks_and_returns() {
        let mut eng = high_alarm(0.0, 0);
        assert!(!eng.note_snapshot(&snap(1_000_000, 50.0), 11));
        assert!(eng.note_snapshot(&snap(2_000_000, 95.0), 22), "raise");
        let st = &eng.states()[0];
        assert!(st.active && !st.acked && st.standing());
        assert_eq!(st.value_at_raise, 95.0.into());

        eng.ack("level_high", 3_000_000).unwrap();
        assert!(eng.states()[0].acked);

        assert!(eng.note_snapshot(&snap(4_000_000, 50.0), 44), "return");
        let st = &eng.states()[0];
        assert!(!st.active && !st.standing(), "acked + returned = quiet");

        let events: Vec<String> = eng.journal(10).iter().map(|j| j.event.clone()).collect();
        assert_eq!(events, ["returned", "acked", "raised"]);
    }

    /// The one alarm no `alarms.toml` entry can express: "alarm evaluation
    /// itself is lost". It must look and behave like any other standing alarm
    /// (listed, counted, journalled, held until acknowledged), or the list
    /// stays quiet in exactly the case it must not.
    #[test]
    fn the_supervision_alarm_raises_returns_and_waits_for_an_acknowledge_like_any_other() {
        let id = project::SUPERVISION_ALARM_ID;
        let mut eng = high_alarm(0.0, 0);
        assert!(
            eng.states().iter().all(|s| s.id != id),
            "absent while healthy"
        );

        assert!(eng.note_supervision(Some("the snapshot task has stopped"), 1_000));
        assert!(
            !eng.note_supervision(Some("it is stuck now"), 2_000),
            "idempotent"
        );
        let s = eng.states().into_iter().find(|s| s.id == id).unwrap();
        assert!(s.active && !s.acked && s.standing());
        assert_eq!(s.count, 1);
        assert_eq!(s.raised_at_us, 1_000, "the first raise, not the repeat");
        assert!(s.message.contains("has stopped") && s.message.contains("not an all-clear"));
        assert_eq!(
            eng.states()[0].id,
            id,
            "standing and Critical, so it leads the list"
        );

        // Back: it returns but stays standing until someone acknowledges it.
        assert!(eng.note_supervision(None, 3_000));
        assert!(!eng.note_supervision(None, 4_000), "idempotent");
        let s = eng.states().into_iter().find(|s| s.id == id).unwrap();
        assert!(!s.active && s.standing(), "returned but unacknowledged");

        let acked = eng.ack(id, 5_000).expect("an operator can acknowledge it");
        assert!(acked.acked && !acked.standing());

        // And it can happen again.
        assert!(eng.note_supervision(Some("the snapshot task has stopped"), 6_000));
        let s = eng.states().into_iter().find(|s| s.id == id).unwrap();
        assert_eq!((s.active, s.count), (true, 2));

        let events: Vec<String> = eng
            .journal(10)
            .iter()
            .filter(|j| j.id == id)
            .map(|j| j.event.clone())
            .collect();
        assert_eq!(events, ["raised", "acked", "returned", "raised"]);
        assert!(!eng.is_empty());
    }

    /// Process alarms keep working beside it; neither disturbs the other.
    #[test]
    fn the_supervision_alarm_does_not_disturb_process_alarms() {
        let mut eng = high_alarm(0.0, 0);
        eng.note_snapshot(&snap(1_000_000, 95.0), 11);
        eng.note_supervision(Some("x"), 12);
        eng.note_snapshot(&snap(2_000_000, 50.0), 13);
        let by_id = |id: &str| eng.states().into_iter().find(|s| s.id == id).unwrap();
        assert!(
            !by_id("level_high").active,
            "the process alarm still returned"
        );
        assert!(
            by_id(project::SUPERVISION_ALARM_ID).active,
            "and this one still stands"
        );
    }

    #[test]
    fn journal_limit_is_a_bound_not_a_size() {
        // `limit` comes straight off GET /alarms-journal. Zero is an empty
        // slice, anything past what is held is everything held, and the
        // largest value must not be turned into an allocation or a range.
        let mut eng = high_alarm(0.0, 0);
        eng.note_snapshot(&snap(1_000_000, 95.0), 11);
        eng.note_snapshot(&snap(2_000_000, 50.0), 22);
        assert_eq!(eng.journal(0).len(), 0);
        assert_eq!(eng.journal(1).len(), 1);
        assert_eq!(eng.journal(1)[0].event, "returned", "newest first");
        assert_eq!(eng.journal(2).len(), 2);
        assert_eq!(eng.journal(usize::MAX).len(), 2);
        assert_eq!(AlarmEngine::default().journal(usize::MAX).len(), 0);
    }

    #[test]
    fn cleared_unacked_stays_standing_until_ack() {
        let mut eng = high_alarm(0.0, 0);
        eng.note_snapshot(&snap(1_000_000, 95.0), 11);
        eng.note_snapshot(&snap(2_000_000, 50.0), 22); // self-clears, never acked
        let st = &eng.states()[0];
        assert!(!st.active && st.standing(), "03:00 alarm must stay visible");
        eng.ack("level_high", 3_000_000).unwrap();
        assert!(!eng.states()[0].standing());
    }

    #[test]
    fn deadband_stops_chatter() {
        let mut eng = high_alarm(2.0, 0);
        eng.note_snapshot(&snap(1_000_000, 91.0), 11); // raise (>90)
        assert!(eng.states()[0].active);
        // Dips to 89 — inside the deadband window (>88 keeps it active).
        assert!(
            !eng.note_snapshot(&snap(2_000_000, 89.0), 22),
            "no state change"
        );
        assert!(eng.states()[0].active, "still active inside deadband");
        // Below 88 — now it clears.
        eng.note_snapshot(&snap(3_000_000, 87.5), 33);
        assert!(!eng.states()[0].active);
    }

    #[test]
    fn delay_debounces_spikes() {
        let mut eng = high_alarm(0.0, 500);
        eng.note_snapshot(&snap(1_000_000, 95.0), 11); // spike starts
        assert!(!eng.states()[0].active, "not yet — needs 500ms");
        eng.note_snapshot(&snap(1_200_000, 50.0), 12); // spike ends at 200ms
        assert!(
            !eng.states()[0].active,
            "spike shorter than delay never raises"
        );
        eng.note_snapshot(&snap(2_000_000, 95.0), 22);
        eng.note_snapshot(&snap(2_600_000, 95.0), 26); // held 600ms
        assert!(eng.states()[0].active, "sustained condition raises");
    }

    #[test]
    fn ack_unknown_id_is_an_error() {
        let mut eng = high_alarm(0.0, 0);
        assert!(eng.ack("nope", 0).is_err());
    }

    fn bus_snap(t_us: u64, healthy: bool) -> VarSnapshot {
        let mut snap = snap(t_us, 0.0);
        snap.device_health = Some(vec![crate::DeviceHealth {
            cycle: None,
            modbus: None,
            name: "bus0".into(),
            healthy,
        }]);
        snap
    }

    #[test]
    fn device_loss_raises_without_config_and_recovery_still_needs_ack() {
        let mut eng = AlarmEngine::default();
        assert!(!eng.note_snapshot(&bus_snap(0, false), 1));
        assert!(!eng.note_snapshot(&bus_snap(999_999, false), 2));
        assert!(eng.note_snapshot(&bus_snap(1_000_000, false), 123_456));
        let state = &eng.states()[0];
        assert_eq!(state.id, "__device/bus0");
        assert_eq!(state.severity, AlarmSeverity::High);
        assert_eq!(state.raised_at_us, 123_456, "journal uses wall clock");
        assert!(state.active && !state.acked);
        assert!(eng.note_snapshot(&bus_snap(2_000_000, true), 234_567));
        assert!(!eng.states()[0].active && eng.states()[0].standing());
        eng.ack("__device/bus0", 345_678).unwrap();
        assert!(!eng.states()[0].standing());
        let events: Vec<_> = eng.journal(10).into_iter().map(|j| j.event).collect();
        assert_eq!(events, ["acked", "returned", "raised"]);
    }

    #[test]
    fn short_device_blip_does_not_accumulate_across_recovery() {
        let mut eng = AlarmEngine::default();
        for (t, healthy) in [
            (0, false),
            (900_000, true),
            (1_000_000, false),
            (1_900_000, false),
            (2_000_000, true),
        ] {
            assert!(!eng.note_snapshot(&bus_snap(t, healthy), t));
        }
        assert!(eng.journal(10).is_empty());
        assert!(!eng.states()[0].standing());
    }

    #[test]
    fn stale_process_value_neither_raises_nor_clears_and_breaks_debounce() {
        let mut eng = high_alarm(0.0, 500);
        let stale = |t, value| {
            let mut snap = snap(t, value);
            std::sync::Arc::make_mut(&mut snap.vars[0]).input = Some(crate::InputQuality {
                device: "bus0".into(),
                channel: "level".into(),
                stale: true,
            });
            snap
        };
        assert!(!eng.note_snapshot(&snap(0, 95.0), 0));
        assert!(!eng.note_snapshot(&stale(600_000, 95.0), 1));
        assert!(!eng.note_snapshot(&snap(700_000, 95.0), 2));
        assert!(!eng.note_snapshot(&snap(1_199_999, 95.0), 3));
        assert!(eng.note_snapshot(&snap(1_200_000, 95.0), 4));
        assert!(!eng.note_snapshot(&stale(2_000_000, 0.0), 5));
        assert!(eng.states()[0].active, "unknown cannot confirm a return");
        assert!(eng.note_snapshot(&snap(3_000_000, 0.0), 6));
        assert!(!eng.states()[0].active);
    }

    #[test]
    fn infinity_raises_high_alarm_and_clock_rewind_resets_debounce() {
        let mut eng = AlarmEngine::new(vec![
            AlarmDef {
                id: "hi".into(),
                variable: "level".into(),
                condition: AlarmCondition::Gt,
                limit: Some(80.0.into()),
                deadband: NumericValue::ZERO,
                delay_ms: 500,
                severity: AlarmSeverity::High,
                message: "high level".into(),
            },
            // Duplicate id must be ignored, not double-evaluated.
            AlarmDef {
                id: "hi".into(),
                variable: "level".into(),
                condition: AlarmCondition::Lt,
                limit: Some(10.0.into()),
                deadband: NumericValue::ZERO,
                delay_ms: 0,
                severity: AlarmSeverity::High,
                message: "dup".into(),
            },
        ]);
        assert_eq!(eng.states().len(), 1);

        // NaN is unorderable and ignored.
        assert!(!eng.note_snapshot(&snap(10_000_000, f32::NAN), 1));
        assert!(!eng.states()[0].active);

        // +Infinity starts debounce at t=10s; then clock rewinds to t=1s,
        // resetting pending_since_us so debounce finishes at t=1.5s.
        assert!(!eng.note_snapshot(&snap(10_000_000, f32::INFINITY), 2));
        assert!(!eng.note_snapshot(&snap(1_000_000, f32::INFINITY), 3));
        assert!(!eng.note_snapshot(&snap(1_400_000, f32::INFINITY), 4));
        assert!(eng.note_snapshot(&snap(1_500_000, f32::INFINITY), 5));
        assert!(eng.states()[0].active);
        assert!(
            eng.states()[0].value_at_raise.is_finite(),
            "recorded value_at_raise must stay JSON-finite"
        );
    }

    #[test]
    fn bool_alarm_via_is_true() {
        let mut eng = AlarmEngine::new(vec![AlarmDef {
            id: "estop".into(),
            variable: "estop_hit".into(),
            condition: AlarmCondition::IsTrue,
            limit: None,
            deadband: NumericValue::ZERO,
            delay_ms: 0,
            severity: AlarmSeverity::Critical,
            message: "E-stop engaged".into(),
        }]);
        let snap = VarSnapshot {
            instances: None,
            run_id: None,
            sequence: None,
            changes: None,
            timestamp_us: 1,
            scan_count: 1,
            device_health: None,
            vars: vec![std::sync::Arc::new(VarValue {
                name: "estop_hit".into(),
                type_name: "BOOL".into(),
                value: "TRUE".into(),
                bits: 1,
                numeric: Some(1.0),
                access: None,
                input: None,
            })],
        };
        assert!(eng.note_snapshot(&snap, 1));
        assert!(eng.states()[0].active);
    }
}
