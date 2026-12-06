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

## Second review pass (window resize, Tab suggestions, code-wide sweep)

Requested by the owner: push the history rewrite, fix the white band seen when
resizing the window, fix the missing suggestions after `/`, then audit the whole
code base and commit one fix per real defect. Every claim below was checked
twice: once by reading the code path and once by running the build.

Fixed (each with the listed coverage):

- `1a79954` **Bar row left behind by a taller window.** `refresh_region` only
  re-reserved the scroll region and repainted the bar on the new bottom row;
  the white row painted before the resize stayed on screen as a band in the
  middle of the transcript. The row is now erased before re-reserving. Covered
  by `statusbar::tests::a_taller_window_clears_the_row_the_bar_used_to_occupy`
  and `the_stale_row_is_erased_without_moving_the_cursor`.
- `301c0c6` **Suggestions after `/`.** Rustyline lists ambiguous completions
  only on a second Tab unless `completion_show_all_if_ambiguous` is set; the
  option does not exist before rustyline 17, so the dependency moved from 15 to
  17 (17.0.2) and the option is requested. Covered by
  `ui::tests::the_first_tab_already_lists_ambiguous_completions`.
- `5197749` **Bar lost after a very short window.** A window too small for the
  gap and the bar turned the bar off permanently, so it never came back when the
  window grew. Only the scroll region is released now. Covered by
  `statusbar::tests::a_window_shrunk_below_the_bar_keeps_it_enabled_for_later_growth`.
- `a6e2b03` **Permission segment after a failed save.** `save_permissions`
  applies the new mode in memory and the message says "this session only", but
  the bar was refreshed only on the success path and kept the old mode.
- `125b3d3` **`~` shortening of a sibling directory.** The bar used a string
  prefix, so `C:\Users\Adm2` became `~2` under home `C:\Users\Adm`. A path
  separator is required now. Covered by
  `statusbar::tests::only_a_real_home_directory_is_shortened_to_a_tilde`, plus
  the older sibling case.

Checked and found *not* to be defects (so no change):

- A timed-out shell command reports no "[timeout]" notice: the reference does
  not either, it only appends the exit code.
- `delta.reasoning` (the field this provider streams) is ignored, exactly like
  the reference, which reads `reasoning_content` only.
- `/subagents` stamps a "done" agent with the current time: the reference does
  the same.
- `sessions::find` slugifies the query, so a name with its `.json` suffix only
  resolves through the callers that strip it first; every caller does.
- `ui::complete_paths` returns nothing on Tab after whitespace while the
  reference lists the directory: deliberate, and asserted by an existing test.
- No rustyline input event exists for a window resize (`Event` is only
  `Any`/`KeySeq`/`Mouse`), so a resize is handled at the next prompt boundary
  or repaint. The band is now erased there instead of persisting for the run.

Verification performed for this pass (Windows/MSVC):

- `cargo fmt -- --check`, `cargo test --all-targets`: **119 passed, 0 failed**.
- `cargo clippy --all-targets -- -D warnings`: passed.
- `cargo build --release`: passed.
- Real PTY runs of the release binary (`script`-free, through a ConPTY session),
  not piped stdin:
  - `/` + one Tab now prints the eight-command list (before: nothing until the
    second Tab).
  - Shrinking 28 -> 20 rows and growing back to 40 emits `row 20` + erase before
    drawing the bar on row 40; the pre-fix binary emitted no such erase.
  - Shrinking to 4 rows and back to 40 dropped the bar for good before the fix;
    the bar is drawn again now.
  - A full turn through `https://api.numes.ai/api/v1` (`amazon/ergo-1.0:free`,
    local `config.json` only, never committed) ran the `bash` tool, showed the
    `$ echo hello-from-tool` panel and printed the final answer.
- Not verified: the band as seen by a human on a real resizable Windows Terminal
  window (only the emitted sequences and the PTY transcript were inspected), and
  the same behaviour on Unix.
