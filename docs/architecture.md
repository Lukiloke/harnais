# Architecture

## Process and turn loop

`main.rs` loads `config.json`/`.env`, then either runs one headless task or the
interactive REPL. One interactive turn is `agent::chat_with_skill`:

1. `Guard` advances the tool-round budget and, near the cap, adds a one-shot
   wrap-up system message to the request (never to the saved history).
2. `request_messages` builds an owned copy when project instructions, a skill
   prompt or the nudge must be added; the base system prompt stays first.
3. `Provider::complete` performs one streaming or plain chat-completions call.
4. Streamed tool calls are executed in order. `bash` goes through the permission
   policy; native file tools are dispatched by name; `spawn_subagent` and
   `subagent_status` delegate to `SubagentManager`.
5. The assistant text and each tool result are appended to the conversation.
   Ctrl+C truncates the turn back to its start mark.
6. When the budget is exhausted, one tool-less request asks for a closing
   summary.

## Configuration and discovery

`config::discover` searches the working directory, the executable directory and
`~/.config/harnais`; a user-level file is a base overridden by a project file.
`.env` is searched independently and fills only unset process variables, so
shell commands inherit the same environment. `/permissions` and `/model` write a
single field back atomically without dropping fields written by another process.

## Sessions

`SessionStore` writes versioned JSON atomically under `~/.harnais/sessions/`.
`current.json` is the pre-turn slot; each conversation gets one timestamped
autosave whose name is chosen on the first user turn. Loading replaces the
system prompt, repairs an incomplete tool-call tail and applies stored thinking,
permissions, working directory and skill. `prune_autosaves` removes old
timestamped files, never named saves.

## Skills

A skill is `<root>/.harnais/skills/<slug>/SKILL.md`: front matter
(`name`, `description`, `tools`, `allow`, `permissions`) and a prompt body.
Roots are searched user → executable → project, so the project wins. Activation
is per REPL: the prompt is injected per request (not persisted), `tools` filters
the schemas offered to the model, and `allow`/`permissions` can only narrow the
global policy. Import/export uses versioned JSON and the same atomic write path
as sessions.

## Tools and permissions

`tools::approved` implements the three prefix modes and is deliberately weak.
`PermissionMode` is global for the main agent, per manager for subagents and
optional per skill. Native tools (`read_file`, `write_file`, `edit_file`,
`glob`, `grep`) are dispatched in `agent::run_tool`; a skill that does not list
them cannot call them.

## Subagents

Each worker is a thread with its own conversation and the manager's permission
mode. A command needing approval parks the worker on a channel; the REPL pumps
those requests between turns with `pump_permissions`. Headless workers deny
instead of waiting. `wait_progress` lets a parent yield briefly after spawning.

## Terminal

`render` emits ANSI Markdown and tool panels; `statusbar` reserves the bottom
rows with DECSTBM and redraws on changes; `width` accounts for wide characters
and SGR escapes. `ui` owns rustyline input, history, Tab completion, the live
slash-command hint and multi-line Ctrl+J.

## Delivery

`.github/workflows/rust.yml` runs fmt/clippy/tests on Windows and Linux.
`.github/workflows/release.yml` builds the Rust binary for Linux, macOS and
Windows on a `v*` tag; `build.sh` packages the same binary locally.
