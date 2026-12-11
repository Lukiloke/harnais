# Web UI, message queue and skills marketplace — implementation plan

> **For agentic workers:** steps use checkbox (`- [ ]`) tracking. Each task ends
> with a testable deliverable and its own commit.

**Goal:** add a modern, interactive graphical interface to harnais (local web
app), a message queue with edit/reorder/delete, and a skills marketplace with a
risk scanner.

**Architecture:** the binary gains `--web PORT`, a loopback-only HTTP server with
a random access token. One session lives in shared state; a worker thread runs
the existing `agent::chat_with_skill_ui` loop through a `TurnUi` adapter that
publishes events. The browser polls a JSON state endpoint and posts actions
(send, queue edit/delete/move, approve, theme, skills). No new Rust dependency:
the HTTP/1.1 subset, SSE-free polling and the page are embedded.

**Tech stack:** Rust `std` TCP + threads, existing agent/provider/skills/sessions
modules, one HTML document with CSS/JS.

**Spec:** this file, plus `FEATURES.md` (roadmap) and competitor notes in
`docs/UI_IMPROVEMENTS.md`.

## Global constraints

- No new crate dependency for the UI.
- Server binds `127.0.0.1` only and requires the launch token on every route.
- The TUI stays the default; `--web` is opt-in.
- `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`,
  `cargo test --all-targets` stay green.
- The existing agent loop, approvals and safety gates are unchanged; the web
  layer only implements `TurnUi`.
- Skills are prompts plus shell patterns: the scanner reports heuristics and
  says so; it is not an antivirus.

## Tasks

### Task 1: risk scanner

**Files:** modify `rust-port/src/skills.rs`, tests in the same module.

- [x] `pub struct Finding { severity, rule, detail }`, `pub struct ScanReport { verdict, findings }`
- [x] `pub fn scan(skill: &Skill) -> ScanReport` checks prompt body, `allow` patterns and tool list.
- [x] Rules: remote script execution, destructive shell, privilege escalation, encoded payloads, credential access, exfiltration, prompt injection, over-broad approval.
- [x] Test: clean skill → clean; `curl ... | sh` + `sudo` → dangerous with both rules; `.env` read → review.
- [x] Commit.

### Task 2: marketplace catalog and install gate

**Files:** modify `rust-port/src/skills.rs`.

- [x] `pub struct CatalogSkill { name, description, tools, allow, prompt }`
- [x] `pub fn catalog() -> Vec<CatalogSkill>` with four first-party starter skills.
- [x] `pub fn catalog_skill(name) -> Option<CatalogSkill>` and `pub fn from_catalog(entry, path) -> Skill`.
- [x] Install refuses a `dangerous` verdict unless `force` is set; returns the scan.
- [x] Test: install completes and writes `SKILL.md`; dangerous content is refused without force.
- [x] Commit.

### Task 3: web session state and worker

**Files:** create `rust-port/src/web.rs`.

- [x] `WebState` (config, messages, queue, meta, approval, events) behind one mutex.
- [x] `QueueItem { id, text }`, `send` queues while busy, worker runs queued items in order.
- [x] `WebUi: TurnUi` publishes streamed text, tool cards, reasoning, errors; `confirm` blocks on a condvar until `/api/approve`.
- [x] Actions: send, edit/delete/move a queued item, interrupt, theme, save.
- [x] Unit tests for the queue model (enqueue, edit, move, delete, next-on-idle).
- [x] Commit.

### Task 4: HTTP server and API

**Files:** `rust-port/src/web.rs`, `rust-port/src/main.rs`.

- [x] Parse request line, headers, `Content-Length`, JSON body; respond with
  `Content-Type`, no keep-alive.
- [x] Routes: `GET /`, `GET /api/state`, `POST /api/send`, `/api/queue`,
  `/api/approve`, `/api/interrupt`, `/api/theme`, `/api/skills`,
  `/api/skills/scan`, `/api/skills/install`, `/api/skills/remove`,
  `/api/save`.
- [x] Token check with constant-time comparison; `401` otherwise.
- [x] `--web [--web-port N]` wiring, printed URL with token.
- [x] Test: unknown route 404, missing token 401, state answers JSON.
- [x] Commit.

### Task 5: the page

**Files:** create `rust-port/src/web_assets.rs` (or a `PAGE` const in `web.rs`).

- [x] Glass panels, 20 px radii, gradient background, per-theme accents.
- [x] Chat transcript with user/assistant/tool cards, auto-scroll, live streaming.
- [x] Composer: Enter sends or queues while busy; queue cards with edit, delete,
  move up/down.
- [x] Approval overlay, theme switcher, activity panel, skills drawer with scan
  results and install.
- [x] Keyboard: `Ctrl+K` skills, `Esc` closes overlays, `Shift+Enter` newline.
- [x] Commit.

### Task 6: docs and improvement list

**Files:** modify `README.md`, `rust-port/README.md`, `rust-port/FEATURES.md`;
create `docs/UI_IMPROVEMENTS.md`.

- [x] Document `--web`, the port, the token and the queue semantics.
- [x] Competitor-grounded improvement list with priority and prerequisites.
- [x] Commit.

## Review focus

- Sending while the provider is slow must queue, never block the page.
- An approval prompt must survive polling and cannot be bypassed by another tab.
- The token must not leak into logs; only the launch line prints the URL.
- A malformed or huge request must get an error, not a panic.
- The scanner must not call a clean skill dangerous because of the word "rm" in
  prose without a command shape.
