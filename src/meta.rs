//! Shared metadata types.

use serde::{Deserialize, Serialize};

/// Metadata attached to every shadow commit. Serialized as the commit message.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotMeta {
    /// Commit SHA (filled in after commit creation; absent in the stored message).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// RFC3339-ish timestamp.
    pub ts: String,
    /// Attributed agent / process name (claude, codex, human, ...).
    pub agent: String,
    /// Repo-relative paths changed in this snapshot.
    #[serde(default)]
    pub files: Vec<String>,
    /// Line delta stats: (added, deleted).
    #[serde(default)]
    pub added: u64,
    #[serde(default)]
    pub deleted: u64,
    /// Optional test status badge, e.g. "pass" / "fail".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_status: Option<String>,
    /// What produced this snapshot: "watch" | "rewind" | "run" | "manual".
    #[serde(default)]
    pub kind: String,
    /// Free-form note (e.g. rewind target).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl SnapshotMeta {
    pub fn new(agent: impl Into<String>, kind: impl Into<String>) -> Self {
        SnapshotMeta {
            id: None,
            ts: chrono_lite_now(),
            agent: agent.into(),
            files: Vec::new(),
            added: 0,
            deleted: 0,
            test_status: None,
            kind: kind.into(),
            note: None,
        }
    }
}

/// A snapshot as returned by `git log` (id + parsed metadata).
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub id: String,
    pub meta: SnapshotMeta,
}

fn chrono_lite_now() -> String {
    // Seconds since epoch formatted as ISO-8601 UTC without extra deps.
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    epoch_to_iso8601(secs)
}

/// Minimal civil-from-days conversion (Howard Hinnant's algorithm).
pub fn epoch_to_iso8601(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if mo <= 2 { y + 1 } else { y };

    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}
