# kaal git

**Stop babysitting 4 AI agents that break your repo.**

kaal git is a zero-config **Shadow-Git Time Machine** and **Cross-Agent Context Handoff** engine for developers running AI coding agents — Claude Code, Codex CLI, Cursor, Kimi Code, Aider, and friends — on the same repository.

Native IDE checkpoints only track a single session, pollute your real `git log`, or lose context the moment you switch models mid-task. kaal git gives you a private, isolated timeline of *everything* that happens in your working tree — attributed to the process that did it — and compiles lossless handoff packets so the next agent never repeats a failed approach.

```
$ git status            # your repo: completely untouched, always
$ git log               # your history: completely untouched, always
```

---

## How it works

kaal git never touches `.git/index`, `.git/HEAD`, or your real history. Instead it maintains an isolated bare Git object store at `.git/kaal-shadow/` and drives it with `GIT_DIR` / `GIT_INDEX_FILE` / `GIT_WORK_TREE` plumbing. Every mutation batch becomes an atomic shadow commit whose message is a JSON metadata record: timestamp, attributed agent, changed paths, and `+/-` line stats.

```
 your repo                          .git/kaal-shadow/  (isolated)
┌──────────────────────┐           ┌─────────────────────────────┐
│  working tree        │           │  bare git object store      │
│  ┌────────────────┐  │  notify   │  ┌───────────────────────┐  │
│  │ claude edits   │──┼──────────▶│  │ commit: agent=claude  │  │
│  │ codex edits    │  │ debounce  │  │   files=[a.rs,b.rs]    │  │
│  │ human edits    │  │  250ms    │  │   +42 -18             │  │
│  └────────────────┘  │           │  ├───────────────────────┤  │
│         │            │           │  │ commit: agent=human   │  │
│         ▼            │           │  │   files=[c.rs]        │  │
│   attribution:       │           │  └───────────────────────┘  │
│   sysinfo scan →     │           │  index: private, never       │
│   "claude"/"codex"/  │           │  touches real .git/index     │
│   "human"            │           └─────────────────────────────┘
└──────────────────────┘
```

Because every shadow commit stores the *full* working tree, any snapshot is self-contained: rewinding is just "write these blobs back", and diffs between any two snapshots are always meaningful.

---

## Install

**From crates.io**:

```sh
cargo install kaal-git   # installs the `kaal` binary
```

**Prebuilt binaries** — when release assets are published, download the archive
for your platform from [GitHub Releases](https://github.com/peopleofproduct/kaal/releases)
(macOS Apple Silicon `aarch64-apple-darwin`, macOS Intel `x86_64-apple-darwin`,
Linux `x86_64`/`aarch64` gnu+musl, Windows `x86_64-pc-windows-msvc`), verify it
against `checksums.txt`, and put `kaal` on your `PATH`.

**From source** (requires a Rust toolchain and `git`):

```sh
git clone https://github.com/peopleofproduct/kaal
cd kaal
cargo install --path .
```

## Quickstart

```sh
cd your-repo

kaal watch                 # background timeline recorder (Ctrl+C to stop)
kaal watch --test-cmd "npm test"   # + auto test badge & failure journal
kaal watch --all-worktrees         # watch every git worktree of the repo
kaal watch --daemon                # run detached in background
kaal status                        # is the watcher alive? last snapshot?
kaal watch --stop                  # stop the watcher gracefully
kaal                       # or: interactive TUI timeline scrubber
kaal rewind --steps 3      # go back 3 snapshots
kaal rewind --agent claude # undo ONLY claude's mutations
kaal handoff --clipboard   # packet for the next agent, on your clipboard
kaal handoff --transcripts # + digests of recent agent session logs
kaal run -- cargo test     # run tests; failures feed the handoff packet
kaal blame src/main.rs     # per-file agent timeline ("blame for agents")
kaal gc --keep-days 7      # prune old shadow objects
```

## Commands

| Command | What it does |
|---|---|
| `kaal watch [--test-cmd CMD] [--all-worktrees] [--daemon] [--stop]` | Watches the working tree (debounced ~250ms, respects `.gitignore` + nested `.gitignore` files). Every batch becomes a shadow commit tagged with the attributed agent/process. With `--test-cmd`, the command runs before each snapshot in the primary worktree: snapshots are badged pass/fail, `last-run.json` is updated, and failures are journaled into handoff packets — catching silent breakage while agents work. With `--all-worktrees`, every `git worktree` of the repo is watched; each keeps its own isolated shadow timeline (run `kaal ui`/`rewind`/`handoff` inside the worktree to inspect it). `--daemon` detaches it to the background; `--stop` shuts it down cleanly. A second watcher on the same repo is refused while one is alive. |
| `kaal ui` / kaal git | Interactive ratatui timeline: left pane = snapshots color-coded by agent with `+a -d` stats; right pane = unified diff. Keys: `j/k` scrub, `f` filter by agent, `r` rewind (reversible — a recovery snapshot is taken first), `h` handoff, `q` quit. |
| `kaal rewind --steps N` | Restore the working tree to N snapshots ago. |
| `kaal rewind --agent NAME` | Selectively undo only mutations attributed to `NAME`. Files whose *latest* change came from a human or another agent are never touched. |
| `kaal rewind --to ID` | Restore to an exact snapshot id. |
| `kaal handoff [--to FMT] [--clipboard] [--transcripts]` | Compiles a token-efficient context packet: branch + changed-file summary, `git stash list` (shared-state warning), active diff vs `HEAD`, **`PREVIOUSLY_FAILED_APPROACHES`** (rewound diffs + failing test output), and optionally tail-budgeted digests of detected agent session transcripts (Claude Code, Codex, Aider). `--to claude|codex|kimi|markdown`. |
| `kaal run -- <cmd>` | Runs a command (e.g. tests), streams output, snapshots the result with a pass/fail badge, and journals failures into the handoff packet. Exit code is propagated. |
| `kaal blame <file>` | Per-file agent timeline: every snapshot that touched the file, who made the change, and the line delta — "blame for agents" on uncommitted work. Works on deleted files. |
| `kaal gc [--keep-days N]` | Squashes shadow history older than N days into self-contained snapshots and runs `git gc` inside `.git/kaal-shadow`. |
| `kaal status` | Shows whether a watcher is alive (pid + heartbeat), how many worktrees it covers, the last snapshot, and the last test badge. |

## Attribution

On every mutation batch, kaal git scans live OS processes (`sysinfo`) and attributes the batch to the most likely author: known agents (`claude`, `codex`, `cursor`, `kimi`, `aider`, `gemini`, `copilot`, `cline`, `opencode`, …) score higher when their command line references the repo; otherwise you get `human` (or a generic runtime like `node`/`python`). Attribution is a heuristic — it tells you *which runaway agent* to rewind, not a forensic proof.

## Safety guarantees

- **Zero pollution**: the real `.git/index`, `HEAD`, refs, and history are never opened for writing. Verified by tests: 50 shadow commits leave `git status` and `git log` byte-identical.
- **Reversible rewinds**: every rewind first records a recovery snapshot, so rewinding is itself undoable (`kaal rewind --steps 1` again, or pick any point in the TUI).
- **No lockfiles on Ctrl+C**: `watch` flushes a final snapshot on SIGINT/SIGTERM; the private shadow index lock is cleared on startup if a previous process died mid-write.
- **Ignored files stay ignored**: `.gitignore`, `.git/`, and `info/exclude` are respected — `node_modules`, `target/`, build output never enter the timeline.

## Documentation

New here? Start with **[docs/GETTING-STARTED.md](docs/GETTING-STARTED.md)** — install to first rewind in ~5 minutes.

- **[docs/COMMANDS.md](docs/COMMANDS.md)** — every command and flag, with copy-paste examples
- **[docs/USE-CASES.md](docs/USE-CASES.md)** — real scenarios: runaway agents, model switching, multi-agent repos, audits
- **[docs/HOW-IT-WORKS.md](docs/HOW-IT-WORKS.md)** — the friendly technical tour (architecture, snapshot lifecycle, rewind protocol)
- **[docs/FAQ.md](docs/FAQ.md)** — plain answers to the questions everyone asks

## Development

```sh
cargo test          # 29 tests: shadow isolation, selective rewind, handoff packets, worktrees, daemon lifecycle, CLI e2e
cargo build --release
```

Layout: `src/shadow_git.rs` (isolated object store), `src/watcher.rs` (notify + debounce), `src/attribution.rs` (process scan), `src/handoff.rs` (packet compiler + journal), `src/commands.rs` (CLI ops), `src/tui.rs` (ratatui UI).

## License

Apache-2.0 — see [LICENSE](LICENSE).
