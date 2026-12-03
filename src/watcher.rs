//! Filesystem watcher: debounced mutation batches -> shadow snapshots.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ignore::gitignore::{Gitignore, GitignoreBuilder};
use ignore::Match;
use notify::{Event, EventKind, RecursiveMode, Watcher as NotifyWatcher};
use serde_json::json;

use crate::attribution::detect_agent;
use crate::error::Result;
use crate::handoff;
use crate::meta::{epoch_to_iso8601, SnapshotMeta};
use crate::shadow_git::ShadowGit;

const DEBOUNCE: Duration = Duration::from_millis(250);

/// Paths we never snapshot.
fn is_shadow_path(p: &Path, shadow_dir: &Path) -> bool {
    p.starts_with(shadow_dir)
}

/// Build a gitignore matcher for the repo (root .gitignore + nested ones are
/// handled by `ignore` crate's `Walk` — here we use the root matcher plus
/// per-directory matchers via `Gitignore::matched` on each ancestor is overkill;
/// `ignore::gitignore::GitignoreBuilder` with root covers the common case and
/// `skip_entry` style filtering handles `.git` explicitly).
pub struct Watcher {
    /// Debounce state shared between notify thread and flusher thread.
    pending: Arc<Mutex<Vec<PathBuf>>>,
    last_event: Arc<Mutex<Instant>>,
    /// Optional command run before each snapshot (`watch --test-cmd`).
    test_cmd: Option<String>,
}

impl Watcher {
    pub fn new() -> Self {
        Watcher {
            pending: Arc::new(Mutex::new(Vec::new())),
            last_event: Arc::new(Mutex::new(Instant::now())),
            test_cmd: None,
        }
    }

    /// Enable `--test-cmd`: run this shell command before each snapshot and
    /// badge the snapshot pass/fail. Failures are journaled into handoff
    /// packets — this is what catches *silent* breakage while agents work.
    pub fn with_test_cmd(mut self, cmd: impl Into<String>) -> Self {
        self.test_cmd = Some(cmd.into());
        self
    }

    /// Run the watch loop. Blocks until `shutdown` is set (Ctrl+C) — on
    /// shutdown it flushes one final snapshot and returns.
    pub fn run(
        &self,
        shadow: &ShadowGit,
        shutdown: Arc<AtomicBool>,
    ) -> Result<()> {
        let root = shadow.repo_root().to_path_buf();
        let shadow_dir = shadow.dir().to_path_buf();

        // Gitignore matcher: root + all nested .gitignore files.
        let gi = std::sync::Arc::new(IgnoreMatcher::new(&root));

        let pending_for_cb = self.pending.clone();
        let last_event_for_cb = self.last_event.clone();
        let shadow_dir_for_cb = shadow_dir.clone();
        let gi_for_cb = gi.clone();

        let mut watcher = notify::recommended_watcher(
            move |res: notify::Result<Event>| {
                if std::env::var("KAAL_WATCH_DEBUG").is_ok() {
                    eprintln!("[dbg] event: {:?}", res.as_ref().map(|e| &e.kind));
                }
                if let Ok(event) = res {
                    if matches!(
                        event.kind,
                        EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
                    ) {
                        let mut paths = pending_for_cb.lock().unwrap();
                        for p in event.paths {
                            // Normalise: notify gives absolute paths already
                            // when watching an absolute root.
                            if is_shadow_path(&p, &shadow_dir_for_cb) {
                                continue;
                            }
                            if p.components().any(|c| c.as_os_str() == ".git") {
                                continue;
                            }
                            if gi_for_cb.is_ignored(&p, p.is_dir()) {
                                continue;
                            }
                            paths.push(p);
                        }
                        *last_event_for_cb.lock().unwrap() = Instant::now();
                    }
                }
            },
        )?;

        watcher.watch(&root, RecursiveMode::Recursive)?;

        eprintln!(
            "kaal watch: tracking {} (shadow store: {})",
            root.display(),
            shadow_dir.display()
        );
        eprintln!("Press Ctrl+C to stop. Snapshots land in .git/kaal-shadow.");

        // Debounce flusher: poll every 50ms; flush 250ms after last event.
        loop {
            std::thread::sleep(Duration::from_millis(50));
            let due = {
                let le = self.last_event.lock().unwrap();
                let pending_empty = self.pending.lock().unwrap().is_empty();
                !pending_empty && le.elapsed() >= DEBOUNCE
            };
            if due {
                self.flush(shadow, &root)?;
            }
            if shutdown.load(Ordering::SeqCst) {
                // Final flush so Ctrl+C never loses the last batch.
                if !self.pending.lock().unwrap().is_empty() {
                    self.flush(shadow, &root)?;
                }
                break;
            }
        }
        Ok(())
    }

    /// Take a snapshot for the pending batch.
    fn flush(&self, shadow: &ShadowGit, root: &Path) -> Result<()> {
        // Feedback-loop guard: while a rewind holds `.git/kaal-shadow/.rewinding`,
        // postpone the flush. Pending paths are kept (not cleared) so genuine
        // concurrent edits are still captured once the guard lifts — and the
        // rewind's own post-snapshot makes a follow-up flush dedup to HEAD.
        if crate::shadow_git::rewinding_active(shadow.dir()) {
            return Ok(());
        }
        let files: Vec<PathBuf> = std::mem::take(&mut *self.pending.lock().unwrap());
        if files.is_empty() {
            return Ok(());
        }
        let agent = detect_agent(root);
        let mut meta = SnapshotMeta::new(agent, "watch");
        if let Some(cmd) = &self.test_cmd {
            // Run BEFORE the snapshot so the badge lands on the commit that
            // captured this state, and any test side-effects are recorded too.
            let (code, output) = run_shell(root, cmd);
            let pass = code == 0;
            meta.test_status = Some(if pass { "pass" } else { "fail" }.into());
            record_run_result(shadow, cmd, code, &output);
            if !pass {
                eprintln!("[kaal] tests FAILED ({cmd}) — tail:");
                for line in output.lines().rev().take(8).collect::<Vec<_>>().into_iter().rev() {
                    eprintln!("       {line}");
                }
                let _ = handoff::log_event(
                    shadow,
                    "run",
                    json!({
                        "cmd": cmd,
                        "exit_code": code,
                        "output": tail_lines(&output, 120),
                        "source": "watch --test-cmd",
                    }),
                );
            } else {
                eprintln!("[kaal] tests pass ({cmd})");
            }
        } else {
            meta.test_status = read_test_status(shadow);
        }
        let id = shadow.snapshot(meta)?;
        let short = &id[..id.len().min(8)];
        eprintln!("[kaal] snapshot {short} ({files_len} paths)", files_len = files.len());
        Ok(())
    }
}

/// Run a shell command, returning (exit code, combined output). A spawn
/// failure reports -1.
fn run_shell(root: &Path, cmd: &str) -> (i32, String) {
    match Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .current_dir(root)
        .output()
    {
        Ok(out) => {
            let combined = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            (out.status.code().unwrap_or(-1), combined)
        }
        Err(e) => (-1, format!("failed to spawn: {e}")),
    }
}

/// Write `.git/kaal-shadow/last-run.json` — same shape as `kaal run` so the
/// TUI badge and handoff packet pick it up.
fn record_run_result(shadow: &ShadowGit, cmd: &str, code: i32, output: &str) {
    let last_run = json!({
        "cmd": cmd,
        "exit_code": code,
        "ts": epoch_to_iso8601(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0)
        ),
        "test_status": if code == 0 { "pass" } else { "fail" },
        "output_tail": tail_lines(output, 200),
    });
    if let Ok(s) = serde_json::to_string_pretty(&last_run) {
        let p = shadow.last_run_file();
        if let Some(par) = p.parent() {
            let _ = std::fs::create_dir_all(par);
        }
        let _ = std::fs::write(p, s);
    }
}

fn tail_lines(s: &str, max_lines: usize) -> String {
    let lines: Vec<&str> = s.lines().collect();
    if lines.len() <= max_lines {
        return s.to_string();
    }
    lines[lines.len() - max_lines..].join("\n")
}

/// Gitignore-aware path filter that respects NESTED `.gitignore` files
/// (e.g. `frontend/.gitignore`, `packages/*/.gitignore`) in addition to the
/// root one.
///
/// Git precedence, highest to lowest: deeper `.gitignore` > shallower
/// `.gitignore` > `$GIT_DIR/info/exclude` > `core.excludesFile`. A path is
/// ignored if it matches, or if any ancestor directory is ignored.
pub struct IgnoreMatcher {
    root: PathBuf,
    /// dir -> that dir's `.gitignore` matcher (None = no `.gitignore` there).
    gitignores: Mutex<HashMap<PathBuf, Option<Gitignore>>>,
    /// Memoised "is this directory ignored" answers.
    dir_cache: Mutex<HashMap<PathBuf, bool>>,
    /// Lowest-precedence matcher: info/exclude + core.excludesFile.
    exclude: Gitignore,
}

impl IgnoreMatcher {
    pub fn new(root: &Path) -> Self {
        let mut b = GitignoreBuilder::new(root);
        // $GIT_DIR/info/exclude
        if let Ok(out) = std::process::Command::new("git")
            .args(["rev-parse", "--absolute-git-dir"])
            .current_dir(root)
            .output()
        {
            if out.status.success() {
                let p = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim())
                    .join("info/exclude");
                let _ = b.add(p);
            }
        }
        // core.excludesFile (global excludes), with ~ expansion.
        if let Ok(out) = std::process::Command::new("git")
            .args(["config", "--get", "core.excludesFile"])
            .current_dir(root)
            .output()
        {
            if out.status.success() {
                let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
                let expanded = if let Some(rest) = raw.strip_prefix("~/") {
                    std::env::var("HOME").map(|h| format!("{h}/{rest}")).unwrap_or(raw)
                } else {
                    raw
                };
                let _ = b.add(expanded);
            }
        }
        IgnoreMatcher {
            root: root.to_path_buf(),
            gitignores: Mutex::new(HashMap::new()),
            dir_cache: Mutex::new(HashMap::new()),
            exclude: b.build().unwrap_or_else(|_| Gitignore::empty()),
        }
    }

    /// Whether `path` (file or dir) is ignored. `is_dir` should reflect the
    /// path itself; ancestor directories are always tested as dirs.
    pub fn is_ignored(&self, path: &Path, is_dir: bool) -> bool {
        if let Some(parent) = path.parent() {
            if parent.starts_with(&self.root) && self.dir_ignored(parent) {
                return true;
            }
        }
        self.match_path(path, is_dir)
    }

    /// Whether directory `dir` is ignored (memoised).
    fn dir_ignored(&self, dir: &Path) -> bool {
        if let Some(v) = self.dir_cache.lock().unwrap().get(dir) {
            return *v;
        }
        let v = if let Some(parent) = dir.parent() {
            parent.starts_with(&self.root) && self.dir_ignored(parent)
        } else {
            false
        } || self.match_path(dir, true);
        self.dir_cache.lock().unwrap().insert(dir.to_path_buf(), v);
        v
    }

    /// Match `path` against the .gitignore chain (deepest dir first) and then
    /// the low-precedence exclude matcher.
    fn match_path(&self, path: &Path, is_dir: bool) -> bool {
        // Ancestor dirs that can carry a .gitignore: parent(path) ..= root,
        // deepest first.
        let mut dirs = Vec::new();
        let mut d = path.parent();
        while let Some(dir) = d {
            if !dir.starts_with(&self.root) {
                break;
            }
            dirs.push(dir.to_path_buf());
            if dir == self.root {
                break;
            }
            d = dir.parent();
        }

        let mut cache = self.gitignores.lock().unwrap();
        for dir in &dirs {
            let gi = cache.entry(dir.clone()).or_insert_with(|| {
                let f = dir.join(".gitignore");
                if f.is_file() {
                    let mut b = GitignoreBuilder::new(dir);
                    b.add(f);
                    b.build().ok()
                } else {
                    None
                }
            });
            if let Some(gi) = gi.as_ref() {
                match gi.matched(path, is_dir) {
                    Match::Ignore(_) => return true,
                    Match::Whitelist(_) => return false,
                    Match::None => {}
                }
            }
        }
        drop(cache);

        self.exclude.matched(path, is_dir).is_ignore()
    }
}

/// Read `.git/kaal-shadow/last-run.json` test_status if fresh (<10 min).
fn read_test_status(shadow: &ShadowGit) -> Option<String> {
    let p = shadow.last_run_file();
    let meta = std::fs::metadata(&p).ok()?;
    let age = meta.modified().ok()?.elapsed().ok()?;
    if age > Duration::from_secs(600) {
        return None;
    }
    let raw = std::fs::read_to_string(p).ok()?;
    let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
    v.get("test_status")?.as_str().map(|s| s.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::SnapshotMeta;
    use crate::shadow_git::{Repo, RewindGuard, ShadowGit};
    use std::fs;
    use std::path::Path;
    use std::process::Command;

    fn git(root: &Path, args: &[&str]) {
        let out = Command::new("git").args(args).current_dir(root).output().unwrap();
        assert!(out.status.success(), "git {:?} failed", args);
    }

    fn fixture() -> (tempfile::TempDir, ShadowGit) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-b", "main"]);
        git(root, &["config", "user.email", "t@t"]);
        git(root, &["config", "user.name", "t"]);
        fs::write(root.join("a.txt"), "hello\n").unwrap();
        git(root, &["add", "-A"]);
        git(root, &["commit", "-m", "init"]);
        let repo = Repo::discover(root).unwrap();
        let sh = ShadowGit::open_or_init(repo).unwrap();
        sh.snapshot(SnapshotMeta::new("human", "watch")).unwrap();
        (dir, sh)
    }

    /// Prove: while `.rewinding` exists, flush produces NO snapshot and keeps
    /// pending paths; after the guard lifts, the flush snapshots normally.
    #[test]
    fn flush_suppressed_during_rewind_guard() {
        let (tmp, sh) = fixture();
        let root = tmp.path().to_path_buf();
        let w = Watcher::new();

        // Simulate pending fs events for a file the "rewind" will touch.
        w.pending.lock().unwrap().push(root.join("a.txt"));
        fs::write(root.join("a.txt"), "rewound\n").unwrap();

        let before = sh.count().unwrap();

        // Guard active -> flush must be a no-op and pending must be retained.
        let guard = RewindGuard::new(&sh).unwrap();
        w.flush(&sh, &root).unwrap();
        assert_eq!(sh.count().unwrap(), before, "guard must suppress snapshot");
        assert!(
            !w.pending.lock().unwrap().is_empty(),
            "pending paths must be retained during guard"
        );
        assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "rewound\n");

        // Guard lifted -> flush proceeds and snapshots the change.
        drop(guard);
        assert!(!crate::shadow_git::rewinding_active(sh.dir()));
        w.flush(&sh, &root).unwrap();
        assert_eq!(sh.count().unwrap(), before + 1, "post-guard flush must snapshot");
    }

    /// `watch --test-cmd`: a failing command badged "fail" on the snapshot,
    /// recorded in last-run.json, and journaled for handoff packets.
    #[test]
    fn test_cmd_badges_snapshot_and_journals_failure() {
        let (tmp, sh) = fixture();
        let root = tmp.path().to_path_buf();
        let w = Watcher::new().with_test_cmd("echo boom >&2; exit 3");

        w.pending.lock().unwrap().push(root.join("a.txt"));
        fs::write(root.join("a.txt"), "changed\n").unwrap();

        let before = sh.count().unwrap();
        w.flush(&sh, &root).unwrap();
        assert_eq!(sh.count().unwrap(), before + 1);

        // Snapshot carries the fail badge.
        let snaps = sh.list(1).unwrap();
        assert_eq!(snaps[0].meta.test_status.as_deref(), Some("fail"));

        // last-run.json mirrors `kaal run` output shape.
        let raw = fs::read_to_string(sh.last_run_file()).unwrap();
        let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(v["test_status"], "fail");
        assert_eq!(v["exit_code"], 3);
        assert!(v["output_tail"].as_str().unwrap().contains("boom"));

        // Failure journaled for handoff.
        let log = fs::read_to_string(sh.dir().join("handoff-log.jsonl")).unwrap();
        assert!(log.contains("watch --test-cmd"));
        assert!(log.contains("boom"));
    }

    /// A passing --test-cmd badges "pass" and writes no journal entry.
    #[test]
    fn test_cmd_pass_badges_snapshot() {
        let (tmp, sh) = fixture();
        let root = tmp.path().to_path_buf();
        let w = Watcher::new().with_test_cmd("true");

        w.pending.lock().unwrap().push(root.join("a.txt"));
        fs::write(root.join("a.txt"), "changed\n").unwrap();

        let before = sh.count().unwrap();
        w.flush(&sh, &root).unwrap();
        assert_eq!(sh.count().unwrap(), before + 1);
        assert_eq!(
            sh.list(1).unwrap()[0].meta.test_status.as_deref(),
            Some("pass")
        );
        assert!(!sh.dir().join("handoff-log.jsonl").exists());
    }

    /// Nested .gitignore files must be respected with git precedence:
    /// deeper files win, `!` re-includes, ancestor-dir ignores cascade.
    #[test]
    fn nested_gitignores_respected() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("frontend/dist")).unwrap();
        fs::create_dir_all(root.join("packages/api/node_modules")).unwrap();
        fs::write(root.join(".gitignore"), "*.log\nroot-only.txt\n").unwrap();
        // `dist/*` (not `dist/`) so the dir itself stays includable — matching
        // real git semantics where `!` cannot resurrect files under an
        // excluded directory.
        fs::write(root.join("frontend/.gitignore"), "dist/*\n!dist/keep.js\n").unwrap();
        fs::write(root.join("packages/api/.gitignore"), "node_modules/\n").unwrap();

        let m = IgnoreMatcher::new(root);

        // Root gitignore applies everywhere.
        assert!(m.is_ignored(&root.join("deep/nested/x.log"), false));
        assert!(m.is_ignored(&root.join("root-only.txt"), false));
        // Nested gitignore: dir pattern ignores whole subtree.
        assert!(m.is_ignored(&root.join("frontend/dist/bundle.js"), false));
        // ...but `!` re-include in the same deeper file wins.
        assert!(!m.is_ignored(&root.join("frontend/dist/keep.js"), false));
        // Sibling package gitignore does NOT leak to other dirs.
        assert!(!m.is_ignored(&root.join("frontend/node_modules/x.js"), false));
        assert!(m.is_ignored(&root.join("packages/api/node_modules/dep/index.js"), false));
        // Normal files unaffected.
        assert!(!m.is_ignored(&root.join("frontend/src/app.ts"), false));
    }

    /// Prove: guard marker is removed on Drop (panic/error path safety is
    /// covered by RAII — Drop runs regardless of how scope exits).
    #[test]
    fn rewind_guard_marker_lifecycle() {
        let (_tmp, sh) = fixture();
        {
            let _g = RewindGuard::new(&sh).unwrap();
            assert!(crate::shadow_git::rewinding_active(sh.dir()));
            assert!(sh.dir().join(".rewinding").exists());
        }
        assert!(!crate::shadow_git::rewinding_active(sh.dir()));
        assert!(!sh.dir().join(".rewinding").exists());
    }
}
