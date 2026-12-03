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

/// Spawn `kaal watch` as a child process; returns the Child.
fn spawn_watch(root: &Path) -> std::process::Child {
    Command::new(env!("CARGO_BIN_EXE_kaal"))
        .arg("watch")
        .current_dir(root)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap()
}

fn commit_kinds(root: &Path) -> Vec<String> {
    git(root, &["--git-dir=.git/kaal-shadow", "log", "--format=%B"])
        .lines()
        .filter_map(|l| {
            let v: serde_json::Value = serde_json::from_str(l).ok()?;
            v.get("kind").and_then(|k| k.as_str()).map(|s| s.to_string())
        })
        .collect()
}

#[test]
fn rewind_does_not_trigger_duplicate_watch_snapshot() {
    let tmp = init_repo();
    let root = tmp.path();

    // Two run snapshots so there is something to rewind to.
    assert!(kaal(root, &["run", "--", "sh", "-c", "echo v1 > a.txt"]).status.success());
    assert!(kaal(root, &["run", "--", "sh", "-c", "echo v2 > a.txt"]).status.success());

    // Start the watcher, let it settle, then rewind while it runs.
    let mut watch = spawn_watch(root);
    std::thread::sleep(std::time::Duration::from_millis(800));

    let o = kaal(root, &["rewind", "--steps", "1"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));

    // Let the debounced watcher flush window pass, then stop it.
    std::thread::sleep(std::time::Duration::from_millis(1200));
    let _ = watch.kill();
    let _ = watch.wait();

    // Exactly 3 commits: run(v1), run(v2), rewind. The rewind's file writes
    // must NOT have produced an extra kind="watch" snapshot.
    let kinds = commit_kinds(root);
    assert_eq!(kinds.len(), 3, "kinds: {kinds:?}");
    assert!(kinds.contains(&"rewind".to_string()), "kinds: {kinds:?}");
    assert!(
        !kinds.contains(&"watch".to_string()),
        "rewind leaked a watch-kind snapshot: {kinds:?}"
    );
}

#[test]
fn blame_shows_per_file_agent_timeline() {
    let tmp = init_repo();
    let root = tmp.path();

    assert!(kaal(root, &["run", "--", "sh", "-c", "echo v1 > a.txt"]).status.success());
    fs::write(root.join("b.txt"), "other\n").unwrap();
    assert!(kaal(root, &["run", "--", "sh", "-c", "echo v2 > a.txt"]).status.success());

    let o = kaal(root, &["blame", "a.txt"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let out = String::from_utf8_lossy(&o.stdout).to_string();
    assert!(out.contains("blame for a.txt"), "{out}");
    assert!(out.contains("last touched by"), "{out}");
    // Two run snapshots touched a.txt; the "last touched" line must not count.
    let rows = out.lines().filter(|l| l.contains(" run ")).count();
    assert_eq!(rows, 2, "{out}");

    // A file never snapshotted reports cleanly.
    let o = kaal(root, &["blame", "nope.txt"]);
    assert!(o.status.success());
    assert!(String::from_utf8_lossy(&o.stdout).contains("no shadow history"));

    // Absolute path under the repo root resolves too.
    let abs = root.join("a.txt").to_string_lossy().to_string();
    let o = kaal(root, &["blame", &abs]);
    assert!(o.status.success());
    assert!(String::from_utf8_lossy(&o.stdout).contains("blame for a.txt"));
}

#[test]
fn handoff_packet_lists_git_stashes() {
    let tmp = init_repo();
    let root = tmp.path();

    // Create a stash entry (shared-state hazard the packet must surface).
    fs::write(root.join("a.txt"), "stashed work\n").unwrap();
    git(root, &["stash", "push", "-m", "wip: agent experiment"]);

    let o = kaal(root, &["handoff"]);
    assert!(o.status.success());
    let packet = String::from_utf8_lossy(&o.stdout).to_string();
    assert!(packet.contains("## Git stashes"), "{packet}");
    assert!(packet.contains("wip: agent experiment"), "{packet}");
    assert!(packet.contains("stash@{0}"), "{packet}");
}

#[test]
fn handoff_transcripts_flag_includes_session_digest() {
    let tmp = init_repo();
    let root = tmp.path();

    // Fake an aider session history in the repo.
    fs::write(
        root.join(".aider.chat.history.md"),
        "# aider chat\n\nuser: tried rewriting auth module\nassistant: that broke 14 tests, reverted\n",
    )
    .unwrap();

    // Without the flag: no transcript section.
    let o = kaal(root, &["handoff"]);
    assert!(o.status.success());
    assert!(!String::from_utf8_lossy(&o.stdout).contains("session transcripts"));

    // With the flag: digest is included.
    let o = kaal(root, &["handoff", "--transcripts"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let packet = String::from_utf8_lossy(&o.stdout).to_string();
    assert!(packet.contains("Recent agent session transcripts"), "{packet}");
    assert!(packet.contains("aider"), "{packet}");
    assert!(packet.contains("broke 14 tests"), "{packet}");
}

#[test]
fn watch_test_cmd_badges_failures() {
    let tmp = init_repo();
    let root = tmp.path();

    // Watcher that always fails its test command.
    let mut watch = Command::new(env!("CARGO_BIN_EXE_kaal"))
        .args(["watch", "--test-cmd", "echo broke >&2; exit 1"])
        .current_dir(root)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(800));

    fs::write(root.join("a.txt"), "agent broke this\n").unwrap();
    // debounce (250ms) + test run + snapshot — generous margin.
    std::thread::sleep(std::time::Duration::from_millis(2000));
    let _ = watch.kill();
    let _ = watch.wait();

    // Snapshot exists with a fail badge.
    let log = git(root, &["--git-dir=.git/kaal-shadow", "log", "--format=%B"]);
    assert!(log.contains("\"test_status\":\"fail\""), "log: {log}");

    // Failure was journaled -> handoff packet carries it.
    let o = kaal(root, &["handoff"]);
    assert!(o.status.success());
    let packet = String::from_utf8_lossy(&o.stdout).to_string();
    assert!(packet.contains("broke"), "{packet}");
}

#[test]
fn watch_all_worktrees_snapshots_each() {
    let tmp = init_repo();
    let root = tmp.path();

    // Add a linked worktree on its own branch.
    let wt_tmp = tempfile::tempdir().unwrap();
    let wt_root = wt_tmp.path();
    let wt_root_str = wt_root.to_str().unwrap().to_string();
    git(root, &["worktree", "add", &wt_root_str, "-b", "feat"]);
    let wt_gitdir = git(wt_root, &["rev-parse", "--absolute-git-dir"]);
    let wt_gitdir = wt_gitdir.trim();

    // Watch ALL worktrees from the main checkout.
    let mut watch = Command::new(env!("CARGO_BIN_EXE_kaal"))
        .args(["watch", "--all-worktrees"])
        .current_dir(root)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    // Two recursive watches need time to register.
    std::thread::sleep(std::time::Duration::from_millis(1500));

    // Edit in BOTH worktrees.
    fs::write(root.join("a.txt"), "main change\n").unwrap();
    fs::write(wt_root.join("a.txt"), "feat change\n").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(3500));
    let _ = watch.kill();
    let _ = watch.wait();

    // Each worktree got its own shadow snapshot in its own store.
    assert!(shadow_log_count(root) >= 1, "main worktree not snapshotted");
    let wt_count = git(
        wt_root,
        &["--git-dir", &format!("{wt_gitdir}/kaal-shadow"), "log", "--format=%H"],
    )
    .lines()
    .count();
    assert!(wt_count >= 1, "linked worktree not snapshotted");

    // The linked-worktree snapshot is tagged with its worktree name.
    let wt_log = git(
        wt_root,
        &["--git-dir", &format!("{wt_gitdir}/kaal-shadow"), "log", "--format=%B"],
    );
    assert!(wt_log.contains("worktree:"), "wt log: {wt_log}");

    // Real repo state still clean: main repo has exactly 1 commit.
    assert_eq!(git(root, &["log", "--format=%H"]).lines().count(), 1);
}

#[test]
fn daemon_lifecycle_status_and_stop() {
    let tmp = init_repo();
    let root = tmp.path();

    // Fresh repo: status reports never-run.
    let o = kaal(root, &["status"]);
    assert!(String::from_utf8_lossy(&o.stdout).contains("never run"));

    // Start daemon.
    let o = kaal(root, &["watch", "--daemon"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));

    // Poll status until heartbeat appears (daemon needs a moment to boot).
    let mut running = false;
    for _ in 0..40 {
        let o = kaal(root, &["status"]);
        if String::from_utf8_lossy(&o.stdout).contains("RUNNING") {
            running = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    assert!(running, "daemon never reported RUNNING");

    // Daemon captures a change.
    fs::write(root.join("a.txt"), "daemon saw this\n").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(2000));

    // Second watcher refused while daemon alive.
    let o = kaal(root, &["watch", "--daemon"]);
    assert!(String::from_utf8_lossy(&o.stdout).contains("already running"));

    // Stop it.
    let o = kaal(root, &["watch", "--stop"]);
    assert!(o.status.success());
    std::thread::sleep(std::time::Duration::from_millis(1500));

    let o = kaal(root, &["status"]);
    let out = String::from_utf8_lossy(&o.stdout).to_string();
    assert!(out.contains("not running"), "{out}");
    assert!(out.contains("snapshots: 1 total"), "{out}");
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
