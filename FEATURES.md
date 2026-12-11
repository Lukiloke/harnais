# harnais — feature roadmap

This roadmap is grounded in the Rust binary in `rust-port/` and in
[issue #1](https://github.com/Lukiloke/harnais/issues/1) ("Skills creation and
integration system", open, label *Planned Feature*, fetched 2026-12-11). Each
row says what the item does, why it matters for this agent, where it came from,
a rough size, and what must exist first. Items already shipped are listed so the
gap is visible; the roadmap itself is the "missing" block of each theme.

Issue #1 asks for three things:

1. Let users build their own skills with custom prompts.
2. Let users attach tools to the skills they make.
3. Import/export skills.

Items 2 and 3 are delivered. Item 1 is only half delivered: a user can hand-write
`SKILL.md`, but nothing in the app helps create, edit or validate one.

Size: **S** ≈ a day, **M** ≈ a few days, **L** ≈ one to two weeks, **XL** needs a
design pass. Priority: **P0** blocks daily use, **P1** high leverage, **P2**
comfort, **P3** later.

## Start here

1. **`/skills new` — create a skill inside the app** (issue #1, S/M): prompt for
   name, description, tools, command patterns and prompt text, validate, write
   `SKILL.md`, offer `/skill <name>`. Prerequisite: none; reuse `skills::install`
   and the existing frontmatter parser.
2. **Markdown in the transcript** (UX, M): the full-screen pane prints plain
   text while `--classic` renders Markdown. Render headings, lists, code blocks
   and inline code into styled ratatui lines. Prerequisite: none.
3. **Terminal restore hardening** (safety, M): restore the terminal on panic and
   on a hard kill request, and poll for Ctrl+C while the provider is silent. See
   *Known limitations*.
4. **`/skills edit` and model-drafted skills** (issue #1, M/L): edit tools,
   permissions and prompt; let the model draft a skill that the user reviews
   before it is written. Prerequisite: `/skills new`.
5. **Session lock** (sessions, M): one writer per session file, clear error for
   a second terminal. Prerequisite: none.

## 1. Agent loop and tooling

| Item | What it does | Why it matters here | Source | Size | Prerequisites |
|---|---|---|---|---|---|
| Multi-round tool loop with budget and wrap-up | Runs tools until the model answers; extends the round budget while progress is new; asks for a final summary when it runs out (done) | The core of the agent; long tasks either finish or close cleanly | Code | — | — |
| Native file tools (`read_file`, `write_file`, `edit_file`, `glob`, `grep`) | File edits without a shell round trip (done) | Fewer approval prompts and exact edits | Code | — | — |
| Shell approval modes | `allow` / `excluded` / `override` prefixes, `y`/`a`/`n` modal (done) | Convenience gate, not a security boundary | Code | — | — |
| Background subagents | `spawn_subagent`, `subagent_status`, results, cancel, own permission mode (done) | Long side work without blocking the transcript | Code | — | — |
| MCP stdio client | Connect external tool servers, expose their tools next to the built-ins | Biggest ecosystem win; today only the fixed tool set exists | Review | L | Tool schema merging; approval policy for external tools; `/mcp` config format |
| Pre/PostToolUse hooks | Run a command before/after a tool call (lint, format, block) | Lets a project enforce its own checks without patching the core | Review | M | Decide: observe, block or rewrite? Hooks need the same permission gate |
| Checkpoints and `/undo` | Snapshot touched files per turn, restore on demand | Native writes are immediate; one bad `edit_file` can ruin a file | Review | L | File snapshot store; `/undo` UI; decide copy-based or Git-based |
| Per-subagent model and budget | Choose model and `max_tool_rounds` per worker | Cost control and fewer runaway workers | Review | M | Config schema per subagent |
| Stream resume/reconnect | Continue a cut SSE response instead of failing the turn | Long answers on unstable networks | Review | L | Provider-side resume support; request bookkeeping |

## 2. Skills (issue #1)

| Item | What it does | Why it matters here | Source | Size | Prerequisites |
|---|---|---|---|---|---|
| `SKILL.md` prompt + frontmatter | Name, description, prompt, optional metadata (done) | The unit issue #1 asks for | Issue #1 | — | — |
| `tools:` narrows the tool schemas | A skill only sees the tools it lists (done) | Keeps a review skill away from `write_file` | Issue #1 (item 2) | — | — |
| `allow:` / `permissions:` can only tighten | Command patterns and a stricter mode (done) | A skill cannot widen the global policy | Issue #1 (item 2) | — | — |
| Import/export of versioned JSON | `/skills export <name> <file>`, `/skills import <file>` in both interfaces (done) | Share skills between machines and people | Issue #1 (item 3) | — | — |
| Built-in marketplace | Four starter skills, `/skills marketplace`, install/remove/activate from the web drawer (done) | A new user has nothing to install from | Review | — | — |
| Heuristic risk scan | Remote scripts, destructive commands, secrets and prompt injection, shown before install (done) | Installing a shared prompt is running someone else's instructions | Review | — | — |
| Remote marketplace index | Optional `index.json` URL with the same scan gate and categories | The built-in catalog is small and offline | Review | M | Index schema; fetch with a timeout; signature decision |
| In-app creation: `/skills new` | Guided creation of a skill and its prompt, with validation | Issue #1's first half is still manual file editing | Issue #1 | S/M | Frontmatter parser; `skills::install` |
| In-app editing: `/skills edit` | Change description, tools, allow list and prompt; re-validate | Tools change often; hand-editing YAML is error prone | Issue #1 | M | `/skills new` |
| Model-drafted skills | A tool or command lets the model propose a skill; the user reviews and accepts | The agent can capture a workflow it just performed | Issue #1 | L | `/skills new`; an approval modal that shows the whole prompt |
| Skill browser in the rail | Select and activate a skill with the keyboard | The rail lists skills but cannot start one | Review | S | None |
| Skill-scoped model and budget | Each skill can pick a model or a smaller round budget | Expensive or narrow skills deserve limits | Review | M | Config schema |

## 3. TUI and UX

| Item | What it does | Why it matters here | Source | Size | Prerequisites |
|---|---|---|---|---|---|
| Three-pane full-screen shell | Rail, transcript, activity, prompt, status (done) | The default interface; the old REPL stays behind `--classic` | Review | — | — |
| Three themes, live switch, persisted | `orbit`, `atelier`, `flux` via `/theme` (done) | Identity and readability | Review | — | — |
| Scroll, mouse wheel, resize | Follow mode, `PgUp`/`PgDn`, `Ctrl+End` (done) | Usable long transcripts | Review | — | — |
| Shared Tab completion and live `/` menu | Commands, arguments, skill names and paths complete the same way in both interfaces (done) | README promised it; the shell only completed command names | Review | — | — |
| Markdown in the transcript | Headings, lists, code blocks, inline code rendered as styled lines | Answers are Markdown; today the pane shows the raw markers | Review | M | A `render` → ratatui line adapter |
| Tool cards: collapse/expand | Show a few output lines with a key to expand the full output | Output is cut at 18/24 lines with no way to see the rest | Review | S/M | Scroll model that supports a focused card |
| Transcript search | `/find` or `Ctrl+F` over the transcript | Finding an earlier command in a long session | Review | M | None |
| Multi-line input | `Ctrl+J` newline and a taller prompt box | The classic shell has it; the full-screen one does not | Review | S | Prompt layout that grows |
| Status bar: live tokens and cost | Show tokens and an estimated cost as they change | Cost is only visible through `/cost` and a rail line | Review | S/M | Pricing table in config |
| Turn-finished bell/flash | Terminal bell or a visible marker when a long turn ends | The user looks away during long runs | Review | S | None |
| Selectable text and copy | Mouse selection that copies instead of scrolling | Copying an answer or a command is a common need | Review | M | Mouse-mode policy; clipboard crate decision |

## 4. Web interface

| Item | What it does | Why it matters here | Source | Size | Prerequisites |
|---|---|---|---|---|---|
| Local glass UI with three themes | `--web` serves one page on loopback with a random token (done) | A modern surface without a framework or a new dependency | Review | — | — |
| Streaming, tool cards, approvals | The same `TurnUi` events reach the browser (done) | The agent loop is shared, not forked | Code | — | — |
| Message queue | Type while busy; edit, delete, reorder; auto-send next (done) | Competitors all queue; typing during a turn is common | Review | — | — |
| Skills drawer with scan | Install/remove/activate and read the scan findings (done) | The marketplace needs a UI, not only commands | Review | — | — |
| Queue in the TUI | Reuse the same queue semantics in the terminal shell | The web UI has it, the TUI does not | Review | S | Shared queue module |
| Find in transcript and quote | `Ctrl+F`, quote a message into the composer | Long sessions need retrieval | Review | S | None |
| Tool card collapse and copy | Keep the first lines, expand on click, copy the output | Output is long and currently always shown | Review | S | None |
| Plan mode | Propose steps, block writes until the plan is approved | Pairs with the approval modal | Review | M | Plan state in the turn |
| Diff review before a write | Show the pending edit and approve or reject it | Native writes are immediate | Review | M | Diff renderer; approval gate |
| Model picker in the header | Switch model per session and persist it | The header only displays the model | Review | S | `/model` plumbing |

## 5. Sessions and persistence

| Item | What it does | Why it matters here | Source | Size | Prerequisites |
|---|---|---|---|---|---|
| Autosave per conversation, resume, rename, prune | One file per conversation, atomic writes; 50 autosaves kept (done) | Nothing is lost between turns | Code | — | — |
| Export/import and tool-call repair | Versioned JSON, truncated tool tails repaired on load (done) | A crashed session stays sendable | Code | — | — |
| Session lock | One process owns a session file; the second gets a clear message | Two terminals can overwrite each other today | Review | M | Lock file or advisory lock; stale-lock cleanup |
| Session titles | A short title from the first user turn instead of a timestamp slug | The rail shows long timestamp names | Review | S | None |
| `/sessions` picker in the shell | Arrow-key selection with a preview | Number typing is the only way today | Review | S/M | None |
| Resume restores the skill | A saved session remembers its active skill | Today resume clears the skill | Review | S | Skill name in `SessionSettings`; decide whether the prompt is re-read |
| Archival/compaction on resume | Warn when a session is near the context limit and offer `/compact` | Long sessions fail at the provider with a 400 | Review | S/M | Token estimate |

## 6. Providers and models

| Item | What it does | Why it matters here | Source | Size | Prerequisites |
|---|---|---|---|---|---|
| OpenAI-compatible SSE client with retries | Streaming, usage, reasoning field, 408/429/5xx retries (done) | One client for many endpoints | Code | — | — |
| `/model` persists and applies live | Model switch without restart (done) | Quick A/B of models | Code | — | — |
| Request extras in config | `temperature`, `max_tokens`, extra headers | Some endpoints need them; today the body is fixed | Review | S | Config schema; body merge |
| `/models` list | Query `GET /models` and choose from a list | Guessing model names is the common failure | Review | M | Provider client method |
| Multiple provider profiles | Named base_url/key/model sets, switch by name | Work and local endpoints side by side | Review | L | Config schema versioning; `/provider` command |
| Cost estimate | Price table per model, tokens × price | Usage exists but has no money value | Review | S/M | Pricing config |
| Real-provider smoke test | One opt-in test against a real endpoint | Tests stop at a local stub today | Review | S | Owner-supplied key; CI secret decision |

## 7. Safety and terminal robustness

| Item | What it does | Why it matters here | Source | Size | Prerequisites |
|---|---|---|---|---|---|
| Alt-screen, raw mode and cursor restored on exit | `Drop` restores on normal return and unwinding (done) | A broken terminal is unrecoverable for a user | Code | — | — |
| Restore on panic | Install a panic hook that leaves the alternate screen before the message prints | A panic inside a draw leaves the shell unusable | Review | S | The same restore routine as `Drop` |
| Restore on hard termination | Handle Ctrl+Break/SIGTERM and restore before exit | `Drop` does not run on a hard kill | Review | M | OS signal hook that can reach the terminal state |
| Prompt interrupt without stream data | Cancel within a keypress even when the provider is silent | Ctrl+C latency today equals the next byte from the provider | Review | M/L | Non-blocking read or a separate event thread shared with the UI |
| Command audit log | Append every executed command and its decision to a local file | Useful after an autonomous run | Review | M | Log location and rotation decision |
| Subagent approvals during a turn | Pump approvals while the main turn is running | Today a worker that needs approval waits for the turn to end | Review | S/M | Modal readable from the turn callback |

## 8. Packaging and delivery

| Item | What it does | Why it matters here | Source | Size | Prerequisites |
|---|---|---|---|---|---|
| One static binary | Release build with no runtime (done) | The project's main promise | Code | — | — |
| CI for fmt, clippy, tests | `.github/workflows/rust.yml` (present, not yet seen green on GitHub) | Catches Linux-only breakage | Code | S | Confirm the workflow runs |
| Linux/macOS builds | Build and smoke-test the binary on each platform | Only Windows/MSVC has been run here | Review | M | CI matrix; Unix permission paths verified |
| Installers | `cargo install`, MSI/winget, Homebrew, Linux packages | Distribution beyond copying a file | Review | L | Signed binaries; release naming |
| `--version` in the status bar | Show the binary version in the rail | Bug reports then name the build | Review | S | None |

## 9. Testing and verification

| Item | What it does | Why it matters here | Source | Size | Prerequisites |
|---|---|---|---|---|---|
| Mock-provider unit and e2e tests | Tool loop, skills, sessions, compaction, subagents (done) | Fast, offline, no key | Code | — | — |
| Checked-in PTY smoke test | Drive the real binary in a ConPTY session and assert screen text | The UI is currently verified by a throwaway harness | Review | M | ConPTY driver in the repo; CI support decision |
| Failing-test gate for every bug | Each fixed bug keeps a regression test | The project convention; several UI bugs had none | Code | S | None |
| Session-file fuzzing | Malformed and huge session files are rejected safely | Sessions are loaded from disk on resume | Review | M | None |

## Known limitations and risks this roadmap removes

- **No restore on a hard kill or panic.** `Screen::drop` is the only restore
  path. A panic is covered by unwinding today, but nothing else is; a terminal
  that needs `reset` is the worst failure this app can produce.
- **Ctrl+C latency with a silent provider.** The interrupt is polled when stream
  data or an event arrives. A provider that hangs delays cancellation until the
  HTTP deadline. The signal handler sets the flag, so the turn does end — late.
- **The transcript is plain text.** Markdown markers are shown literally in the
  full-screen shell, while `--classic` renders them.
- **Tool output is capped.** The transcript keeps 18 lines and the activity card
  one line per call; there is no way to expand.
- **No in-app skill creation.** Issue #1's first request is still a manual
  `SKILL.md` edit.
- **Subagent approvals wait for the main turn.** The shell pumps them between
  turns.
- **No session lock.** Two terminals can write the same session file.
- **No MCP, hooks, checkpoints or `/undo`.** The tool set is fixed and native
  writes are immediate.
- **No real-provider test.** Compatibility is proven against a local stub only.
- **Only Windows/MSVC has run here.** Unix process-group and file-permission
  paths compile but are unverified.
- **Narrow terminals.** Below roughly 76 columns the rail and activity panes
  squeeze the transcript; text truncates per pane but the layout is tight.

## Already delivered from this roadmap's themes

- Skills: `SKILL.md` prompts, `tools:` filtering, `allow:`/`permissions:`
  narrowing, import/export, project/user/exe discovery (issue #1 items 2–3).
- Full-screen shell with three themes, live `/theme`, mouse/PgUp/PgDn scroll,
  resize handling, shared Tab completion and live `/` menu.
- Shared command logic: `/model`, `/theme`, `/think`, `/permissions`, `/compact`,
  `/cost`, `/save`, `/resume`, `/sessions [rm n]`, `/session
  resume|export|import|rename`, `/skills show|rm|export|import`, `/skill`,
  `/export`, `/import`.
- Sessions: autosave, resume, rename, prune, atomic writes, repair of a cut tool
  tail, export/import.
- Safety: approval modal, always-approve, interrupt rollback of the turn.
- Web interface: `--web`/`--web-port`, glass page, streaming, tool cards,
  approvals, message queue with edit/delete/reorder, theme switch, skills drawer.
- Skills: built-in marketplace, heuristic risk scan, `/skills
  marketplace|scan|install` in both interfaces.
