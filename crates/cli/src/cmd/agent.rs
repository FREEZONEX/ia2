//! `cs agent` — explicit takeover-session enter / leave / wrap.

use anyhow::{Context, Result};

use crate::announce::{session_id, SESSION_ENV};
use crate::http::{http_agent, Client};
use crate::AgentCmd;

pub(crate) fn cmd_agent(client: &Client, cmd: AgentCmd) -> Result<i32> {
    match cmd {
        AgentCmd::Run { label, cmd } => cmd_agent_run(client, &label, cmd),
        AgentCmd::Enter { label } => {
            let id = session_id().to_string();
            agent_session_start(client, &id, &label)?;
            // Print the id on stdout so shell scripts can capture it:
            //   SESSION=$(cs agent enter --label ...)
            //   ...
            //   cs agent leave --id "$SESSION"
            println!("{id}");
            Ok(0)
        }
        AgentCmd::Leave { id } => {
            let target = id.or_else(|| std::env::var(SESSION_ENV).ok());
            let body = match target {
                Some(id) => serde_json::json!({ "id": id }),
                None => serde_json::json!({}),
            };
            let _ = client.post("/api/agent/session/end", &body)?;
            Ok(0)
        }
    }
}

fn cmd_agent_run(client: &Client, label: &str, cmd: Vec<String>) -> Result<i32> {
    use std::process::{Command, Stdio};
    use std::sync::{Arc, Condvar, Mutex};

    if cmd.is_empty() {
        return Err(crate::http::UsageError::wrap(anyhow::anyhow!(
            "cs agent run: expected a command after `--`"
        )));
    }

    let id = session_id().to_string();
    agent_session_start(client, &id, label)?;

    // Background heartbeat keeper. Every second, refresh the session's
    // last_heartbeat so the server-side watchdog (SESSION_TTL = 30 s)
    // doesn't age us out mid-execution. A Condvar wakes the thread promptly
    // on exit instead of stalling up to 1 second in thread::sleep.
    let stop = Arc::new((Mutex::new(false), Condvar::new()));
    let stop_for_keeper = stop.clone();
    let server_owned = client.server.clone();
    let id_for_keeper = id.clone();
    let keeper = std::thread::spawn(move || {
        let (lock, cvar) = &*stop_for_keeper;
        loop {
            let stopped = *lock.lock().unwrap_or_else(|e| e.into_inner());
            if stopped {
                break;
            }
            // Best-effort — short timeout, swallow errors. A failed
            // heartbeat only matters after SESSION_TTL of failures
            // in a row.
            let _ = http_agent()
                .post(&format!("{server_owned}/api/agent/heartbeat"))
                .timeout(std::time::Duration::from_millis(500))
                .send_json(serde_json::json!({
                    "command": null,
                    "session": id_for_keeper,
                }));
            let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            if *guard {
                break;
            }
            let _ = cvar.wait_timeout(guard, std::time::Duration::from_secs(1));
        }
    });

    // Run the inner command. Expose the session id in its env so any
    // cs subcalls within `bash -c '...'` carry the same session.
    let mut child = Command::new(&cmd[0]);
    child
        .args(&cmd[1..])
        .env(SESSION_ENV, &id)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    let status = child.status();

    // Cleanup: wake and join the keeper immediately, then close the session
    // with a short timeout so an unreachable server never stalls exit.
    {
        let (lock, cvar) = &*stop;
        *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
        cvar.notify_all();
    }
    let _ = keeper.join();
    let _ = client.request(
        "POST",
        "/api/agent/session/end",
        crate::http::Body::Json(&serde_json::json!({ "id": id })),
        Some(std::time::Duration::from_secs(2)),
    );

    Ok(status
        .with_context(|| format!("spawning `{}`", cmd[0]))?
        .code()
        .unwrap_or(1))
}

/// Open a session on the server. Errors propagate so the caller can
/// decide whether to still run the wrapped command — current policy is
/// "fail fast" since the user explicitly asked for session-mode visual
/// feedback.
fn agent_session_start(client: &Client, id: &str, label: &str) -> Result<()> {
    let _ = client.post(
        "/api/agent/session/start",
        &serde_json::json!({ "id": id, "label": label }),
    )?;
    Ok(())
}
