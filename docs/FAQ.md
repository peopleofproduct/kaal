# Frequently Asked Questions

Plain answers to the questions people actually ask. If yours isn't here, [open an issue](https://github.com/peopleofproduct/kaal/issues) — we read them all.

---

## Basics

### Do I need to be a Git expert to use kaal git?

No. If you can run `git init` and `git commit`, you can use kaal git. The mental model is just "a time machine for your files that lives next to Git but doesn't touch it."

### Does kaal git replace Git?

No — and it shouldn't. Git is for *committed* history: branches, reviews, releases. kaal git is for the *uncommitted* chaos in between: agent edits, half-finished refactors, experimental changes you might want to undo. They complement each other.

### Will kaal git slow down my editor or build tools?

Barely. The watcher debounces events into ~4 snapshots per second *maximum*, and only when files actually change. Each snapshot is a `git add` + commit on a private index — typically tens of milliseconds. If you're doing heavy builds (`cargo build`, `npm install`), those generate lots of events but kaal git ignores gitignored output anyway.

### Does it work on Windows / Mac / Linux?

Yes. Prebuilt binaries for macOS (Intel + Apple Silicon), Linux (x86_64 + ARM64, glibc + musl), and Windows x86_64. kaal git shells out to your system `git`, so you need Git installed — which you already do if you're using this.

---

## Safety & privacy

### Can kaal git break my repo or lose my work?

kaal git is designed so the answer is "no," and here's why:

- It **never writes** to `.git/index`, `.git/HEAD`, or your real history. There's a test proving 50 snapshots leave `git status` and `git log` bit-identical.
- Every rewind first takes a recovery snapshot, so even a mistaken rewind is undoable.
- Worst case: `rm -rf .git/kaal-shadow` and you're exactly where you started — your real repo is untouched.

The only files kaal git writes in your project are inside `.git/kaal-shadow/` — invisible to Git and to your editor's file tree.

### Does anything get sent over the network?

No. kaal git is 100% local. No telemetry, no accounts, no phone-home, no update checker. What happens in your repo stays in your repo.

### Is my code safe in `.git/kaal-shadow`?

It's stored as standard Git objects inside your own `.git` folder — same security model as your existing commits. If your repo is private, your snapshots are private. If you push `.git` somewhere (you shouldn't), they'd go with it — same as everything else in `.git`.

### What if two `kaal watch` processes run at once?

They can't — starting a second watcher on the same repo is refused while one is alive (the first one's heartbeat is fresh). If you somehow end up with two (e.g. one was `kill -9`'d seconds ago), Git's `index.lock` still prevents corruption. Check `kaal status` to see what's running.

### Can the watcher run in the background?

Yes — `kaal watch --daemon` detaches it (survives terminal close; logs to `.git/kaal-shadow/watch.log`). `kaal status` shows whether it's alive via a heartbeat pidfile, and `kaal watch --stop` shuts it down gracefully with a final snapshot. It deliberately does *not* install OS services (launchd/systemd) — you control the lifecycle.

### Does it work with `git worktree`?

Yes — each worktree gets its own isolated shadow timeline automatically, because a linked worktree's git dir (`.git/worktrees/<name>`) is separate from the main `.git`. Run `kaal watch --all-worktrees` once to cover every worktree from a single process; then `cd` into any worktree and use `kaal ui` / `rewind` / `handoff` / `blame` as usual. Note: removing a worktree (`git worktree remove`) deletes its shadow history along with its git dir.

---

## How attribution works

### How does kaal git know which agent made a change?

It scans running OS processes when a batch of file changes flushes. It looks for known agent process names (`claude`, `codex`, `cursor`, `kimi`, `aider`, etc.) and checks if their command line references your project folder. Best match wins; if nothing matches, it's tagged `human`.

### What if I have Claude AND Codex running?

kaal git picks the most likely candidate — the one whose command line mentions your repo, with ties broken toward the more recently started process. It's a heuristic, not a guarantee. For ambiguous cases, use `kaal rewind --steps N` or `--to <id>` for precise control instead of `--agent`.

### What about changes I make in my editor?

Tagged as `human` (or the editor's process name if it matches — `code`, `vim`, `cursor`, etc.). Your manual edits and agent edits are distinguishable in the timeline by color.

### Can I lie to kaal git about attribution?

There's no config for it — attribution is automatic. If it's wrong often in your setup, [open an issue](https://github.com/peopleofproduct/kaal/issues) with your process list (`ps aux | grep -E "claude|codex|cursor"`) and we'll improve the heuristics.

---

## Rewinding

### What's the difference between `--steps`, `--agent`, and `--to`?

- `--steps N` — "go back N snapshots in time." Simple, predictable.
- `--agent NAME` — "undo only what NAME did." File-granular and safe: files touched by others after NAME's last change are left alone.
- `--to ID` — "restore this exact snapshot." Use IDs from `kaal ui`.

### Is rewind destructive?

It modifies your working tree files, yes — but non-destructively:

1. A recovery snapshot is taken first (you can undo the rewind).
2. Only files that differ between the target and current state are touched.
3. Ignored files (`node_modules`, build output) are never affected.
4. If a file was created after the target snapshot, it gets deleted — that's what "rewind" means. The recovery snapshot has it if you need it back.

### Can I rewind just ONE file?

Not directly in v1 — rewind works at snapshot granularity. But `kaal ui` shows per-snapshot diffs, so you can see exactly which snapshot touched the file you care about, rewind to just before it, and accept the collateral. A `--file` flag is on the roadmap.

### What happens to uncommitted changes I want to keep?

If they're in snapshots *after* your rewind target, rewinding removes them — but they're preserved in those later snapshots. You can rewind forward again (`--steps 1` after a rewind goes forward) or restore individual files from `kaal ui`.

---

## Handoffs

### What's actually in a handoff packet?

Three things by default: your current branch + changed-file summary, any `git stash list` entries (stashes are shared across agents and worktrees — the next agent should see WIP that isn't theirs), the active uncommitted diff vs `HEAD`, and `PREVIOUSLY_FAILED_APPROACHES` — diffs of rewound attempts plus failing test output from `kaal run` / `kaal watch --test-cmd`. With `--transcripts` it also appends tail-budgeted digests (~6KB each, max 3) of detected agent session logs — Claude Code, Codex, and Aider sessions for this repo. It's designed to be pasted directly into another agent's prompt.

### Which agents does `--to` support?

`markdown` (default, plain), `claude`, `codex`, `kimi`. The agent-specific versions just wrap the same markdown in XML-ish tags with a hint comment — the content is identical. If your agent isn't listed, `markdown` works fine everywhere.

### What does `--transcripts` read, and is it safe?

It's **opt-in** (off by default) and **local-only** — nothing is uploaded anywhere; the packet is just text you paste wherever you want. It reads the most recent session file for this repo from `~/.claude/projects/<repo>/`, `~/.codex/sessions/` (matched by recorded working directory), and `.aider.chat.history.md`. Only conversational text is extracted — tool-call arguments and raw JSON are stripped — and each excerpt is capped at ~6KB. If a transcript contains secrets you pasted into a chat, they'll be in the excerpt too, so skim before sharing the packet.

### Does the packet leak my whole codebase?

No — it's token-efficient by design. The active diff is truncated (~400 lines), each failed-approach entry is capped (~150 lines diff + ~120 lines output), only the last few journal entries are included, and `--transcripts` excerpts are capped at ~6KB each. It's a summary, not a repo dump.

### Can I hand off to a human teammate?

Absolutely — `kaal handoff` (markdown) produces a readable summary a person can paste into Slack, a ticket, or an email. The `PREVIOUSLY_FAILED_APPROACHES` section is valuable for humans too ("here's what we already tried").

---

## `kaal run`

### Do I have to use `kaal run` for tests?

No — it's optional. But it's what feeds `PREVIOUSLY_FAILED_APPROACHES` with real failure output. Without it, handoffs still include rewound diffs, just not captured test logs. Recommended for any project where tests matter.

### Does `kaal run` change how my tests execute?

No — it runs your exact command with your exact args, streams stdout/stderr through, and propagates the exit code. `kaal run -- cargo test` behaves identically to `cargo test` for scripting purposes.

### What gets stored from a failed run?

The last ~120 lines of combined output (stdout + stderr) plus the exit code and command, in `.git/kaal-shadow/last-run.json` and the handoff journal. Enough for the next agent to see the actual error, not the whole log.

---

## `kaal gc` and disk usage

### How much disk do snapshots take?

Less than you'd think — Git objects are content-addressed, so unchanged files share blobs across snapshots. A snapshot of a 10k-file repo where 3 files changed costs roughly the size of those 3 files plus a tree object. `kaal gc --keep-days 7` prunes old ones if you want a hard cap.

### Is `kaal gc` safe?

Yes — it only drops snapshots older than `--keep-days` (or just repacks if you omit it). Your real Git history is never touched. If you wouldn't miss old snapshots, run it occasionally.

### What if I want to keep EVERYTHING forever?

Just don't run `gc --keep-days`. Snapshots accumulate but stay small thanks to dedup. For truly massive repos over years, you can always `kaal gc` with a generous window like `--keep-days 90`.

---

## Troubleshooting

### "kaal: error: not inside a git repository"

You're not in a Git repo (or `git` isn't installed). `cd` into a repo first, or `git init` one.

### "kaal watch" shows no snapshots

- Are you editing files *inside* the repo? Changes outside the watched root don't count.
- Is everything you're touching gitignored? If so, kaal git correctly ignores it — check `.gitignore`.
- Wait ~300ms after your last edit — the debounce needs a quiet moment.
- Try `KAAL_WATCH_DEBUG=1 kaal watch` to see raw events.

### Attribution keeps saying "human" when an agent is running

The agent's process name might not match our patterns. [Open an issue](https://github.com/peopleofproduct/kaal/issues) with `ps aux | grep -i <agent>` output and we'll add it.

### `kaal rewind` says "only N snapshots exist"

You haven't taken enough snapshots yet — run `kaal watch` or `kaal run` a few times first. There's nothing to rewind to.

### TUI looks weird / keys don't work

- Make sure you're in a real terminal, not an IDE's output panel.
- Try a different terminal (iTerm2, Windows Terminal, GNOME Terminal all work well).
- `q` or `Esc` always quits.

### `.git/kaal-shadow` shows up in `git status`

It shouldn't — it lives inside `.git/`. If you see it, something exotic is going on (custom `GIT_DIR`, worktree). [Open an issue](https://github.com/peopleofproduct/kaal/issues) with your setup.

### I deleted `.git/kaal-shadow` by accident

Your real repo is 100% fine — kaal git will just recreate the shadow store on next use. You lost the snapshot history, but nothing else.

---

## Still stuck?

- **Docs:** [Getting Started](GETTING-STARTED.md) · [Commands](COMMANDS.md) · [Use Cases](USE-CASES.md) · [How It Works](HOW-IT-WORKS.md)
- **Issues:** https://github.com/peopleofproduct/kaal/issues
- **Discussions:** https://github.com/peopleofproduct/kaal/discussions
