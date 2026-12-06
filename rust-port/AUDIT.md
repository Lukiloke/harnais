# Rust port audit: findings, scope, and verification

## Scope

This audit evaluates Rust-only defects in `rust-port/`. Python's existing bugs are out of scope; Python source is consulted only as the reference for features newly added to `origin/main`. The branch started from `4668907`, fetched GitHub `main`, merged `origin/main` through `152c9f2`, and later merged `380cb9d` (a CI-only change). No Python files were modified.

## Reference changes since the port base

Inventory of `harness/*.py`, `main.py` and `tests/` between the port base and `origin/main`, and what the Rust port does with each:

| Reference feature | Rust status |
|---|---|
| Progress-aware tool-round budget, requiring a majority of a recent result window | Ported, then corrected in this pass (see below). |
| Session working directory saved and restored | Ported; saves and permission writes now use the restored directory. |
| Status bar shows the shell permission mode | Added in this pass. |
| `/session resume|export|import` consolidated command | Added in this pass; the older `/save`, `/resume`, `/sessions`, `/export`, `/import` aliases remain. |
| Closing summary requested when the tool budget is exhausted | Added in this pass. |
| Timestamped autosaves named from the first user turn | Already present. |
| Unique partial session-name lookup | Already present (Rust deliberately refuses ambiguous matches). |
| Interruptible shell execution and queued worker permission requests | Rust has its own thread flag, cancellable process-tree kill and channel-based subagent approval handoff. The Python worker/prompt queue itself was not ported. |
| Pinned input row outside the transcript, queued turns typed while a run streams | Not ported: it depends on the asynchronous prompt/worker architecture. The Rust REPL remains synchronous; this is a known UI gap, not a silent claim of parity. |
| First-run setup wizard and config discovery (cwd, executable directory, `~/.config/harnais`, global-then-local merge) | Not ported. Rust still requires a `config.json` in the working directory and fails fast with a clear message; writing an API key from an interactive wizard was left out of scope. |
| Interrupt keeps generated text and answers unanswered tool calls | Not ported. Rust keeps the documented rollback (`del messages[mark:]`-style) behavior and its cancellation tests. |
| Provider/tool plumbing for the above (interrupt event, queued permission object) | Rust equivalents exist for cancellation; the permission queue is replaced by the approval channel pumped between turns. |

## Rust defects fixed in this pass

Each item was committed separately, with the listed regression coverage.

- `e73334f` **Round progress window.** The extension check asked whether any result had ever been novel, so an early discovery kept extending a run that later repeated one result. It now requires at least half of the five most recent results to be novel, like the reference feature. New `guard::tests::a_repeated_tail_does_not_earn_an_extension_from_older_novel_results`.
- `134e737` **Subagent progress wait and its test.** The headless loop waited after every tool call, and the failing test let the worker's own provider request consume the parent's mock reply, so it inspected the wrong request. The wait now happens only after `spawn_subagent`, workers have a `progress` status, and the mock server routes parent and worker traffic by conversation; the parent's next request asserts the worker already answered, and the test must finish well under the 30 s fallback.
- `1bd0915` **Closing summary on budget exhaustion.** One final request without tools asks what was done and what remains; the nudge stays out of the saved context and the summary is stored as the closing assistant message. The provider omits an empty `tools` field, as the SDK does. New `agent::tests::exhausted_tool_budget_requests_a_final_summary_without_tools`.
- `6ec6d38` **Restored working directory.** `/save`, autosaves and `/permissions` used the directory captured at startup, so after a resume changed cwd they recorded or wrote the old path. They now read the process directory at each use; the existing restore test asserts the saved settings carry the new directory.
- `517c65a` **Permission mode in the status bar.** The bar now shows `perm: <mode>` and refreshes it after `/permissions`, resume and import; the bar-text test covers it.
- `3eb6bcf` **`/session` command.** Completion offered `/session resume|export|import` while the parser had no such command, so the line became chat text. It is parsed now, shares the numbered resume picker with `/sessions`, and keeps the old aliases. Tests cover parsing (including `/sessionless`) and argument completion, including a cursor in the middle of a line.

## Remaining verification and known limits

- **Resize / white band.** The reported white band during a Windows window resize was not reproduced in a live resizable terminal. No visual fix is claimed; unit tests only validate the ANSI sequences.
- **Interactive TTY.** Completion is exercised through unit tests of the rustyline completer, not a real console. Session selection and live worker approvals were exercised through a piped session, not a real TTY.
- **No real provider.** All tests use local mock HTTP servers; provider interoperability, rate limits and streams longer than the 600 s client limit are unverified.
- **Unix/macOS.** Only Windows/MSVC was compiled and run in this environment; Unix-only process-group and file-mode paths are not verified.
- **Python tests.** Not run here; their status is unknown.
- **Not ported** features are listed in the table above (async pinned prompt/queue, setup wizard and global config discovery, Python's newer interrupt-retention semantics).

## Verification actually performed

From `rust-port/` on Windows/MSVC, after the merge of `origin/main`:

- `cargo fmt --manifest-path rust-port/Cargo.toml -- --check`: passed.
- `cargo test --manifest-path rust-port/Cargo.toml --all-targets`: **114 passed, 0 failed**.
- `cargo clippy --manifest-path rust-port/Cargo.toml --all-targets --all-features -- -D warnings`: passed.
- `cargo build --manifest-path rust-port/Cargo.toml --release`: passed.
- `git diff --check`: passed.

Piped interactive smoke tests with an isolated `USERPROFILE`/`HOME` and a temporary `config.json`:

- `/session`, `/session bogus`, `/session export` printed the expected usage lines; `/help` lists `/session resume|export|import`; `/permissions excluded` reported `(saved)` and rewrote the temporary `config.json` with four-space indentation.
- `/session export out.json` wrote the session file and `/session import out.json` (answered `y`) reported `imported: … (2 messages)`.
- These were piped sessions, not a TTY, so no terminal rendering or Tab completion was observed there.

## Delivery

- Branch `rust-port`, merged with `origin/main` at `380cb9d` through merge commit `61cc096`.
- Fix commits: `e73334f`, `134e737`, `1bd0915`, `6ec6d38`, `517c65a`, `3eb6bcf`; this audit is a separate documentation commit.
- Python files and unrelated workspace files remain unchanged; only `rust-port/` sources and this report are staged.
- Push of `rust-port` was requested by the owner and performed only after the checks above.
