//! Integration tests for the shadow-git isolation engine.

use std::fs;
use std::path::Path;
use std::process::Command;

use kaal::meta::SnapshotMeta;
use kaal::shadow_git::{Repo, ShadowGit};

fn git(root: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .expect("git spawn");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn init_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-b", "main"]);
    git(root, &["config", "user.email", "t@t.dev"]);
    git(root, &["config", "user.name", "t"]);
    fs::write(root.join("a.txt"), "hello\n").unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/lib.rs"), "fn main() {}\n").unwrap();
    fs::write(root.join(".gitignore"), "ignored.log\n").unwrap();
    fs::write(root.join("ignored.log"), "noise\n").unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-m", "init"]);
    dir
}

fn shadow(root: &Path) -> ShadowGit {
    let repo = Repo::discover(root).unwrap();
    ShadowGit::open_or_init(repo).unwrap()
}

fn snap(sh: &ShadowGit, agent: &str) -> String {
    sh.snapshot(SnapshotMeta::new(agent, "watch")).unwrap()
}

#[test]
fn shadow_isolation_real_repo_untouched() {
    let tmp = init_repo();
    let root = tmp.path();

    let log_before = git(root, &["log", "--format=%H"]).lines().count();
    // Baseline status with only the test's own pending edit.
    fs::write(root.join("a.txt"), "pending\n").unwrap();
    let status_before = git(root, &["status", "--porcelain"]);
    assert_eq!(status_before, " M a.txt\n");

    let sh = shadow(root);
    for i in 0..50 {
        fs::write(root.join("a.txt"), format!("v{i}\n")).unwrap();
        snap(&sh, "claude");
    }

    // Real repo must be 100% untouched: same status (only our own edit),
    // same commit count, no trace of the shadow store.
    assert_eq!(git(root, &["status", "--porcelain"]), status_before);
    assert_eq!(git(root, &["log", "--format=%H"]).lines().count(), log_before);
    assert!(!status_before.contains("kaal-shadow"));

    // Shadow store has 50 commits on its own branch.
    let count = sh.count().unwrap();
    assert_eq!(count, 50);
}

#[test]
fn ignored_files_never_snapshotted() {
    let tmp = init_repo();
    let root = tmp.path();
    let sh = shadow(root);
    snap(&sh, "human");

    fs::write(root.join("ignored.log"), "changed\n").unwrap();
    fs::write(root.join("new.txt"), "new\n").unwrap();
    let id = snap(&sh, "human");

    let files = sh
        .list(10)
        .unwrap()
        .into_iter()
        .find(|s| s.id == id)
        .unwrap()
        .meta
        .files;
    assert!(files.contains(&"new.txt".to_string()));
    assert!(!files.iter().any(|f| f.contains("ignored.log")));
}

#[test]
fn rewind_steps_restores_file() {
    let tmp = init_repo();
    let root = tmp.path();
    let sh = shadow(root);

    let base = snap(&sh, "human"); // v0 = "hello"
    fs::write(root.join("a.txt"), "changed-by-agent\n").unwrap();
    snap(&sh, "claude");

    // Rewind to baseline: a.txt must return to "hello".
    let restored = sh.restore_to(&base).unwrap();
    assert!(restored.contains(&"a.txt".to_string()));
    assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "hello\n");
}

#[test]
fn rewind_agent_preserves_human_edits() {
    let tmp = init_repo();
    let root = tmp.path();
    let sh = shadow(root);

    snap(&sh, "human"); // baseline

    // claude edits a.txt and creates agent.txt
    fs::write(root.join("a.txt"), "claude-version\n").unwrap();
    fs::write(root.join("agent.txt"), "made by claude\n").unwrap();
    snap(&sh, "claude");

    // human edits b.txt (new file) afterwards
    fs::write(root.join("b.txt"), "human work\n").unwrap();
    snap(&sh, "human");

    let (restored, _) = sh.rewind_agent("claude").unwrap();
    assert!(restored.contains(&"a.txt".to_string()));
    assert!(restored.contains(&"agent.txt".to_string()));

    // a.txt back to baseline, agent.txt deleted, b.txt untouched.
    assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "hello\n");
    assert!(!root.join("agent.txt").exists());
    assert_eq!(fs::read_to_string(root.join("b.txt")).unwrap(), "human work\n");
}

#[test]
fn rewind_agent_skips_files_touched_by_human_after() {
    let tmp = init_repo();
    let root = tmp.path();
    let sh = shadow(root);

    snap(&sh, "human");
    fs::write(root.join("a.txt"), "claude-v1\n").unwrap();
    snap(&sh, "claude");
    // human then edits the SAME file after claude
    fs::write(root.join("a.txt"), "human-fix-on-top\n").unwrap();
    snap(&sh, "human");

    let (restored, _) = sh.rewind_agent("claude").unwrap();
    // Latest toucher of a.txt is human -> file must be left alone.
    assert!(!restored.contains(&"a.txt".to_string()));
    assert_eq!(
        fs::read_to_string(root.join("a.txt")).unwrap(),
        "human-fix-on-top\n"
    );
}

#[test]
fn diff_between_snapshots() {
    let tmp = init_repo();
    let root = tmp.path();
    let sh = shadow(root);
    let s1 = snap(&sh, "human");
    fs::write(root.join("a.txt"), "line2\n").unwrap();
    let s2 = snap(&sh, "claude");

    let d = sh.diff(Some(&s1), &s2).unwrap();
    assert!(d.contains("+line2"));
    let (a, d_) = sh.diff_stat(Some(&s1), &s2).unwrap();
    assert_eq!((a, d_), (1, 1));
}
