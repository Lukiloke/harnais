# BETA - hArnaïs

A minimal AI coding agent in Rust: one binary, no runtime, no framework. A native window is the default interface; the browser and the terminal shell are one flag away.
You talk to an OpenAI-compatible model; it runs a tool loop against your shell,
spawns background subagents, and asks before doing anything your permission mode
does not allow.

![hArnaïs web interface](assets/screenshot-theme-orbit.png)

| Approval with a pending diff | Skills drawer |
| --- | --- |
| ![Approval modal with the pending git diff](assets/screenshot-approval.png) | ![Skills drawer with installed skills and marketplace](assets/screenshot-skills.png) |

## Features

- Native window by default (`harnais`): glass panels, rounded corners, streaming, approvals, message queue and the skills marketplace; `--web` uses the browser instead and prints the token URL
- Native desktop window (`harnais --window`): the same page and agent in a dark system web view on Windows (WebView2), macOS (WKWebView) and Linux (WebKitGTK), no browser tab and no URL to copy; closing the window stops the server
- Terminal shell (`--tui`): full-screen three-pane interface (rail, transcript, activity) with three themes and Markdown answers; `--classic` keeps the scrollback REPL
- Shell tool (`bash`), native file tools (`read_file`, `write_file`, `edit_file`, `glob`, `grep`) and three permission modes
- User skills: `SKILL.md` prompts with their own tool list, command patterns, import/export, a built-in marketplace and a heuristic risk scan; the same folders from Claude Code, Codex, Cursor, Gemini CLI and Copilot are read too
- Background subagents with their own permission policy, result lookup and cancellation
- Progress-aware tool budget: repetition detection, wrap-up nudge, closing summary
- Sessions that autosave, resume, rename, prune, export and import — working directory included
- Project instructions from `AGENTS.md`/`CLAUDE.md`, `/cost`, `/compact`, `/model`
- Headless mode for one-shot tasks, with an optional context file
- Tab completion for commands, arguments, skills and paths in both interfaces, plus a live `/` command menu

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
the binary in, then next to the executable, then in the user-level config
directory. That is what makes a double-click on the executable work, once one
of those places holds a config. A user-level file is only a base: a project file
overrides the fields it declares. The user-level directory follows the host
convention: `~/Library/Application Support/harnais` on macOS,
`$XDG_CONFIG_HOME/harnais` (or `~/.config/harnais`) on Linux,
`~/.config/harnais` on Windows. Create `config.json` (it is Git-ignored):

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
harnais                                                     # native window (browser if unsupported)
harnais --tui                                               # full-screen terminal shell
harnais --classic                                           # old scrollback REPL
harnais --web                                               # same page in the browser
harnais --web                                               # the same page in the browser
harnais --web --web-port 9000                               # pick the port
harnais --no-open                                           # serve without opening anything
harnais --resume [name]                                     # reopen a session
harnais --model gpt-5 --no-instructions                     # one-run overrides
harnais --headless "fix the failing tests"                  # one-shot task
harnais --headless "refactor X" --context notes.md --permissions allow --yes
harnais --headless "fix it" --json                          # one JSON object on stdout
harnais --help
harnais --version
```

Headless runs cannot ask for approval: a command the chosen permission mode does
not allow is denied, and the denial is returned to the model. Usage errors exit
with status 2, provider failures with status 1. With `--json`, stdout is one
JSON object (`ok`, `summary`, `model`, `duration_seconds`, or `error`), so a
script does not parse the human summary.

## Interface

A plain `harnais` opens the interface in a native window, including a double-click on the exe. The window header switches the model, the thinking level and the permission mode; the Context panel compacts the conversation, and the Sessions panel starts a new conversation or resumes a saved one. Every one of those choices is written to `config.json` or to the session file, so it survives a restart. The window and the terminal shell share one session directory: a second instance stops with a clear message until the first exits. The window shows the page in a system web view with a dark title bar and an app icon; close the window to stop the server. It uses WebView2 on Windows, WKWebView on macOS, and WebKitGTK on Linux. Linux needs the WebKitGTK 4.1 and GTK 3 development packages at build time (`libwebkit2gtk-4.1-dev libgtk-3-dev libdbus-1-dev pkg-config` on Debian/Ubuntu, `webkit2gtk4.1-devel gtk3-devel dbus-devel` on Fedora). macOS needs the Xcode command line tools for the system frameworks. `--web` serves the same page in the browser instead (and is the fallback when the platform has no web view); `--no-open` prints the URL without opening anything. `--tui` starts the terminal shell instead. A pipe starts the window too; use `--classic` for the scrollback REPL.

### Themes

Three themes: `orbit`, `atelier` and `flux`. Switch with `/theme <name>` in the terminal or the theme menu in the header; the choice is saved to `config.json`.

| Orbit | Atelier | Flux |
| --- | --- | --- |
| ![Orbit theme](assets/screenshot-theme-orbit.png) | ![Atelier theme](assets/screenshot-theme-atelier.png) | ![Flux theme](assets/screenshot-theme-flux.png) |

### Terminal shell (`--tui`)

![Terminal shell](assets/HelloGithub.png)

The terminal shell fills the screen and has three panes:

- **Harnais rail** (left): theme, sessions, context (model, directory, skill,
  thinking level) and discovered skills.
- **Transcript** (middle): your turns, the streamed answer and one card per tool
  call with its command and output. Scroll with the mouse or `PgUp`/`PgDn`,
  `Ctrl+End` returns to the newest line.
- **Activity** (right): recent tool calls, subagents, permissions and token use.

Below them sit the input line, a hint or live command menu, and a status bar.
`/theme orbit|atelier|flux` repaints the whole layout live and saves the choice
to `config.json`. `Tab` completes commands, their arguments, skill names and
paths. `Ctrl+C` clears the input, or interrupts the running turn. `Ctrl+Q`,
`Ctrl+D` and `/exit` leave the interface and restore the terminal.

The transcript renders Markdown: bold, italics, inline code, fenced code
blocks, headings, lists and links.

For pipes, tests and the previous look, `--classic` starts the scrollback REPL
with rustyline input and the pinned status bar. The agent loop, tools,
permissions and commands are the same in both interfaces.

### Web interface

`harnais` (or `harnais --web`) serves one page on `127.0.0.1` (port 7878 by default) and prints
a URL with a random token; every route needs that token. The page has glass
panels, rounded corners and the same three themes. It streams the answer, shows
tool cards and approvals, and keeps a message queue: type while the agent works,
then edit, reorder or delete a queued message before it is sent. `Ctrl+K` opens
the skills drawer, where the marketplace installs a skill only after showing its
heuristic scan. The server is loopback only and stops with `Ctrl+C`.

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

`/permissions <mode>` · `/model <name>` · `/think <off|low|medium|high>` · `/cost` · `/compact` · `/subagents [perm <mode>|result <id>|cancel <id>]` · `/skills [show|rm|export|import|marketplace|scan <name>|install <name>]` · `/skill <name> [args]` · `/continue` · `/clear` · `/save [name]` · `/resume [name]` · `/sessions [rm <n>]` · `/session resume [name]|export <file>|import <file>|rename <name>` · `/help` · `/exit`

`Tab` completes commands, their arguments, skill names and paths in both
interfaces; `↑`/`↓` walk the history; `Ctrl+C` clears the line at the prompt, or
interrupts the running command during a turn (the turn is rolled back and the
session keeps going).

## Skills

A skill is a prompt plus the permissions it may use, stored in
`.harnais/skills/<name>/SKILL.md` in the project, or in the user state
directory (see Sessions). The old `~/.harnais/skills/` is still read:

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

`/skills` lists them, `/skills show <name>` prints the prompt, `/skill <name>`
activates one and `/skill off` clears it. The web drawer and `/skills` also read the `SKILL.md` folders of Claude Code (`~/.claude/skills`, `.claude/skills`), Codex (`~/.agents/skills`, `.codex/skills`), Cursor, Gemini CLI and Copilot (`~/.copilot/skills`, `.github/skills`). Those folders are read-only: `/skills rm` refuses them and the web shows a read-only badge. `tools` filters the schemas offered to
the model and `allow` narrows the commands the skill may run; a skill can only
make the global policy stricter. `/skills export <name> <file>` and
`/skills import <file>` move versioned JSON files; an imported skill is shown
for review before use.

`/skills marketplace` lists the built-in catalog (`rust-review`, `test-fixer`,
`docs-writer`, `commit-helper`). `/skills scan <name>` prints a heuristic report
(remote scripts, destructive commands, secrets, prompt injection) and
`/skills install <name>` installs a catalog skill, asking first when the scan is
dangerous. The scan is a warning, not an antivirus. The web drawer shows the same
report for every installed and catalog skill.

The web drawer also has **Browse the internet**. It searches the public
skills.sh index through `api.skyll.app` (no account or key), shows the source
and install count, and installs a result with one click. The server downloads
the SKILL.md, scans it, and writes only that file under `.harnais/skills`;
supporting files stay on the source site. A dangerous verdict or an existing
skill needs an explicit confirmation. Set `HARNATS_SKILLS_API` to use a mirror.

## Sessions

Conversations and user skills live in the state directory:
`~/Library/Application Support/harnais/` on macOS, `$XDG_STATE_HOME/harnais/`
(default `~/.local/state/harnais/`) on Linux, and `~/.harnais/` on Windows.
Set `HARNATS_STATE_DIR` to move it. On the first launch after the move,
`~/.harnais/sessions` and `~/.harnais/skills` are copied there; nothing is
deleted, and a file already in the new root wins. Sessions are versioned JSON
files, autosaved after every turn, with settings and the working directory
travelling with them.
Writes are atomic, and a session cut in the middle of a tool call is repaired on
load before it is sent back to the model. `/session rename` renames the current
file, `/sessions rm <n>` deletes one, and old timestamped autosaves are pruned
beyond 50 files.

## Tool budget

`max_tool_rounds` (default 30) is a starting budget. While at least half of the
last five tool results are new, it is extended, up to 3× the base; a run that
repeats the same command and output gets no extension. When a budget truly runs
out, the model is asked for a final summary of what it did and found.

## Project instructions

`AGENTS.md` and `CLAUDE.md` in the working directory are added to the system
prompt (capped at 50 KiB each). Pass `--no-instructions` for a run that must
ignore them.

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
  FEATURES.md          porting-era feature status (French)
  ../FEATURES.md       prioritized roadmap from issue #1 and this review
  ../docs/architecture.md  runtime overview
  src/
    main.rs            CLI, classic interactive loop, session/skill commands
    tui.rs             full-screen shell: rail, transcript, activity, prompt
    ops.rs             command logic shared by both interfaces
    theme.rs           orbit/atelier/flux palettes
    config.rs          config.json and .env loading
    provider.rs        OpenAI-compatible HTTP/SSE client, tool schemas, usage
    agent.rs           interactive, headless and subagent tool loops
    tools.rs           shell, native file tools and permission modes
    skills.rs          SKILL.md parsing, discovery, import/export
    guard.rs           repetition detection and round limits
    subagents.rs       worker threads, status, approvals, cancellation
    sessions.rs        atomic session files, sanitising, export/import
    render.rs          ANSI Markdown, live answer, tool panels
    statusbar.rs       reserved scroll region and bottom bar
    ui.rs              rustyline input, history, completion and live hint
```

## Limits

- Windows and Unix both compile; only Windows/MSVC has been built and run here,
  so the Unix process-group and file-permission paths are unverified.
- The status bar needs VT processing (enabled at startup on Windows) and is
  best-effort on Windows consoles.
- `--classic`: a window resize is reconciled at the next prompt or repaint,
  because the input library has no resize event.
- The full-screen transcript shows plain text, not Markdown, and tool output is
  capped at 18 lines with no expander yet.
- Restoring the terminal relies on normal exit or unwinding: a hard kill leaves
  the console in the alternate screen.
- Ctrl+C during a turn is noticed when the provider sends data; a silent
  provider delays cancellation.

More detail: [`FEATURES.md`](FEATURES.md), [`rust-port/README.md`](rust-port/README.md),
[`rust-port/AUDIT.md`](rust-port/AUDIT.md),
[`rust-port/PORTING_REPORT.md`](rust-port/PORTING_REPORT.md).
