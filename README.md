# hArnaïs

A minimal, readable terminal AI coding agent — ~1,200 lines of Python, no framework,
no LangChain, no abstraction for abstraction's sake. You talk to an OpenAI-compatible
model; it runs a tool loop against your shell, spawns background subagents, and asks
before it does anything dangerous.

Built to be read. Every module has one job, and the whole loop fits in your head.

## Why

Most agent frameworks bury a simple idea — *call a model, run its tool calls, feed
results back, repeat* — under layers of abstraction. Harness is that loop, written
out plainly, with the parts that actually matter done properly:

- **Streaming with tool-call reassembly.** Tool calls arrive as fragments across
  stream chunks (possibly interleaved). `glue_tool_call` reassembles them by index,
  and it's the one part with unit tests, because it's the part that breaks silently.
- **A real loop guard, not a bare counter.** Three layers: repetition detection
  (same command + same result twice → the model is warned in its own tool output),
  a wrap-up nudge before the cap ("finish now, don't start new work"), and a hard
  cap as the last-resort circuit breaker. See `harness/guard.py`.
- **Process-group-safe shell execution.** Commands run in their own process group
  so a timeout or Ctrl+C kills the whole tree, not just the shell. Output is
  truncated to a 4,000-char tail so one noisy command can't blow the context.
- **Subagents that actually run in the background.** Each is a headless tool loop
  in its own thread with its own message history. When one hits a command its
  permission mode doesn't allow, it *pauses*, and the y/n prompt surfaces on your
  main window — answer it and the subagent resumes.

## Architecture

```
main.py                 launcher shim
harness/
  main.py      interactive REPL loop, slash commands
  headless.py  one-shot autonomous runs (--headless "task")
  provider.py  OpenAI-compatible client, streaming, tool schema, system prompt
  tools.py     bash execution, permission modes (allow / excluded / override)
  guard.py     loop guard: repetition detection + wrap-up nudge + hard cap
  subagents.py threaded background agents with delegated permissions
  ui.py        prompt_toolkit session, completers, live subagent toolbar
  render.py    rich output: banner, tool panels, thinking display
  config.py    config.json + .env loading
tests/
  fake_server.py
  test_glue.py unit tests for streamed tool-call reassembly
```

The core loop (in `provider.chat` and `headless.run_headless`) is:

1. send messages (+ tool results so far) to the model, streaming the reply
2. if the reply contains tool calls → run them through the permission gate →
   append results as `tool` messages → loop
3. if it's plain text → that's the answer; stop

`Guard` wraps every iteration of that loop.

## Permissions

Three modes, switchable at runtime with `/permissions` and persisted to
`config.json`:

| Mode        | Behaviour                                                            |
|-------------|----------------------------------------------------------------------|
| `allow`     | read-only commands (`ls`, `cat`, `grep`, `git status`, …) run free; everything else asks y/n (default) |
| `excluded`  | a deny-list (`rm`, `git push`, `sudo`, `curl`, …) always asks; the rest runs free |
| `override`  | everything runs, no prompts                                          |

Subagents get their own default (`subagent_permissions` in `config.json`, default
`excluded`), and their pending approvals surface as prompts on the main window —
press Enter on an empty input box or just keep working; the pending request is
shown in the bottom toolbar and via `/subagents`.

## Usage

```bash
python -m venv venv && ./venv/bin/pip install -r requirements.txt
cp your-config-into config.json        # base_url, model, permissions
echo 'HARNESS_API_KEY=sk-...' >> .env  # or export it

./venv/bin/python main.py                            # interactive
./venv/bin/python main.py --headless "fix the failing tests"
./venv/bin/python main.py --headless "refactor X" --context notes.md --permissions allow
```

Requires Python 3.10+.

### Slash commands

| Command | Effect |
|---|---|
| `/permissions <mode>` | switch + persist permission mode |
| `/think <off\|low\|medium\|high>` | set thinking level (sent as your provider's thinking arg) |
| `/subagents` | list subagents and their status |
| `/subagents perm <mode>` | change the default permission mode for future subagents |
| `/continue` | resume after a stop |
| `/clear` | clear the screen |
| `/exit` | quit (Ctrl+D also works) |

Tab completes commands and their arguments; ↑↓ walks session history; Ctrl+C with
text in the box clears the line instead of quitting.

### config.json

```json
{
    "base_url": "https://api.inferhub.dev/v1",
    "model": "glm-5.3-flash",
    "max_tool_rounds": 30,
    "thinking_level": "high",
    "thinking_arg": "reasoning_effort",
    "permissions": "override"
}
```

- `thinking_arg` — the request-body field your provider expects for reasoning
  effort (`reasoning_effort` for OpenAI-compatible APIs); set `thinking_level`
  to `null`/`""` to disable.
- `headless_max_rounds` (optional) — autonomous runs and subagents get more
  room than interactive chat (default 40).


## Design notes

- **No dependencies beyond three**: `openai`, `rich`, `prompt_toolkit`. The agent
  logic itself is stdlib.
- **Streaming everywhere in interactive mode** — markdown renders live, thinking
  is shown dimmed with its duration, tool calls print as compact panels with a
  six-line output preview.
- **Denials are fed back to the model.** In headless mode a blocked command
  doesn't dead-end the run; the denial is returned as the tool result so the
  model can route around it.
- **One session object for the whole REPL** — that's what makes ↑↓ history work
  across prompts.

## Known limits (stated honestly)

- One tool: `bash`. File edits happen through shell commands. That's a feature
  for transparency, but it means no diff previews before writes.
- Permission checks are prefix-based (`command.startswith(...)`), so
  `echo rm -rf /` counts as safe. Fine for a personal tool on a machine you
  control; not a security boundary.
- Subagents share the working directory and don't coordinate with each other —
  coordination is the main agent's job.
