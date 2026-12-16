use super::fresh_governance;
use project::ProjectStore;

/// `/api/run` must enforce the `[governance]` table as it is ON DISK
/// at spawn time, not the copy cached when the project was opened —
/// otherwise tightening open → allowlist between runs silently fails
/// open. This pins the helper the run handler's spawn closure uses.
#[test]
fn run_governance_is_reread_from_disk() {
    let dir = tempfile::tempdir().unwrap();
    let _ = ProjectStore::create(dir.path().join("p"), "p").unwrap();
    let root = dir.path().join("p");
    let cached = ProjectStore::open(root.clone()).unwrap();
    assert_eq!(cached.governance().write_mode, project::WriteMode::Open);

    // An agent edits project.toml between runs (the documented way
    // to declare governance — there is no API that writes it).
    std::fs::write(
        root.join("project.toml"),
        "name = \"p\"\n\n[governance]\nwrite_mode = \"allowlist\"\n",
    )
    .unwrap();

    // The registry's cached copy is stale by design…
    assert_eq!(cached.governance().write_mode, project::WriteMode::Open);
    // …and the run path must not use it.
    let fresh = fresh_governance(&cached).unwrap();
    assert_eq!(fresh.write_mode, project::WriteMode::Allowlist);
}
