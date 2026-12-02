//! Filesystem watcher: debounced mutation batches -> shadow snapshots.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ignore::gitignore::{Gitignore, GitignoreBuilder};
use notify::{Event, EventKind, RecursiveMode, Watcher as NotifyWatcher};

use crate::attribution::detect_agent;
use crate::error::Result;
use crate::meta::SnapshotMeta;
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
}

impl Watcher {
    pub fn new() -> Self {
        Watcher {
            pending: Arc::new(Mutex::new(Vec::new())),
            last_event: Arc::new(Mutex::new(Instant::now())),
        }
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

        // Gitignore matcher rooted at the worktree.
        let gi = std::sync::Arc::new(build_gitignore(&root));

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
                            if gi_for_cb.matched(&p, p.is_dir()).is_ignore() {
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
        meta.test_status = read_test_status(shadow);
        let id = shadow.snapshot(meta)?;
        let short = &id[..id.len().min(8)];
        eprintln!("[kaal] snapshot {short} ({files_len} paths)", files_len = files.len());
        Ok(())
    }
}

fn build_gitignore(root: &Path) -> Gitignore {
    let mut b = GitignoreBuilder::new(root);
    let _ = b.add(root.join(".gitignore"));
    // Also honour the repo's info/exclude.
    if let Ok(gitdir) = std::process::Command::new("git")
        .args(["rev-parse", "--absolute-git-dir"])
        .current_dir(root)
        .output()
    {
        if gitdir.status.success() {
            let p = PathBuf::from(String::from_utf8_lossy(&gitdir.stdout).trim())
                .join("info/exclude");
            let _ = b.add(p);
        }
    }
    b.build().unwrap_or_else(|_| Gitignore::empty())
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
