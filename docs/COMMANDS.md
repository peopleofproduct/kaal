# kaal git Command Reference

Every command, every flag, with examples you can copy and paste. Run `kaal --help` or `kaal <command> --help` any time for the built-in version of this.

---

## `kaal watch` — the recorder

Starts watching your project and records a private snapshot every time files change.

```sh
kaal watch
```

**What it does:**

- Watches your whole project folder recursively.
- Waits for a ~250ms quiet period after the last change, then bundles everything into **one** snapshot (so saving a file 10 times quickly = 1 snapshot, not 10).
- Respects `.gitignore` — including `.gitignore` files in subfolders like `frontend/.gitignore` — so `node_modules`, `target/`, build output, etc. never get recorded.
- Tries to work out *which program* made the change (Claude, Codex, Cursor, Kimi, Aider, your editor, or just "human") and tags the snapshot with it.
- If you ran `kaal run -- <tests>` recently and it failed, the snapshot gets a `fail` badge.

**Auto-testing while you watch** — `kaal watch --test-cmd "<shell command>"` runs your test command *before every snapshot*:

```sh
kaal watch --test-cmd "cargo test"
kaal watch --test-cmd "npm test"
kaal watch --test-cmd "pytest -x"
kaal watch --test-cmd "dbt build"        # data teams: catch silent model drift
```

Each snapshot is badged `pass`/`fail`, `last-run.json` is updated (so the TUI badge works too), and **every failure is journaled into the handoff packet** — so if an agent breaks the build at 2am and you hand off in the morning, the next agent sees exactly what failed and why. On failure, the last ~8 lines of output print to the terminal so you notice immediately.

Trade-off: the command runs on *every* debounced change batch, so pick something reasonably fast. It's the answer to "the agent said it was done but tests were silently broken".

**Multiple worktrees** — if your agents each get their own `git worktree` (the isolation pattern a lot of teams use), one watcher can cover them all:

```sh
kaal watch --all-worktrees
```

- Discovers every worktree via `git worktree list` and watches them all from one process.
- Each worktree gets its **own isolated shadow timeline** — snapshots from the `feat` worktree can never collide with `main`'s, because each worktree's shadow store lives in its own git dir (`.git/worktrees/<name>/`).
- Snapshots from linked worktrees are tagged `worktree:<name>` in their metadata.
- `--test-cmd` runs in the **primary** worktree only (the one you launched `kaal` from).
- To inspect a worktree's timeline, `cd` into it and run `kaal ui` / `kaal rewind` / `kaal handoff` as usual — every command works per-worktree.

**Run it in the background** — the watcher is designed to be always-on, so you don't have to babysit a terminal:

```sh
kaal watch --daemon        # detached background process
kaal status                # is it alive? pid, heartbeat, last snapshot, test badge
kaal watch --stop          # graceful stop (SIGINT — final snapshot is flushed)
```

- The daemon survives your terminal closing (it's `setsid`-detached on Unix, a detached process on Windows) and logs to `.git/kaal-shadow/watch.log`.
- Liveness is a **heartbeat**: the watcher refreshes `watch.pid` every ~2s. `kaal status` cross-checks the pid against the process table, so it can't be fooled by a stale file — and a crashed watcher never blocks a new `kaal watch` for more than a few seconds.
- Starting a second watcher on the same repo is **refused** while one is alive — no more silent double-watchers fighting over the shadow index.
- `--daemon` combines with the other flags: `kaal watch --daemon --all-worktrees --test-cmd "npm test"`.

**Good to know:**

- In the foreground, `Ctrl+C` stops it cleanly and saves a final snapshot — nothing is lost.
- Snapshots live in `.git/kaal-shadow/` inside your repo's `.git` folder. They're invisible to `git status` and `git log`.

---

## `kaal` / `kaal ui` — the timeline

Opens the interactive time machine.

```sh
kaal        # same as:
kaal ui
```

**Layout:**

- **Left pane — timeline.** Every snapshot, newest first. Each row shows the time, the attributed agent (color-coded), `+added -deleted` stats, and the snapshot kind.
- **Right pane — diff.** The unified diff for the selected snapshot, with additions in green and deletions in red.

**Keys:**

| Key | Action |
|---|---|
| `j` / `k`, `↑` / `↓` | Scrub through time |
| `f` | Filter by agent — type e.g. `claude` + Enter. `Esc` cancels. |
| `r` | **Rewind** the working tree to the selected snapshot |
| `h` | **Handoff** — build a context packet, copy to clipboard |
| `q` / `Esc` | Quit |

**About `r` (rewind):** before rewinding, kaal git silently takes a "recovery" snapshot of the current state. So a rewind is itself undoable — scrub back or `kaal rewind --steps 1` to go forward again.

---

## `kaal rewind` — undo from the command line

Three ways to rewind, pick one:

### Go back N snapshots

```sh
kaal rewind --steps 3
```

Restores your files to how they were 3 snapshots ago.

### Undo only one agent's work

```sh
kaal rewind --agent claude
kaal rewind --agent codex
```

This is the killer feature. It only reverts files whose **latest** change was made by that agent. If a human (or another agent) touched the same file afterwards, that file is left alone — kaal git never clobbers work it can't attribute to the target agent.

### Go to an exact snapshot

```sh
kaal rewind --to a1b2c3d4
```

Use the short ID shown in `kaal ui`, or any prefix Git understands.

**Output** tells you how many files were restored and the ID of the new post-rewind snapshot.

---

## `kaal handoff` — pass context to the next agent

Builds a ready-to-paste context packet for another AI agent.

```sh
kaal handoff                    # prints markdown to stdout
kaal handoff --to claude        # wrapped for Claude
kaal handoff --to codex         # wrapped for Codex
kaal handoff --to kimi          # wrapped for Kimi
kaal handoff --clipboard        # copies to clipboard instead of printing
kaal handoff --transcripts      # + recent agent session digests (see below)
```

**What's inside the packet:**

1. **Repo state** — current branch and a summary of changed files.
2. **Git stashes** — `git stash list` output (when non-empty). Stashes are shared across agents *and* worktrees, so the next agent can see WIP that isn't yours before re-doing or popping it.
3. **Active diff** — your uncommitted changes vs the last real commit (truncated to keep it token-efficient).
4. **`PREVIOUSLY_FAILED_APPROACHES`** — this is the important part. It lists:
   - diffs of things you (or an agent) tried and then **rewound** — so the next model doesn't retry the same dead end,
   - output from **failing test runs** recorded via `kaal run` or `kaal watch --test-cmd` — including the error text.
5. **Recent agent session transcripts** *(only with `--transcripts`)* — auto-detected tails (~6KB each, max 3) of the most recent sessions for this repo:
   - **Claude Code** — newest `.jsonl` session under `~/.claude/projects/<this-repo>/`
   - **Codex CLI** — newest `rollout-*.jsonl` under `~/.codex/sessions/` whose recorded working directory matches this repo
   - **Aider** — `.aider.chat.history.md` in the repo root

   Tool-call arguments and JSON noise are stripped; you get the actual conversation — what was asked, what was tried, what failed. This is the "the note is the summary, the transcript is the record" problem solved automatically: no more manually pasting session logs into the next agent's prompt.

**Typical workflow:** Claude gets stuck → you rewind its bad attempt → `kaal handoff --to codex --clipboard --transcripts` → paste into Codex → Codex sees the diff, the dead ends, *and* what you two discussed before it went off the rails.

The packet is also saved to `.git/kaal-shadow/handoff-latest.md` every time.

---

## `kaal run -- <command>` — run tests with memory

```sh
kaal run -- cargo test
kaal run -- npm test
kaal run -- pytest
kaal run -- make check
```

What it does:

1. Runs your command and streams its output like normal.
2. Passes through the exit code, so it works in scripts: `kaal run -- cargo test || echo "tests failed"`.
3. Takes a snapshot tagged with a `pass`/`fail` badge.
4. **If it fails**, the output tail is journaled into the handoff packet — so the next agent sees the actual error, not just "tests failed".

This is optional but recommended — it's what feeds `PREVIOUSLY_FAILED_APPROACHES` with real failure output.

---

## `kaal blame <file>` — who touched this file?

```sh
kaal blame src/auth.ts
kaal blame ./README.md
kaal blame /absolute/path/inside/repo/file.txt   # works too
```

Shows the per-file agent timeline — every shadow snapshot that touched the file, oldest first:

```
blame for src/auth.ts — 4 snapshot(s) touched it
timestamp             agent      kind           +       -  commit
2026-12-03T07:11:21Z  claude     run           +12     -3  1bd20cad
2026-12-03T08:02:44Z  human      watch          +2     -0  44aa9910

last touched by human (watch) at 2026-12-03T08:02:44Z
```

This is "blame for agents": instead of `git blame` (which needs commits), it reads the shadow timeline — so it works on uncommitted work and answers "which agent should I ask about this change?" or "is it safe to keep this file's current state?".

Works on deleted files too — blame reads snapshot history, not the working tree.

---

## `kaal gc` — clean up old snapshots

```sh
kaal gc                      # just repack/prune the shadow store
kaal gc --keep-days 7        # also drop snapshots older than 7 days
```

Shadow snapshots share Git objects, so disk usage stays small — but if you've been running `kaal watch` for months, `gc` keeps things tidy. Old snapshots are squashed safely; recent ones are untouched.

---

## Exit codes & scripting

| Situation | Result |
|---|---|
| `kaal run -- false` | exits `1` (the child's code) |
| `kaal run -- sh -c 'exit 3'` | exits `3` |
| Any other command error | prints `kaal: error: ...` to stderr, exits `1` |
| Not inside a git repo | `kaal: error: not inside a git repository...` |

---

## Environment variables

| Variable | Effect |
|---|---|
| `KAAL_WATCH_DEBUG=1` | `kaal watch` prints every raw filesystem event — useful when reporting watcher issues |
