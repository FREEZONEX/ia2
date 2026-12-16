//! Private cold runs on the project compiler's bounded worker pool.
use super::{language_job, owned_store, ProjectName};
use crate::{error::ApiError, state::AppState};
use axum::{extract::State, Json};
use ia2_engine::{RunTarget, SimulationReport};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use tokio::sync::Semaphore;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SimulationRequest {
    program: Option<String>,
    scenario: String,
    #[serde(default)]
    watch: Vec<String>,
}

struct Cancel(Arc<AtomicBool>);

impl Drop for Cancel {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

pub async fn simulate(
    State(state): State<AppState>,
    project: ProjectName,
    Json(request): Json<SimulationRequest>,
) -> Result<Json<SimulationReport>, ApiError> {
    static SLOTS: Semaphore = Semaphore::const_new(1);
    let permit = SLOTS
        .try_acquire()
        .map_err(|_| ApiError::TooManyRequests("a virtual simulation is already running".into()))?;
    let schedules = state.schedules.clone();
    let store = owned_store(&state, &project)?;
    let stop = Arc::new(AtomicBool::new(false));
    let _cancel = Cancel(stop.clone());
    let task = language_job(move || -> Result<_, ApiError> {
        let _permit = permit;
        let scenario: project::scenario::Scenario = toml::from_str(&request.scenario)
            .map_err(|err| ApiError::BadRequest(format!("invalid scenario: {err}")))?;
        let target = RunTarget::scenario(request.program.as_deref());
        let plan = schedules.prepare_run(store, target)?;
        plan.simulate_watching(&scenario, &request.watch, &stop)
            .map(Json)
            .map_err(ApiError::BadRequest)
    });
    tokio::select! {
        result=task=>result?,
        _=state.closing.cancelled()=>Err(ApiError::Conflict("server is shutting down".into())),
    }
}
