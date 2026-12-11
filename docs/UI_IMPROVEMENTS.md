# UI improvements — competitor scan and next steps

Written 2026-12-11, after shipping the local web interface (`harnais --web`),
the message queue and the skills marketplace. The goal is a modern, calm,
interactive surface for the same agent loop the terminal shells use.

## What shipped

| Change | Where |
|---|---|
| Glass, rounded, three-theme interface served on loopback with a random token | `rust-port/src/web_assets.rs`, `rust-port/src/web.rs` |
| Streaming answer, reasoning line, tool cards, live activity and token use | `web.rs` (`TurnUi` adapter) |
| Approval modal for commands the permission mode does not allow | `web.rs` + page |
| Message queue: type while busy, edit, delete, reorder, auto-send next | `web.rs` (`Queue`), page |
| Skills marketplace: built-in catalog, install/remove/activate, heuristic scan with findings | `skills.rs`, page drawer |
| Welcome state with suggestion chips | page |
| Theme switch persisted to `config.json` | page + `config.rs` |

## What competitors do that is worth copying

| Product | Idea | Why it fits harnais | Size |
|---|---|---|---|
| Claude Code | Queue a message while the agent works, then edit or drop it before it runs | Already shipped in the web UI; the TUI still has no queue | S |
| Claude Code | Plan mode: the agent proposes a plan, the user approves before any write | Cheap to add on top of the approval modal; avoids surprise edits | M |
| Claude Code | Hooks (`PreToolUse`/`PostToolUse`) so a repo can lint or block a tool call | The roadmap already lists it; the web UI can show hook results as tool cards | M |
| Cursor | Checkpoints per turn with a one-click restore | Native `write_file`/`edit_file` are immediate; one bad edit is unrecoverable today | L |
| Cursor | Inline diff review before a file write is applied | The web page can render a diff card and reuse the approval gate | M |
| Cursor | Background agents with a status list | `spawn_subagent` exists; the web activity panel is the natural home | S/M |
| Orca | Find in chat and quote a previous message into the composer | Long sessions need it; the transcript is already in the DOM | S |
| Orca | Per-message actions (copy, retry, branch from here) | Retry is the most useful; branching needs a message index in the session format | M |
| Traycer | Review the plan as a checklist before execution | Pairs with plan mode; the queue can hold the approved steps | M |
| Nekko | Marketplace shelves with categories and a one-click install | The catalog is flat today; categories are a data change only | S |
| Zed | Agent panel with a compact context header and a model picker | The web header already shows model/cwd; add a model picker | S |
| Warp | Command blocks that can be collapsed and copied | Tool cards are close; add collapse and copy | S |
| Amp | Threads that can be forked and compared | Later; needs a session tree | L |

## Prioritized next steps

1. **Queue in the TUI** (S): the web UI proved the semantics; reuse `Queue`
   behind a small shared module so both interfaces behave the same.
2. **Find in transcript + quote to composer** (S): `Ctrl+F` in the page, a
   quote button on each message.
3. **Tool card collapse/copy** (S): keep the first lines, expand on click, copy
   the full output.
4. **Plan mode** (M): a `/plan` toggle that makes the model propose steps and
   blocks writes until the user approves the plan.
5. **Checkpoints** (L): snapshot files touched by a turn, restore from the
   activity panel. This is the largest safety win.
6. **Marketplace categories and remote index** (S/M): shelves in the drawer,
   optional `index.json` URL with the same scan gate.
7. **Model picker in the header** (S): list configured models, switch per
   session, persist like the theme.
8. **Diff review before writes** (M): render the pending edit, approve or
   reject, then apply.

## Design notes

- Glass is a thin layer: `backdrop-filter`, one border, one inner highlight.
  It must stay readable in all three themes; the `atelier` light theme uses a
  stronger white glass instead of a dark one.
- The page polls `/api/state` every 700 ms and skips rendering when `version`
  did not change. Streaming bumps the version, so text still appears live.
- The server is loopback only and every route needs the token from the printed
  URL. There is no CORS header and no static file serving.
- The scan is heuristic (remote scripts, destructive commands, secrets, prompt
  injection). It is a warning, not an antivirus; the drawer says so.
