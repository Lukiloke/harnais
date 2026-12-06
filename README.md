# BETA - hArnaïs

The Rust implementation of this agent lives in [`rust-port/`](rust-port/README.md) — build it with `cargo build --release --manifest-path rust-port/Cargo.toml`. Everything below describes the Python reference.

A minimal terminal AI coding agent ; ~3,200 lines of Python, no framework. You talk to an OpenAI-compatible model; it runs a tool loop against your shell, spawns background subagents, and asks before doing anything dangerous.


## Features

- Interactive TUI 
- Bash command usage
- Permission system
- Subagents
- Thinking
- Headless mode with custom context


![hArnaïs TUI](assets/HelloGithub.png)

## Setup

```bash
python -m venv venv && ./venv/bin/pip install -r requirements.txt
cp config.example.json config.json    # base_url, model, permissions
echo 'HARNESS_API_KEY=sk-...' >> .env  # or export it

./venv/bin/python main.py                            # interactive
./venv/bin/python main.py --headless "fix the failing tests"
./venv/bin/python main.py --headless "refactor X" --context notes.md --permissions allow
```

Requires Python 3.10+.

## Install (no Python needed)

Grab the single-file binary from [Releases](../../releases) — no Python install required:

```bash
chmod +x harnais-linux-x86_64
./harnais-linux-x86_64          # first run asks for provider, model and API key
```

First launch runs a setup wizard and saves your config to `~/.config/harnais/`
(`config.json` + `.env`, chmod 600) — works for all projects. Any project can
override with a local `config.json`.

Binaries are built for Linux x86_64, macOS arm64 and Windows x86_64. On macOS the
binary is unsigned — right-click → Open, or `xattr -d com.apple.quarantine harnais`.


## Layout

```
main.py                 launcher shim
harness/
  main.py      interactive REPL loop, slash commands
  headless.py  one-shot autonomous runs
  provider.py  OpenAI-compatible client, streaming, tool schema, system prompt
  tools.py     bash execution, permission modes
  guard.py     loop guard: repetition detection + wrap-up nudge + hard cap
  subagents.py threaded background agents with delegated permissions
  ui.py        prompt_toolkit session, completers, live subagent toolbar
  render.py    rich output
  config.py    config.json + .env loading
tests/         unit tests: tool-call reassembly, history, queue, sessions, statusbar
```

## Tests

```bash
./venv/bin/pip install -r requirements-dev.txt   # test-only deps (pyte)
for t in tests/test_*.py; do ./venv/bin/python "$t"; done
```

## Permissions

Switch at runtime with `/permissions`; persisted to `config.json`.

| Mode        | Behaviour |
|-------------|-----------|
| `allow`     | read-only commands run free; everything else asks y/n (default) |
| `excluded`  | deny-list (`rm`, `git push`, `sudo`, `curl`, …) always asks; the rest runs free |
| `override`  | everything runs, no prompts |

Subagents get their own mode (`subagent_permissions`, default `excluded`); their pending approvals surface as prompts on the main window.

## Slash commands

`/permissions <mode>` · `/think <off|low|medium|high>` · `/subagents [perm <mode>]` · `/continue` · `/clear` · `/session [resume [name]|export <file>|import <file>]` · `/help` · `/exit`

Sessions autosave after every turn (settings and working directory travel with the file; a resume restores the cwd); `Tab` completes commands, their arguments and file paths.

## Tool budget

The round cap (`max_tool_rounds`, default 30) is progress-aware: an agent still finding new ground gets its budget extended — up to 3× the base — instead of being killed mid-task (deep work like reverse engineering needs many rounds). A stuck agent repeating itself gets no extension; when a budget truly runs out, the model writes a final summary of what it did and found.

