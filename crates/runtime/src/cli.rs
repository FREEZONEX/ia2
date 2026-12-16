//! Edge launch options and the version-pinned operator panel directory.
use anyhow::{anyhow, Context, Result};
use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
};

const DEFAULT_BIND: &str = "127.0.0.1:13001";

pub(super) struct Args {
    pub(super) project_dir: PathBuf,
    pub(super) bind: SocketAddr,
    /// Where to load/save RETAIN variable values. Defaults to
    /// `<project_dir>/../state/retain.json`, matching how
    /// `infra/install.sh` lays out a typical edge deployment
    /// (`/opt/ia2/state/retain.json` alongside `/opt/ia2/current/`).
    pub(super) state_dir: PathBuf,
    pub(super) retain_resolve: Option<PathBuf>,
    /// Built web assets (the IDE's `dist/`). When set, the runtime
    /// serves the standalone HMI panel at `/hmi/{screen}` so operator
    /// clients on the plant network can open screens straight off the
    /// edge box — no IDE in the loop. When absent, the project's
    /// sibling `web/` is auto-served if it holds the built panel — see
    /// `sibling_web_dir`.
    pub(super) static_dir: Option<PathBuf>,
    /// Extra origins (`http://host[:port]`) whose pages may call the API, for a
    /// panel reached through a reverse proxy whose public name differs from the
    /// `Host` it forwards. Same-origin pages need nothing; see `panic_guard.rs`.
    pub(super) allow_origins: Vec<String>,
}

pub(super) fn parse_args() -> Result<Args> {
    let mut project_dir: Option<PathBuf> = None;
    let mut bind = DEFAULT_BIND.to_string();
    let mut state_dir: Option<PathBuf> = None;
    let mut retain_resolve = None;
    let mut static_dir: Option<PathBuf> = None;
    let mut allow_origins: Vec<String> = Vec::new();

    let mut iter = std::env::args().skip(1);
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--project-dir" => {
                project_dir = Some(PathBuf::from(
                    iter.next().context("--project-dir requires a value")?,
                ));
            }
            "--bind" => {
                bind = iter.next().context("--bind requires a value")?;
            }
            "--state-dir" => {
                state_dir = Some(PathBuf::from(
                    iter.next().context("--state-dir requires a value")?,
                ));
            }
            "--retain-resolve" => {
                retain_resolve = Some(PathBuf::from(
                    iter.next()
                        .context("--retain-resolve requires a JSON request file")?,
                ));
            }
            "--static-dir" => {
                static_dir = Some(PathBuf::from(
                    iter.next().context("--static-dir requires a value")?,
                ));
            }
            "--allow-origin" => {
                allow_origins.push(iter.next().context("--allow-origin requires a value")?);
            }
            // Legacy flag from the pre-tasks-refactor builds. Accept but
            // ignore so existing systemd unit files keep launching.
            "--app" => {
                let _ = iter.next();
                tracing::warn!(
                    "--app is deprecated; the runtime now compiles the whole project. \
                     Update your systemd unit to drop this flag."
                );
            }
            "--version" | "-V" => {
                println!(
                    "ia2-runtime {} ({})",
                    env!("CARGO_PKG_VERSION"),
                    env!("IA2_BUILD_COMMIT")
                );
                std::process::exit(0);
            }
            "--help" | "-h" => {
                print_help();
                std::process::exit(0);
            }
            other => return Err(anyhow!("unknown argument: {other}")),
        }
    }

    let project_dir = project_dir.context("--project-dir is required")?;
    let bind: SocketAddr = bind
        .parse()
        .with_context(|| format!("--bind '{bind}' is not a valid socket address"))?;
    // Default: the sibling `state/` directory of the project, so a
    // project at `/opt/ia2/current/project` gets state at
    // `/opt/ia2/state/`. Survives `current` symlink rotations on
    // redeploy because the path is anchored to the install root, not
    // the version dir.
    let state_dir = state_dir.unwrap_or_else(|| {
        project_dir
            .parent()
            .and_then(|p| p.parent())
            .map(|root| root.join("state"))
            .unwrap_or_else(|| project_dir.join("state"))
    });

    Ok(Args {
        project_dir,
        bind,
        state_dir,
        retain_resolve,
        static_dir,
        allow_origins,
    })
}

fn print_help() {
    eprintln!(
        "ia2-runtime — headless edge runtime\n\n\
         USAGE:\n  \
         ia2-runtime --project-dir <path> [--bind <addr>] [--state-dir <path>] [--static-dir <path>]\n  \
         [--allow-origin <origin>]...\n\n\
         FLAGS:\n  \
         --version, -V          Show the version and source commit, then exit.\n  \
         --project-dir <path>   Path to the project directory (containing project.toml).\n  \
         --bind <addr>          Local socket for the monitor server (default {DEFAULT_BIND}).\n  \
         --state-dir <path>     Where to persist RETAIN variables (default: sibling 'state/' of\n                         \
         the install root). Survives version swaps; safe to back up.\n  \
         --retain-resolve <json> Resolve stopped RETAIN state without connecting devices.\n  \
         --static-dir <path>    Built web assets. When set, operator clients can open the\n                         \
         project's HMI screens at http://<edge>:<port>/hmi/<screen>.\n                         \
         Default: web/ next to the project dir, when it holds the\n                         \
         built panel (the deploy layout).\n  \
         --allow-origin <o>     Also let pages served from this origin (http://host[:port]) call\n                         \
         the API; repeatable, or comma-separated in IA2_ALLOWED_ORIGINS. Only\n                         \
         for a panel behind a reverse proxy; same-origin pages need nothing.\n\n\
         The runtime exposes:\n  \
         GET  /health           Liveness check.\n  \
         GET  /status           Project + runtime metadata + last-known scan count.\n  \
         GET  /timing           Per-instance scan duration, start delay and deadline misses.\n  \
         GET  /events           Server-Sent Events stream of VarSnapshot updates.\n  \
         GET  /api/hmi          HMI screens deployed with the project (read-only).\n  \
         POST /stop             Request graceful shutdown.\n\n\
         What runs is determined by the project's tasks.toml — every PROGRAM\n\
         instance declared there is bound to its task and scheduled.\n"
    );
}

/// Deploy lays an edge box out as `current/project` + `current/web`
/// (see `docs/edge-deploy.md`), but systemd units installed before
/// `--static-dir` existed launch without the flag — so when it is
/// absent, the panel falls back to the project's sibling `web/`. Gated
/// on `hmi.html` — the vite panel entry every deployed bundle contains
/// — so a coincidental `web/` directory next to a dev project is never
/// exposed through ServeDir. An explicit `--static-dir` bypasses this.
fn sibling_web_dir(project_dir: &Path) -> Option<PathBuf> {
    let dir = project_dir.parent()?.join("web");
    dir.join("hmi.html")
        .symlink_metadata()
        .is_ok_and(|m| m.is_file())
        .then_some(dir)
}

/// Resolve the panel against the selected project release. During
/// handover, `current` can move while the old process is still serving.
pub(super) fn panel_directory(args: &Args, opened: &Path) -> Option<PathBuf> {
    match &args.static_dir {
        None => sibling_web_dir(opened),
        Some(explicit)
            if args
                .project_dir
                .parent()
                .is_some_and(|p| p.join("web") == *explicit) =>
        {
            Some(opened.parent()?.join("web"))
        }
        Some(explicit) => Some(explicit.canonicalize().unwrap_or_else(|_| explicit.clone())),
    }
}

#[cfg(test)]
mod tests {
    use super::sibling_web_dir;
    #[test]
    fn deploy_layout_sibling_web_is_picked_up() {
        // The exact layout remote_deploy_script creates: current/project
        // next to current/web with the built panel inside.
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        let web = root.path().join("web");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&web).unwrap();
        std::fs::write(web.join("hmi.html"), "<!doctype html>").unwrap();
        assert_eq!(sibling_web_dir(&project), Some(web));
    }

    #[test]
    fn sibling_web_without_panel_marker_is_not_served() {
        // A directory merely named `web` next to a dev project must not
        // be exposed through ServeDir.
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(root.path().join("web")).unwrap();
        assert_eq!(sibling_web_dir(&project), None);
    }

    #[test]
    fn no_sibling_web_means_no_panel() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        assert_eq!(sibling_web_dir(&project), None);
    }
}
