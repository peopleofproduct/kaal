//! Audit test: prove `.git/kaal-shadow/` is a true bare repo whose worktree
//! is bound in-memory only, and that the user's real git state is bit-for-bit
//! unchanged after 10 shadow snapshots + a rewind.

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
    fs::write(root.join("b.txt"), "world\n").unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-m", "init"]);
    dir
}

fn snap(sh: &ShadowGit, agent: &str) -> String {
    sh.snapshot(SnapshotMeta::new(agent, "watch")).unwrap()
}

#[test]
fn shadow_store_is_true_bare_with_in_memory_worktree() {
    let tmp = init_repo();
    let root = tmp.path();
    let repo = Repo::discover(root).unwrap();
    let sh = ShadowGit::open_or_init(repo).unwrap();
    snap(&sh, "human");

    let cfg = fs::read_to_string(sh.dir().join("config")).unwrap();

    // Bare layout on disk: objects/, refs/, HEAD at the top level of
    // .git/kaal-shadow — no nested .git directory.
    assert!(sh.dir().join("HEAD").exists());
    assert!(sh.dir().join("objects").is_dir());
    assert!(sh.dir().join("refs").is_dir());
    assert!(!sh.dir().join(".git").exists());

    // Audit criteria: core.bare stays true, and NO core.worktree is persisted —
    // the worktree binding is supplied per-command via GIT_WORK_TREE env
    // (equivalent of `repo.set_workdir(root, false)` in libgit2 terms).
    assert!(
        cfg.lines().any(|l| l.trim() == "bare = true"),
        "shadow config must keep bare = true:\n{cfg}"
    );
    assert!(
        !cfg.lines().any(|l| l.trim_start().starts_with("worktree")),
        "shadow config must NOT persist core.worktree:\n{cfg}"
    );
}

#[test]
fn real_repo_bit_identical_after_10_snapshots_and_rewind() {
    let tmp = init_repo();
    let root = tmp.path();

    // Real-repo fingerprint BEFORE any kaal activity.
    let head_before = git(root, &["rev-parse", "HEAD"]).trim().to_string();
    let status_before = git(root, &["status", "--porcelain"]);
    let index_before = git(root, &["ls-files", "--stage"]);
    assert!(status_before.is_empty());

    let repo = Repo::discover(root).unwrap();
    let sh = ShadowGit::open_or_init(repo).unwrap();

    // Baseline snapshot captures the committed state.
    let baseline = snap(&sh, "human");
    assert_eq!(sh.count().unwrap(), 1);

    // 10 shadow snapshots, each mutating the worktree.
    for i in 0..10 {
        fs::write(root.join("a.txt"), format!("agent-edit-{i}\n")).unwrap();
        fs::write(root.join("b.txt"), format!("more-{i}\n")).unwrap();
        snap(&sh, if i % 2 == 0 { "claude" } else { "codex" });
    }
    assert_eq!(sh.count().unwrap(), 11);

    // Rewind the worktree back to the baseline snapshot.
    let restored = sh.restore_to(&baseline).unwrap();
    assert!(restored.contains(&"a.txt".to_string()));
    assert!(restored.contains(&"b.txt".to_string()));
    assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "hello\n");
    assert_eq!(fs::read_to_string(root.join("b.txt")).unwrap(), "world\n");

    // THE audit assertions: real repo state completely unchanged.
    assert_eq!(
        git(root, &["rev-parse", "HEAD"]).trim(),
        head_before,
        "real HEAD must be identical"
    );
    assert_eq!(
        git(root, &["status", "--porcelain"]),
        status_before,
        "real working-tree status must be identical"
    );
    assert_eq!(
        git(root, &["ls-files", "--stage"]),
        index_before,
        "real index entries must be identical"
    );
    assert_eq!(
        git(root, &["log", "--format=%H"]).lines().count(),
        1,
        "real history must still have exactly 1 commit"
    );
}
