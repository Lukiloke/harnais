# hArnaïs — Rust

A minimal terminal coding agent: one static binary, no runtime, no framework. You
talk to any OpenAI-compatible model; it runs a tool loop against your shell,
spawns background subagents, and asks before doing anything your permission mode
does not allow.

The Python implementation at the repository root is the reference this port is
checked against; this directory is the Rust version and is what the binary
builds from.

## Features

- Native desktop window (WebView2 on Windows) showing the page `--web` serves in a browser
- Interactive TUI: streaming Markdown, compact tool panels, anchored status bar
- Three visual themes (`orbit`, `atelier`, `flux`) switched with `/theme`
- Shell tool (`bash`), native file tools and three permission modes
- User skills (`SKILL.md`) with their own tool list, command patterns and import/export
- Background subagents with their own policy, result lookup and cancellation
- Progress-aware tool budget with repetition detection and a closing summary
- Sessions: autosave, named saves, resume, rename, prune, export/import
- `AGENTS.md`/`CLAUDE.md` instructions, `/model`, `/cost`, `/compact`
- Headless mode for one-shot tasks with an optional context file
- Tab completion for commands, arguments, skills and paths; live `/` menu

## Quick start

```sh
cargo build --release --manifest-path rust-port/Cargo.toml

cp config.example.json config.json          # base_url, model, permissions
echo 'HARNESS_API_KEY=sk-...' >> .env       # or put api_key in config.json
./rust-port/target/release/harnais          # native window
./rust-port/target/release/harnais --tui    # terminal, full-screen shell
./rust-port/target/release/harnais --web    # same page in a browser
./rust-port/target/release/harnais --resume # reopen a session
./rust-port/target/release/harnais --model gpt-5 --no-instructions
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

## Project instructions

`AGENTS.md` and `CLAUDE.md` in the working directory are added to the system
prompt, capped at 50 KiB each. `--no-instructions` disables this for a run.

## Configuration

`config.json` (required, Git-ignored):

| Field | Default | Meaning |
|-------------|---------|---------|
| `base_url` | — | API base, e.g. `https://api.openai.com/v1` (not `/chat/completions`) |
| `model` | — | model name sent with every request |
| `theme` | `orbit` | `orbit`, `atelier` or `flux`; `/theme` persists the choice |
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

`/help` · `/exit` · `/clear` · `/continue` · `/model <name>` ·
`/theme [orbit|atelier|flux]` · `/cost` ·
`/compact` · `/think <off|low|medium|high>` ·
`/permissions <allow|excluded|override>` ·
`/subagents [perm <mode>|result <id>|cancel <id>]` ·
`/skills [show|rm|export|import]` · `/skill <name> [args]` ·
`/save [name]` · `/resume [name]` · `/sessions [rm <n>]` ·
`/session resume [name]|export <file>|import <file>|rename <name>` ·
`/export <file>` · `/import <file>`

`Tab` completes commands, their arguments, skill names and paths (the first Tab
lists every match) in both the full-screen shell and `--classic`. `↑`/`↓` walk
the history. `Ctrl+C` clears a typed line, and on an empty line exits; during a
turn it kills the running command, drops the messages that turn added, prints
`· interrupted, removed from context`, and keeps the REPL.

## Skills

A skill is `.harnais/skills/<name>/SKILL.md` in the project (or
`~/.harnais/skills/` for all projects):

```markdown
---
name: review-rust
description: Review a Rust diff for correctness bugs.
tools: [bash, read_file]
allow: ["git diff*", "cargo *"]
permissions: excluded
---
You are a strict Rust reviewer...
```

`/skills` lists installed skills, `/skills show <name>` prints the prompt,
`/skill <name>` activates one and `/skill off` clears it. `tools` filters the
schemas sent to the model; `allow` and `permissions` can only narrow the global
policy. `/skills export|import` moves versioned JSON files, and an import shows
the prompt before it can be used.

## Sessions

Versioned JSON files under `~/.harnais/sessions/`. A conversation is autosaved
after every turn into its own timestamped file; `current.json` is the slot used
before the first turn and by `/save`. Each file carries the messages plus model,
thinking level, permission mode and working directory; a resume applies the
thinking level, the permissions and the directory (the model stays the one you
started with). Loading replaces the stored system prompt and repairs an
incomplete tool-call tail, so a session cut mid-call is still sendable. Writes go
through a unique same-directory temp file and an atomic rename.

## Full-screen interface

`--tui` opens the full-screen shell (`src/tui.rs`) instead of writing into the
scrollback. A launch without a mode flag opens the native window instead, so
this shell is opt-in on a terminal. The layout has three panes:

- **Harnais rail**: theme label and tagline, saved sessions, context (model,
  working directory, active skill, thinking level) and the skills found in the
  project and user directories.
- **Transcript**: the conversation, streamed answer text, reasoning notes and
  one card per tool call showing the command and its output. Use the mouse wheel
  or `PgUp`/`PgDn` to scroll, `↑`/`↓` for history, `Ctrl+End` to jump to the
  newest line.
- **Activity**: recent tool calls, subagent state, the permission mode and token
  counts.

Under the panes are the input line, a hint or live slash-command menu, and the
status bar (`theme · model · directory · thinking · permissions · state`).
Answers are shown as plain text in this shell; Markdown rendering belongs to
`--classic`. `/theme orbit|atelier|flux`
recolors every pane live and saves the choice to `config.json`. The three themes
are Orbit (dark blue cockpit), Atelier (warm paper) and Flux (green terminal).
`Ctrl+C` clears the typed line, or interrupts the running turn; `Ctrl+Q`,
`Ctrl+D` and `/exit` restore the terminal.

Pipes and tests use the previous scrollback REPL, and `--classic` selects it on
a terminal too. That mode streams ANSI Markdown (about 15 frames per second) and
reprints the answer once when the turn ends, shows tool calls as `⚙ shell`
panels with at most six output lines, and keeps the status bar pinned to the
bottom row with a DECSTBM scroll region. It also reconciles a window resize at
the next prompt, while the full-screen shell redraws on the resize event.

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
    skills.rs        SKILL.md parsing, discovery, import/export
    sessions.rs      atomic session files, sanitising, export/import, pruning
    tui.rs           full-screen shell: rail, transcript, activity, prompt
    ops.rs           command logic shared by both interfaces
    theme.rs         orbit/atelier/flux palettes and labels
    render.rs        ANSI Markdown, live answer, tool panels (classic mode)
    statusbar.rs     reserved scroll region and bottom bar (classic mode)
    ui.rs            rustyline input, history, completion and live hint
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

The tests use local mock HTTP servers, so they need no API key. `src/e2e.rs`
runs a complete skill + tool + session turn offline, and
`tests/session_cli.rs` drives the real binary for `--resume`, rename, removal
and autosave pruning. [`AUDIT.md`](AUDIT.md) lists what each review pass
actually verified, and
[`PORTING_REPORT.md`](PORTING_REPORT.md) records the compatibility scope,
including reference features that were deliberately not ported.

## Known limits

- `--classic`: the status bar is best-effort on Windows consoles; it needs VT
  processing, which the binary enables at startup.
- `--classic`: `rustyline` has no window-resize event, so a resize is
  reconciled at the next prompt or repaint rather than when the window changes.
- The full-screen shell needs a terminal at least wide enough for the rail and
  the activity pane (60 columns); a narrower window still draws, but the
  transcript gets very little room.
- The transcript is plain text: Markdown markers are shown literally, and tool
  output is capped at 18 lines.
- A hard kill does not restore the terminal, and Ctrl+C during a turn is noticed
  only when the provider sends data. Both are on the roadmap in `../FEATURES.md`.
- Only Windows/MSVC has been built and run here; the Unix process-group and
  file-permission paths are compiled but unverified.
- Not ported from the Python version: the setup wizard and global
  `~/.config/harnais` discovery, the pinned prompt with a queued-turn buffer,
  and Python's newer interrupt-retention semantics.
