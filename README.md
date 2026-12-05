# BETA - hArnaïs

A minimal terminal AI coding agent — ~1,200 lines of Python, no framework. You talk to an OpenAI-compatible model; it runs a tool loop against your shell, spawns background subagents, and asks before doing anything dangerous.


## Features

- Interactive TUI with an anchored input bar — like the status bar, the
  typing prompt is reserved outside the transcript's scroll region: it
  stays visible and fixed at the same row while the model works, and text
  typed mid-turn appears immediately. Anything you submit while a turn is
  running is queued and runs after it; Ctrl+C interrupts the current turn
  (queued prompts keep their place); a pending y/n turns the bar red.
- Bash command usage
- Permission system
- Subagents
- Thinking
- Headless mode with custom context


![hArnaïs TUI](assets/HelloGithub.png)

## Setup

```bash
python -m venv venv && ./venv/bin/pip install -r requirements.txt
cp your-config-into config.json        # base_url, model, permissions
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

## Releasing

Push a tag and CI builds all three platforms automatically (~15 min):

```bash
git tag v0.1.0 && git push origin v0.1.0
```

Build locally with `./build.sh` (requires `gcc`, `python3-devel`, `patchelf`; uses
Nuitka onefile mode with a cached extraction dir so launches stay fast — openai's
lazy module imports need explicit `--include-module` flags, which the script
generates). Rebuilds are fast thanks to ccache.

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
tests/         unit tests for streamed tool-call reassembly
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

`/permissions <mode>` · `/think <off|low|medium|high>` · `/subagents [perm <mode>]` · `/continue` · `/clear` · `/save [name]` · `/resume [name]` · `/sessions` · `/export <file>` · `/import <file>` · `/exit`

## Sessions

Every completed turn autosaves (atomic write — a crash never leaves a truncated file) to `~/.harnais/sessions/<timestamp>-<slug-of-your-first-prompt>.json`, so sessions are named after the conversation. On startup you'll see a hint if one exists; `/session resume` shows the list to pick from (or `/session resume <name>`, partial names match). Loaded sessions are sanitized: interrupted tool calls are repaired, the system prompt is refreshed, thinking/permission settings are restored. `/session export <file>` / `/session import <file>` move sessions between machines. Subagents are live threads and intentionally do not survive a resume.

Tab completes commands; ↑↓ walks history; Ctrl+C with text clears the line.

While the model is working, the input bar stays anchored on its reserved
row: its color shows the state (purple idle · grey working · red y/n
question). Prompts submitted mid-turn are queued and run in order when
the current turn finishes; slash commands submitted mid-turn run when you
next press Enter. A worker y/n permission question shows up on the
pinned prompt — answer it with `y`/`n` + Enter (empty Enter denies).
Ctrl+C interrupts the current turn at the next safe point; queued prompts
keep their place. Subagent approvals are answered with Enter on an empty
box while busy.

## Notes

- Permission checks are prefix-based — not a security boundary.
- One tool: `bash`. No diff previews before writes.
- Denials are fed back to the model so headless runs can route around blocked commands.
