//! Shadow-git engine.
//!
//! Maintains a fully isolated bare-ish git object store at `<gitdir>/kaal-shadow`
//! that snapshots the *entire* working tree on every mutation batch. The real
//! repository's `.git/index`, `HEAD`, and history are never touched: every
//! plumbing command runs with `GIT_DIR`/`GIT_INDEX_FILE`/`GIT_WORK_TREE`
//! pointed at the shadow store.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use crate::error::{KaalError, Result};
use crate::meta::{Snapshot, SnapshotMeta};

/// The git empty tree object — diffing against it yields "everything is new".
const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// A discovered real repository.
#[derive(Debug, Clone)]
pub struct Repo {
    /// Absolute path to the worktree root.
    pub root: PathBuf,
    /// Absolute path to the real `.git` directory.
    pub git_dir: PathBuf,
}

impl Repo {
    /// Discover the repository containing `cwd` (walks up via git itself).
    pub fn discover(cwd: &Path) -> Result<Repo> {
        let root = git_out(cwd, &["rev-parse", "--show-toplevel"], &[])?;
        let git_dir = git_out(cwd, &["rev-parse", "--absolute-git-dir"], &[])?;
        if root.trim().is_empty() || git_dir.trim().is_empty() {
            return Err(KaalError::NotARepo(format!(
                "{} is not inside a git work tree",
                cwd.display()
            )));
        }
        Ok(Repo {
            root: PathBuf::from(root.trim()),
            git_dir: PathBuf::from(git_dir.trim()),
        })
    }

    /// Path of the shadow store: `<gitdir>/kaal-shadow`.
    pub fn shadow_dir(&self) -> PathBuf {
        self.git_dir.join("kaal-shadow")
    }
}

/// Handle to the isolated shadow repository.
pub struct ShadowGit {
    repo: Repo,
    /// `<gitdir>/kaal-shadow`
    dir: PathBuf,
    /// `<gitdir>/kaal-shadow/index` — private index, never the real one.
    index: PathBuf,
    author_name: String,
    author_email: String,
}

impl ShadowGit {
    /// Open the shadow store, creating and initialising it if needed.
    pub fn open_or_init(repo: Repo) -> Result<ShadowGit> {
        let dir = repo.shadow_dir();
        fs::create_dir_all(&dir)?;

        // Resolve commit identity once: real repo config -> global -> fallback.
        let mut author_name = String::from("kaal");
        let mut author_email = String::from("kaal@localhost");
        for key in ["user.name", "user.email"] {
            if let Ok(v) = run_capture(&repo.root, &["config", "--get", key], &[]) {
                let v = v.trim();
                if !v.is_empty() {
                    if key == "user.name" {
                        author_name = v.to_string();
                    } else {
                        author_email = v.to_string();
                    }
                }
            }
        }

        if !dir.join("HEAD").exists() {
            run_git(
                &dir,
                &["init", "--bare", "-b", "kaal", "."],
                &[],
            )?;
            // The store stays a TRUE bare repo: core.bare remains true and no
            // core.worktree is ever persisted. The worktree is supplied
            // per-command via GIT_WORK_TREE (the plumbing equivalent of
            // `repo.set_workdir(root, false)` — in-memory only).
            git_config_set(&dir, "core.logAllRefUpdates", "true")?;
            git_config_set(&dir, "user.name", &author_name)?;
            git_config_set(&dir, "user.email", &author_email)?;
        } else {
            // Migrate stores created by earlier versions that wrote
            // core.bare=false / core.worktree into the shadow config.
            let _ = git_config_unset(&dir, "core.worktree");
            git_config_set(&dir, "core.bare", "true")?;
        }

        // Make sure the shadow dir can never be tracked even in exotic setups
        // (it lives inside .git so it is already invisible to git status).
        ensure_info_exclude(&repo.git_dir);

        // A leftover index.lock means a previous kaals died mid-write; the
        // shadow index is private to kaal so it is safe to clear.
        let lock = dir.join("index.lock");
        if lock.exists() {
            let _ = fs::remove_file(&lock);
        }

        Ok(ShadowGit {
            repo,
            index: dir.join("index"),
            dir,
            author_name,
            author_email,
        })
    }

    /// Environment for every shadow plumbing command.
    fn env(&self) -> Vec<(String, String)> {
        vec![
            ("GIT_DIR".into(), self.dir.to_string_lossy().into()),
            ("GIT_WORK_TREE".into(), self.repo.root.to_string_lossy().into()),
            ("GIT_INDEX_FILE".into(), self.index.to_string_lossy().into()),
            ("GIT_AUTHOR_NAME".into(), self.author_name.clone()),
            ("GIT_AUTHOR_EMAIL".into(), self.author_email.clone()),
            ("GIT_COMMITTER_NAME".into(), self.author_name.clone()),
            ("GIT_COMMITTER_EMAIL".into(), self.author_email.clone()),
        ]
    }

    fn git(&self, args: &[&str]) -> Result<Output> {
        run_git_capture(&self.repo.root, args, &self.env())
    }

    fn git_str(&self, args: &[&str]) -> Result<String> {
        let out = self.git(args)?;
        if !out.status.success() {
            return Err(KaalError::Git {
                cmd: format!("git {}", args.join(" ")),
                stderr: String::from_utf8_lossy(&out.stderr).to_string(),
            });
        }
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    }

    /// Current head commit of the shadow branch, if any.
    pub fn head(&self) -> Result<Option<String>> {
        let out = self.git(&["rev-parse", "--verify", "--quiet", "HEAD"])?;
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !s.is_empty() {
                return Ok(Some(s));
            }
        }
        Ok(None)
    }

    /// Stage the whole working tree (respecting .gitignore) into the private
    /// index and return (tree_oid, changed_files, added, deleted).
    fn stage_and_stats(&self) -> Result<(String, Vec<String>, u64, u64)> {
        // `add -A` honours .gitignore for untracked files and never descends
        // into `.git`. Deletions are staged too.
        self.git_str(&["add", "-A", "--", "."])?;

        let files = self
            .git_str(&["diff", "--cached", "--name-only", "-z", "--no-renames"])?
            .split('\0')
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .collect::<Vec<_>>();

        let mut added = 0u64;
        let mut deleted = 0u64;
        for line in self
            .git_str(&["diff", "--cached", "--numstat", "--no-renames"])?
            .lines()
        {
            let mut it = line.split('\t');
            match (it.next(), it.next()) {
                (Some(a), Some(d)) => {
                    added += a.parse::<u64>().unwrap_or(0);
                    deleted += d.parse::<u64>().unwrap_or(0);
                }
                _ => {}
            }
        }

        let tree = self.git_str(&["write-tree"])?.trim().to_string();
        Ok((tree, files, added, deleted))
    }

    /// Create a shadow snapshot of the current working tree.
    ///
    /// `meta.files`/`added`/`deleted` are filled from the actual staged diff;
    /// caller-supplied values are overridden. Returns the new commit id.
    pub fn snapshot(&self, mut meta: SnapshotMeta) -> Result<String> {
        let parent = self.head()?;
        let (tree, files, added, deleted) = self.stage_and_stats()?;

        // Nothing changed since last snapshot -> reuse head, no new commit.
        if let Some(p) = &parent {
            let ptree = self.git_str(&["rev-parse", &format!("{p}^{{tree}}")])?;
            if ptree.trim() == tree {
                meta.id = Some(p.clone());
                return Ok(p.clone());
            }
        }

        meta.files = files;
        meta.added = added;
        meta.deleted = deleted;
        let message = serde_json::to_string(&meta)?;

        let mut args: Vec<String> = vec!["commit-tree".into(), tree];
        if let Some(p) = &parent {
            args.push("-p".into());
            args.push(p.clone());
        }
        args.push("-m".into());
        args.push(message);

        let arg_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        let out = self.git(&arg_refs)?;
        if !out.status.success() {
            return Err(KaalError::Git {
                cmd: format!("git {}", arg_refs.join(" ")),
                stderr: String::from_utf8_lossy(&out.stderr).to_string(),
            });
        }
        let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
        self.git_str(&["update-ref", "refs/heads/kaal", &id])?;
        Ok(id)
    }

    /// List snapshots, newest first (like `git log`).
    pub fn list(&self, limit: usize) -> Result<Vec<Snapshot>> {
        // %x1e separates records; %H id, %aI author date.
        let limit = limit.min(1_000_000);
        let raw = self.git_str(&[
            "log", "--format=%x1e%H%x1f%aI", "--max-count", &limit.to_string(),
            "refs/heads/kaal",
        ])?;
        let mut out = Vec::new();
        for rec in raw.split('\x1e') {
            let rec = rec.trim_matches('\n');
            if rec.is_empty() {
                continue;
            }
            let mut parts = rec.split('\x1f');
            let id = parts.next().unwrap_or("").trim().to_string();
            let _date = parts.next().unwrap_or("");
            if id.is_empty() {
                continue;
            }
            let msg = self.git_str(&["log", "-1", "--format=%B", &id])?;
            let meta: SnapshotMeta =
                serde_json::from_str(msg.trim()).unwrap_or_else(|_| SnapshotMeta {
                    id: Some(id.clone()),
                    ts: String::new(),
                    agent: "unknown".into(),
                    files: vec![],
                    added: 0,
                    deleted: 0,
                    test_status: None,
                    kind: "watch".into(),
                    note: None,
                });
            out.push(Snapshot { id, meta });
        }
        Ok(out)
    }

    /// Unified diff between two snapshots (empty tree for "before the first").
    pub fn diff(&self, from: Option<&str>, to: &str) -> Result<String> {
        let from = from.unwrap_or(EMPTY_TREE);
        Ok(self.git_str(&["diff", "--no-renames", from, to])?)
    }

    /// `diff --numstat` between two snapshots -> (added, deleted).
    pub fn diff_stat(&self, from: Option<&str>, to: &str) -> Result<(u64, u64)> {
        let from = from.unwrap_or(EMPTY_TREE);
        let raw = self.git_str(&["diff", "--numstat", "--no-renames", from, to])?;
        let (mut a, mut d) = (0u64, 0u64);
        for line in raw.lines() {
            let mut it = line.split('\t');
            if let (Some(x), Some(y)) = (it.next(), it.next()) {
                a += x.parse::<u64>().unwrap_or(0);
                d += y.parse::<u64>().unwrap_or(0);
            }
        }
        Ok((a, d))
    }

    /// File contents at a snapshot. `Ok(None)` if path absent in that tree.
    pub fn show_file(&self, commit: &str, path: &str) -> Result<Option<Vec<u8>>> {
        let spec = format!("{commit}:{path}");
        let out = self.git(&["show", &spec])?;
        if out.status.success() {
            Ok(Some(out.stdout))
        } else {
            Ok(None)
        }
    }

    /// Whether `path` exists in the given commit's tree.
    pub fn file_exists(&self, commit: &str, path: &str) -> Result<bool> {
        let spec = format!("{commit}:{path}");
        let out = self.git(&["cat-file", "-e", &spec])?;
        Ok(out.status.success())
    }

    /// Paths that differ between two snapshots.
    pub fn changed_paths(&self, from: &str, to: &str) -> Result<Vec<String>> {
        Ok(self
            .git_str(&[
                "diff", "--name-only", "-z", "--no-renames", from, to,
            ])?
            .split('\0')
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .collect())
    }

    /// Parent commit id of a snapshot (None for root).
    pub fn parent_of(&self, id: &str) -> Result<Option<String>> {
        let raw = self.git_str(&["log", "-1", "--format=%P", id])?;
        Ok(raw.split_whitespace().next().map(|s| s.to_string()))
    }

    /// Tree oid of a commit.
    pub fn tree_of(&self, id: &str) -> Result<String> {
        Ok(self
            .git_str(&["rev-parse", &format!("{id}^{{tree}}")])?
            .trim()
            .to_string())
    }

    /// Restore working-tree files to the state captured in `target`.
    ///
    /// Only files that differ between `target` and the latest shadow HEAD are
    /// touched; everything else (ignored files, in-flight edits not yet
    /// snapshotted) is left alone. Returns the list of restored paths.
    ///
    /// Caller is responsible for taking a recovery snapshot first.
    pub fn restore_to(&self, target: &str) -> Result<Vec<String>> {
        let head = match self.head()? {
            Some(h) => h,
            None => return Ok(vec![]),
        };
        if head == target {
            return Ok(vec![]);
        }
        let paths = self.changed_paths(target, &head)?;
        let mut restored = Vec::new();
        for rel in paths {
            let fs_path = self.repo.root.join(&rel);
            if self.file_exists(target, &rel)? {
                if let Some(bytes) = self.show_file(target, &rel)? {
                    if let Some(parent) = fs_path.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    fs::write(&fs_path, bytes)?;
                    restored.push(rel);
                }
            } else if fs_path.exists() {
                fs::remove_file(&fs_path)?;
                restored.push(rel);
            }
        }
        Ok(restored)
    }

    /// Selectively rewind mutations attributed to `agent`.
    ///
    /// For every file whose *latest* mutation came from `agent`, the file is
    /// restored to the state of the newest commit that touched it which was
    /// NOT attributed to `agent` — or to the parent of the agent's first
    /// touch if no such commit exists (i.e. the file is removed when the
    /// agent introduced it). Files also touched by humans/other agents after
    /// the agent's last touch are left completely alone.
    ///
    /// Returns (restored_paths, source_description).
    pub fn rewind_agent(&self, agent: &str) -> Result<(Vec<String>, String)> {
        // Oldest -> newest.
        let mut commits = self.list(10_000)?;
        commits.reverse();
        if commits.is_empty() {
            return Ok((vec![], "no snapshots".into()));
        }

        // file -> [(commit_index, is_target_agent)]
        // Index 0 is the baseline snapshot: its file list is the whole
        // pre-existing tree, not an agent mutation, so it is excluded.
        let mut touches: HashMap<String, Vec<(usize, bool)>> = HashMap::new();
        for (i, c) in commits.iter().enumerate().skip(1) {
            for f in &c.meta.files {
                touches
                    .entry(f.clone())
                    .or_default()
                    .push((i, c.meta.agent == agent));
            }
        }

        let mut restore_ops: Vec<(String, Option<String>)> = Vec::new(); // path -> source commit (None = delete)
        for (file, t) in &touches {
            let Some(&(_, latest_is_target)) = t.last() else {
                continue;
            };
            if !latest_is_target {
                continue; // someone else touched it more recently — leave alone
            }
            // Newest non-target touch = desired source state.
            let src_idx = t
                .iter()
                .rev()
                .find(|(_, is_t)| !*is_t)
                .map(|(i, _)| *i);
            if let Some(src_idx) = src_idx {
                restore_ops.push((file.clone(), Some(commits[src_idx].id.clone())));
            } else {
                // Only the target agent ever touched this file: restore to the
                // parent of its first touch (None => file did not exist).
                let first_idx = t.first().map(|(i, _)| *i).unwrap_or(0);
                let src = self.parent_of(&commits[first_idx].id)?;
                restore_ops.push((file.clone(), src));
            }
        }

        let mut restored = Vec::new();
        for (rel, src) in restore_ops {
            let fs_path = self.repo.root.join(&rel);
            match src {
                Some(cid) => {
                    if self.file_exists(&cid, &rel)? {
                        if let Some(bytes) = self.show_file(&cid, &rel)? {
                            if let Some(p) = fs_path.parent() {
                                fs::create_dir_all(p)?;
                            }
                            fs::write(&fs_path, bytes)?;
                            restored.push(rel);
                        }
                    } else if fs_path.exists() {
                        fs::remove_file(&fs_path)?;
                        restored.push(rel);
                    }
                }
                None => {
                    if fs_path.exists() {
                        fs::remove_file(&fs_path)?;
                        restored.push(rel);
                    }
                }
            }
        }
        restored.sort();
        restored.dedup();
        Ok((restored, format!("agent:{agent}")))
    }

    /// Number of snapshots.
    pub fn count(&self) -> Result<usize> {
        Ok(self.list(usize::MAX)?.len())
    }

    /// Resolve a user-supplied snapshot reference: full/short SHA prefix, or
    /// "steps back from head" handled by callers. Returns commit id.
    pub fn resolve(&self, reference: &str) -> Result<String> {
        // Try exact/prefix resolution via rev-parse.
        let out = self.git(&["rev-parse", "--verify", reference])?;
        if out.status.success() {
            let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !id.is_empty() {
                return Ok(id);
            }
        }
        Err(KaalError::SnapshotNotFound(reference.to_string()))
    }

    /// Commit metadata for handoff log / gc: (id, tree, message, author line,
    /// committer line, committer unix ts), oldest first.
    pub fn commits_full(&self) -> Result<Vec<CommitInfo>> {
        let raw = self.git_str(&[
            "log",
            "--reverse",
            "--format=%x1e%H%x1f%T%x1f%an%x1f%ae%x1f%at%x1f%cn%x1f%ce%x1f%ct%x1f%B%x04",
            "refs/heads/kaal",
        ])?;
        let mut out = Vec::new();
        for rec in raw.split('\x1e') {
            let rec = rec.trim_start_matches('\n');
            if rec.trim().is_empty() {
                continue;
            }
            let mut it = rec.splitn(9, '\x1f');
            let id = it.next().unwrap_or("").trim().to_string();
            let tree = it.next().unwrap_or("").trim().to_string();
            let an = it.next().unwrap_or("").to_string();
            let ae = it.next().unwrap_or("").to_string();
            let at = it.next().unwrap_or("0").to_string();
            let cn = it.next().unwrap_or("").to_string();
            let ce = it.next().unwrap_or("").to_string();
            let ct = it.next().unwrap_or("0").trim_end_matches("\x04\n").to_string();
            // %B output ends with "}\n\x04\n" — strip the \x04 record
            // terminator AND surrounding whitespace, in either order.
            let msg = it
                .next()
                .unwrap_or("")
                .trim_matches(|c: char| c == '\x04' || c.is_whitespace())
                .to_string();
            if id.is_empty() {
                continue;
            }
            out.push(CommitInfo {
                id,
                tree,
                author_name: an,
                author_email: ae,
                author_ts: at.parse().unwrap_or(0),
                committer_name: cn,
                committer_email: ce,
                committer_ts: ct.parse().unwrap_or(0),
                message: msg,
            });
        }
        Ok(out)
    }

    /// Per-file agent timeline ("blame for agents"): every shadow snapshot
    /// that touched `path`, oldest first, with that file's line delta.
    pub fn blame_file(&self, path: &str) -> Result<Vec<BlameEntry>> {
        let commits = self.commits_full()?;
        let mut out = Vec::new();
        for (i, c) in commits.iter().enumerate() {
            let Ok(meta) = serde_json::from_str::<SnapshotMeta>(&c.message) else {
                continue;
            };
            if !meta.files.iter().any(|f| f == path) {
                continue;
            }
            // Linear single-branch history: parent is the previous commit,
            // or the empty tree for the root snapshot.
            let parent = if i == 0 {
                EMPTY_TREE.to_string()
            } else {
                commits[i - 1].id.clone()
            };
            let raw = self.git_str(&[
                "diff", "--numstat", "--no-renames", &parent, &c.id, "--", path,
            ])?;
            let (mut added, mut deleted) = (0u64, 0u64);
            for line in raw.lines() {
                let mut it = line.split('\t');
                if let (Some(a), Some(d)) = (it.next(), it.next()) {
                    added += a.parse::<u64>().unwrap_or(0);
                    deleted += d.parse::<u64>().unwrap_or(0);
                }
            }
            out.push(BlameEntry {
                ts: meta.ts,
                agent: meta.agent,
                kind: meta.kind,
                added,
                deleted,
                commit: c.id.clone(),
            });
        }
        Ok(out)
    }

    /// Rebuild the branch keeping only commits at/after `keep_from_index`
    /// (index into the oldest-first commit list), squashing nothing — each
    /// commit keeps its own full tree so history stays self-contained.
    /// Returns number of dropped commits.
    pub fn gc_squash_older_than(&self, keep_from_index: usize) -> Result<usize> {
        let commits = self.commits_full()?;
        if keep_from_index == 0 || keep_from_index >= commits.len() {
            return Ok(0);
        }
        let kept = &commits[keep_from_index..];
        let dropped = keep_from_index;

        let mut new_parent: Option<String> = None;
        let mut new_ids = Vec::new();
        for c in kept {
            let mut args: Vec<String> = vec!["commit-tree".into(), c.tree.clone()];
            if let Some(p) = &new_parent {
                args.push("-p".into());
                args.push(p.clone());
            }
            args.push("-m".into());
            args.push(c.message.clone());
            let arg_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
            let mut env = self.env();
            // Strip the generic identity we set in env() and use the original.
            env.retain(|(k, _)| !k.starts_with("GIT_AUTHOR") && !k.starts_with("GIT_COMMITTER"));
            env.push(("GIT_AUTHOR_NAME".into(), c.author_name.clone()));
            env.push(("GIT_AUTHOR_EMAIL".into(), c.author_email.clone()));
            env.push((
                "GIT_AUTHOR_DATE".into(),
                format!("@{} +0000", c.author_ts),
            ));
            env.push(("GIT_COMMITTER_NAME".into(), c.committer_name.clone()));
            env.push(("GIT_COMMITTER_EMAIL".into(), c.committer_email.clone()));
            env.push((
                "GIT_COMMITTER_DATE".into(),
                format!("@{} +0000", c.committer_ts),
            ));
            let out = run_git_capture(&self.repo.root, &arg_refs, &env)?;
            if !out.status.success() {
                return Err(KaalError::Git {
                    cmd: format!("git {}", arg_refs.join(" ")),
                    stderr: String::from_utf8_lossy(&out.stderr).to_string(),
                });
            }
            let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
            new_parent = Some(id.clone());
            new_ids.push(id);
        }
        if let Some(tip) = new_ids.last() {
            self.git_str(&["update-ref", "refs/heads/kaal", tip])?;
        }
        Ok(dropped)
    }

    /// Run `git gc` inside the shadow store.
    pub fn gc(&self) -> Result<()> {
        self.git_str(&[
            "reflog", "expire", "--expire=now", "--all",
        ])?;
        self.git_str(&["gc", "--prune=now", "--quiet"])?;
        Ok(())
    }

    /// Path of the JSONL journal used by handoff (rewinds, failed runs).
    pub fn handoff_log(&self) -> PathBuf {
        self.dir.join("handoff-log.jsonl")
    }

    /// Path of the last `kaal run` result.
    pub fn last_run_file(&self) -> PathBuf {
        self.dir.join("last-run.json")
    }

    /// Directory of the shadow store (for TUI/tests).
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Root of the real repo.
    pub fn repo_root(&self) -> &Path {
        &self.repo.root
    }
}

/// RAII guard marker at `.git/kaal-shadow/.rewinding`.
///
/// Created before a rewind mutates the working tree and removed on Drop —
/// including on panic or error — so a concurrent `kaal watch` can suppress
/// filesystem events produced by the rewind itself (feedback-loop guard).
pub struct RewindGuard {
    path: PathBuf,
}

impl RewindGuard {
    /// Create the marker. Errors if the shadow store isn't initialised.
    pub fn new(shadow: &ShadowGit) -> Result<Self> {
        let path = shadow.dir().join(".rewinding");
        fs::write(&path, format!("{} {}\n", std::process::id(), now_unix()))?;
        Ok(RewindGuard { path })
    }
}

impl Drop for RewindGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Whether a rewind is currently in progress (guard marker exists).
pub fn rewinding_active(shadow_dir: &Path) -> bool {
    shadow_dir.join(".rewinding").exists()
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// One row of `kaal blame` output: which snapshot touched a file, by whom.
#[derive(Debug, Clone)]
pub struct BlameEntry {
    pub ts: String,
    pub agent: String,
    pub kind: String,
    pub added: u64,
    pub deleted: u64,
    pub commit: String,
}

/// Full commit info used by gc rewriting.
#[derive(Debug, Clone)]
pub struct CommitInfo {
    pub id: String,
    pub tree: String,
    pub author_name: String,
    pub author_email: String,
    pub author_ts: u64,
    pub committer_name: String,
    pub committer_email: String,
    pub committer_ts: u64,
    pub message: String,
}

// ---------------------------------------------------------------------------
// git plumbing helpers
// ---------------------------------------------------------------------------

fn run_git(cwd: &Path, args: &[&str], env: &[(String, String)]) -> Result<()> {
    run_git_capture(cwd, args, env).map(|_| ())
}

fn run_git_capture(
    cwd: &Path,
    args: &[&str],
    env: &[(String, String)],
) -> Result<Output> {
    let mut cmd = Command::new("git");
    cmd.args(args).current_dir(cwd);
    for (k, v) in env {
        cmd.env(k, v);
    }
    Ok(cmd.output()?)
}

/// Run git in the *real* repo context (no shadow env).
fn git_out(cwd: &Path, args: &[&str], _env: &[(String, String)]) -> Result<String> {
    run_capture(cwd, args, &[])
}

fn run_capture(cwd: &Path, args: &[&str], env: &[(String, String)]) -> Result<String> {
    let mut cmd = Command::new("git");
    cmd.args(args).current_dir(cwd);
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd.output()?;
    if !out.status.success() {
        return Err(KaalError::Git {
            cmd: format!("git {}", args.join(" ")),
            stderr: String::from_utf8_lossy(&out.stderr).to_string(),
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

/// Public wrapper: run git in the *real* repo context (no shadow env).
pub fn run_capture_pub(cwd: &Path, args: &[&str]) -> Result<String> {
    run_capture(cwd, args, &[])
}

fn git_config_set(dir: &Path, key: &str, value: &str) -> Result<()> {
    // `git config` inside the shadow dir uses its own config file.
    let out = Command::new("git")
        .args(["config", "--file", &dir.join("config").to_string_lossy(), key, value])
        .output()?;
    if !out.status.success() {
        return Err(KaalError::Git {
            cmd: format!("git config {key}"),
            stderr: String::from_utf8_lossy(&out.stderr).to_string(),
        });
    }
    Ok(())
}

fn git_config_unset(dir: &Path, key: &str) -> Result<()> {
    let out = Command::new("git")
        .args([
            "config",
            "--file",
            &dir.join("config").to_string_lossy(),
            "--unset",
            key,
        ])
        .output()?;
    // Exit 5 = key not present: fine.
    if !out.status.success() && out.status.code() != Some(5) {
        return Err(KaalError::Git {
            cmd: format!("git config --unset {key}"),
            stderr: String::from_utf8_lossy(&out.stderr).to_string(),
        });
    }
    Ok(())
}

fn ensure_info_exclude(git_dir: &Path) {
    let info = git_dir.join("info");
    let _ = fs::create_dir_all(&info);
    let exclude = info.join("exclude");
    let entry = "kaal-shadow/";
    let existing = fs::read_to_string(&exclude).unwrap_or_default();
    if !existing.lines().any(|l| l.trim() == entry) {
        use std::io::Write;
        if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&exclude) {
            let _ = writeln!(f, "{entry}");
        }
    }
}
