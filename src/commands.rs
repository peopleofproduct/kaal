//! Command implementations shared by the CLI and the TUI.

use std::io::Write;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::json;

use crate::error::{KaalError, Result};
use crate::handoff;
use crate::meta::{epoch_to_iso8601, SnapshotMeta};
use crate::shadow_git::{Repo, RewindGuard, ShadowGit};

/// Discover the repo and open/create the shadow store.
pub fn open() -> Result<(Repo, ShadowGit)> {
    let cwd = std::env::current_dir()?;
    let repo = Repo::discover(&cwd)?;
    let shadow = ShadowGit::open_or_init(repo.clone())?;
    Ok((repo, shadow))
}

/// Open a shadow store for EVERY worktree of the current repo
/// (`git worktree list`). Each linked worktree's `--absolute-git-dir`
/// resolves to `.git/worktrees/<name>`, so each gets its own isolated
/// `.git/kaal-shadow`-equivalent store — no path collisions between
/// branches. The repo containing the cwd is always first (the "primary"
/// worktree for `--test-cmd` and logging).
pub fn open_worktrees() -> Result<Vec<ShadowGit>> {
    use std::collections::HashSet;
    let cwd = std::env::current_dir()?;
    let primary = Repo::discover(&cwd)?;

    let out = Command::new("git")
        .args(["worktree", "list", "--porcelain"])
        .current_dir(&primary.root)
        .output()?;
    if !out.status.success() {
        return Err(KaalError::Msg("git worktree list failed".into()));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);

    let mut roots: Vec<std::path::PathBuf> = Vec::new();
    for line in stdout.lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            let pb = std::path::PathBuf::from(p.trim());
            if pb.is_dir() {
                roots.push(pb);
            }
        }
    }

    // Primary worktree first, then the rest in git's order, deduped.
    roots.sort_by_key(|r| if *r == primary.root { 0 } else { 1 });
    roots.dedup();

    let mut seen = HashSet::new();
    let mut shadows = Vec::new();
    for root in roots {
        let Ok(repo) = Repo::discover(&root) else { continue };
        if !seen.insert(repo.git_dir.clone()) {
            continue;
        }
        if let Ok(sh) = ShadowGit::open_or_init(repo) {
            shadows.push(sh);
        }
    }
    if shadows.is_empty() {
        return Err(KaalError::Msg("no worktrees could be opened".into()));
    }
    Ok(shadows)
}

/// Take a recovery snapshot of the current state, run `f` (which mutates the
/// worktree), then take a post-action snapshot. Returns (pre_id, post_id).
pub fn with_recovery_snapshots<F>(shadow: &ShadowGit, kind: &str, note: &str, f: F) -> Result<(String, String)>
where
    F: FnOnce() -> Result<()>,
{
    let mut pre = SnapshotMeta::new("kaal", "recovery");
    pre.note = Some(format!("pre-{kind}: {note}"));
    let pre_id = shadow.snapshot(pre)?;

    // Feedback-loop guard: while this marker exists, `kaal watch` suppresses
    // flushes so the rewind's own file writes can't spawn a duplicate or
    // torn "watch" snapshot attributed to the wrong agent. RAII Drop removes
    // it on success, error, or panic.
    let _guard = RewindGuard::new(shadow)?;

    f()?;

    let mut post = SnapshotMeta::new("kaal", kind);
    post.note = Some(note.to_string());
    let post_id = shadow.snapshot(post)?;
    Ok((pre_id, post_id))
}

/// Rewind working tree to `target` snapshot id, with recovery + record.
pub fn rewind_to(shadow: &ShadowGit, target: &str) -> Result<(String, String, Vec<String>)> {
    let target = shadow.resolve(target)?;
    // Attribute the rewind to whoever authored the latest snapshot.
    let agent = shadow
        .list(1)?
        .first()
        .map(|s| s.meta.agent.clone())
        .unwrap_or_else(|| "kaal".into());
    let (pre_id, post_id) = with_recovery_snapshots(
        shadow,
        "rewind",
        &format!("to {target}"),
        || {
            shadow.restore_to(&target).map(|_| ())
        },
    )?;
    // Files actually changed by the rewind = diff between pre and post.
    let changed = shadow.changed_paths(&pre_id, &post_id).unwrap_or_default();
    // Journal the reverted diff for handoff packets.
    if let Ok(diff) = shadow.diff(Some(&post_id), &pre_id) {
        let _ = handoff::log_event(
            shadow,
            "rewind",
            json!({
                "target": target,
                "agent": agent,
                "files": changed,
                "diff": diff,
            }),
        );
    }
    Ok((pre_id, post_id, changed))
}

/// Rewind all mutations attributed to `agent`, with recovery + record.
pub fn rewind_agent_cmd(shadow: &ShadowGit, agent: &str) -> Result<(String, String, Vec<String>)> {
    let agent = agent.to_string();
    let (pre_id, post_id, restored) = {
        let mut restored_out = Vec::new();
        let (pre, post) = with_recovery_snapshots(
            shadow,
            "rewind",
            &format!("agent:{agent}"),
            || {
                let (r, _) = shadow.rewind_agent(&agent)?;
                restored_out = r;
                Ok(())
            },
        )?;
        (pre, post, restored_out)
    };
    if let Ok(diff) = shadow.diff(Some(&post_id), &pre_id) {
        let _ = handoff::log_event(
            shadow,
            "rewind",
            json!({
                "agent": agent,
                "files": restored,
                "diff": diff,
            }),
        );
    }
    Ok((pre_id, post_id, restored))
}

/// `kaal rewind` entry point.
pub fn rewind(args: &crate::cli::RewindArgs) -> Result<()> {
    let (_repo, shadow) = open()?;
    match (&args.steps, &args.agent, &args.to) {
        (Some(n), None, None) => {
            // N snapshots back from HEAD.
            let snaps = shadow.list(*n + 2)?; // need n+1 to find parent-of-target? see below
            if snaps.len() <= *n {
                return Err(KaalError::Msg(format!(
                    "only {} snapshots exist",
                    snaps.len()
                )));
            }
            let target = snaps[*n].id.clone();
            let (_, post, changed) = rewind_to(&shadow, &target)?;
            println!("rewound to {} ({} files restored)", &target[..8.min(target.len())], changed.len());
            println!("post-rewind snapshot: {}", &post[..8.min(post.len())]);
        }
        (None, Some(agent), None) => {
            let (_, post, restored) = rewind_agent_cmd(&shadow, agent)?;
            println!("rewound {agent} changes: {} files", restored.len());
            for f in restored.iter().take(20) {
                println!("  {f}");
            }
            println!("post-rewind snapshot: {}", &post[..8.min(post.len())]);
        }
        (None, None, Some(to)) => {
            let (_, post, changed) = rewind_to(&shadow, to)?;
            println!("rewound to {to} ({} files restored)", changed.len());
            println!("post-rewind snapshot: {}", &post[..8.min(post.len())]);
        }
        _ => {
            return Err(KaalError::Msg(
                "specify exactly one of --steps, --agent, --to".into(),
            ))
        }
    }
    Ok(())
}

/// `kaal run -- <cmd>`: execute, stream output, record result, snapshot.
pub fn run_cmd(cmd: &[String]) -> Result<i32> {
    let (repo, shadow) = open()?;
    if cmd.is_empty() {
        return Err(KaalError::Msg("no command given after --".into()));
    }

    eprintln!("[kaal] running: {}", cmd.join(" "));
    let mut child = Command::new(&cmd[0])
        .args(&cmd[1..])
        .current_dir(&repo.root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    // Capture both pipes, then mirror them to our terminal.
    let mut out_pipe = child.stdout.take().unwrap();
    let mut err_pipe = child.stderr.take().unwrap();
    let out_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = std::io::copy(&mut out_pipe, &mut buf);
        buf
    });
    let err_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = std::io::copy(&mut err_pipe, &mut buf);
        buf
    });
    let stdout_bytes = out_handle.join().unwrap_or_default();
    std::io::stdout().write_all(&stdout_bytes).ok();
    let stderr_bytes = err_handle.join().unwrap_or_default();
    std::io::stderr().write_all(&stderr_bytes).ok();

    let status = child.wait()?;
    let code = status.code().unwrap_or(-1);
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&stdout_bytes),
        String::from_utf8_lossy(&stderr_bytes)
    );

    let pass = code == 0;
    let now = epoch_to_iso8601(
        SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
    );

    // Persist last-run result for watcher badges + handoff.
    let last_run = json!({
        "cmd": cmd.join(" "),
        "exit_code": code,
        "ts": now,
        "test_status": if pass { "pass" } else { "fail" },
        "output_tail": tail(&combined, 200),
    });
    if let Ok(s) = serde_json::to_string_pretty(&last_run) {
        let p = shadow.last_run_file();
        if let Some(par) = p.parent() {
            let _ = std::fs::create_dir_all(par);
        }
        let _ = std::fs::write(p, s);
    }

    // Snapshot with test badge.
    let mut meta = SnapshotMeta::new(crate::attribution::detect_agent(&repo.root), "run");
    meta.test_status = Some(if pass { "pass" } else { "fail" }.into());
    meta.note = Some(cmd.join(" "));
    let _ = shadow.snapshot(meta);

    if !pass {
        let _ = handoff::log_event(
            &shadow,
            "run",
            json!({
                "cmd": cmd.join(" "),
                "exit_code": code,
                "output": tail(&combined, 120),
            }),
        );
    }

    Ok(code)
}

/// `kaal blame <file>`: show which agent touched a file in each snapshot.
pub fn blame_cmd(file: &str) -> Result<()> {
    let (repo, shadow) = open()?;
    let rel = repo_rel_path(&repo.root, file);
    let entries = shadow.blame_file(&rel)?;
    if entries.is_empty() {
        println!("no shadow history for {rel}");
        return Ok(());
    }
    println!("blame for {rel} — {} snapshot(s) touched it", entries.len());
    println!("{:<20}  {:<10} {:<8} {:>7} {:>7}  {}", "timestamp", "agent", "kind", "+", "-", "commit");
    for e in &entries {
        println!(
            "{:<20}  {:<10} {:<8} {:>+7} {:>+7}  {}",
            e.ts,
            e.agent,
            e.kind,
            e.added,
            -(e.deleted as i64),
            &e.commit[..8.min(e.commit.len())]
        );
    }
    let last = entries.last().unwrap();
    println!(
        "\nlast touched by {} ({}) at {}",
        last.agent, last.kind, last.ts
    );
    Ok(())
}

/// Normalize a user-supplied path to a repo-relative path with forward slashes.
/// Absolute paths under the repo root are relativized; `..` escaping the root
/// is rejected.
fn repo_rel_path(root: &std::path::Path, p: &str) -> String {
    use std::path::{Component, Path, PathBuf};
    // Canonicalize so symlinked roots (e.g. /var -> /private/var on macOS)
    // don't break the prefix check.
    let canon_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut buf = PathBuf::new();
    let joined = if Path::new(p).is_absolute() {
        let path = Path::new(p);
        std::fs::canonicalize(path).unwrap_or_else(|_| {
            // File may not exist (e.g. blame on a deleted file): canonicalize
            // the parent dir and re-attach the file name.
            match (path.parent().and_then(|d| std::fs::canonicalize(d).ok()), path.file_name()) {
                (Some(d), Some(f)) => d.join(f),
                _ => path.to_path_buf(),
            }
        })
    } else {
        canon_root.join(p)
    };
    for c in joined.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                buf.pop();
            }
            other => buf.push(other.as_os_str()),
        }
    }
    let rel = buf.strip_prefix(&canon_root).unwrap_or(&buf);
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// `kaal handoff` entry point.
pub fn handoff_cmd(to: &str, clipboard: bool, transcripts: bool) -> Result<()> {
    let (repo, shadow) = open()?;
    let packet = handoff::build_packet(&repo.root, &shadow, to, transcripts)?;
    let path = handoff::write_latest(&shadow, &packet)?;
    if clipboard {
        handoff::copy_clipboard(&packet)?;
        eprintln!("packet copied to clipboard");
    } else {
        print!("{packet}");
    }
    eprintln!("packet written to {}", path.display());
    Ok(())
}

/// `kaal gc` entry point.
pub fn gc_cmd(keep_days: Option<u64>) -> Result<()> {
    let (_repo, shadow) = open()?;
    let mut dropped = 0usize;
    if let Some(days) = keep_days {
        let cutoff = now_unix().saturating_sub(days.saturating_mul(86_400));
        let commits = shadow.commits_full()?;
        // commits_full is oldest-first; find first index at/after cutoff.
        let keep_from = commits
            .iter()
            .position(|c| c.committer_ts >= cutoff)
            .unwrap_or(commits.len());
        if keep_from > 0 {
            dropped = shadow.gc_squash_older_than(keep_from)?;
        }
        println!("pruned {dropped} snapshots older than {days} days");
    }
    shadow.gc()?;
    println!("shadow store gc complete ({} snapshots kept)", shadow.count()?);
    Ok(())
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn tail(s: &str, max_lines: usize) -> String {
    let lines: Vec<&str> = s.lines().collect();
    if lines.len() <= max_lines {
        return s.to_string();
    }
    lines[lines.len() - max_lines..].join("\n")
}
