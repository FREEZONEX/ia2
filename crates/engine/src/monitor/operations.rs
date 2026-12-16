//! Shared operator contract. HTTP queues intent, and the PLC scan owns dispatch
//! and evidence. Losing the HTTP request does not cancel or repeat an intent.

mod plc;
pub use plc::bind;

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use project::operation::{OperationDefinition, OperationField};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const API_VERSION: u8 = 1;
const CHECK_LIFETIME: Duration = Duration::from_secs(30);
const MAX_CHECKS: usize = 32;
const MAX_ORDINARY_RECEIPTS: usize = 4096;
const MAX_STOP_RECEIPTS: usize = 256;
const MAX_LEASES: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub project: String,
    pub group: String,
    pub instance: Uuid,
    pub rules_version: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub target: Target,
    pub command: Action,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Acquire {
        lease: Uuid,
        owner: String,
    },
    Renew {
        lease: Uuid,
    },
    Transfer {
        lease: Uuid,
        next_lease: Uuid,
        owner: String,
    },
    Release {
        lease: Uuid,
    },
    Check {
        lease: Uuid,
        values: BTreeMap<String, String>,
    },
    Commit {
        lease: Uuid,
        check_id: Uuid,
        operation_id: Uuid,
    },
    Start {
        lease: Uuid,
        accepted_version: i32,
        operation_id: Uuid,
    },
    Stop {
        operation_id: Uuid,
    },
}

impl Action {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Acquire { .. } => "acquire",
            Self::Renew { .. } => "renew",
            Self::Transfer { .. } => "transfer",
            Self::Release { .. } => "release",
            Self::Check { .. } => "check",
            Self::Commit { .. } => "commit",
            Self::Start { .. } => "start",
            Self::Stop { .. } => "stop",
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Error {
    #[serde(skip)]
    pub status: u16,
    pub code: &'static str,
    pub message: String,
}

impl Error {
    fn conflict(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status: 409,
            code,
            message: message.into(),
        }
    }

    pub fn unavailable() -> Self {
        Self {
            status: 404,
            code: "operation_unavailable",
            message: "This target has no operation group.".into(),
        }
    }

    fn invalid(message: impl Into<String>) -> Self {
        Self {
            status: 422,
            code: "invalid_parameters",
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Parameters {
    pub values: BTreeMap<String, String>,
    pub encoded: BTreeMap<String, i32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Accepted {
    pub version: i32,
    pub parameters: Parameters,
    pub commit_id: Uuid,
}

#[derive(Debug, Clone, Serialize)]
pub struct Checked {
    pub target: Target,
    pub check_id: Uuid,
    pub based_on_version: i32,
    pub checked_scan: u64,
    pub check_epoch: u64,
    pub expires_in_ms: u64,
    pub parameters: Parameters,
    pub commit_block: Option<&'static str>,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Commit,
    Start,
    Stop,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Queued,
    Sent,
    Accepted,
    Running,
    Completed,
    ProtectionStopped,
    OperatorStopped,
    Cancelled,
    Rejected,
    Unknown,
    StopConfirmed,
    StopUnconfirmed,
}

#[derive(Debug, Clone, Serialize)]
pub struct Receipt {
    pub target: Target,
    pub operation_id: Uuid,
    pub kind: Kind,
    pub status: Status,
    pub origin: String,
    pub owner: Option<String>,
    pub parameter_version: Option<i32>,
    pub stop_sequence: Option<i32>,
    pub parameters: Option<Parameters>,
    pub issued_scan: Option<u64>,
    pub observed_scan: Option<u64>,
    pub plc_readback: Option<PlcReadback>,
    pub detail: String,
}

#[derive(Debug, Serialize)]
pub struct FieldView {
    id: String,
    label: String,
    unit: String,
    counts_per_unit: u32,
    min_encoded: i32,
    max_encoded: i32,
}

impl From<&OperationField> for FieldView {
    fn from(field: &OperationField) -> Self {
        Self {
            id: field.id.clone(),
            label: field.label.clone(),
            unit: field.unit.clone(),
            counts_per_unit: field.counts_per_unit,
            min_encoded: field.min_encoded,
            max_encoded: field.max_encoded,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PlcReadback {
    accepted_version: i32,
    encoded: BTreeMap<String, i32>,
    run_version: i32,
    run_state: i32,
    stop_seen: i32,
    stop_feedback: bool,
}

#[derive(Debug, Clone, Serialize)]
struct Observation {
    scan: u64,
    accepted_version: i32,
    encoded: BTreeMap<String, i32>,
    commit_seen: i32,
    start_seen: i32,
    run_version: i32,
    run_state: i32,
    stop_seen: i32,
    stop_feedback: bool,
    commit_ready: bool,
    start_ready: bool,
}

struct Sample {
    at: Instant,
    eligible: bool,
    observation: Observation,
}

#[derive(Debug, Serialize)]
pub struct Controller {
    pub owner: String,
    pub origin: String,
    pub remaining_ms: u64,
}

#[derive(Debug, Serialize)]
pub struct View {
    pub api_version: u8,
    pub target: Target,
    pub label: String,
    pub members: Vec<String>,
    pub fields: Vec<FieldView>,
    pub lease_ms: u32,
    pub controller: Option<Controller>,
    pub fresh: bool,
    pub check_epoch: u64,
    plc: Option<Observation>,
    pub accepted: Option<Accepted>,
    pub armed: bool,
    pub commit_block: Option<&'static str>,
    pub start_block: Option<&'static str>,
    pub stop_required: bool,
    pub pending_stop: Option<Uuid>,
    pub recent: Vec<Receipt>,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum Reply {
    View(View),
    Checked(Checked),
    Receipt(Receipt),
}

pub struct Operations {
    pub target: Target,
    definition: OperationDefinition,
    pub(crate) plc: plc::BoundPlc,
    fresh_for: Duration,
    state: Mutex<State>,
}

struct Lease {
    token: Uuid,
    owner: String,
    origin: String,
    expires: Instant,
}

#[derive(Debug, PartialEq, Eq)]
enum Intent {
    Commit { lease: Uuid, check: Uuid },
    Start { lease: Uuid, version: i32 },
    Stop,
}

struct Recorded {
    intent: Intent,
    receipt: Receipt,
}

struct Pending {
    id: Uuid,
    deadline: Instant,
    epoch: u64,
}

struct CheckRecord {
    check: Checked,
    expires: Instant,
}

#[derive(Default)]
struct State {
    lease: Option<Lease>,
    used_leases: HashSet<Uuid>,
    checks: HashMap<Uuid, CheckRecord>,
    sample: Option<Sample>,
    closed: bool,
    accepted: Option<Accepted>,
    armed: bool,
    stop_required: bool,
    epoch: u64,
    issued_version: i32,
    issued_stop: i32,
    ordinary: Option<Pending>,
    stopping: Option<Pending>,
    receipts: HashMap<Uuid, Recorded>,
    order: VecDeque<Uuid>,
    stops: VecDeque<Uuid>,
    ordinary_count: usize,
}

impl Operations {
    pub fn status(&self) -> View {
        let mut state = self.state.lock();
        let now = Instant::now();
        self.advance(&mut state, now);
        self.view(&state, now)
    }

    pub fn receipt(&self, id: &str) -> Result<Receipt, Error> {
        let mut state = self.state.lock();
        let now = Instant::now();
        self.advance(&mut state, now);
        Uuid::parse_str(id)
            .ok()
            .and_then(|id| state.receipts.get(&id))
            .map(|r| r.receipt.clone())
            .ok_or(Error {
                status: 404,
                code: "receipt_unavailable",
                message: "Receipt is unavailable in this runtime instance.".into(),
            })
    }

    pub fn request(&self, req: Request, origin: &str) -> Result<Reply, Error> {
        if req.target != self.target {
            return Err(Error::conflict(
                "target_changed",
                "Refresh the project, runtime instance and rules version.",
            ));
        }
        let origin: String = origin
            .chars()
            .filter(|c| !c.is_control())
            .take(64)
            .collect();
        let mut state = self.state.lock();
        let now = Instant::now();
        self.advance(&mut state, now);

        match req.command {
            Action::Acquire { lease, owner } => {
                if let Some(current) = &state.lease {
                    if current.token == lease && current.owner == owner {
                        return Ok(Reply::View(self.view(&state, now)));
                    }
                    return Err(Error::conflict(
                        "controller_busy",
                        format!("Control belongs to {}.", current.owner),
                    ));
                }
                self.grant(&mut state, lease, owner, origin, now)?;
            }
            Action::Renew { lease } => {
                self.require_lease(&state, lease)?;
                if let Some(current) = state.lease.as_mut() {
                    current.expires = now + self.lease_time();
                }
            }
            Action::Transfer {
                lease,
                next_lease,
                owner,
            } => {
                self.require_lease(&state, lease)?;
                if state.ordinary.is_some() || state.stop_required {
                    return Err(Error::conflict(
                        "operation_pending",
                        "Wait for the operation or Stop receipt before transferring control.",
                    ));
                }
                self.grant(&mut state, next_lease, owner, origin, now)?;
                state.invalidate();
            }
            Action::Release { lease } => {
                self.require_lease(&state, lease)?;
                self.end_control(&mut state, now, "Control released.");
            }
            Action::Check { lease, values } => {
                self.require_lease(&state, lease)?;
                let parameters = encode(&self.definition, values)?;
                let sample = state.sample.as_ref().ok_or_else(|| {
                    Error::conflict("no_plc_readback", "Waiting for the first PLC scan.")
                })?;
                let check = Checked {
                    target: self.target.clone(),
                    check_id: Uuid::new_v4(),
                    based_on_version: sample.observation.accepted_version,
                    checked_scan: sample.observation.scan,
                    check_epoch: state.epoch,
                    expires_in_ms: CHECK_LIFETIME.as_millis() as u64,
                    parameters,
                    commit_block: self.block(&state, Kind::Commit, now),
                };
                if state.checks.len() >= MAX_CHECKS {
                    return Err(Error::conflict(
                        "check_limit",
                        "Too many outstanding checks. Release control or wait for them to expire.",
                    ));
                }
                state.checks.insert(
                    check.check_id,
                    CheckRecord {
                        check: check.clone(),
                        expires: now + CHECK_LIFETIME,
                    },
                );
                return Ok(Reply::Checked(check));
            }
            Action::Commit {
                lease,
                check_id,
                operation_id,
            } => {
                let intent = Intent::Commit {
                    lease,
                    check: check_id,
                };
                if let Some(old) = state.replay(operation_id, &intent)? {
                    return Ok(Reply::Receipt(old));
                }
                self.require_lease(&state, lease)?;
                self.admit(&state, Kind::Commit, now)?;
                let checked = state.checks.get(&check_id).ok_or_else(stale_check)?;
                let plc = &state
                    .sample
                    .as_ref()
                    .expect("admission requires a recent sample")
                    .observation;
                if plc.accepted_version != checked.check.based_on_version {
                    return Err(stale_check());
                }
                let version = next_sequence(
                    state
                        .issued_version
                        .max(plc.accepted_version)
                        .max(plc.commit_seen)
                        .max(plc.run_version),
                )?;
                // Keep the base-version check for dispatch. Admission is not a PLC write.
                let parameters = checked.check.parameters.clone();
                state.armed = false;
                state.issued_version = version;
                let receipt = self.begin(
                    &mut state,
                    operation_id,
                    intent,
                    origin,
                    Some((version, parameters)),
                    now,
                );
                return Ok(Reply::Receipt(receipt));
            }
            Action::Start {
                lease,
                accepted_version,
                operation_id,
            } => {
                let intent = Intent::Start {
                    lease,
                    version: accepted_version,
                };
                if let Some(old) = state.replay(operation_id, &intent)? {
                    return Ok(Reply::Receipt(old));
                }
                self.require_lease(&state, lease)?;
                self.admit(&state, Kind::Start, now)?;
                let accepted = state
                    .accepted
                    .as_ref()
                    .filter(|p| p.version == accepted_version)
                    .ok_or_else(|| {
                        Error::conflict(
                            "version_changed",
                            "Refresh the accepted parameter version.",
                        )
                    })?;
                let parameters = accepted.parameters.clone();
                // An admitted version is single-use, even if its start times out.
                state.armed = false;
                let receipt = self.begin(
                    &mut state,
                    operation_id,
                    intent,
                    origin,
                    Some((accepted_version, parameters)),
                    now,
                );
                return Ok(Reply::Receipt(receipt));
            }
            Action::Stop { operation_id } => {
                if let Some(old) = state.replay(operation_id, &Intent::Stop)? {
                    return Ok(Reply::Receipt(old));
                }
                if state.stopping.is_some() {
                    return Err(Error::conflict(
                        "stop_pending",
                        "A Stop is already pending. Read its receipt from status.",
                    ));
                }
                let receipt = self.stop(&mut state, operation_id, origin, now, "Stop requested.");
                return Ok(Reply::Receipt(receipt));
            }
        }
        Ok(Reply::View(self.view(&state, now)))
    }

    pub(crate) fn closed(&self) {
        let mut state = self.state.lock();
        state.closed = true;
        state.lease = None;
        state.invalidate();
        if let Some(id) = state.ordinary.take().map(|p| p.id) {
            let status = if state.receipts[&id].receipt.status == Status::Queued {
                Status::Cancelled
            } else {
                state.stop_required = true;
                Status::Unknown
            };
            state.update(id, status, "The scan loop ended.", None);
        }
        if let Some(id) = state.stopping.take().map(|p| p.id) {
            state.update(
                id,
                Status::StopUnconfirmed,
                "The scan loop ended before Stop was verified.",
                None,
            );
        }
    }

    pub(crate) fn paused(&self) {
        let mut state = self.state.lock();
        self.advance(&mut state, Instant::now());
        if let Some(sample) = &mut state.sample {
            sample.eligible = false;
        }
    }

    fn lease_time(&self) -> Duration {
        Duration::from_millis(self.definition.lease_ms.into())
    }

    fn ack_time(&self) -> Duration {
        Duration::from_millis(self.definition.ack_ms.into())
    }

    fn grant(
        &self,
        state: &mut State,
        token: Uuid,
        owner: String,
        origin: String,
        now: Instant,
    ) -> Result<(), Error> {
        if state.closed {
            return Err(Error::conflict(
                "runtime_stopped",
                "The scan loop has ended.",
            ));
        }
        if token.is_nil()
            || owner.trim().is_empty()
            || owner.len() > 96
            || owner.chars().any(char::is_control)
        {
            return Err(Error::invalid(
                "Provide a fresh lease UUID and a controller label of up to 96 bytes.",
            ));
        }
        if state.used_leases.len() >= MAX_LEASES {
            return Err(Error::conflict(
                "lease_limit",
                "This runtime instance has reached its control session limit.",
            ));
        }
        if !state.used_leases.insert(token) {
            return Err(Error::conflict(
                "lease_reused",
                "Use a new lease UUID to request control.",
            ));
        }
        state.lease = Some(Lease {
            token,
            owner,
            origin,
            expires: now + self.lease_time(),
        });
        Ok(())
    }

    fn require_lease(&self, state: &State, token: Uuid) -> Result<(), Error> {
        if state
            .lease
            .as_ref()
            .is_some_and(|lease| lease.token == token)
        {
            Ok(())
        } else {
            Err(Error::conflict(
                "lease_required",
                "The control session is missing, expired or transferred.",
            ))
        }
    }

    fn view(&self, state: &State, now: Instant) -> View {
        View {
            api_version: API_VERSION,
            target: self.target.clone(),
            label: self.definition.label.clone(),
            members: self.definition.members.clone(),
            fields: self.definition.fields.iter().map(FieldView::from).collect(),
            lease_ms: self.definition.lease_ms,
            controller: state.lease.as_ref().map(|l| Controller {
                owner: l.owner.clone(),
                origin: l.origin.clone(),
                remaining_ms: l.expires.saturating_duration_since(now).as_millis() as u64,
            }),
            fresh: self.fresh(state, now),
            check_epoch: state.epoch,
            plc: state.sample.as_ref().map(|s| s.observation.clone()),
            accepted: state.accepted.clone(),
            armed: state.armed,
            commit_block: self.block(state, Kind::Commit, now),
            start_block: self.block(state, Kind::Start, now),
            stop_required: state.stop_required,
            pending_stop: state.stopping.as_ref().map(|p| p.id),
            recent: state
                .order
                .iter()
                .rev()
                .take(12)
                .map(|id| state.receipts[id].receipt.clone())
                .collect(),
        }
    }

    fn fresh(&self, state: &State, now: Instant) -> bool {
        !state.closed
            && state
                .sample
                .as_ref()
                .is_some_and(|s| now.duration_since(s.at) <= self.fresh_for && s.eligible)
    }

    fn block(&self, state: &State, kind: Kind, now: Instant) -> Option<&'static str> {
        if state.closed {
            return Some("Scan loop has stopped.");
        }
        if state.stop_required {
            return Some("Stop requires confirmation.");
        }
        if state.ordinary.is_some() {
            return Some("An operation is in progress.");
        }
        if !self.fresh(state, now) {
            return Some("PLC scan or input feedback is unavailable, inhibited or stale.");
        }
        let plc = &state.sample.as_ref()?.observation;
        match kind {
            Kind::Commit if !plc.commit_ready => Some("PLC interlock blocks parameter submission."),
            Kind::Start if !state.armed => Some("Submit and verify a new parameter version."),
            Kind::Start if !plc.start_ready => Some("PLC interlock blocks Start."),
            _ => None,
        }
    }

    fn admit(&self, state: &State, kind: Kind, now: Instant) -> Result<(), Error> {
        if let Some(reason) = self.block(state, kind, now) {
            return Err(Error::conflict("operation_blocked", reason));
        }
        if state.ordinary_count >= MAX_ORDINARY_RECEIPTS {
            return Err(Error::conflict(
                "receipt_limit",
                "This runtime instance has reached its Commit and Start receipt limit.",
            ));
        }
        Ok(())
    }

    fn begin(
        &self,
        state: &mut State,
        id: Uuid,
        intent: Intent,
        origin: String,
        plan: Option<(i32, Parameters)>,
        now: Instant,
    ) -> Receipt {
        let kind = match intent {
            Intent::Commit { .. } => Kind::Commit,
            Intent::Start { .. } => Kind::Start,
            Intent::Stop => Kind::Stop,
        };
        let (parameter_version, parameters) = plan.map_or((None, None), |(version, values)| {
            (Some(version), Some(values))
        });
        let receipt = Receipt {
            target: self.target.clone(),
            operation_id: id,
            kind,
            status: Status::Queued,
            origin,
            owner: state.lease.as_ref().map(|l| l.owner.clone()),
            parameter_version,
            stop_sequence: None,
            parameters,
            issued_scan: None,
            observed_scan: None,
            plc_readback: None,
            detail: "Waiting for a PLC scan.".into(),
        };
        state.receipts.insert(
            id,
            Recorded {
                intent,
                receipt: receipt.clone(),
            },
        );
        state.order.push_back(id);
        let pending = Pending {
            id,
            deadline: now + self.ack_time(),
            epoch: state.epoch,
        };
        if kind == Kind::Stop {
            state.stopping = Some(pending);
            state.stops.push_back(id);
            if state.stops.len() > MAX_STOP_RECEIPTS {
                let old = state
                    .stops
                    .pop_front()
                    .expect("stop history has an oldest item");
                state.receipts.remove(&old);
                state.order.retain(|id| *id != old);
            }
        } else {
            state.ordinary_count += 1;
            state.ordinary = Some(pending);
        }
        receipt
    }

    fn stop(
        &self,
        state: &mut State,
        id: Uuid,
        origin: String,
        now: Instant,
        why: &str,
    ) -> Receipt {
        state.invalidate();
        state.stop_required = true;
        if let Some(p) = &state.ordinary {
            let id = p.id;
            if state.receipts[&id].receipt.status == Status::Queued {
                state.ordinary = None;
                state.update(
                    id,
                    Status::Cancelled,
                    "Stop cancelled this request before dispatch.",
                    None,
                );
            }
        }
        self.begin(state, id, Intent::Stop, origin, None, now);
        if state.closed {
            state.stopping = None;
            state.update(
                id,
                Status::StopUnconfirmed,
                "The scan loop has stopped.",
                None,
            );
        } else {
            state.update(id, Status::Queued, why, None);
        }
        state.receipts[&id].receipt.clone()
    }

    fn end_control(&self, state: &mut State, now: Instant, reason: &str) {
        state.lease = None;
        let requires_stop = state.armed
            || state
                .ordinary
                .as_ref()
                .is_some_and(|p| state.receipts[&p.id].receipt.status != Status::Queued);
        state.invalidate();
        if requires_stop && !state.stop_required {
            self.stop(state, Uuid::new_v4(), "runtime".into(), now, reason);
        } else if let Some(pending) = &state.ordinary {
            let id = pending.id;
            if state.receipts[&id].receipt.status == Status::Queued {
                state.ordinary = None;
                state.update(id, Status::Cancelled, reason, None);
            }
        }
    }

    fn advance(&self, state: &mut State, now: Instant) {
        if state.lease.as_ref().is_some_and(|l| l.expires <= now) {
            self.end_control(state, now, "Control session expired.");
        }
        state.checks.retain(|_, check| check.expires > now);
        if let Some(p) = &state.stopping {
            if p.deadline <= now {
                let id = p.id;
                state.stopping = None;
                state.update(
                    id,
                    Status::StopUnconfirmed,
                    "Stop timed out without a matching PLC sequence and qualified stop feedback.",
                    None,
                );
            }
        }
        if let Some(p) = &state.ordinary {
            if p.deadline <= now {
                let id = p.id;
                state.ordinary = None;
                if state.receipts[&id].receipt.status == Status::Queued {
                    state.update(
                        id,
                        Status::Cancelled,
                        "Dispatch timed out before any PLC request was issued.",
                        None,
                    );
                } else {
                    self.unknown(state, id, now, "Timed out without a matching PLC result.");
                }
            }
        }
    }

    fn unknown(&self, state: &mut State, id: Uuid, now: Instant, why: &str) {
        state.ordinary = None;
        state.invalidate();
        state.update(id, Status::Unknown, why, None);
        if !state.stop_required {
            self.stop(state, Uuid::new_v4(), "runtime".into(), now, why);
        }
    }
}

impl State {
    fn replay(&self, id: Uuid, intent: &Intent) -> Result<Option<Receipt>, Error> {
        if id.is_nil() {
            return Err(Error::invalid("Provide a non-nil operation UUID."));
        }
        match self.receipts.get(&id) {
            Some(entry) if entry.intent == *intent => Ok(Some(entry.receipt.clone())),
            Some(_) => Err(Error::conflict(
                "operation_id_conflict",
                "This operation ID belongs to another request.",
            )),
            None => Ok(None),
        }
    }

    fn invalidate(&mut self) {
        self.epoch += 1;
        self.checks.clear();
        self.armed = false;
    }

    fn update(&mut self, id: Uuid, status: Status, detail: &str, plc: Option<&Observation>) {
        let receipt = &mut self
            .receipts
            .get_mut(&id)
            .expect("pending receipt is recorded")
            .receipt;
        receipt.status = status;
        receipt.detail = detail.into();
        if let Some(plc) = plc {
            receipt.observed_scan = Some(plc.scan);
            receipt.plc_readback = Some(PlcReadback {
                accepted_version: plc.accepted_version,
                encoded: plc.encoded.clone(),
                run_version: plc.run_version,
                run_state: plc.run_state,
                stop_seen: plc.stop_seen,
                stop_feedback: plc.stop_feedback,
            });
        }
    }
}

fn next_sequence(previous: i32) -> Result<i32, Error> {
    previous.max(0).checked_add(1).ok_or_else(|| {
        Error::conflict("sequence_exhausted", "The PLC sequence space is exhausted.")
    })
}

fn stale_check() -> Error {
    Error::conflict("stale_check", "The check expired, was invalidated, or the PLC accepted version changed. Check the draft again.")
}

fn encode(
    definition: &OperationDefinition,
    values: BTreeMap<String, String>,
) -> Result<Parameters, Error> {
    if values.len() != definition.fields.len() {
        return Err(Error::invalid(
            "Supply every parameter in the group exactly once.",
        ));
    }
    let mut encoded = BTreeMap::new();
    for f in &definition.fields {
        let counts = values
            .get(&f.id)
            .and_then(|text| decimal_counts(text, f.counts_per_unit))
            .ok_or_else(|| {
                Error::invalid(format!(
                    "{} requires an exact decimal in {} at a resolution of 1/{}.",
                    f.label, f.unit, f.counts_per_unit
                ))
            })?;
        if !(f.min_encoded..=f.max_encoded).contains(&counts) {
            return Err(Error::invalid(format!(
                "{} is outside its allowed range.",
                f.label
            )));
        }
        encoded.insert(f.id.clone(), counts);
    }
    for limit in &definition.limits {
        let sum: i128 = limit
            .terms
            .iter()
            .map(|(id, factor)| i128::from(encoded[id]) * i128::from(*factor))
            .sum();
        if limit.min.is_some_and(|min| sum < i128::from(min))
            || limit.max.is_some_and(|max| sum > i128::from(max))
        {
            return Err(Error::invalid(limit.message.clone()));
        }
    }
    Ok(Parameters { values, encoded })
}

/// Decimal strings preserve exactly what the operator saw; no binary-float
/// rounding, clamp or implicit digit truncation crosses the PLC boundary.
fn decimal_counts(text: &str, scale: u32) -> Option<i32> {
    let (negative, digits) = text
        .strip_prefix('-')
        .map_or((false, text), |rest| (true, rest));
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    if whole.is_empty()
        || whole.len() > 11
        || fraction.len() > 12
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|c| c.is_ascii_digit())
        || digits.ends_with('.')
    {
        return None;
    }
    let divisor = 10_i128.pow(fraction.len() as u32);
    let whole = whole.parse::<i128>().ok()?;
    let fraction = if fraction.is_empty() {
        0
    } else {
        fraction.parse::<i128>().ok()?
    };
    let numerator = (whole * divisor + fraction) * i128::from(scale);
    if numerator % divisor != 0 {
        return None;
    }
    let counts = numerator / divisor;
    (if negative { -counts } else { counts }).try_into().ok()
}
