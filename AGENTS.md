# harnais — agent instructions

This repository contains the Rust terminal agent in `rust-port/`. The Python
tree at the root is the historical reference; it is not the shipped binary.

## Build and checks

From the repository root:

```sh
cargo fmt --manifest-path rust-port/Cargo.toml -- --check
cargo test --manifest-path rust-port/Cargo.toml --all-targets
cargo clippy --manifest-path rust-port/Cargo.toml --all-targets -- -D warnings
cargo build --manifest-path rust-port/Cargo.toml --release
```

Run all four after a change. Tests use local mock HTTP servers and temporary
directories under `rust-port/target/test-tmp`; no API key or network is needed.

## Layout

- `src/main.rs` — CLI, REPL, session/skill commands, autosave.
- `src/config.rs` — `config.json`/`.env` discovery, field persistence.
- `src/provider.rs` — OpenAI-compatible HTTP/SSE client, tool schemas, usage.
- `src/agent.rs` — interactive/headless/subagent loops, approvals, instructions.
- `src/tools.rs` — shell execution, native file tools, permission prefixes.
- `src/skills.rs` — `SKILL.md` parsing, discovery, import/export.
- `src/sessions.rs` — versioned session files, sanitising, pruning.
- `src/ui.rs` — rustyline input, history, completion, live command hint.
- `render.rs`, `statusbar.rs`, `width.rs` — terminal output.
- `AUDIT.md`, `PORTING_REPORT.md`, `FEATURES.md` — review and roadmap history.

## Conventions

- Keep changes focused; every bug fix needs a regression test.
- `unsafe_code` is forbidden at crate level; do not add unsafe blocks.
- Tests must not depend on the developer's home directory or a real provider.
- Do not commit or push unless the owner asks for it.
- The shell permission prefixes are convenience prompts, not a security
  boundary; do not present them as one.
