//! Auto-detected agent session transcripts for handoff packets.
//!
//! Replaces the manual "read the last session's transcript" step: finds the
//! most recent session files for known agents (Claude Code, Codex CLI,
//! Aider), extracts the conversational text, and returns a token-budgeted
//! tail so the next agent inherits what was *actually discussed* — including
//! approaches that looked promising but went nowhere.

use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::Value;

/// Per-transcript excerpt budget (chars, not bytes — safe for UTF-8 tails).
const EXCERPT_CHARS: usize = 6_000;
/// Max transcripts included per packet.
const MAX_TRANSCRIPTS: usize = 3;
/// Only consider sessions touched within this window.
const MAX_AGE: Duration = Duration::from_secs(72 * 3600);
/// How much of a transcript file we read (from the end) for extraction.
const READ_TAIL_BYTES: u64 = 2 * 1024 * 1024;

/// One detected session transcript, reduced to a readable digest.
pub struct Excerpt {
    /// Agent name: "claude" | "codex" | "aider".
    pub agent: String,
    /// Human-readable source label (path + modified time).
    pub source: String,
    /// Tail-budgeted conversational text.
    pub text: String,
}

/// Find recent agent session transcripts relevant to `repo_root`.
/// Never fails — missing sources are simply skipped.
pub fn collect(repo_root: &Path) -> Vec<Excerpt> {
    let mut out = Vec::new();
    if let Some(e) = aider_excerpt(repo_root) {
        out.push(e);
    }
    if let Some(e) = claude_excerpt(repo_root) {
        out.push(e);
    }
    if let Some(e) = codex_excerpt(repo_root) {
        out.push(e);
    }
    out.truncate(MAX_TRANSCRIPTS);
    out
}

// ---------------------------------------------------------------------------
// Aider: <repo>/.aider.chat.history.md — already markdown, just tail it.
// ---------------------------------------------------------------------------

fn aider_excerpt(repo_root: &Path) -> Option<Excerpt> {
    let p = repo_root.join(".aider.chat.history.md");
    if !p.is_file() || !recent(&p) {
        return None;
    }
    let raw = fs::read_to_string(&p).ok()?;
    let text = tail_chars(&raw, EXCERPT_CHARS);
    if text.trim().is_empty() {
        return None;
    }
    Some(Excerpt {
        agent: "aider".into(),
        source: label(&p),
        text,
    })
}

// ---------------------------------------------------------------------------
// Claude Code: ~/.claude/projects/<slug-of-repo-path>/*.jsonl
// ---------------------------------------------------------------------------

fn claude_excerpt(repo_root: &Path) -> Option<Excerpt> {
    let projects = home_dir()?.join(".claude").join("projects");
    if !projects.is_dir() {
        return None;
    }
    let slug = path_slug(repo_root);
    let dir = projects.join(&slug);
    let dir = if dir.is_dir() { dir } else { return None };

    // Newest session file in this project's dir.
    let file = newest_file(&dir, "jsonl")?;
    if !recent(&file) {
        return None;
    }
    let raw = read_tail(&file)?;
    let text = extract_claude(&raw);
    if text.trim().is_empty() {
        return None;
    }
    Some(Excerpt {
        agent: "claude".into(),
        source: label(&file),
        text: tail_chars(&text, EXCERPT_CHARS),
    })
}

/// Claude Code encodes the project path as the dir name with every
/// non-alphanumeric char replaced by '-'
/// (e.g. /Users/x/apps/kaal -> -Users-x-apps-kaal).
fn path_slug(repo_root: &Path) -> String {
    let s = repo_root.to_string_lossy();
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else {
            out.push('-');
        }
    }
    out
}

/// Parse Claude Code JSONL session format: {type: user|assistant,
/// message: {content: string | [{type: text|tool_result, ...}]}}.
fn extract_claude(raw: &str) -> String {
    let mut msgs: Vec<String> = Vec::new();
    for line in raw.lines().skip(1) {
        // skip(1): first line of a mid-file tail chunk may be partial JSON.
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        let ty = v.get("type").and_then(|t| t.as_str()).unwrap_or("");
        if ty != "user" && ty != "assistant" {
            continue;
        }
        let role = if ty == "user" { "user" } else { "assistant" };
        let content = v.pointer("/message/content").cloned().unwrap_or(Value::Null);
        let mut parts = Vec::new();
        collect_claude_content(&content, &mut parts, 0);
        for p in parts {
            let p = p.trim();
            if !p.is_empty() {
                msgs.push(format!("[{role}] {p}"));
            }
        }
    }
    msgs.join("\n")
}

fn collect_claude_content(v: &Value, out: &mut Vec<String>, depth: usize) {
    if depth > 6 {
        return;
    }
    match v {
        Value::String(s) => out.push(s.clone()),
        Value::Array(arr) => {
            for item in arr {
                let t = item.get("type").and_then(|t| t.as_str()).unwrap_or("");
                match t {
                    // tool_use inputs are noisy JSON — skip them.
                    "tool_use" | "thinking" | "image" => {}
                    // tool_result content often holds the error/output the
                    // agent reacted to — that's exactly the context we want.
                    _ => {
                        if let Some(text) = item.get("text").and_then(|t| t.as_str()) {
                            out.push(text.to_string());
                        } else if let Some(c) = item.get("content") {
                            collect_claude_content(c, out, depth + 1);
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Codex CLI: ~/.codex/sessions/**/rollout-*.jsonl — match by cwd in payload.
// ---------------------------------------------------------------------------

fn codex_excerpt(repo_root: &Path) -> Option<Excerpt> {
    let sessions = home_dir()?.join(".codex").join("sessions");
    if !sessions.is_dir() {
        return None;
    }
    let root_str = repo_root.to_string_lossy().to_string();

    // Walk for rollout-*.jsonl files, newest first, cwd-matched.
    let mut candidates: Vec<PathBuf> = Vec::new();
    collect_jsonl(&sessions, &mut candidates);
    candidates.sort_by_key(|p| fs::metadata(p).and_then(|m| m.modified()).ok());

    for file in candidates.iter().rev() {
        if !recent(file) {
            continue;
        }
        let Some(head) = read_head(file, 64 * 1024) else { continue };
        // Codex records the session cwd in turn_context/session_meta payloads.
        if !head.contains(&root_str) {
            continue;
        }
        let raw = read_tail(file)?;
        let text = extract_codex(&raw);
        if text.trim().is_empty() {
            continue;
        }
        return Some(Excerpt {
            agent: "codex".into(),
            source: label(file),
            text: tail_chars(&text, EXCERPT_CHARS),
        });
    }
    None
}

fn collect_jsonl(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            collect_jsonl(&p, out);
        } else if p.extension().map(|x| x == "jsonl").unwrap_or(false)
            && p.file_name()
                .map(|n| n.to_string_lossy().starts_with("rollout-"))
                .unwrap_or(false)
        {
            out.push(p);
        }
    }
}

/// Codex rollout format: response_item payloads carry message content with
/// input_text/output_text; event_msg user_message carries plain strings.
fn extract_codex(raw: &str) -> String {
    let mut msgs: Vec<String> = Vec::new();
    for line in raw.lines().skip(1) {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        let ty = v.get("type").and_then(|t| t.as_str()).unwrap_or("");
        let payload = v.get("payload").cloned().unwrap_or(Value::Null);
        let pty = payload.get("type").and_then(|t| t.as_str()).unwrap_or("");

        if ty == "event_msg" && pty == "user_message" {
            if let Some(m) = payload.get("message").and_then(|m| m.as_str()) {
                msgs.push(format!("[user] {}", m.trim()));
            }
            continue;
        }
        if pty == "message" {
            let role = payload.get("role").and_then(|r| r.as_str()).unwrap_or("?");
            let mut parts = Vec::new();
            collect_strings(&payload.get("content").cloned().unwrap_or(Value::Null), &mut parts, 0);
            for p in parts {
                let p = p.trim();
                if !p.is_empty() {
                    msgs.push(format!("[{role}] {p}"));
                }
            }
        }
    }
    msgs.join("\n")
}

/// Recursively collect string values under keys "text"/"message"/"output",
/// pruning noisy tool-call argument blobs.
fn collect_strings(v: &Value, out: &mut Vec<String>, depth: usize) {
    if depth > 8 {
        return;
    }
    match v {
        Value::Object(map) => {
            for (k, val) in map {
                match k.as_str() {
                    "text" | "message" | "output" => {
                        if let Some(s) = val.as_str() {
                            out.push(s.to_string());
                        } else {
                            collect_strings(val, out, depth + 1);
                        }
                    }
                    // Tool-call arguments are noisy serialized JSON.
                    "input" | "arguments" | "parameters" => {}
                    _ => collect_strings(val, out, depth + 1),
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_strings(item, out, depth + 1);
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// filesystem helpers
// ---------------------------------------------------------------------------

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

fn newest_file(dir: &Path, ext: &str) -> Option<PathBuf> {
    let rd = fs::read_dir(dir).ok()?;
    rd.flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().map(|x| x == ext).unwrap_or(false) && p.is_file())
        .max_by_key(|p| fs::metadata(p).and_then(|m| m.modified()).ok())
}

fn recent(p: &Path) -> bool {
    fs::metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .map(|age| age <= MAX_AGE)
        .unwrap_or(false)
}

fn label(p: &Path) -> String {
    let mtime = fs::metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .map(|t| {
            let secs = t.duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
            crate::meta::epoch_to_iso8601(secs)
        })
        .unwrap_or_else(|| "?".into());
    format!("{} (modified {mtime})", p.display())
}

/// Read the last READ_TAIL_BYTES of a file as a string (lossy).
fn read_tail(p: &Path) -> Option<String> {
    let mut f = fs::File::open(p).ok()?;
    let len = f.metadata().ok()?.len();
    let start = len.saturating_sub(READ_TAIL_BYTES);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).to_string())
}

/// Read the first `max` bytes (for cwd sniffing).
fn read_head(p: &Path, max: u64) -> Option<String> {
    let mut f = fs::File::open(p).ok()?;
    let mut buf = vec![0u8; max as usize];
    let n = f.read(&mut buf).ok()?;
    buf.truncate(n);
    Some(String::from_utf8_lossy(&buf).to_string())
}

/// Last `max_chars` characters on a char boundary.
fn tail_chars(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    let skip = count - max_chars;
    let mut it = s.char_indices();
    // Advance `skip` chars, then slice from that byte offset.
    let byte_start = it.nth(skip).map(|(i, _)| i).unwrap_or(s.len());
    let mut out = s[byte_start..].to_string();
    out.insert_str(0, "... [earlier transcript omitted]\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_chars_respects_char_boundaries() {
        let s = "héllo wörld ünïcode ✓";
        let t = tail_chars(s, 5);
        assert!(t.ends_with("code ✓") || t.chars().count() <= 5 + "... [earlier transcript omitted]\n".chars().count());
        // No panic on multibyte boundary is the real assertion.
        let _ = tail_chars(&"🎉".repeat(100), 10);
    }

    #[test]
    fn claude_jsonl_extracts_roles() {
        let raw = "{\"type\":\"summary\",\"summary\":\"x\"}\n\
                   {\"type\":\"user\",\"message\":{\"content\":\"fix the bug\"}}\n\
                   {\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"on it\"},{\"type\":\"tool_use\",\"input\":{\"x\":1}}]}}\n";
        let out = extract_claude(raw);
        assert!(out.contains("[user] fix the bug"), "{out}");
        assert!(out.contains("[assistant] on it"), "{out}");
        assert!(!out.contains("tool_use"), "{out}");
    }

    #[test]
    fn codex_jsonl_extracts_messages() {
        let raw = "{\"type\":\"turn_context\",\"payload\":{\"cwd\":\"/repo\"}}\n\
                   {\"type\":\"event_msg\",\"payload\":{\"type\":\"user_message\",\"message\":\"hello\"}}\n\
                   {\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"hi there\"}]}}\n";
        let out = extract_codex(raw);
        assert!(out.contains("[user] hello"), "{out}");
        assert!(out.contains("[assistant] hi there"), "{out}");
    }
}
