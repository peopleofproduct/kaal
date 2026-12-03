//! clap CLI definitions.

use clap::{Args, Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(name = "kaal", version, about = "Shadow-Git Time Machine and Cross-Agent Context Handoff")]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Args)]
pub struct RewindArgs {
    /// Steps back from HEAD (e.g. --steps 3).
    #[arg(long, conflicts_with_all = ["agent", "to"])]
    pub steps: Option<usize>,
    /// Selectively undo mutations attributed to this agent.
    #[arg(long, conflicts_with_all = ["steps", "to"])]
    pub agent: Option<String>,
    /// Rewind to a specific snapshot id (sha or prefix).
    #[arg(long)]
    pub to: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Watch the working tree and create shadow snapshots on every change.
    Watch {
        /// Shell command run before each snapshot (e.g. --test-cmd "cargo test").
        /// Snapshots are badged pass/fail and failures are journaled into
        /// handoff packets — catches silent breakage while agents work.
        /// With --all-worktrees it runs in the primary worktree only.
        #[arg(long)]
        test_cmd: Option<String>,
        /// Watch every git worktree of this repo, not just the current one.
        /// Each worktree keeps its own isolated shadow timeline.
        #[arg(long)]
        all_worktrees: bool,
        /// Run the watcher detached in the background (logs to
        /// .git/kaal-shadow/watch.log). Check with `kaal status`.
        #[arg(long, conflicts_with = "stop")]
        daemon: bool,
        /// Stop the running watcher for this repo (sends SIGTERM; the
        /// watcher flushes a final snapshot and exits cleanly).
        #[arg(long, conflicts_with = "daemon")]
        stop: bool,
    },

    /// Show whether a watcher is running for this repo, plus snapshot stats.
    Status,

    /// Interactive timeline scrubber (also the default when run with no args).
    Ui,

    /// Rewind the working tree to a prior snapshot.
    Rewind(RewindArgs),

    /// Compile a context handoff packet for another agent.
    Handoff {
        /// Target agent/format: markdown | claude | codex | kimi.
        #[arg(long, default_value = "markdown")]
        to: String,
        /// Also copy the packet to the system clipboard.
        #[arg(long)]
        clipboard: bool,
        /// Append tail-budgeted digests of detected agent session
        /// transcripts (Claude Code, Codex, Aider) to the packet.
        #[arg(long)]
        transcripts: bool,
    },

    /// Per-file agent timeline ("blame for agents"): which snapshots touched
    /// a file, by whom, with line deltas.
    Blame {
        /// Repo-relative path (absolute paths under the repo root also work).
        file: String,
    },

    /// Prune old shadow objects and gc the shadow store.
    Gc {
        /// Drop snapshots older than this many days.
        #[arg(long)]
        keep_days: Option<u64>,
    },

    /// Run a command (usually tests), capture output, and snapshot the result.
    Run {
        /// The command and its arguments, after `--`.
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        cmd: Vec<String>,
    },
}
