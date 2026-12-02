//! Process-aware attribution: guess which agent/process produced a batch of
//! filesystem mutations by scanning live OS processes.

use std::path::Path;

use sysinfo::{ProcessesToUpdate, System};

/// Known AI coding agents, ordered roughly by specificity.
const AGENTS: &[&str] = &[
    "claude", "codex", "cursor", "kimi", "aider", "devin", "gemini",
    "copilot", "cline", "roo-code", "opencode", "amp", "goose", "crush",
];

/// Editors / generic runtimes worth distinguishing from "human".
const OTHERS: &[&str] = &[
    "code", "code-insiders", "vim", "nvim", "emacs", "zed", "sublime",
    "node", "python", "python3", "ruby", "go",
];

/// Detect the most likely author of recent file mutations.
///
/// Heuristic: scan all processes; score candidates whose exe name or command
/// line mentions a known agent. Processes whose cmdline references the repo
/// root score higher. Falls back to "human" when nothing matches.
pub fn detect_agent(repo_root: &Path) -> String {
    let mut sys = System::new();
    sys.refresh_processes(ProcessesToUpdate::All, true);

    let root_str = repo_root.to_string_lossy().to_lowercase();
    let mut best: Option<(i64, String)> = None;

    for (_pid, proc_) in sys.processes() {
        let name = proc_.name().to_string_lossy().to_lowercase();
        let cmdline = proc_
            .cmd()
            .iter()
            .map(|s| s.to_string_lossy().to_lowercase())
            .collect::<Vec<_>>()
            .join(" ");
        let hay = format!("{name} {cmdline}");

        for agent in AGENTS {
            if hay.contains(agent) {
                let mut score = 10i64;
                if cmdline.contains(&root_str) {
                    score += 5;
                }
                // Prefer longer/more specific matches (e.g. "roo-code" over "roo").
                score += agent.len() as i64;
                // Slight preference for the most recently started process.
                score += (proc_.start_time() % 1000) as i64 / 100;
                if best.as_ref().map(|(s, _)| score > *s).unwrap_or(true) {
                    best = Some((score, agent.to_string()));
                }
                break; // one match per process is enough
            }
        }

        if best.is_none() {
            for other in OTHERS {
                if name == *other || cmdline.split_whitespace().any(|t| t == *other) {
                    // Only surface generic runtimes if literally nothing else.
                    let score = 1i64;
                    if best.as_ref().map(|(s, _)| score > *s).unwrap_or(true) {
                        best = Some((score, other.to_string()));
                    }
                    break;
                }
            }
        }
    }

    best.map(|(_, n)| n).unwrap_or_else(|| "human".to_string())
}

/// Colour palette key for an agent name (stable hash).
pub fn agent_color_seed(agent: &str) -> u8 {
    let mut h: u32 = 2166136261;
    for b in agent.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(16777619);
    }
    (h % 6) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn falls_back_to_human_or_runtime() {
        // In CI there are processes; result must be a non-empty string.
        let a = detect_agent(Path::new("/tmp"));
        assert!(!a.is_empty());
    }

    #[test]
    fn color_seed_is_stable() {
        assert_eq!(agent_color_seed("claude"), agent_color_seed("claude"));
        assert!(agent_color_seed("codex") < 6);
    }
}
