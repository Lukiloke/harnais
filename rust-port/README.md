# hArnaïs — Rust

A minimal terminal coding agent: one static binary, no runtime, no framework. You
talk to any OpenAI-compatible model; it runs a tool loop against your shell,
spawns background subagents, and asks before doing anything your permission mode
does not allow.

The Python implementation at the repository root is the reference this port is
checked against; this directory is the Rust version and is what the binary
builds from.

## Features

- Interactive TUI: streaming Markdown, compact tool panels, anchored status bar
- Shell tool (`bash`) with three permission modes
- Background subagents (`spawn_subagent` / `subagent_status`) with their own policy
- Progress-aware tool budget with repetition detection and a closing summary
- Sessions: autosave, named saves, resume, export/import, working directory restored
- Headless mode for one-shot tasks with an optional context file
- Tab completion for commands, their arguments and file paths

## Quick start

```sh
cargo build --release --manifest-path rust-port/Cargo.toml

cp config.example.json config.json          # base_url, model, permissions
echo 'HARNESS_API_KEY=sk-...' >> .env       # or put api_key in config.json
./rust-port/target/release/harnais          # interactive
```

`config.json` and `.env` are searched in the current directory, then next to
the executable, then in `~/.config/harnais`; a user-level file is only a base
that a local file overrides field by field. Sessions record the directory a
conversation was started in, so start it where you want to work.

Headless:

```sh
./rust-port/target/release/harnais --headless "fix the failing tests"
./rust-port/target/release/harnais --headless "refactor X" --context notes.md --permissions allow
```

Usage errors (missing task, bad `--permissions` value, unreadable `--context`
file) exit 2; a provider failure exits 1. Text after `--headless` is the task,
so a literal `--help` there is task text, not a help request.

## Configuration

`config.json` (required, Git-ignored):

| Field | Default | Meaning |
|-------------|---------|---------|
| `base_url` | — | API base, e.g. `https://api.openai.com/v1` (not `/chat/completions`) |
| `model` | — | model name sent with every request |
| `api_key` | — | optional; `HARNESS_API_KEY` wins over it |
| `thinking_arg` | `reasoning_effort` | request field used for the thinking level |
| `thinking_level` | none | `off`/`low`/`medium`/`high`; absent or empty sends no field |
| `max_tool_rounds` | `30` | interactive round cap |
| `headless_max_rounds` | `40` | cap for headless runs and subagents |
| `permissions` | `allow` | shell policy, see below |
| `subagent_permissions` | `excluded` | default policy for subagents |

`.env` is read from the same directory; values already set in the environment
win, and for a duplicated key the first occurrence wins.

## Permissions

Switch with `/permissions <mode>`; the choice is persisted to `config.json`.

| Mode | Behaviour |
|-------------|-----------|
| `allow` | read-only commands run free; anything else asks y/n |
| `excluded` | deny-list (`rm`, `git push`, `sudo`, `curl`, …) asks; the rest runs free |
| `override` | everything runs, no prompts |

The checks are the same command-prefix lists as the reference implementation:
convenience prompts, **not a security boundary**. Headless runs cannot ask, so a
command the mode does not approve is denied and the denial is returned to the
model.

## Slash commands

`/help` · `/exit` · `/clear` · `/continue` · `/think <off|low|medium|high>` ·
`/permissions <allow|excluded|override>` · `/subagents [perm <mode>]` ·
`/save [name]` · `/resume [name]` · `/sessions` ·
`/session resume [name]|export <file>|import <file>` · `/export <file>` ·
`/import <file>`

`Tab` completes commands, their arguments and paths (the first Tab lists every
match). `↑`/`↓` walk the history. `Ctrl+C` clears a typed line, and on an empty
line exits; during a turn it kills the running command, drops the messages that
turn added, prints `· interrupted, removed from context`, and keeps the REPL.

## Sessions

Versioned JSON files under `~/.harnais/sessions/`. A conversation is autosaved
after every turn into its own timestamped file; `current.json` is the slot used
before the first turn and by `/save`. Each file carries the messages plus model,
thinking level, permission mode and working directory; a resume applies the
thinking level, the permissions and the directory (the model stays the one you
started with). Loading replaces the stored system prompt and repairs an
incomplete tool-call tail, so a session cut mid-call is still sendable. Writes go
through a unique same-directory temp file and an atomic rename.

## Terminal behaviour

Answers stream as ANSI Markdown (about 15 frames per second) and are reprinted
once as final Markdown when the turn ends. Tool calls appear as
`⚙ shell` panels with at most six output lines. Reasoning is shown in grey
before the answer. A live frame that would outgrow the screen is dropped and the
whole answer is printed once at the end, which keeps scrolling from corrupting
the cursor.

The status bar (`model · directory · thinking · perm`) is pinned to the bottom
row, with the two rows above it left blank and a DECSTBM scroll region keeping
all output above them. Growing the window erases the row the bar used to occupy
instead of leaving a white band in the middle; shrinking it below the minimum
only releases the region, so the bar comes back when the window grows again.

## Subagents

The model can call `spawn_subagent` (name, task, optional context) to start a
worker thread with its own conversation, and `subagent_status` to read their
state and results. Each worker runs with `subagent_permissions`; a command that
needs approval surfaces as a prompt on the main terminal. In headless runs and
nested workers such commands are denied. `/subagents` lists them.

## Tool budget

`max_tool_rounds` is a starting budget, not a hard wall: while at least half of
the last five tool results are new, the budget is extended, up to 3× the base.
A run that repeats the same command and output earns no extension, receives a
one-shot wrap-up nudge before the cap, and — when the budget really runs out —
one final request without tools asking for a summary of what was done and what
remains.

## Project layout

```text
rust-port/
  Cargo.toml
  Cargo.lock
  README.md
  AUDIT.md            review passes: fixes, tests, verified limits
  PORTING_REPORT.md   porting scope and reference gaps
  src/
    main.rs          CLI, interactive loop, session commands
    config.rs        config.json and .env loading
    provider.rs      OpenAI-compatible HTTP/SSE client and tool schemas
    agent.rs         interactive, headless and subagent tool loops
    tools.rs         shell execution and permission modes
    guard.rs         repetition detection and round limits
    subagents.rs     worker threads, status and approval handoff
    sessions.rs      atomic session files, sanitising, export/import
    render.rs        ANSI Markdown, live answer, tool panels
    statusbar.rs     reserved scroll region and bottom bar
    ui.rs            rustyline input, history and completion
    width.rs         display-width accounting
    atomic.rs        durable file replacement
    sync.rs          poison-tolerant locking
    test_support.rs  mock HTTP server and temporary directories
```

## Checks

From `rust-port/`:

```sh
cargo fmt -- --check
cargo test --all-targets
cargo clippy --all-targets -- -D warnings
cargo build --release
```

The tests use local mock HTTP servers, so they need no API key. [`AUDIT.md`](AUDIT.md)
lists what each review pass actually verified, and
[`PORTING_REPORT.md`](PORTING_REPORT.md) records the compatibility scope,
including reference features that were deliberately not ported.

## Known limits

- The status bar is best-effort on Windows consoles; it needs VT processing,
  which the binary enables at startup.
- `rustyline` has no window-resize event, so a resize is reconciled at the next
  prompt or repaint rather than the instant the window changes.
- Only Windows/MSVC has been built and run here; the Unix process-group and
  file-permission paths are compiled but unverified.
- Not ported from the Python version: the setup wizard and global
  `~/.config/harnais` discovery, the pinned prompt with a queued-turn buffer,
  and Python's newer interrupt-retention semantics.
