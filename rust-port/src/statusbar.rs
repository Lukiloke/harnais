//! Anchored status bar: model · directory · thinking mode, pinned to the
//! bottom line of the terminal.
//!
//! The bottom rows are reserved with a DECSTBM scroll region, so output —
//! including the input prompt — scrolls above the bar instead of over it.
//! The bar is redrawn only when something may have touched it: startup,
//! `/clear`, a resize, a thinking-level change, and just before/after the
//! input prompt. Every entry point is a no-op when stdout is not a terminal.
//!
//! Windows note: ANSI processing is enabled through `enable-ansi-support`.
//! Rustyline renders with the Win32 console API, so the bar is a best-effort
//! visual layer there; the REPL remains fully usable if a terminal ignores
//! the scroll region.

use crate::{theme::BAR, width::fit};
use std::{
    env,
    io::{self, IsTerminal, Write},
    sync::{Mutex, MutexGuard, OnceLock},
};

pub const GAP_ROWS: usize = 2;

#[derive(Debug)]
struct State {
    active: bool,
    size: Option<(usize, usize)>,
    model: String,
    cwd: String,
    home: Option<String>,
    thinking: String,
    permissions: String,
    agents: usize,
}

impl Default for State {
    fn default() -> Self {
        Self {
            active: false,
            size: None,
            model: "?".to_owned(),
            cwd: String::new(),
            home: None,
            thinking: "off".to_owned(),
            permissions: "allow".to_owned(),
            agents: 0,
        }
    }
}

fn state() -> MutexGuard<'static, State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE
        .get_or_init(|| Mutex::new(State::default()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Rows taken from the terminal by the bar machinery (gap + bar).
pub const fn reserved_rows() -> usize {
    GAP_ROWS + 1
}

/// What a terminal size change does to the reserved region.
#[derive(Debug, PartialEq, Eq)]
enum RegionChange {
    /// The size is the one already reserved: nothing to redraw.
    Unchanged,
    /// Too short for a gap and a bar: the region is released.
    TooSmall,
    /// Re-reserve the region. `stale_row` is the row the bar occupied on the
    /// previous screen when the window grew: that row keeps the white fill and
    /// must be erased, or it stays visible in the middle of the transcript.
    Resize { stale_row: Option<usize> },
}

fn region_change(previous: Option<(usize, usize)>, next: (usize, usize)) -> RegionChange {
    let (_, rows) = next;
    if previous == Some(next) {
        return RegionChange::Unchanged;
    }
    if rows < reserved_rows() + 2 {
        return RegionChange::TooSmall;
    }
    let stale_row = previous.and_then(|(_, old_rows)| (rows > old_rows).then_some(old_rows));
    RegionChange::Resize { stale_row }
}

/// Reserves the bottom rows and draws the bar. Returns whether it was enabled.
pub fn enable(model: &str, thinking: &str, permissions: &str) -> bool {
    if !io::stdout().is_terminal()
        || env::var_os("TERM").is_some_and(|value| value == "dumb")
        || !ensure_ansi()
    {
        return false;
    }
    let mut current = state();
    current.active = true;
    current.model = model.to_owned();
    current.thinking = thinking.to_owned();
    current.permissions = permissions.to_owned();
    // A terminal too short for a gap and a bar stays enabled: `redraw` releases
    // the region now and draws the bar as soon as the window is tall enough.
    redraw(&mut current);
    true
}

/// Number of subagents the bar is currently reporting; used by tests to
/// prove the counter follows the manager instead of being painted by hand.
#[cfg(test)]
pub fn agents() -> usize {
    state().agents
}

/// Updates the count of running/queued subagents and redraws the bar.
pub fn set_agents(count: usize) {
    let mut current = state();
    current.agents = count;
    if current.active {
        redraw(&mut current);
    }
}

/// Updates the model name and redraws the bar.
pub fn set_model(model: &str) {
    let mut current = state();
    current.model = model.to_owned();
    if current.active {
        redraw(&mut current);
    }
}

/// Updates the thinking level and redraws the bar.
pub fn set_thinking(level: &str) {
    let mut current = state();
    current.thinking = level.to_owned();
    if current.active {
        redraw(&mut current);
    }
}

/// Updates the shell permission mode shown at the right of the bar.
pub fn set_permissions(mode: &str) {
    let mut current = state();
    current.permissions = mode.to_owned();
    if current.active {
        redraw(&mut current);
    }
}

/// Redraws the bar on the reserved line. Always writes when active: the
/// prompt renderer erases to end-of-display, so a content check would skip
/// redraws after such an erase.
pub fn repaint() {
    let mut current = state();
    if !current.active {
        return;
    }
    redraw(&mut current);
}

fn redraw(current: &mut State) {
    refresh_cwd(current);
    if let Some((cols, rows)) = refresh_region(current) {
        draw(current, cols, rows);
    }
}

/// Re-reads where the process is working.
///
/// A resumed or imported session changes the working directory, and the bar
/// kept showing the directory the program had been launched in.
fn refresh_cwd(current: &mut State) {
    current.cwd = env::current_dir()
        .map(|path| path.display().to_string())
        .unwrap_or_default();
    current.home = crate::sessions::home_dir().map(|path| path.display().to_string());
}

/// Re-checks the terminal size after a resize, re-reserving the scroll region.
pub fn sync() {
    repaint();
}

/// Re-reserves the region when the size changed; returns the usable size.
fn refresh_region(current: &mut State) -> Option<(usize, usize)> {
    let size = term_size();
    apply_size(current, size)
}

/// Applies one observed terminal size to the reserved region.
///
/// A window too short for the gap and the bar keeps the bar *enabled*: only the
/// reservation is released. An earlier version turned the bar off there, so
/// shrinking the window once hid it until the program restarted.
fn apply_size(current: &mut State, size: (usize, usize)) -> Option<(usize, usize)> {
    match region_change(current.size, size) {
        RegionChange::Unchanged => Some(size),
        RegionChange::TooSmall => {
            if current.size.take().is_some() {
                write_raw(&release_sequence(size.1));
            }
            None
        }
        RegionChange::Resize { stale_row } => {
            if let Some(row) = stale_row {
                write_raw(&clear_row_sequence(row));
            }
            write_raw(&region_sequence(size.1));
            current.size = Some(size);
            Some(size)
        }
    }
}

fn draw(current: &State, cols: usize, rows: usize) {
    write_raw(&bar_sequence_at(cols, rows, &text_for(current)));
}

/// Releases the scroll region so the terminal behaves normally on exit.
pub fn disable() {
    let mut current = state();
    if !current.active {
        return;
    }
    current.active = false;
    current.size = None;
    let (_, rows) = term_size();
    write_raw(&release_sequence(rows));
}

fn text_for(current: &State) -> String {
    let thinking = if current.thinking.is_empty() {
        "off"
    } else {
        &current.thinking
    };
    let cwd = match &current.home {
        Some(home) if is_under_home(&current.cwd, home) => {
            format!("~{}", &current.cwd[home.len()..])
        }
        _ => current.cwd.clone(),
    };
    format!(
        " {}  ·  {}  ·  thinking: {thinking}{}  ·  perm: {} ",
        current.model,
        cwd,
        if current.agents == 0 {
            String::new()
        } else {
            format!("  ·  agents: {}", current.agents)
        },
        current.permissions
    )
}

/// Whether `path` is `home` itself or lives inside it.
///
/// A plain `starts_with` shortened `C:\Users\Adm2\x` to `~2\x`, because the
/// home directory's name is only a string prefix of that sibling directory.
fn is_under_home(path: &str, home: &str) -> bool {
    path.strip_prefix(home)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(['/', '\\']))
}

fn bar_sequence_at(cols: usize, rows: usize, text: &str) -> String {
    format!("\x1b7\x1b[{rows};1H{BAR}{}\x1b[0m\x1b8", fit(text, cols))
}

fn region_sequence(rows: usize) -> String {
    format!("\x1b7\x1b[1;{}r\x1b8", rows.saturating_sub(1 + GAP_ROWS))
}

/// Erases one row without moving the cursor away from where it was.
fn clear_row_sequence(row: usize) -> String {
    format!("\x1b7\x1b[{row};1H\x1b[2K\x1b8")
}

/// Releases the scroll region and leaves the cursor on the last row.
fn release_sequence(rows: usize) -> String {
    format!("\x1b[{rows};1H\x1b[r\n")
}

fn term_size() -> (usize, usize) {
    terminal_size::terminal_size()
        .map(|(width, height)| (usize::from(width.0), usize::from(height.0)))
        .filter(|(cols, rows)| *cols > 0 && *rows > 0)
        .unwrap_or((80, 24))
}

fn write_raw(sequence: &str) {
    let mut stdout = io::stdout().lock();
    let _ = stdout.write_all(sequence.as_bytes());
    let _ = stdout.flush();
}

/// Whether escape sequences reach the terminal (see `ensure_ansi`).
pub fn ansi_enabled() -> bool {
    ensure_ansi()
}

/// Turns on Windows virtual-terminal processing once, before any styled
/// output. The result is cached so `enable` can re-check cheaply.
pub fn ensure_ansi() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        #[cfg(windows)]
        {
            enable_ansi_support::enable_ansi_support().is_ok()
        }
        #[cfg(not(windows))]
        {
            true
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserves_a_gap_and_one_bar_row() {
        assert_eq!(GAP_ROWS, 2);
        assert_eq!(reserved_rows(), 3);
    }

    #[test]
    fn scroll_region_stops_above_the_gap() {
        assert_eq!(region_sequence(24), "\x1b7\x1b[1;21r\x1b8");
        assert_eq!(region_sequence(5), "\x1b7\x1b[1;2r\x1b8");
    }

    #[test]
    fn bar_is_padded_truncated_and_restores_the_cursor() {
        let sequence = bar_sequence_at(10, 24, "abcdefghijkl");
        assert_eq!(
            sequence,
            format!("\x1b7\x1b[24;1H{BAR}abcdefghij\x1b[0m\x1b8")
        );
        let padded = fit("ab", 4);
        assert_eq!(padded, "ab  ");
        assert_eq!(fit("模型", 3), "模 ");
        assert_eq!(fit("a\tb", 3), "ab ");
    }

    #[test]
    fn text_shows_model_directory_and_thinking() {
        let current = State {
            cwd: "/home/me/project".to_owned(),
            home: Some("/home/me".to_owned()),
            model: "gpt-test".to_owned(),
            thinking: "high".to_owned(),
            permissions: "excluded".to_owned(),
            ..State::default()
        };
        assert_eq!(
            text_for(&current),
            " gpt-test  ·  ~/project  ·  thinking: high  ·  perm: excluded "
        );
    }

    #[test]
    fn running_subagents_get_a_segment_in_the_bar() {
        let current = State {
            model: "gpt-test".to_owned(),
            cwd: "~/project".to_owned(),
            agents: 2,
            ..State::default()
        };
        assert_eq!(
            text_for(&current),
            " gpt-test  ·  ~/project  ·  thinking: off  ·  agents: 2  ·  perm: allow "
        );
    }

    #[test]
    fn a_taller_window_clears_the_row_the_bar_used_to_occupy() {
        // Growing keeps the old screen content: the white bar would stay as a
        // band in the middle unless that row is erased.
        assert_eq!(
            region_change(Some((100, 24)), (100, 30)),
            RegionChange::Resize {
                stale_row: Some(24)
            }
        );
        // Shrinking loses the row, and a new width repaints the same row.
        assert_eq!(
            region_change(Some((100, 30)), (100, 24)),
            RegionChange::Resize { stale_row: None }
        );
        assert_eq!(
            region_change(Some((100, 24)), (120, 24)),
            RegionChange::Resize { stale_row: None }
        );
        assert_eq!(
            region_change(Some((100, 24)), (100, 24)),
            RegionChange::Unchanged
        );
    }

    #[test]
    fn a_window_shrunk_below_the_bar_keeps_it_enabled_for_later_growth() {
        let mut current = State {
            active: true,
            size: Some((100, 28)),
            ..State::default()
        };
        assert_eq!(apply_size(&mut current, (100, 4)), None);
        assert!(
            current.active,
            "the bar must come back when the window grows"
        );
        assert_eq!(current.size, None);
        assert_eq!(apply_size(&mut current, (100, 30)), Some((100, 30)));
        assert_eq!(current.size, Some((100, 30)));
    }

    #[test]
    fn the_stale_row_is_erased_without_moving_the_cursor() {
        assert_eq!(clear_row_sequence(24), "\x1b7\x1b[24;1H\x1b[2K\x1b8");
        assert_eq!(release_sequence(24), "\x1b[24;1H\x1b[r\n");
    }

    #[test]
    fn only_a_real_home_directory_is_shortened_to_a_tilde() {
        let mut current = State {
            cwd: "/home/me2/project".to_owned(),
            home: Some("/home/me".to_owned()),
            ..State::default()
        };
        assert!(
            text_for(&current).contains(" /home/me2/project "),
            "a sibling directory with the same prefix must stay absolute"
        );
        current.cwd = "/home/me/project".to_owned();
        assert!(text_for(&current).contains(" ~/project "));
        current.cwd = "/home/me".to_owned();
        assert!(text_for(&current).contains(" ~ "));
    }

    #[test]
    fn the_bar_directory_follows_the_process_working_directory() {
        let mut current = State {
            cwd: "a directory the program has left".to_owned(),
            home: None,
            ..State::default()
        };
        refresh_cwd(&mut current);
        assert_eq!(
            current.cwd,
            env::current_dir().unwrap().display().to_string()
        );
    }

    #[test]
    fn empty_thinking_level_displays_off() {
        let current = State {
            cwd: "/tmp".to_owned(),
            home: None,
            thinking: String::new(),
            ..State::default()
        };
        assert!(text_for(&current).contains("thinking: off"));
    }
}
