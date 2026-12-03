# How kaal git Works — the friendly technical tour

You don't need to read this to use kaal git, but if you're the kind of person who likes to know what's under the hood, this is for you. We'll keep it simple.

---

## The big idea in one paragraph

Your project already has a `.git` folder — Git's private diary. kaal git keeps a **second, separate diary** inside it at `.git/kaal-shadow/`. Every time files change, kaal git writes a snapshot into that second diary: the full contents of your changed files, plus a sticky note saying *when* it happened, *which program* probably did it, and *what the line counts were*. Your real Git diary is never opened for writing. Ever.

---

## The three non-negotiable rules

kaal git was designed around three rules that everything else follows from:

### 1. Zero pollution of real Git

kaal git never touches:

- `.git/index` — the staging area
- `.git/HEAD` — what commit you're on
- your branches, tags, or commit history

Instead it runs Git plumbing commands with environment variables that redirect *everything* into the shadow store:

```
GIT_DIR=.git/kaal-shadow
GIT_INDEX_FILE=.git/kaal-shadow/index
GIT_WORK_TREE=/your/project
```

Think of it like giving Git a costume: same engine, completely separate stage. There's even a test that makes 50 shadow snapshots and then verifies `git status` and `git log` in your real repo are **bit-for-bit identical** to before.

### 2. Process-aware attribution

When files change, kaal git asks the operating system: *"which programs are running right now?"* It looks for known AI coding agents — `claude`, `codex`, `cursor`, `kimi`, `aider`, `gemini`, `copilot`, `cline`, `opencode`, and friends — plus generic runtimes like `node` and `python`. If it finds one whose command line mentions your project folder, that's probably your author. If nothing matches, the snapshot is tagged `human` (i.e., you or your editor).

**Honest caveat:** this is a heuristic, not magic. If you have Claude and Codex both running and both edit files in the same 250ms window, kaal git picks the most likely one. It's designed for "rewind the runaway agent," not courtroom evidence.

### 3. Lossless negative-constraint handoff

Most handoff tools give the next agent *what's there*. kaal git also tells it **what was already tried and failed**. Every rewind and every failing `kaal run` is journaled into `.git/kaal-shadow/handoff-log.jsonl`. When you run `kaal handoff`, those entries become the `PREVIOUSLY_FAILED_APPROACHES` section — diffs of reverted attempts plus captured error output. The next model literally cannot see your packet without seeing the graveyard of failed approaches.

---

## The lifecycle of a snapshot

```
file changes on disk
      │
      ▼
notify event ──► debounce 250ms ──► batch all pending paths
      │                                  │
      │                                  ▼
      │                    is .rewinding guard active?
      │                         yes ──► skip (rewind in progress)
      │                         no  ──► continue
      │                                  │
      │                                  ▼
      │                    detect_agent() scans processes
      │                                  │
      │                                  ▼
      │                    git add -A  (respects ALL .gitignore files)
      │                                  │
      │                                  ▼
      │                    write-tree + commit-tree
      │                    message = JSON metadata
      │                    update refs/heads/kaal
      │                                  │
      ▼                                  ▼
   .git/kaal-shadow/  ◄──────────  snapshot committed
   (invisible to real git)
```

### Why debounce?

Editors and build tools touch files constantly — a single save can fire 5 events. The 250ms debounce means "wait until things go quiet, then snapshot once." You get meaningful snapshots, not noise.

### Why a private index?

`git add` normally stages into `.git/index` — your real staging area. kaal git sets `GIT_INDEX_FILE` to a private file inside the shadow store, so the "staging" happens in a parallel universe. Your `git status` doesn't even know it happened.

### Why full-tree snapshots?

Each shadow commit stores the *entire* working tree state (well, everything not gitignored). That means:

- Any snapshot is self-contained — you can restore from it directly.
- Diffs between any two snapshots always work, even non-adjacent ones.
- No dependency on your real commit history at all.

The cost is some disk usage, mitigated by `kaal gc` and Git's built-in object deduplication (unchanged files share blobs across snapshots).

---

## The rewind protocol

When you rewind, kaal git does this dance:

```
1. Take a "recovery" snapshot of CURRENT state   (kind=recovery)
2. Create .git/kaal-shadow/.rewinding guard file (RAII — auto-removed)
3. Restore files from the target snapshot
4. Take a "rewind" snapshot of the NEW state      (kind=rewind)
5. Guard file drops → watcher resumes normally
6. Journal the reverted diff for handoff packets
```

Step 2 is the feedback-loop guard: while `.rewinding` exists, `kaal watch` suppresses flushes. Without it, the watcher's debounce could fire mid-restore and snapshot a half-rewound tree, misattributed to whatever agent happens to be running. With it, the only snapshot of the rewound state is the deliberate `kind=rewind` one.

Step 1 is why rewind is reversible: the pre-rewind state is preserved as a normal snapshot, so "undo the undo" is just another rewind.

---

## The handoff packet anatomy

```
# Kaal Handoff Packet
- generated: 2026-12-02T14:00:00Z
- target_agent: codex
- branch: `main`
- changed_paths: 7

## Working tree status          ← git status --porcelain
## Active diff vs HEAD          ← git diff HEAD (truncated to ~400 lines)

## PREVIOUSLY_FAILED_APPROACHES
  "The following approaches were already tried and reverted/failed.
   Do NOT repeat them."

  ### 1. rewound `claude` changes @ 2026-12-01T...
      files: src/auth.rs, src/session.rs
      ```diff ... ```            ← the actual reverted diff

  ### 2. `kaal run cargo test` failed (exit 101) @ ...
      ```
      assertion failed: token expired
      ...
      ```                          ← captured test output tail
```

Wrap it for your target (`--to claude|codex|kimi`) and it's paste-ready. `--clipboard` puts it on your system clipboard via `arboard`.

---

## File map

```
your-repo/
├── .git/
│   ├── index                    ← real Git staging (kaal git NEVER touches)
│   ├── HEAD                      ← real Git pointer (kaal git NEVER touches)
│   ├── refs/heads/main           ← your real branches
│   └── kaal-shadow/              ← everything kaal git owns lives here
│       ├── HEAD                  (branch: kaal git)
│       ├── objects/              (all snapshot blobs/trees/commits)
│       ├── refs/heads/kaal       (the shadow timeline tip)
│       ├── index                 (private shadow index)
│       ├── config                (bare=true, no worktree persisted)
│       ├── handoff-log.jsonl     (rewind/run journal for handoffs)
│       ├── last-run.json         (latest `kaal run` result + badge)
│       ├── handoff-latest.md     (last generated packet)
│       └── .rewinding            (guard marker, only exists mid-rewind)
└── your files...
```

Because `kaal-shadow/` lives *inside* `.git/`, Git already ignores it — it can never be committed or shown in `git status`. kaal git additionally writes a `kaal-shadow/` entry into `.git/info/exclude` for exotic setups (worktrees, custom GIT_DIR).

---

## What's deliberately NOT here

- **No git2/libgit2.** All Git operations go through the `git` CLI with isolated env vars. Simpler, more portable, and the plumbing is stable.
- **No background daemon.** `kaal watch` is a normal foreground process you Ctrl+C. No launchd/systemd plumbing, no surprise CPU usage when you're not using it.
- **No network.** kaal git is 100% local. Nothing leaves your machine.
- **No telemetry.** Zero analytics, zero phone-home, zero accounts.

---

## Limits you should know

| Limit | Why | Workaround |
|---|---|---|
| Attribution is heuristic | OS process scanning can't know which process wrote which byte | Use `kaal rewind --steps/--to` for precise control |
| Nested `.gitignore` files *are* respected | — | — |
| Very large repos: first snapshot is slowish | `git add -A` scans everything once | Subsequent snapshots are incremental |
| `.git/kaal-shadow` deleted = history gone | It's inside `.git` | Don't delete `.git`; run `kaal gc` instead of manual cleanup |
| Rewind doesn't touch ignored files | They're not tracked | By design — `node_modules` etc. are never rewound |

---

## Where to go next

- **[Command Reference](COMMANDS.md)** — every flag, every example
- **[Use Cases](USE-CASES.md)** — real scenarios from solo devs to platform teams
- **[FAQ](FAQ.md)** — the questions everyone asks
