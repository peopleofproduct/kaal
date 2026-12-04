# Getting Started with kaal git

Welcome! This guide will take you from zero to productive in about five minutes. No prior knowledge of kaal git or Git internals is needed — just a repo you're working in.

---

## What problem does kaal git solve?

Picture this: you're running Claude Code in one terminal, Codex in another, and your teammate's Cursor agent is touching the same repo. Someone's agent just deleted half your files, broke the build, and you have no idea *which* agent did it or *how* to get your code back without losing everyone else's work.

That's the mess kaal git cleans up. It quietly records a private timeline of every change in your working directory — **without touching your real Git history** — and tags each snapshot with the agent that probably made it. When things go wrong, you rewind. When you switch models, you hand off cleanly.

---

## Step 1 — Install

Pick whichever is easiest for you.

### Option A: crates.io (fastest)

You need a Rust toolchain (`rustup` is the easiest way) and `git` installed:

```sh
cargo install kaal-git   # installs the `kaal` binary
```

### Option B: Build from source

```sh
git clone https://github.com/peopleofproduct/kaal
cd kaal
cargo install --path .
```

This compiles `kaal` and puts the `kaal` command on your PATH automatically.

### Option C: Prebuilt binary

When release assets are published on the [Releases page](https://github.com/peopleofproduct/kaal/releases):

1. Download the file for your computer:

   | Your machine | Download |
   |---|---|
   | Mac with Apple Silicon (M1/M2/M3/M4) | `kaal-aarch64-apple-darwin` |
   | Mac with Intel processor | `kaal-x86_64-apple-darwin` |
   | Linux x86_64 | `kaal-x86_64-unknown-linux-gnu` or `-musl` |
   | Linux ARM64 (e.g. Raspberry Pi, ARM servers) | `kaal-aarch64-unknown-linux-gnu` |
   | Windows x86_64 | `kaal-x86_64-pc-windows-msvc.exe` |

2. Optional but recommended: check the file matches `checksums.txt` in the same release.
3. Put the `kaal` file somewhere on your `PATH` (e.g. `/usr/local/bin` on Mac/Linux, or a folder you've added to PATH on Windows).
4. Test it:

   ```sh
   kaal --version
   ```

   You should see something like `kaal 0.1.0`.

---

## Step 2 — Try it in a safe repo

Before pointing kaal git at something important, spend two minutes in a scratch repo.

```sh
mkdir kaal-playground && cd kaal-playground
git init
```

Now start the watcher in one terminal:

```sh
kaal watch
```

You'll see:

```
kaal watch: tracking /Users/you/kaal-playground (shadow store: .../.git/kaal-shadow)
Press Ctrl+C to stop. Snapshots land in .git/kaal-shadow.
```

Leave it running. In a **second** terminal, make some changes like an agent would:

```sh
# pretend you're "an AI agent" editing files
echo "line one" > notes.txt
echo "print('hello')" > script.py
```

Watch the first terminal — within a second you'll see:

```
[kaal] snapshot a1b2c3d4 (2 paths)
```

Every burst of edits becomes one snapshot. Now press `Ctrl+C` in the watch terminal to stop it.

---

## Step 3 — Look at your timeline

```sh
kaal
```

(`kaal` with no arguments opens the interactive timeline — same as `kaal ui`.)

You'll see two panes:

- **Left**: a list of snapshots, newest at top, each showing the time, which agent/process is believed to have made the change, and `+added -deleted` line counts.
- **Right**: the actual diff of whichever snapshot is selected.

Try these keys:

| Key | What it does |
|---|---|
| `j` / `k` or arrow keys | Move up and down the timeline |
| `f` | Filter to one agent (e.g. type `claude`, press Enter) |
| `r` | Rewind the working tree to this snapshot |
| `h` | Copy a handoff packet to your clipboard |
| `q` | Quit |

Press `q` to exit. Nothing was committed to your real Git history — check for yourself:

```sh
git log        # still just your original commits
git status     # only shows your real edits
```

---

## Step 4 — Break something on purpose, then fix it

This is the moment kaal git earns its keep.

```sh
# "agent goes rogue"
echo "total garbage" > notes.txt
rm script.py
```

Start `kaal watch` again briefly (or use `kaal ui` if you left snapshots). Then rewind:

```sh
kaal rewind --steps 1
```

`notes.txt` is back to `"line one"` and `script.py` is back. And the rewind itself was recorded — you can undo the rewind too:

```sh
kaal rewind --steps 1   # oops, undo that — go forward again
```

---

## You're ready

From here, the [Command Reference](COMMANDS.md) goes deep on every flag, [Use Cases](USE-CASES.md) shows how teams actually use this day to day, and the [FAQ](FAQ.md) answers the questions people ask most.

**Golden rule to remember:** kaal git never touches your real Git history. Worst case, you delete `.git/kaal-shadow/` and you're back to normal — your repo is exactly as it was.
