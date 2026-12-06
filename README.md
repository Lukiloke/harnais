# BETA - hArnaïs

A minimal terminal AI coding agent in Rust: one binary, no runtime, no framework.
You talk to an OpenAI-compatible model; it runs a tool loop against your shell,
spawns background subagents, and asks before doing anything your permission mode
does not allow.

![hArnaïs TUI](assets/HelloGithub.png)

## Features

- Interactive TUI with streamed Markdown, tool panels and an anchored status bar
- Shell tool (`bash`) with three permission modes
- Background subagents with their own permission policy
- Progress-aware tool budget: repetition detection, wrap-up nudge, closing summary
- Sessions that autosave, resume, export and import — working directory included
- Headless mode for one-shot tasks, with an optional context file
- Tab completion for commands, their arguments and file paths

## Install

Requires a Rust toolchain (`cargo` and `rustc`, stable). Nothing else: no
interpreter and no runtime dependency at execution time.

```sh
git clone https://github.com/Lukiloke/harnais
cd harnais
cargo build --release --manifest-path rust-port/Cargo.toml
```

The binary is `rust-port/target/release/harnais` (`harnais.exe` on Windows). Copy
it anywhere on your `PATH`, or install it with Cargo:

```sh
cargo install --path rust-port
```

## Configure

`config.json` and, when present, `.env` are searched in the directory you start
the binary in, then next to `harnais.exe`, then in `~/.config/harnais`. That is
what makes a double-click on the executable work, once one of those places
holds a config. A user-level file is only a base: a project file overrides the
fields it declares. Create `config.json` (it is Git-ignored):

```json
{
  "base_url": "https://api.openai.com/v1",
  "model": "your-model",
  "api_key": "",
  "thinking_arg": "reasoning_effort",
  "thinking_level": "off",
  "max_tool_rounds": 30,
  "headless_max_rounds": 40,
  "permissions": "allow",
  "subagent_permissions": "excluded"
}
```

The API key can live in `.env` instead:

```sh
printf 'HARNESS_API_KEY=sk-...\n' > .env
```

`HARNESS_API_KEY` wins over `api_key` in the file. `base_url` is the API base
(for example ending in `/v1`, not `/chat/completions`). Every field except
`base_url` and `model` is optional and falls back to the values above.

## Run

```sh
harnais                                                     # interactive
harnais --headless "fix the failing tests"                  # one-shot task
harnais --headless "refactor X" --context notes.md --permissions allow
harnais --help
```

Headless runs cannot ask for approval: a command the chosen permission mode does
not allow is denied, and the denial is returned to the model. Usage errors exit
with status 2, provider failures with status 1.

## Permissions

Switch at runtime with `/permissions <mode>`; the choice is persisted to
`config.json`.

| Mode | Behaviour |
|-------------|-----------|
| `allow` | read-only commands run free; everything else asks y/n (default) |
| `excluded` | deny-list (`rm`, `git push`, `sudo`, `curl`, …) always asks; the rest runs free |
| `override` | everything runs, no prompts |

These are command-prefix heuristics, convenient prompts rather than a security
boundary. Subagents get their own mode (`subagent_permissions`, default
`excluded`); their pending approvals appear on the main terminal.

## Slash commands

`/permissions <mode>` · `/think <off|low|medium|high>` · `/subagents [perm <mode>]` · `/continue` · `/clear` · `/save [name]` · `/resume [name]` · `/sessions` · `/session resume [name]|export <file>|import <file>` · `/help` · `/exit`

`Tab` completes commands, their arguments and paths; `↑`/`↓` walk the history;
`Ctrl+C` clears the line at the prompt, or interrupts the running command during
a turn (the turn is rolled back and the session keeps going).

## Sessions

Conversations are versioned JSON files under `~/.harnais/sessions/`, autosaved
after every turn, with settings and the working directory travelling with them.
Writes are atomic, and a session cut in the middle of a tool call is repaired on
load before it is sent back to the model.

## Tool budget

`max_tool_rounds` (default 30) is a starting budget. While at least half of the
last five tool results are new, it is extended, up to 3× the base; a run that
repeats the same command and output gets no extension. When a budget truly runs
out, the model is asked for a final summary of what it did and found.

## Build and test

```sh
cd rust-port
cargo fmt -- --check
cargo test --all-targets
cargo clippy --all-targets -- -D warnings
cargo build --release
```

The tests use local mock HTTP servers, so they need no API key.

## Layout

```text
rust-port/
  Cargo.toml
  README.md            user guide for this binary
  AUDIT.md             review passes: fixes, tests, verified limits
  PORTING_REPORT.md    reference scope and deliberate gaps
  src/
    main.rs            CLI, interactive loop, session commands
    config.rs          config.json and .env loading
    provider.rs        OpenAI-compatible HTTP/SSE client and tool schemas
    agent.rs           interactive, headless and subagent tool loops
    tools.rs           shell execution and permission modes
    guard.rs           repetition detection and round limits
    subagents.rs       worker threads, status and approval handoff
    sessions.rs        atomic session files, sanitising, export/import
    render.rs          ANSI Markdown, live answer, tool panels
    statusbar.rs       reserved scroll region and bottom bar
    ui.rs              rustyline input, history and completion
```

## Limits

- Windows and Unix both compile; only Windows/MSVC has been built and run here,
  so the Unix process-group and file-permission paths are unverified.
- The status bar needs VT processing (enabled at startup on Windows) and is
  best-effort on Windows consoles.
- A window resize is reconciled at the next prompt or repaint, because the input
  library has no resize event.

More detail: [`rust-port/README.md`](rust-port/README.md),
[`rust-port/AUDIT.md`](rust-port/AUDIT.md),
[`rust-port/PORTING_REPORT.md`](rust-port/PORTING_REPORT.md).
