# Harnais — Rust port

This is a separate Rust implementation of Harnais. The original Python source and its tests remain unchanged. The Rust crate is in `rust-port/`; run commands below from the repository root unless noted otherwise, so it reads the root `config.json` and `.env` files.

## Requirements

- Rust stable toolchain (`cargo` and `rustc`)
- An OpenAI-compatible chat-completions endpoint
- Linux, macOS, or Windows. Shell commands run through `sh -c` on Unix and `cmd.exe /C` on Windows, so shell syntax and available tools differ by platform. The system prompt sent to the model is adjusted accordingly: it mentions `cmd.exe` and Windows shell syntax on Windows, and a Linux terminal elsewhere.

Create a local `config.json` in the repository root (it is ignored by Git):

```json
{
  "base_url": "https://api.openai.com/v1",
  "model": "your-model",
  "api_key": "",
  "thinking_arg": "reasoning_effort",
  "thinking_level": "high",
  "max_tool_rounds": 30,
  "headless_max_rounds": 40,
  "permissions": "allow",
  "subagent_permissions": "excluded"
}
```

Set the key in `.env` or the process environment; `.env` takes effect only for variables not already set (the first occurrence of a duplicated key wins):

```sh
printf 'HARNESS_API_KEY=your-key\n' > .env
```

`base_url` should be the API base (for example, ending in `/v1`, not `/chat/completions`). `api_key` can instead be set in `config.json`. The `thinking_arg` and `thinking_level` fields are optional; the default argument name is `reasoning_effort`, and no reasoning field is sent if `thinking_level` is omitted. The two round-limit fields default to 30 and 40 respectively.

## Build and run

From the repository root:

```sh
cargo build --manifest-path rust-port/Cargo.toml
cargo run --manifest-path rust-port/Cargo.toml
cargo run --manifest-path rust-port/Cargo.toml -- --headless "fix the failing tests"
cargo run --manifest-path rust-port/Cargo.toml -- --headless "refactor X" --context notes.md --permissions allow
cargo run --manifest-path rust-port/Cargo.toml -- --help
```

For an optimized binary:

```sh
cargo build --release --manifest-path rust-port/Cargo.toml
```

The headless CLI defaults to `override` permissions, as the Python version does. Pass `--permissions allow`, `excluded`, or `override` to choose another policy. Headless mode has no approval prompt: commands the selected mode does not approve are denied and the denial is returned to the model.

Text that follows `--headless` is the task itself, so a literal `--help` there is treated as task text rather than a help request. Usage errors (missing task, invalid `--permissions` value, unreadable `--context` file) print the Python messages on stderr and exit with status 2; provider failures exit with status 1.

## Interactive controls

- `/exit`, `/clear`, `/continue`, `/help`
- `/think off|low|medium|high`
- `/permissions allow|excluded|override` (saved to `config.json`)
- `/subagents`, `/subagents perm allow|excluded|override`
- `/save [name]`, `/resume [name]`, `/sessions`, `/export <file>`, `/import <file>`
- Tab completion for slash commands, their arguments, and file/directory paths; ↑/↓ history
- Ctrl+C at the prompt clears the current line (and exits on an empty line). Ctrl+C during a turn stops the shell command if one is running (including the rest of a compound `a & b & c` line), drops the messages added by that turn (the history before it is kept), prints `· interrupted, removed from context`, and returns to the prompt.

Permission checks intentionally use the same simple command-prefix lists as the Python implementation. They are convenience prompts, **not a security boundary**.

## Sessions

Sessions are stored as versioned JSON under `~/.harnais/sessions/`. The current context is autosaved to `current.json` after each completed chat turn and after `/continue`; `/save` writes a named copy. `/sessions` lists the newest files first, `/resume` loads the newest or a named file, and `/export`/`/import` move a session to or from an arbitrary path.

Each file carries the conversation plus model, thinking level, and permission mode. Resuming applies the stored thinking level and permissions (but not the model, matching Python). Loading always replaces the stored system prompt with the current one and repairs an incomplete tool-call tail before the context is sent again. Writes use a same-directory temporary file and an atomic rename, so a crash cannot leave a truncated session. A malformed settings field is ignored independently, without discarding the other valid fields.

## Terminal behavior

Answers are rendered as ANSI Markdown while streaming (throttled to roughly 15 frames per second) and replaced by the final Markdown when the turn ends. Tool calls appear as compact command/output panels; reasoning is shown in grey. Live frames are capped to the rows left above the prompt and status bar: if an answer would outgrow the screen, live drawing stops, the last small frame is cleared, and the complete answer is printed once at the end. This avoids cursor corruption after terminal scrolling. The anchored status bar (model · directory · thinking level) is drawn in the terminal's reserved bottom rows on Unix and on Windows consoles with VT support. It is best-effort: `rustyline` uses the Windows console API rather than the raw output stream, so redraws and resizes can differ from the Python `prompt_toolkit` implementation. The typing prompt is the two-cell `▸ ` string, coloured through rustyline's `highlight_prompt` instead of embedding escape codes in it: rustyline measures a prompt by counting characters, so an ANSI prefix was charged as visible width and pushed the typed text nine cells to the right of the triangle. When stdout is not a terminal, the bar and live rendering are disabled.

## Project layout

```text
rust-port/
  Cargo.toml
  Cargo.lock
  README.md
  PORTING_REPORT.md  compatibility scope and known gaps
  src/
    main.rs          CLI, interactive loop, sessions commands
    config.rs        config.json and .env loading
    provider.rs      OpenAI-compatible HTTP/SSE client and tool schemas
    agent.rs         interactive, headless, and subagent tool loops
    tools.rs         shell execution and permission modes
    guard.rs         loop repetition detection and round limits
    subagents.rs     worker threads, status, and approval handoff
    sessions.rs      atomic session files, sanitize, export/import
    render.rs        ANSI Markdown, live answer, and tool output
    statusbar.rs     reserved scroll region and bottom status bar
    ui.rs            rustyline input, history, and completion
    test_support.rs  mock HTTP server and temporary test directories
```

## Checks

Run from `rust-port/`:

```sh
cargo fmt --check
cargo test
cargo clippy --all-targets --all-features -- -D warnings
cargo build --release
```

The tests use local mock HTTP servers for provider streaming and agent-loop behavior; they do not need a real API key or network service. On Windows, point `TEMP`/`TMP` at a short path inside `rust-port/target/` if the default temporary directory is restricted. See [`PORTING_REPORT.md`](PORTING_REPORT.md) for the compatibility scope and unverified behavior.
