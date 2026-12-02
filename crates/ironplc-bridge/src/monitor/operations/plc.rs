//! Bind the configured handshake to VM slots and reconcile one completed scan.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use ironplc_container::{debug_format::VariableRenderer, VarIndex};
use ironplc_vm::VmRunning;
use project::{operation::OperationDefinition, Mapping, WriteGovernance};
use sha2::{Digest, Sha256};

use super::{next_sequence, Accepted, Intent, Observation, Operations, Sample, Status, Target};
use crate::{ProgramUnit, RuntimeWriteError};

#[derive(Clone, Copy)]
struct FieldSlots {
    staging: u16,
    accepted: u16,
}

pub(crate) struct BoundPlc {
    fields: BTreeMap<String, FieldSlots>,
    reserved: HashSet<u16>,
    commit_request: u16,
    commit_seen: u16,
    accepted_version: u16,
    start_request: u16,
    start_seen: u16,
    run_version: u16,
    run_state: u16,
    stop_request: u16,
    stop_seen: u16,
    stop_feedback: u16,
    commit_ready: u16,
    start_ready: u16,
}

pub fn bind(
    definition: OperationDefinition,
    project: String,
    units: &[ProgramUnit],
    mappings: &[Mapping],
    governance: &WriteGovernance,
) -> Result<Arc<Operations>, String> {
    definition.validate()?;
    let [unit] = units else {
        return Err("[operation] requires a single PROGRAM instance".into());
    };
    let period_ms = if unit.interval_ms == 0 {
        crate::DEFAULT_SCAN_INTERVAL_MS
    } else {
        unit.interval_ms
    };
    if u64::from(definition.ack_ms) < period_ms.saturating_mul(2) {
        return Err("[operation] ack_ms must cover at least two task periods".into());
    }

    let debug = VariableRenderer::new(&unit.container);
    let symbols: BTreeMap<_, _> = unit
        .container
        .debug_section
        .iter()
        .flat_map(|section| &section.var_names)
        .map(|info| (info.name.to_ascii_lowercase(), info.var_index.raw()))
        .collect();
    let mut reserved = HashSet::new();
    let mut bind_slot = |name: &str, tag: &str| -> Result<u16, String> {
        let index = symbols
            .get(&name.to_ascii_lowercase())
            .copied()
            .ok_or_else(|| format!("[operation] PLC variable '{name}' is missing"))?;
        let info = debug
            .var(index)
            .ok_or_else(|| format!("[operation] cannot inspect PLC variable '{name}'"))?;
        if !info.type_name.eq_ignore_ascii_case(tag) {
            return Err(format!("[operation] PLC variable '{name}' must be {tag}"));
        }
        if !reserved.insert(index) {
            return Err(format!(
                "[operation] PLC variable '{name}' is assigned to more than one role"
            ));
        }
        if unit
            .retain_vars
            .iter()
            .any(|var| var.eq_ignore_ascii_case(name))
            || mappings.iter().any(|m| {
                m.variable.eq_ignore_ascii_case(name)
                    || m.variable
                        .eq_ignore_ascii_case(&format!("{}.{name}", unit.instance))
            })
        {
            return Err(format!("[operation] PLC variable '{name}' must be internal and cannot be RETAIN or mapped I/O"));
        }
        Ok(index)
    };

    let fields = definition
        .fields
        .iter()
        .map(|f| {
            Ok((
                f.id.clone(),
                FieldSlots {
                    staging: bind_slot(&f.staging, "DINT")?,
                    accepted: bind_slot(&f.accepted, "DINT")?,
                },
            ))
        })
        .collect::<Result<_, String>>()?;
    let def = &definition.plc;
    let plc = BoundPlc {
        fields,
        commit_request: bind_slot(&def.commit_request, "DINT")?,
        commit_seen: bind_slot(&def.commit_seen, "DINT")?,
        accepted_version: bind_slot(&def.accepted_version, "DINT")?,
        start_request: bind_slot(&def.start_request, "DINT")?,
        start_seen: bind_slot(&def.start_seen, "DINT")?,
        run_version: bind_slot(&def.run_version, "DINT")?,
        run_state: bind_slot(&def.run_state, "DINT")?,
        stop_request: bind_slot(&def.stop_request, "DINT")?,
        stop_seen: bind_slot(&def.stop_seen, "DINT")?,
        stop_feedback: bind_slot(&def.stop_feedback, "BOOL")?,
        commit_ready: bind_slot(&def.commit_ready, "BOOL")?,
        start_ready: bind_slot(&def.start_ready, "BOOL")?,
        reserved,
    };
    let encoded_rules =
        serde_json::to_vec(&(&definition, governance)).map_err(|e| e.to_string())?;
    let target = Target {
        project,
        group: definition.id.clone(),
        instance: uuid::Uuid::new_v4(),
        rules_version: format!("{:x}", Sha256::digest(encoded_rules)),
    };
    Ok(Arc::new(Operations {
        target,
        definition,
        plc,
        fresh_for: super::Duration::from_millis(period_ms.saturating_mul(3).max(250)),
        state: Default::default(),
    }))
}

impl BoundPlc {
    pub(crate) fn reserves(&self, unit: usize, index: u16) -> bool {
        unit == 0 && self.reserved.contains(&index)
    }

    fn read(&self, vm: &VmRunning<'_>, scan: u64) -> Option<Observation> {
        let get = |index| vm.read_variable(VarIndex::new(index)).ok();
        Some(Observation {
            scan,
            accepted_version: get(self.accepted_version)?,
            encoded: self
                .fields
                .iter()
                .map(|(id, field)| Some((id.clone(), get(field.accepted)?)))
                .collect::<Option<_>>()?,
            commit_seen: get(self.commit_seen)?,
            start_seen: get(self.start_seen)?,
            run_version: get(self.run_version)?,
            run_state: get(self.run_state)?,
            stop_seen: get(self.stop_seen)?,
            stop_feedback: get(self.stop_feedback)? == 1,
            commit_ready: get(self.commit_ready)? == 1,
            start_ready: get(self.start_ready)? == 1,
        })
    }
}

impl Operations {
    pub(crate) fn before_scan(
        &self,
        vm: &mut VmRunning<'_>,
        scan: u64,
        healthy: bool,
        policy: impl Fn(u16, i32) -> Result<i32, RuntimeWriteError>,
    ) {
        let mut state = self.state.lock();
        let now = super::Instant::now();
        self.advance(&mut state, now);
        if state.closed {
            return;
        }

        if let Some(p) = &state.stopping {
            let id = p.id;
            if state.receipts[&id].receipt.status == Status::Queued {
                let result = vm
                    .read_variable(VarIndex::new(self.plc.stop_seen))
                    .map_err(|e| format!("PLC Stop read failed: {e:?}"))
                    .and_then(|seen| {
                        next_sequence(seen.max(state.issued_stop)).map_err(|e| e.message)
                    })
                    .and_then(|seq| {
                        write_batch(vm, &[(self.plc.stop_request, seq)], &policy)?;
                        Ok(seq)
                    });
                match result {
                    Ok(seq) => {
                        state.issued_stop = seq;
                        state.stopping.as_mut().unwrap().deadline = now + self.ack_time();
                        let receipt = &mut state.receipts.get_mut(&id).unwrap().receipt;
                        receipt.stop_sequence = Some(seq);
                        receipt.issued_scan = Some(scan);
                        state.update(
                            id,
                            Status::Sent,
                            "Waiting for PLC Stop echo and qualified stop feedback.",
                            None,
                        );
                    }
                    Err(reason) => {
                        state.stopping = None;
                        state.update(id, Status::StopUnconfirmed, &reason, None);
                    }
                }
            }
            return;
        }
        let Some(id) = state.ordinary.as_ref().map(|pending| pending.id) else {
            return;
        };
        let entry = &state.receipts[&id];
        if entry.receipt.status != Status::Queued {
            return;
        }

        let live = self.plc.read(vm, scan.saturating_sub(1));
        let version = entry
            .receipt
            .parameter_version
            .expect("ordinary operation has a version");
        let mut writes = Vec::new();
        let result = match (&entry.intent, live.filter(|_| healthy && self.fresh(&state, now))) {
            (Intent::Commit { check, .. }, Some(plc)) if plc.commit_ready
                && state.checks.get(check).is_some_and(|r| r.check.based_on_version == plc.accepted_version) => {
                let params = entry.receipt.parameters.as_ref().expect("Commit has parameters");
                writes.extend(self.plc.fields.iter().map(|(id, slots)| (slots.staging, params.encoded[id])));
                writes.push((self.plc.commit_request, version));
                write_batch(vm, &writes, &policy)
            }
            (Intent::Start { .. }, Some(plc)) if plc.start_ready && plc.accepted_version == version
                && entry.receipt.parameters.as_ref().is_some_and(|p| p.encoded == plc.encoded) => {
                write_batch(vm, &[(self.plc.start_request, version)], &policy)
            }
            _ => Err("PLC interlock, accepted version, check lifetime or scan quality changed before dispatch.".into()),
        };
        let checked_id = match &entry.intent {
            Intent::Commit { check, .. } => Some(*check),
            _ => None,
        };
        if let Some(check) = checked_id {
            state.checks.remove(&check);
        }
        match result {
            Ok(()) => {
                state.ordinary.as_mut().unwrap().deadline = now + self.ack_time();
                state.receipts.get_mut(&id).unwrap().receipt.issued_scan = Some(scan);
                state.update(
                    id,
                    Status::Sent,
                    "Request issued; waiting for PLC readback.",
                    None,
                );
            }
            Err(reason) => {
                state.ordinary = None;
                state.update(id, Status::Rejected, &reason, None);
            }
        }
    }

    pub(crate) fn after_scan(&self, vm: &VmRunning<'_>, scan: u64, healthy: bool) {
        let observation = self.plc.read(vm, scan);
        let mut state = self.state.lock();
        let now = super::Instant::now();
        self.advance(&mut state, now);
        if state.closed {
            return;
        }

        if let Some(plc) = &observation {
            if healthy {
                self.reconcile(&mut state, plc, now);
            }
            state.sample = Some(Sample {
                at: now,
                eligible: healthy,
                observation: plc.clone(),
            });
        } else if let Some(sample) = &mut state.sample {
            sample.eligible = false;
        }
        if !healthy || observation.is_none() {
            if let Some(pending) = state
                .ordinary
                .as_ref()
                .filter(|p| state.receipts[&p.id].receipt.status != Status::Queued)
            {
                let id = pending.id;
                self.unknown(
                    &mut state,
                    id,
                    now,
                    "PLC or input feedback became unavailable after dispatch.",
                );
            }
        }
    }

    fn reconcile(&self, state: &mut super::State, plc: &Observation, now: super::Instant) {
        if state.accepted.as_ref().is_some_and(|accepted| {
            accepted.version != plc.accepted_version || accepted.parameters.encoded != plc.encoded
        }) {
            state.accepted = None;
            state.armed = false;
        }
        if let Some(pending) = &state.ordinary {
            let id = pending.id;
            let same_epoch = pending.epoch == state.epoch;
            let receipt = &state.receipts[&id].receipt;
            let current_status = receipt.status;
            let version = receipt
                .parameter_version
                .expect("ordinary operation has a version");
            let verified = plc.accepted_version == version
                && receipt
                    .parameters
                    .as_ref()
                    .is_some_and(|p| p.encoded == plc.encoded);
            let version_changed_during_commit = plc.accepted_version == version && !verified;
            match (receipt.kind, current_status) {
                (super::Kind::Commit, Status::Sent) if plc.commit_seen == version => {
                    if verified {
                        state.accepted = Some(Accepted {
                            version,
                            parameters: receipt.parameters.clone().unwrap(),
                            commit_id: id,
                        });
                        state.armed = same_epoch && state.lease.is_some() && !state.stop_required;
                        state.ordinary = None;
                        state.update(
                            id,
                            Status::Accepted,
                            "PLC accepted the version and all fields matched.",
                            Some(plc),
                        );
                    } else if version_changed_during_commit {
                        self.unknown(
                            state,
                            id,
                            now,
                            "PLC accepted the version with different parameter readback.",
                        );
                        state.update(
                            id,
                            Status::Unknown,
                            "PLC accepted the version with different parameter readback.",
                            Some(plc),
                        );
                    } else {
                        state.ordinary = None;
                        state.update(
                            id,
                            Status::Rejected,
                            "PLC saw the Commit and retained the previous accepted version.",
                            Some(plc),
                        );
                    }
                }
                (super::Kind::Start, Status::Sent | Status::Running)
                    if plc.start_seen == version =>
                {
                    let next = if plc.run_version == version && verified {
                        match plc.run_state {
                            1 => Some((Status::Running, "PLC is running this accepted version.")),
                            2 => Some((Status::Completed, "PLC reported completion.")),
                            3 => {
                                Some((Status::ProtectionStopped, "PLC reported a protection stop."))
                            }
                            4 => Some((Status::OperatorStopped, "PLC reported an operator stop.")),
                            _ => None,
                        }
                    } else if plc.run_version != version && current_status == Status::Sent {
                        Some((
                            Status::Rejected,
                            "PLC saw Start but did not run this version.",
                        ))
                    } else {
                        self.unknown(
                            state,
                            id,
                            now,
                            "PLC run or parameter readback disagreed with the requested version.",
                        );
                        None
                    };
                    if let Some((status, detail)) = next {
                        if status != Status::Running {
                            state.ordinary = None;
                        } else if current_status == Status::Sent {
                            state.ordinary.as_mut().unwrap().deadline =
                                now + super::Duration::from_millis(self.definition.run_ms.into());
                        }
                        if status != current_status {
                            state.update(id, status, detail, Some(plc));
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(pending) = &state.stopping {
            let id = pending.id;
            let receipt = &state.receipts[&id].receipt;
            if receipt.stop_sequence == Some(plc.stop_seen)
                && plc.stop_feedback
                && matches!(plc.run_state, 0 | 2 | 3 | 4)
            {
                state.stopping = None;
                state.stop_required = false;
                if let Some(ordinary) = state.ordinary.take() {
                    state.update(
                        ordinary.id,
                        Status::Unknown,
                        "Stop was confirmed before a matching result for the dispatched request.",
                        Some(plc),
                    );
                }
                state.update(
                    id,
                    Status::StopConfirmed,
                    "PLC echoed this Stop and reported qualified stop feedback.",
                    Some(plc),
                );
            }
        }
    }
}

fn write_batch(
    vm: &mut VmRunning<'_>,
    writes: &[(u16, i32)],
    policy: &impl Fn(u16, i32) -> Result<i32, RuntimeWriteError>,
) -> Result<(), String> {
    // Preflight the entire write set through the usual policy. A clamp is
    // a rejection for an operation: the operator checked exact values.
    for &(slot, value) in writes {
        let governed = policy(slot, value).map_err(|e| e.to_string())?;
        if governed != value {
            return Err(
                "Write governance would change a checked value or request sequence.".into(),
            );
        }
    }
    // No scan can interleave these writes. If the VM rejects any staging
    // write, return before the final commit marker. The PLC still owns
    // the accepted set, and the next commit replaces every staged field.
    for &(slot, value) in writes {
        vm.write_variable(VarIndex::new(slot), value)
            .map_err(|e| format!("PLC write failed before completing dispatch: {e:?}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironplc_vm::{Vm, VmBuffers};

    fn fixture() -> (Arc<Operations>, Vec<ProgramUnit>) {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/operation_smoke");
        let edge = crate::load_edge_project(&path).unwrap();
        (edge.operations.unwrap(), edge.units)
    }

    #[test]
    fn a_failed_staging_write_leaves_the_commit_marker_unissued() {
        let (_, units) = fixture();
        let container = &units[0].container;
        let mut buffers = VmBuffers::from_container(container);
        let mut vm = Vm::new()
            .load(container, &mut buffers)
            .unwrap()
            .start()
            .unwrap();
        let debug = &container.debug_section.as_ref().unwrap().var_names;
        let slot = |name: &str| {
            debug
                .iter()
                .find(|info| info.name == name)
                .unwrap()
                .var_index
                .raw()
        };
        let staging = slot("staged_ramp");
        let marker = slot("commit_request");

        let result = write_batch(
            &mut vm,
            &[(staging, 25), (u16::MAX, 12), (marker, 7)],
            &|_, v| Ok(v),
        );
        assert!(result.is_err());
        assert_eq!(vm.read_variable(VarIndex::new(staging)).unwrap(), 25);
        assert_eq!(vm.read_variable(VarIndex::new(marker)).unwrap(), 0);
        vm.run_round(0).unwrap();
        assert_eq!(
            vm.read_variable(VarIndex::new(slot("accepted_version")))
                .unwrap(),
            0
        );
        assert_eq!(
            vm.read_variable(VarIndex::new(slot("issued_start_count")))
                .unwrap(),
            0
        );
    }

    #[test]
    fn expired_check_is_rejected_while_the_controller_is_still_valid() {
        use crate::monitor::operations::{Action, Reply, Request};
        use uuid::Uuid;

        let (operations, units) = fixture();
        let container = &units[0].container;
        let mut buffers = VmBuffers::from_container(container);
        let mut vm = Vm::new()
            .load(container, &mut buffers)
            .unwrap()
            .start()
            .unwrap();
        let send = |command| {
            operations.request(
                Request {
                    target: operations.target.clone(),
                    command,
                },
                "test",
            )
        };
        let lease = Uuid::new_v4();
        send(Action::Acquire {
            lease,
            owner: "test runner".into(),
        })
        .unwrap();
        vm.run_round(0).unwrap();
        operations.after_scan(&vm, 1, true);
        let values = BTreeMap::from([
            ("speed".into(), "12.5".into()),
            ("ramp".into(), "0.2".into()),
            ("hold".into(), "0.4".into()),
        ]);
        let Reply::Checked(checked) = send(Action::Check { lease, values }).unwrap() else {
            panic!("expected check")
        };
        operations
            .state
            .lock()
            .checks
            .get_mut(&checked.check_id)
            .unwrap()
            .expires = super::super::Instant::now();
        let operation_id = Uuid::new_v4();
        let error = send(Action::Commit {
            lease,
            check_id: checked.check_id,
            operation_id,
        })
        .unwrap_err();
        assert_eq!(error.code, "stale_check");
        assert_eq!(operations.status().plc.unwrap().commit_seen, 0);
        assert!(operations.receipt(&operation_id.to_string()).is_err());
    }

    #[test]
    fn stop_cancels_a_queued_start_before_the_scan_issues_its_marker() {
        use crate::monitor::operations::{Action, Reply, Request};
        use uuid::Uuid;

        let (operations, units) = fixture();
        let container = &units[0].container;
        let mut buffers = VmBuffers::from_container(container);
        let mut vm = Vm::new()
            .load(container, &mut buffers)
            .unwrap()
            .start()
            .unwrap();
        let send = |command| {
            operations
                .request(
                    Request {
                        target: operations.target.clone(),
                        command,
                    },
                    "test",
                )
                .unwrap()
        };
        let lease = Uuid::new_v4();
        send(Action::Acquire {
            lease,
            owner: "test runner".into(),
        });
        vm.run_round(0).unwrap();
        operations.after_scan(&vm, 1, true);
        let values = BTreeMap::from([
            ("speed".into(), "12.5".into()),
            ("ramp".into(), "0.2".into()),
            ("hold".into(), "0.4".into()),
        ]);
        let Reply::Checked(checked) = send(Action::Check { lease, values }) else {
            panic!("expected check")
        };
        send(Action::Commit {
            lease,
            check_id: checked.check_id,
            operation_id: Uuid::new_v4(),
        });
        operations.before_scan(&mut vm, 2, true, |_, v| Ok(v));
        vm.run_round(10_000).unwrap();
        operations.after_scan(&vm, 2, true);

        let start = Uuid::new_v4();
        let stop = Uuid::new_v4();
        assert!(matches!(send(Action::Start {
            lease, accepted_version: 1, operation_id: start,
        }), Reply::Receipt(receipt) if receipt.status == Status::Queued));
        send(Action::Stop { operation_id: stop });
        assert_eq!(
            operations.receipt(&start.to_string()).unwrap().status,
            Status::Cancelled
        );

        operations.before_scan(&mut vm, 3, true, |_, v| Ok(v));
        vm.run_round(20_000).unwrap();
        operations.after_scan(&vm, 3, true);
        let cancelled = operations.receipt(&start.to_string()).unwrap();
        let confirmed = operations.receipt(&stop.to_string()).unwrap();
        assert_eq!(cancelled.issued_scan, None);
        assert_eq!(confirmed.status, Status::StopConfirmed);
        assert_eq!(operations.status().plc.unwrap().start_seen, 0);
        assert!(!operations.status().armed);
        println!("cancelled={cancelled:?}\nconfirmed={confirmed:?}");
    }
}
