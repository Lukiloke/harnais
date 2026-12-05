# Rust port audit: findings, scope, and verification

## Scope

This audit evaluates only the untracked implementation in `rust-port/`. It does not report or propose changes for bugs already present in the Python implementation. Python files and existing project history are out of scope for fixes. GitHub `origin/main` was fetched and confirmed to match local `main` at `4668907e698c487379def63ed0b88f23da8148d2` before creating this branch.

## Existing port status

- `cargo test --all-targets`: 99 passed.
- `cargo clippy --all-targets -- -D warnings`: fails on dead-code warnings, including `Options.private`, all three helpers in `sync.rs`, and all four helpers in `width.rs`.
- The port already documents significant behavioral differences in `rust-port/PORTING_REPORT.md`, including the Windows status-bar limitations and absence of live subagent toolbar. These are not silently treated as parity.
- No interactive terminal resize reproduction was performed in this audit. Unit tests validate ANSI sequences, not a real resized console. The reported white stripe issue therefore remains unconfirmed at root cause.
- `pytest` could not run: pytest is unavailable in the active Python environment.

## Confirmed Rust-port issues to address

1. **Clippy cleanliness and dead abstractions.** Production helpers in `sync.rs` and `width.rs` have no production callers, and Clippy fails with warnings denied. The shared `width.rs` implementation duplicates display-width logic kept privately in `render.rs` and separately in `statusbar.rs`. Review whether to remove unused code or make one tested shared implementation serve the actual call sites; avoid preserving speculative public helpers.
2. **Rustyline completion edge cases.** `CommandCompleter::complete` uses the full text before the cursor for the argument prefix but returns replacements that omit the command prefix. Verify completion when the cursor is in the middle of a line, with trailing/multiple spaces, and for `/subagents perm ...`. Preserve the Python completion behavior where compatible; write focused tests for any confirmed mismatch.
3. **Status-bar resize behavior.** `refresh_region` updates the reserved scroll region on detected size changes and `repaint` redraws the bar. The report explicitly states Windows resizing has not been visually verified and Rustyline can overwrite/displace the bar. Reproduce in a real terminal and fix only evidenced Rust-specific causes; if the desktop terminal cannot reproduce resize, document that limitation rather than claim resolution.
4. **CLI parity review.** Compare Rust command parsing, persistence, provider, shell execution, subagents, and rendering paths against their Python counterparts to find additional Rust-only behavior gaps. Respect gaps already declared in the port report and distinguish intentional design choices from defects. The current unit suite does not establish full end-to-end equivalence.
5. **Lock-poisoning policy consistency.** The `sync.rs` helpers claim shared poison-tolerant locking, but production call sites still independently recover or return an error. Verify if that is an intentional per-resource choice; remove unused abstractions or apply them only where recovering state is safe, with concurrency tests.

## Delivery sequence

- Keep Rust work on branch `rust-port`; commit the port as a standalone commit, staging only `rust-port/` source/docs/manifests and excluding `rust-port/target/`.
- Commit each confirmed, independent fix/change separately with its regression test.
- Keep Python unchanged. Do not push unless explicitly requested.
- Run formatting, all Rust tests, Clippy, release build, and relevant interactive smoke tests before delivery. Record the exact commands and results here.

## Verification log

- Initial audit: 99 Rust tests passed; Clippy failed on dead code as listed above.
- Resize reproduction, full interactive completion smoke test, comparative port audit, and fixes: pending.
