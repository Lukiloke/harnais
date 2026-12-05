# BETA - hArnaïs

A minimal terminal AI coding agent — ~1,200 lines of Python, no framework. You talk to an OpenAI-compatible model; it runs a tool loop against your shell, spawns background subagents, and asks before doing anything dangerous.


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
cp your-config-into config.json        # base_url, model, permissions
echo 'HARNESS_API_KEY=sk-...' >> .env  # or export it

./venv/bin/python main.py                            # interactive
./venv/bin/python main.py --headless "fix the failing tests"
./venv/bin/python main.py --headless "refactor X" --context notes.md --permissions allow
```

Requires Python 3.10+.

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

Every completed turn autosaves to `~/.harnais/sessions/current.json` (atomic write — a crash never leaves a truncated file). On startup you'll see a hint if one exists; `/resume` brings it back (sanitized: interrupted tool calls are repaired, the system prompt is refreshed, thinking/permission settings are restored). `/save <name>` snapshots, `/sessions` lists, `/export`/`/import` move sessions between machines. Subagents are live threads and intentionally do not survive a resume.

Tab completes commands; ↑↓ walks history; Ctrl+C with text clears the line.

## Notes

- Permission checks are prefix-based — not a security boundary.
- One tool: `bash`. No diff previews before writes.
- Denials are fed back to the model so headless runs can route around blocked commands.
