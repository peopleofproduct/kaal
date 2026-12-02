//! End-to-end CLI tests: spawn the `kaal` binary inside a temp repo.

use std::fs;
use std::path::Path;
use std::process::Command;

fn git(root: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {:?} failed", args);
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn init_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-b", "main"]);
    git(root, &["config", "user.email", "t@t.dev"]);
    git(root, &["config", "user.name", "t"]);
    fs::write(root.join("a.txt"), "hello\n").unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-m", "init"]);
    dir
}

fn kaal(root: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_kaal"))
        .args(args)
        .current_dir(root)
        .output()
        .unwrap()
}

fn shadow_log_count(root: &Path) -> usize {
    git(root, &["--git-dir=.git/kaal-shadow", "log", "--format=%H"])
        .lines()
        .count()
}

#[test]
fn run_snapshots_and_rewind_steps() {
    let tmp = init_repo();
    let root = tmp.path();

    // Two `kaal run` invocations -> two snapshots with test badges.
    let o1 = kaal(root, &["run", "--", "sh", "-c", "echo v1 > a.txt"]);
    assert!(o1.status.success());
    let o2 = kaal(root, &["run", "--", "sh", "-c", "echo v2 > a.txt"]);
    assert!(o2.status.success());
    assert_eq!(shadow_log_count(root), 2);

    // Rewind one step -> a.txt back to v1.
    let o = kaal(root, &["rewind", "--steps", "1"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "v1\n");

    // The rewind itself is snapshotted (recovery snapshot dedupes against
    // HEAD when the tree is unchanged, so total = 2 runs + 1 rewind).
    assert!(shadow_log_count(root) >= 3);

    // Real repo history untouched: still exactly 1 commit.
    assert_eq!(git(root, &["log", "--format=%H"]).lines().count(), 1);
    // Working tree shows only the rewind's own modification vs real HEAD.
    assert_eq!(git(root, &["status", "--porcelain"]), " M a.txt\n");
}

#[test]
fn handoff_packet_contains_failed_approaches() {
    let tmp = init_repo();
    let root = tmp.path();

    kaal(root, &["run", "--", "sh", "-c", "echo attempt-one > a.txt"]);
    kaal(root, &["run", "--", "sh", "-c", "echo attempt-two > a.txt"]);
    let o = kaal(root, &["rewind", "--steps", "1"]);
    assert!(o.status.success());

    let o = kaal(root, &["handoff"]);
    assert!(o.status.success());
    let packet = String::from_utf8_lossy(&o.stdout).to_string();
    assert!(packet.contains("PREVIOUSLY_FAILED_APPROACHES"));
    assert!(packet.contains("attempt-two"));
    assert!(packet.contains("## Active diff"));
}

#[test]
fn run_propagates_exit_code_and_logs_failure() {
    let tmp = init_repo();
    let root = tmp.path();

    let o = kaal(root, &["run", "--", "sh", "-c", "echo boom >&2; exit 3"]);
    assert_eq!(o.status.code(), Some(3));

    let o = kaal(root, &["handoff"]);
    let packet = String::from_utf8_lossy(&o.stdout).to_string();
    assert!(packet.contains("PREVIOUSLY_FAILED_APPROACHES"));
    assert!(packet.contains("boom"));
}

#[test]
fn gc_runs_and_keeps_recent() {
    let tmp = init_repo();
    let root = tmp.path();

    for i in 0..3 {
        kaal(root, &["run", "--", "sh", "-c", &format!("echo v{i} > a.txt")]);
    }
    assert_eq!(shadow_log_count(root), 3);

    let o = kaal(root, &["gc", "--keep-days", "7"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(shadow_log_count(root), 3);
}
