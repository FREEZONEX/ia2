use ia2_engine::VarSnapshot;
use serde::Serialize;
use ts_rs::TS;

/// Server-pushed event delivered over SSE (`GET /api/events`).
///
/// Wire form is adjacently tagged JSON, e.g.
/// `{"project":"demo","type":"snapshot","data":{...VarSnapshot...}}`
/// or `{"type":"started"}`. The IDE adds the project in the frame envelope.
///
/// Two roles share this stream:
///   1. Runtime telemetry: `Snapshot` / `Started` / `Stopped` / `Error`.
///      High-frequency, ephemeral, drives the Monitor pane.
///   2. Structural mutations: `Mutation` carries `{topic, detail}` and
///      drives cache invalidation + the toast surface in the IDE.
///
/// One SSE connection multiplexes two independent queues. Snapshots are
/// replaceable, so slow readers skip to the latest one without evicting
/// mutations or lifecycle events.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum AppEvent {
    #[expect(
        dead_code,
        reason = "Exported to TypeScript. Frame encodes this variant once for all readers."
    )]
    Snapshot(std::sync::Arc<VarSnapshot>),
    #[expect(
        dead_code,
        reason = "Exported to TypeScript. Encoded by the shared SSE transport."
    )]
    SnapshotDelta(ia2_http::telemetry::SnapshotDelta),
    Started,
    Stopped,
    Error(String),
    /// Something on disk or in AppState changed. Frontend reads
    /// `topic` to bust any matching cache key, and `detail` to drive
    /// toasts / focus heuristics ("Agent just created motor.st →
    /// auto-jump if editor is in an empty state").
    Mutation(MutationEvent),
    /// An external client (typically the `cs` CLI driven by an agent)
    /// is actively driving the server. Used by the IDE to render a
    /// "takeover" overlay so the human user knows the agent is in
    /// control and doesn't fight it for state. Goes back to `active
    /// = false` after a few seconds of no heartbeat.
    AgentActivity(AgentActivity),
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct AgentActivity {
    /// `true` while a takeover session is open OR a transient
    /// heartbeat is still within its TTL window. Drops to `false`
    /// when the session is ended (explicit `cs agent leave` / IDE
    /// kick / watchdog) AND the last transient heartbeat ages out.
    pub active: bool,
    /// Most recent command label from a heartbeat (e.g. `"pou
    /// create"`). Used in the banner ONLY when no session label is
    /// set — when a session is open, the session's label wins.
    pub command: Option<String>,
    /// Stable per-CLI-run identifier — the value the agent set via
    /// `/api/agent/session/start` (or guessed via heartbeat).
    /// Lets the frontend tell apart "one agent doing many commands"
    /// from "two agents stepping on each other".
    pub session: Option<String>,
    /// Session label — what `cs agent run --label TEXT` was given.
    /// Surfaced in the banner ("AGENT IN CONTROL · rebuilding tank
    /// controller"). `None` when there's no session, only transient
    /// heartbeats (then `command` is what the banner shows).
    pub session_label: Option<String>,
    /// Milliseconds since the last heartbeat at the time this event
    /// fired. Lets the frontend show "agent active 0.3 s ago" instead
    /// of just a binary indicator.
    pub since_ms: u64,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct MutationEvent {
    /// Which project this mutation belongs to. Server broadcasts on a
    /// single SSE channel; each frontend window filters to events
    /// matching its currently-displayed project so window A doesn't
    /// auto-jump on window B's POU save. CLI agents that run without
    /// `--project` set this to whatever the server's active project
    /// was at the time of the mutation.
    pub project: String,
    /// Cache-bust key. Stable, lowercase, optionally namespaced with
    /// `:` for per-resource granularity (e.g. `pou:main`). The
    /// frontend's `invalidationBus` matches subscribers on this
    /// string verbatim.
    pub topic: String,
    /// Type-tagged details about WHAT changed. Frontend reads this to
    /// surface user-facing notifications and to decide whether to
    /// reposition the editor.
    pub detail: MutationDetail,
}

/// Type-tagged mutation summary. We pair this with `topic` rather
/// than emit a separate enum-per-resource because the frontend has
/// exactly one bus that fans out on topic; the detail is only read
/// when the toast / focus layer wants context.
///
/// Discriminator is `kind`, e.g. `{"kind":"pou_created","path":"foo"}`.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MutationDetail {
    PouCreated {
        path: String,
    },
    PouUpdated {
        path: String,
    },
    PouDeleted {
        path: String,
    },
    LibraryImported {
        name: String,
    },
    LibraryRemoved {
        name: String,
    },
    PouFolderCreated {
        path: String,
    },
    PouFolderDeleted {
        path: String,
    },
    DeviceUpserted {
        name: String,
    },
    DeviceDeleted {
        name: String,
    },
    DeviceFolderCreated {
        path: String,
    },
    DeviceFolderDeleted {
        path: String,
    },
    EdgeUpserted {
        name: String,
    },
    EdgeDeleted {
        name: String,
    },
    EdgeFolderCreated {
        path: String,
    },
    EdgeFolderDeleted {
        path: String,
    },
    /// An HMI screen was created, saved, or edited via ops. `touched`
    /// carries the node ids the mutation created/modified (empty for
    /// whole-document saves) — the canvas uses it to spawn-animate
    /// exactly the elements an agent just placed.
    HmiUpserted {
        path: String,
        touched: Vec<String>,
    },
    HmiDeleted {
        path: String,
    },
    EdgeAttached {
        name: String,
        local_port: u16,
    },
    EdgeDetached {
        name: String,
    },
    IoMapChanged,
    TasksChanged,
    TasksMigrated,
    ProjectOpened {
        name: String,
        path: String,
    },
    ProjectClosed,
    ProjectCreated {
        name: String,
        path: String,
    },
}

/// Canonical topic strings. Centralised so the route handlers and
/// the frontend subscribers can't drift on spelling.
pub mod topic {
    /// Anything that affects the project tree's overall shape (POUs
    /// added/removed, folders, project open/close). Subscribers:
    /// the left-rail ProjectTree.
    pub const PROJECT: &str = "project";
    /// Per-POU content change. Use `format!("pou:{path}")`. Subscribers:
    /// the editor for that specific file.
    pub const PROJECT_META: &str = "project_meta";
    pub const DEVICES: &str = "devices";
    pub const EDGES: &str = "edges";
    pub const IOMAP: &str = "iomap";
    pub const TASKS: &str = "tasks";

    /// Build a per-POU topic key (e.g. `pou:main`).
    pub fn pou(path: &str) -> String {
        format!("pou:{path}")
    }
    /// Build a per-device topic key.
    pub fn device(name: &str) -> String {
        format!("device:{name}")
    }
    /// Build a per-edge topic key.
    pub fn edge(name: &str) -> String {
        format!("edge:{name}")
    }
}
