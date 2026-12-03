//! Lossless negative-constraint handoff packets.
//!
//! Compiles an AST/diff-aware context packet that includes not only the
//! current working diff but also *previously failed approaches* recorded in
//! `.git/kaal-shadow/handoff-log.jsonl` (rewinds and failing `kaal run`s), so
//! the next agent does not repeat the same mistakes.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::Command;

use serde_json::{json, Value};

use crate::error::{KaalError, Result};
use crate::shadow_git::{run_capture_pub, ShadowGit};

const MAX_ACTIVE_DIFF_LINES: usize = 400;
const MAX_ENTRY_DIFF_LINES: usize = 150;
const MAX_OUTPUT_TAIL: usize = 120;
const MAX_ENTRIES: usize = 5;

/// Append a JSON line to the handoff journal.
pub fn log_event(shadow: &ShadowGit, kind: &str, fields: Value) -> Result<()> {
    let path = shadow.handoff_log();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut entry = json!({ "kind": kind, "ts": now_iso() });
    if let (Some(e), Some(f)) = (entry.as_object_mut(), fields.as_object()) {
        for (k, v) in f {
            e.insert(k.clone(), v.clone());
        }
    }
    let mut f = fs::OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(f, "{}", serde_json::to_string(&entry)?)?;
    Ok(())
}

/// Read the most recent journal entries (oldest->newest within the window).
pub fn read_events(shadow: &ShadowGit, limit: usize) -> Vec<Value> {
    let path = shadow.handoff_log();
    let Ok(raw) = fs::read_to_string(path) else {
        return vec![];
    };
    let mut out: Vec<Value> = raw
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    if out.len() > limit {
        out = out.split_off(out.len() - limit);
    }
    out
}

/// Build the handoff packet text.
///
/// `to` selects the wrapper: "markdown" = pure markdown, anything else wraps
/// the packet in `<kaal_handoff>` XML tags tuned for that agent.
/// `include_transcripts` appends tail-budgeted digests of detected agent
/// session transcripts (Claude Code, Codex, Aider).
pub fn build_packet(
    repo_root: &Path,
    shadow: &ShadowGit,
    to: &str,
    include_transcripts: bool,
) -> Result<String> {
    let mut md = String::with_capacity(16 * 1024);

    md.push_str("# Kaal Handoff Packet\n\n");
    md.push_str(&format!("- generated: {}\n", now_iso()));
    md.push_str(&format!("- target_agent: {to}\n"));

    // --- repository state -------------------------------------------------
    let branch = git(repo_root, &["rev-parse", "--abbrev-ref", "HEAD"])
        .unwrap_or_else(|_| "HEAD".into());
    md.push_str(&format!("- branch: `{}`\n", branch.trim()));

    let status = git(repo_root, &["status", "--porcelain"]).unwrap_or_default();
    let status_lines: Vec<&str> = status.lines().filter(|l| !l.trim().is_empty()).collect();
    md.push_str(&format!("- changed_paths: {}\n\n", status_lines.len()));

    if !status_lines.is_empty() {
        md.push_str("## Working tree status\n\n```\n");
        for l in status_lines.iter().take(200) {
            md.push_str(l);
            md.push('\n');
        }
        md.push_str("```\n\n");
    }

    // --- git stashes -------------------------------------------------------
    // Stashes are shared across agents AND worktrees — a next agent that
    // can't see them may redo (or worse, `stash pop` over) someone's WIP.
    let stash = git(repo_root, &["stash", "list"]).unwrap_or_default();
    let stash_lines: Vec<&str> = stash.lines().filter(|l| !l.trim().is_empty()).collect();
    if !stash_lines.is_empty() {
        md.push_str("## Git stashes\n\n```\n");
        for l in stash_lines.iter().take(50) {
            md.push_str(l);
            md.push('\n');
        }
        md.push_str("```\n\n_Stashes are shared across agents and worktrees — inspect before re-doing or popping work that may not be yours._\n\n");
    }

    // --- active diff ------------------------------------------------------
    let diff = git(repo_root, &["diff", "HEAD", "--no-renames"])
        .unwrap_or_default();
    let truncated = truncate_lines(&diff, MAX_ACTIVE_DIFF_LINES);
    if truncated.trim().is_empty() {
        md.push_str("## Active diff\n\n_(clean — no uncommitted changes)_\n\n");
    } else {
        md.push_str("## Active diff vs HEAD\n\n```diff\n");
        md.push_str(&truncated);
        md.push_str("\n```\n\n");
    }

    // --- previously failed approaches ------------------------------------
    let events = read_events(shadow, MAX_ENTRIES * 3);
    let failed: Vec<&Value> = events
        .iter()
        .filter(|e| {
            e.get("kind").and_then(|k| k.as_str()) == Some("rewind")
                || (e.get("kind").and_then(|k| k.as_str()) == Some("run")
                    && e.get("exit_code").and_then(|c| c.as_i64()).unwrap_or(0) != 0)
        })
        .collect();
    let failed = &failed[failed.len().saturating_sub(MAX_ENTRIES)..];

    md.push_str("## PREVIOUSLY_FAILED_APPROACHES\n\n");
    if failed.is_empty() {
        md.push_str("_(none recorded — no rewinds or failing test runs yet)_\n\n");
    } else {
        md.push_str(
            "The following approaches were already tried and reverted/failed. \
             Do NOT repeat them.\n\n",
        );
        for (i, e) in failed.iter().enumerate() {
            let kind = e.get("kind").and_then(|k| k.as_str()).unwrap_or("?");
            let ts = e.get("ts").and_then(|t| t.as_str()).unwrap_or("?");
            match kind {
                "rewind" => {
                    let agent = e.get("agent").and_then(|a| a.as_str()).unwrap_or("?");
                    let files = e
                        .get("files")
                        .and_then(|f| f.as_array())
                        .map(|a| {
                            a.iter()
                                .filter_map(|v| v.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        })
                        .unwrap_or_default();
                    md.push_str(&format!(
                        "### {}. rewound `{agent}` changes @ {ts}\nfiles: {files}\n\n",
                        i + 1
                    ));
                }
                "run" => {
                    let cmd = e.get("cmd").and_then(|c| c.as_str()).unwrap_or("?");
                    let code = e.get("exit_code").and_then(|c| c.as_i64()).unwrap_or(-1);
                    md.push_str(&format!(
                        "### {}. `kaal run {cmd}` failed (exit {code}) @ {ts}\n\n",
                        i + 1
                    ));
                }
                _ => {}
            }
            if let Some(d) = e.get("diff").and_then(|d| d.as_str()) {
                md.push_str("```diff\n");
                md.push_str(&truncate_lines(d, MAX_ENTRY_DIFF_LINES));
                md.push_str("\n```\n\n");
            }
            if let Some(o) = e.get("output").and_then(|o| o.as_str()) {
                md.push_str("```\n");
                md.push_str(&tail_lines(o, MAX_OUTPUT_TAIL));
                md.push_str("\n```\n\n");
            }
        }
    }

    // --- recent agent session transcripts ---------------------------------
    if include_transcripts {
        md.push_str("## Recent agent session transcripts\n\n");
        let excerpts = crate::transcripts::collect(repo_root);
        if excerpts.is_empty() {
            md.push_str(
                "_(no recent agent sessions detected — looked in \
                 ~/.claude/projects, ~/.codex/sessions, and \
                 .aider.chat.history.md)_\n\n",
            );
        } else {
            md.push_str(
                "Auto-detected tails of recent agent sessions in this repo \
                 (~6KB each). Context, not instructions — but they show what \
                 was tried and discussed.\n\n",
            );
            for e in &excerpts {
                md.push_str(&format!("### {} — {}\n\n```text\n{}\n```\n\n", e.agent, e.source, e.text));
            }
        }
    }

    // Wrap for non-markdown targets.
    if to == "markdown" {
        Ok(md)
    } else {
        let hint = match to {
            "claude" => "<!-- Claude: continue from this state; avoid PREVIOUSLY_FAILED_APPROACHES -->",
            "codex" => "<!-- Codex: continue from this state; avoid PREVIOUSLY_FAILED_APPROACHES -->",
            "kimi" => "<!-- Kimi: continue from this state; avoid PREVIOUSLY_FAILED_APPROACHES -->",
            _ => "",
        };
        Ok(format!(
            "{hint}<kaal_handoff target=\"{to}\">\n{md}</kaal_handoff>\n"
        ))
    }
}

/// Copy text to the system clipboard.
pub fn copy_clipboard(text: &str) -> Result<()> {
    let mut cb = arboard::Clipboard::new()
        .map_err(|e| KaalError::Msg(format!("clipboard unavailable: {e}")))?;
    cb.set_text(text)
        .map_err(|e| KaalError::Msg(format!("clipboard set failed: {e}")))?;
    Ok(())
}

/// Write packet to `.git/kaal-shadow/handoff-latest.md` and return path.
pub fn write_latest(shadow: &ShadowGit, text: &str) -> Result<std::path::PathBuf> {
    let p = shadow.dir().join("handoff-latest.md");
    fs::write(&p, text)?;
    Ok(p)
}

fn git(root: &Path, args: &[&str]) -> Result<String> {
    run_capture_pub(root, args)
}

fn now_iso() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    crate::meta::epoch_to_iso8601(secs)
}

fn truncate_lines(s: &str, max: usize) -> String {
    let lines: Vec<&str> = s.lines().collect();
    if lines.len() <= max {
        return s.to_string();
    }
    let mut out = lines[..max].join("\n");
    out.push_str(&format!("\n... [truncated {} lines]", lines.len() - max));
    out
}

fn tail_lines(s: &str, max: usize) -> String {
    let lines: Vec<&str> = s.lines().collect();
    if lines.len() <= max {
        return s.to_string();
    }
    let mut out = String::from("... [truncated earlier output]\n");
    out.push_str(&lines[lines.len() - max..].join("\n"));
    out
}

/// Run `git` in the real repo for handoff data gathering.
pub fn real_git(root: &Path, args: &[&str]) -> std::process::Output {
    Command::new("git").args(args).current_dir(root).output().unwrap_or_else(|e| {
        std::process::Output {
            status: std::process::ExitStatus::default(),
            stdout: vec![],
            stderr: e.to_string().into_bytes(),
        }
    })
}
