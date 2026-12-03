# Use Cases — how teams actually use kaal git

Real scenarios, from solo devs to platform teams. If one of these sounds like your Monday morning, kaal git was built for you.

---

## 1. The runaway agent

**The story:** You're refactoring auth. Claude Code has been at it for an hour and suddenly the app won't build. It made 40 changes and you can't tell which ones are good.

**The fix:**

```sh
kaal ui            # scrub back through Claude's edits
# or directly:
kaal rewind --agent claude
```

Only Claude's changes get reverted. Your own manual edits from this morning — and any Codex work happening in parallel — stay exactly where they are.

---

## 2. Switching models mid-task without losing the thread

**The story:** Claude wrote a parser, hit a wall, and you want to try Codex on the same problem. But Codex has no idea what Claude already tried.

**The fix:**

```sh
# Claude's failed approach is already rewound and journaled
kaal handoff --to codex --clipboard
# paste into Codex's prompt
```

Codex receives: the current diff, the branch state, **and a section titled `PREVIOUSLY_FAILED_APPROACHES`** containing the diff of what Claude tried plus the test failure output. It starts where Claude left off *without* repeating the dead end.

This is the difference between "try another model" and "actually make progress with another model".

---

## 3. Three agents, one repo, zero chaos

**The story:** Your team runs Claude on the backend, Cursor on the frontend, and Aider on docs/scripts — all in the same working tree.

**Why kaal helps:** every snapshot is tagged by process attribution, so `kaal ui` shows a color-coded timeline of *who did what when*. When the frontend build breaks at 4pm, you filter (`f` → `cursor`) and see exactly what Cursor touched in the last hour — instead of `git bisect` through a shared working tree that was never committed.

---

## 4. The "it worked yesterday" mystery

**The story:** Tests passed yesterday, fail today, and nobody remembers what changed because it was all uncommitted agent output.

**The fix:**

```sh
kaal run -- npm test        # capture the failure
kaal ui                     # scrub to yesterday's green snapshot
kaal rewind --to <id>       # or just look at the diff first
```

Because snapshots are timestamped and attributed, "what changed since the last green build" becomes a 30-second question instead of an hour of `git diff` archaeology.

---

## 5. Onboarding a new agent to a messy repo

**The story:** A new hire (or a fresh agent session) joins a repo with a huge uncommitted diff from three different tools.

**The fix:**

```sh
kaal handoff --to claude --clipboard
```

The packet summarizes the entire working-tree state — branch, changed files, active diff — plus every failed approach already tried. Paste it as the first message to any agent and it has full context in one shot.

---

## 6. Compliance & audit trails

**The story:** Your org requires knowing *who/what* changed production-bound code, even when changes never hit `git commit`.

**Why kaal helps:** `.git/kaal-shadow/` is a complete, append-only, content-addressed history of the working tree with per-snapshot metadata (timestamp, attributed process, file list, line deltas, test badges). It's isolated from the real repo but fully inspectable with plain `git log`/`git show` inside `.git/kaal-shadow`. For regulated environments, that's a defensible audit trail that doesn't pollute the team's actual history.

---

## 7. The careful rewind (partial undo)

**The story:** An agent fixed a bug but also "helpfully" reformatted 12 unrelated files. You want the fix, not the formatting.

**The fix:** `kaal rewind --agent <name>` is file-granular — it only restores files whose *latest* mutation came from that agent, and only back to the last state touched by someone else. Combined with `kaal ui`'s per-snapshot diffs, you can also rewind to a midpoint snapshot that has the fix without the noise.

---

## 8. CI/CD smoke checks with memory

**The story:** Your pipeline runs `kaal run -- cargo test` before deploy. When it fails, the output tail is automatically journaled.

**The payoff:** the *next* agent (human or AI) that runs `kaal handoff` sees not just "tests failed" but the actual assertion output — no need to scroll CI logs.

---

## What kaal git is NOT

- **Not a replacement for Git.** It doesn't commit, push, branch, or replace code review. Think of it as a flight recorder for your working directory.
- **Not a backup tool.** Snapshots live inside `.git/kaal-shadow/` — if you delete `.git`, they're gone. For real backups, use your normal backup/CI systems.
- **Not magic attribution.** Agent detection is a heuristic based on running processes. It's great for "which of my 3 agents did this" but it's not forensically provable.

---

## Quick decision guide

| Situation | Command |
|---|---|
| "I don't know what just changed" | `kaal ui` |
| "Undo the last thing that happened" | `kaal rewind --steps 1` |
| "Undo only Claude's work" | `kaal rewind --agent claude` |
| "Hand this mess to another model" | `kaal handoff --to <agent> --clipboard` |
| "Remember why tests are failing" | `kaal run -- <test cmd>` then `kaal handoff` |
| "Clean up old snapshots" | `kaal gc --keep-days 7` |
| "Just record everything" | `kaal watch` |
