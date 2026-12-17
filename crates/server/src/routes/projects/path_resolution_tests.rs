use super::resolve_user_path;
use std::path::PathBuf;

fn home() -> PathBuf {
    // Match production: resolve via project::home_dir (dirs-backed),
    // not $HOME — otherwise a CI runner where the two disagree would
    // fail the assertions for the wrong reason.
    project::home_dir().expect("home dir resolvable in test env")
}

#[test]
fn absolute_path_passes_through() {
    let path = if cfg!(windows) {
        r"C:\Users\x\Documents\IA2\demo"
    } else {
        "/Users/x/Documents/IA2/demo"
    };
    assert_eq!(resolve_user_path(path), PathBuf::from(path));
}

#[test]
fn tilde_slash_expands_to_home() {
    assert_eq!(
        resolve_user_path("~/Documents/IA2/demo"),
        home().join("Documents/IA2/demo")
    );
}

#[test]
fn bare_tilde_is_home() {
    assert_eq!(resolve_user_path("~"), home().join(""));
}

#[test]
fn relative_path_anchors_to_home() {
    assert_eq!(
        resolve_user_path("Documents/IA2/demo"),
        home().join("Documents/IA2/demo")
    );
}

#[test]
fn whitespace_is_trimmed() {
    let path = if cfg!(windows) {
        r"C:\abs\path"
    } else {
        "/abs/path"
    };
    assert_eq!(
        resolve_user_path(&format!("  {path}  ")),
        PathBuf::from(path)
    );
}
