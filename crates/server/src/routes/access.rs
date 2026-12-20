//! Project operations run off the async executor. The worker retains the
//! project permit after a disconnect, through disk commit and notification.
use super::{ApiError, ProjectName};
use crate::state::AppState;
use project::ProjectStore;

pub(crate) async fn edit<T: Send + 'static>(
    state: AppState,
    project: ProjectName,
    change: impl FnOnce(&AppState, &ProjectStore) -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    let session = state.projects.lock().select(project.as_deref())?;
    let permit = session.documents.write_owned().await;
    state.projects.lock().check_open(&session.store)?;
    ia2_engine::background::run(move || {
        let _permit = permit;
        change(&state, &session.store)
    })
    .await
    .map_err(ApiError::from)?
}

pub(crate) async fn inspect<T: Send + 'static>(
    state: AppState,
    project: ProjectName,
    read: impl FnOnce(&ProjectStore) -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    inspect_map(state, project, read, std::convert::identity).await
}

/// Capture one consistent input under the project's read permit. Once the
/// input is owned, parsing it can continue without holding up the next save.
pub(super) async fn inspect_map<S: 'static, T: Send + 'static>(
    state: AppState,
    project: ProjectName,
    read: impl FnOnce(&ProjectStore) -> Result<S, ApiError> + Send + 'static,
    map: impl FnOnce(S) -> T + Send + 'static,
) -> Result<T, ApiError> {
    let session = state.projects.lock().select(project.as_deref())?;
    let permit = session.documents.read_owned().await;
    state.projects.lock().check_open(&session.store)?;
    let pinned = session.store.clone();
    let result = language_job(move || {
        let input = read(&session.store)?;
        drop(permit);
        Ok(map(input))
    })
    .await
    .map_err(ApiError::from)?;
    state.projects.lock().check_open(&pinned)?;
    result
}

/// Pin the selected project before releasing the registry. The immutable
/// manifest is shared. No filesystem or language work runs under this lock.
pub(crate) fn owned_store(
    state: &AppState,
    project: &ProjectName,
) -> Result<ProjectStore, ApiError> {
    Ok(state.projects.lock().select(project.as_deref())?.store)
}

/// Resolve the target once, before handing a request to the network.
pub(crate) async fn edge(
    state: AppState,
    project: ProjectName,
    name: String,
) -> Result<project::Edge, ApiError> {
    inspect(state, project, move |store| Ok(store.read_edge(&name)?)).await
}

pub(crate) fn resolve_project_name(
    state: &AppState,
    project: &ProjectName,
) -> Result<String, ApiError> {
    let guard = state.projects.lock();
    match project.as_deref() {
        Some(name) => {
            if guard.get(name).is_some() {
                Ok(name.to_string())
            } else {
                Err(ApiError::BadRequest(format!(
                    "project '{name}' is not open on this server",
                )))
            }
        }
        None => guard
            .active_name()
            .map(str::to_string)
            .ok_or(ApiError::NoProject),
    }
}

/// Limit concurrent CPU-bound language work independently of filesystem I/O.
/// The worker owns the permit until it returns, even on client disconnect.
pub(super) async fn language_job<T: Send + 'static>(
    job: impl FnOnce() -> T + Send + 'static,
) -> Result<T, ia2_engine::background::WorkError> {
    static WORKERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
    let permit = WORKERS
        .acquire()
        .await
        .expect("static semaphore is never closed");
    ia2_engine::background::run(move || {
        let _permit = permit;
        job()
    })
    .await
}
