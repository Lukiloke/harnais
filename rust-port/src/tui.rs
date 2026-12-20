//! Full-screen terminal shell.
//!
//! The classic scrollback REPL is still available with `--classic`; this module
//! is the default interface. It owns three panes (rail, transcript, activity),
//! the prompt and the status line, and receives agent output through
//! [`agent::TurnUi`] instead of letting `println!` write into the screen.

use std::{
    io::{self, Stdout},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicIsize, Ordering},
        Arc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use pulldown_cmark::{Event as MdEvent, Options, Parser, Tag, TagEnd};

use anyhow::{Context, Result};
use crossterm::{
    cursor::Show,
    event::{
        self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind, KeyModifiers,
        MouseEventKind,
    },
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    backend::CrosstermBackend,
    layout::{Alignment, Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph, Wrap},
    Frame, Terminal,
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::{
    agent::{self, Confirmation, TurnUi},
    commands::{
        self, Command, EXPORT_USAGE, HELP, IMPORT_USAGE, MODEL_USAGE, PERMISSIONS_USAGE,
        SESSION_USAGE, SKILLS_USAGE, SKILL_USAGE, SUBAGENTS_USAGE, THEME_USAGE, THINK_USAGE,
    },
    config::{Config, LEVELS},
    ops,
    provider::{Message, Provider, StreamEvent, SYSTEM},
    sessions::{self, SessionSettings, SessionStore, CURRENT},
    skills::{Skill, SkillStore},
    subagents::SubagentManager,
    theme,
    tools::PermissionMode,
};

const PROMPT_HINT: &str =
    "Enter send · Tab complete · ↑↓ history · PgUp/PgDn scroll · Ctrl+L clear · Ctrl+C cancel/quit";
const SIDEBAR_WIDTH: u16 = 26;
const ACTIVITY_WIDTH: u16 = 34;
const PROMPT_HEIGHT: u16 = 4;

/// Width and height inside the transcript pane's border. The scroll range and
/// the pane must agree, or the last lines cannot be reached.
fn transcript_viewport(width: u16, height: u16) -> (usize, usize) {
    (
        usize::from(
            width
                .saturating_sub(SIDEBAR_WIDTH + ACTIVITY_WIDTH + 2)
                .max(1),
        ),
        usize::from(height.saturating_sub(PROMPT_HEIGHT + 1 + 2)),
    )
}

fn max_scroll(lines: &[Line<'static>], width: usize, height: usize) -> usize {
    let total: usize = lines
        .iter()
        .map(|line| {
            let cells: usize = line.spans.iter().map(|span| span.content.width()).sum();
            cells.max(1).div_ceil(width)
        })
        .sum();
    total.saturating_sub(height)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    User,
    Assistant,
    Tool,
    Note,
    Error,
    Reasoning,
}

#[derive(Clone)]
struct Entry {
    role: Role,
    command: String,
    text: String,
    streaming: bool,
}

impl Entry {
    fn new(role: Role, text: impl Into<String>) -> Self {
        Self {
            role,
            command: String::new(),
            text: text.into(),
            streaming: false,
        }
    }
}

#[derive(Clone, Copy)]
struct Palette {
    bg: Color,
    surface: Color,
    raised: Color,
    text: Color,
    muted: Color,
    accent: Color,
    accent2: Color,
    border: Color,
    code: Color,
    error: Color,
    success: Color,
    user: Color,
}

fn palette(theme: &theme::Theme) -> Palette {
    match theme.slug {
        "atelier" => Palette {
            bg: Color::Rgb(244, 239, 230),
            surface: Color::Rgb(235, 226, 210),
            raised: Color::Rgb(225, 213, 192),
            text: Color::Rgb(45, 40, 34),
            muted: Color::Rgb(128, 118, 102),
            accent: Color::Rgb(170, 82, 57),
            accent2: Color::Rgb(106, 112, 74),
            border: Color::Rgb(205, 193, 172),
            code: Color::Rgb(120, 85, 65),
            error: Color::Rgb(150, 50, 45),
            success: Color::Rgb(80, 120, 70),
            user: Color::Rgb(231, 220, 200),
        },
        "flux" => Palette {
            bg: Color::Rgb(5, 7, 5),
            surface: Color::Rgb(10, 15, 10),
            raised: Color::Rgb(16, 24, 16),
            text: Color::Rgb(216, 255, 208),
            muted: Color::Rgb(100, 120, 95),
            accent: Color::Rgb(170, 255, 80),
            accent2: Color::Rgb(90, 240, 170),
            border: Color::Rgb(45, 80, 45),
            code: Color::Rgb(190, 255, 120),
            error: Color::Rgb(255, 90, 90),
            success: Color::Rgb(90, 240, 170),
            user: Color::Rgb(22, 36, 15),
        },
        _ => Palette {
            bg: Color::Rgb(9, 14, 28),
            surface: Color::Rgb(17, 26, 48),
            raised: Color::Rgb(23, 35, 63),
            text: Color::Rgb(230, 238, 255),
            muted: Color::Rgb(130, 145, 175),
            accent: Color::Rgb(103, 232, 249),
            accent2: Color::Rgb(167, 139, 250),
            border: Color::Rgb(52, 68, 102),
            code: Color::Rgb(130, 220, 255),
            error: Color::Rgb(255, 120, 140),
            success: Color::Rgb(120, 240, 180),
            user: Color::Rgb(27, 42, 74),
        },
    }
}

#[derive(Default)]
struct Meta {
    model: String,
    cwd: String,
    thinking: String,
    permissions: String,
    skill: Option<String>,
    sessions: Vec<String>,
    skills: Vec<String>,
    agents: Vec<String>,
    tokens: String,
    busy: bool,
    status: String,
}

/// The approval panel: the command and, when it looks like a write, the
/// pending `git diff --stat`.
struct Modal {
    command: String,
    preview: Option<String>,
}

struct Screen {
    terminal: Terminal<CrosstermBackend<Stdout>>,
    entries: Vec<Entry>,
    activity: Vec<String>,
    meta: Meta,
    input: String,
    cursor: usize,
    history: Vec<String>,
    history_at: Option<usize>,
    /// Text typed before browsing history; restored when browsing ends.
    draft: String,
    scroll: usize,
    max_scroll: usize,
    follow: bool,
    modal: Option<Modal>,
    current: Option<usize>,
    reasoning: String,
    last_draw: Instant,
    interrupt: Option<InterruptWatch>,
}

/// One step through the input history.
///
/// Returns the new position and the text to show. `None` text means keep the
/// current input: a press with nothing to browse must not erase a draft.
fn history_step(
    entries: &[String],
    at: Option<usize>,
    draft: &str,
    delta: isize,
) -> (Option<usize>, Option<String>) {
    if entries.is_empty() {
        return (at, None);
    }
    match (at, delta.signum()) {
        (None, -1) => (
            Some(entries.len() - 1),
            Some(entries[entries.len() - 1].clone()),
        ),
        (None, _) => (None, None),
        (Some(0), -1) => (None, Some(draft.to_owned())),
        (Some(index), -1) => (Some(index - 1), Some(entries[index - 1].clone())),
        (Some(index), _) if index + 1 < entries.len() => {
            (Some(index + 1), Some(entries[index + 1].clone()))
        }
        (Some(_), _) => (None, Some(draft.to_owned())),
    }
}

impl Screen {
    fn new() -> Result<Self> {
        enable_raw_mode().context("could not enable raw terminal mode")?;
        let mut stdout = io::stdout();
        if let Err(error) = execute!(stdout, EnterAlternateScreen, EnableMouseCapture) {
            // The Screen value does not exist yet, so Drop cannot restore the
            // terminal. Undo the raw mode here or the shell stays broken.
            let _ = disable_raw_mode();
            return Err(error).context("could not enter full-screen mode");
        }
        let terminal = match Terminal::new(CrosstermBackend::new(stdout)) {
            Ok(terminal) => terminal,
            Err(error) => {
                let _ = disable_raw_mode();
                let _ = execute!(
                    io::stdout(),
                    LeaveAlternateScreen,
                    DisableMouseCapture,
                    Show
                );
                return Err(error.into());
            }
        };
        Ok(Self {
            terminal,
            entries: Vec::new(),
            activity: Vec::new(),
            meta: Meta::default(),
            input: String::new(),
            cursor: 0,
            history: Vec::new(),
            history_at: None,
            draft: String::new(),
            scroll: 0,
            max_scroll: 0,
            follow: true,
            modal: None,
            current: None,
            reasoning: String::new(),
            last_draw: Instant::now(),
            interrupt: None,
        })
    }

    fn push(&mut self, entry: Entry) {
        self.entries.push(entry);
        self.follow = true;
    }

    fn push_user(&mut self, text: &str) {
        self.push(Entry::new(Role::User, text));
    }

    fn note(&mut self, text: impl AsRef<str>) {
        self.push(Entry::new(Role::Note, text.as_ref().to_owned()));
    }

    fn error(&mut self, text: impl AsRef<str>) {
        self.push(Entry::new(Role::Error, text.as_ref().to_owned()));
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.activity.clear();
        self.reasoning.clear();
        self.scroll = 0;
        self.follow = true;
        self.current = None;
    }

    fn load_messages(&mut self, messages: &[Message]) {
        self.clear();
        for message in messages {
            match message {
                Message::User { content } => self.push_user(content),
                Message::Assistant { content, .. } => {
                    if let Some(content) = content.as_deref().filter(|text| !text.is_empty()) {
                        self.push(Entry::new(Role::Assistant, content));
                    }
                }
                Message::Tool { content, .. } => {
                    self.push(Entry {
                        role: Role::Tool,
                        command: "previous tool result".to_owned(),
                        text: content.clone(),
                        streaming: false,
                    });
                }
                Message::System { .. } => {}
            }
        }
        self.follow = true;
    }

    fn draw(&mut self) -> Result<()> {
        let theme = theme::current();
        let palette = palette(&theme);
        let size = self.terminal.size()?;
        // Both the scroll range and the pane use the same lines and the same
        // wrap width, so the last line really is reachable.
        let (width, height) = transcript_viewport(size.width, size.height);
        let content = transcript_lines(&self.entries, palette);
        self.max_scroll = max_scroll(&content, width, height);
        if self.follow {
            self.scroll = self.max_scroll;
        } else {
            self.scroll = self.scroll.min(self.max_scroll);
        }

        let entries = &self.entries;
        let activity = &self.activity;
        let meta = &self.meta;
        let input = &self.input;
        let cursor = self.cursor;
        let scroll = self.scroll;
        let modal = self.modal.as_ref();
        let theme_label = theme.label;
        let frame_theme = theme;
        let terminal = &mut self.terminal;
        terminal.draw(|frame| {
            render(
                frame,
                entries,
                activity,
                meta,
                input,
                cursor,
                scroll,
                modal,
                &frame_theme,
                palette,
                theme_label,
            );
        })?;
        self.last_draw = Instant::now();
        Ok(())
    }

    fn draw_throttled(&mut self) {
        if self.last_draw.elapsed() >= Duration::from_millis(50) {
            let _ = self.draw();
        }
    }

    fn set_input(&mut self, text: impl Into<String>) {
        self.input = text.into();
        self.cursor = self.input.chars().count();
        self.history_at = None;
    }

    fn take_input(&mut self) -> String {
        self.history_at = None;
        self.cursor = 0;
        std::mem::take(&mut self.input)
    }

    fn byte_at(&self, char_index: usize) -> usize {
        self.input
            .char_indices()
            .nth(char_index)
            .map_or(self.input.len(), |(byte, _)| byte)
    }

    fn insert_char(&mut self, character: char) {
        let at = self.byte_at(self.cursor);
        self.input.insert(at, character);
        self.cursor += 1;
        self.history_at = None;
    }

    fn insert_str(&mut self, text: &str) {
        let at = self.byte_at(self.cursor);
        self.input.insert_str(at, text);
        self.cursor += text.chars().count();
        self.history_at = None;
    }

    fn backspace(&mut self) {
        if self.cursor > 0 {
            let start = self.byte_at(self.cursor - 1);
            let end = self.byte_at(self.cursor);
            self.input.replace_range(start..end, "");
            self.cursor -= 1;
        }
    }

    fn delete(&mut self) {
        if self.cursor < self.input.chars().count() {
            let start = self.byte_at(self.cursor);
            let end = self.byte_at(self.cursor + 1);
            self.input.replace_range(start..end, "");
        }
    }

    fn move_cursor(&mut self, delta: isize) {
        self.cursor =
            (self.cursor as isize + delta).clamp(0, self.input.chars().count() as isize) as usize;
    }

    fn history(&mut self, delta: isize) {
        if self.history_at.is_none() {
            self.draft = self.input.clone();
        }
        let (at, text) = history_step(&self.history, self.history_at, &self.draft, delta);
        self.history_at = at;
        if let Some(text) = text {
            self.input = text;
            self.cursor = self.input.chars().count();
        }
    }

    /// Tab completion through the same rules as `--classic`: command names,
    /// their arguments and paths. Ambiguous matches stay in the live menu.
    fn complete(&mut self) {
        if self.cursor != self.input.chars().count() {
            return;
        }
        let completion = crate::ui::complete_line(&self.input);
        if let [candidate] = completion.candidates.as_slice() {
            let start = completion.start.min(self.input.len());
            let prefix = self.input[..start].to_owned();
            self.set_input(format!("{prefix}{candidate}"));
        }
    }

    fn scroll_up(&mut self, amount: usize) {
        self.follow = false;
        self.scroll = self.scroll.saturating_sub(amount);
    }

    fn scroll_down(&mut self, amount: usize) {
        self.scroll = (self.scroll + amount).min(self.max_scroll);
        if self.scroll >= self.max_scroll {
            self.follow = true;
        }
    }

    fn bottom(&mut self) {
        self.follow = true;
        self.scroll = self.max_scroll;
    }

    /// Applies a scroll request collected by the watcher while a turn runs.
    fn apply_pending_scroll(&mut self) {
        let Some(delta) = self.interrupt.as_ref().map(InterruptWatch::take_scroll) else {
            return;
        };
        if delta == 0 {
            return;
        }
        let delta = delta * 3;
        if delta > 0 {
            self.scroll_down(delta as usize);
        } else {
            self.scroll_up((-delta) as usize);
        }
    }

    fn confirm_modal(&mut self, command: &str) -> Confirmation {
        let preview = agent::diff_preview(command);
        self.confirm_modal_with(command, preview)
    }

    fn confirm_modal_with(&mut self, command: &str, preview: Option<String>) -> Confirmation {
        self.modal = Some(Modal {
            command: command.to_owned(),
            preview,
        });
        let _ = self.draw();
        loop {
            if !event::poll(Duration::from_millis(100)).unwrap_or(false) {
                continue;
            }
            let Ok(event) = event::read() else {
                self.modal = None;
                return Confirmation::No;
            };
            match event {
                Event::Resize(_, _) => {
                    let _ = self.draw();
                }
                Event::Key(key) if key.kind == KeyEventKind::Press => match key.code {
                    KeyCode::Char('y') | KeyCode::Char('Y') => {
                        self.modal = None;
                        let _ = self.draw();
                        return Confirmation::Yes;
                    }
                    KeyCode::Char('a') | KeyCode::Char('A') => {
                        self.modal = None;
                        let _ = self.draw();
                        return Confirmation::Always;
                    }
                    KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc | KeyCode::Enter => {
                        self.modal = None;
                        let _ = self.draw();
                        return Confirmation::No;
                    }
                    KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        self.modal = None;
                        let _ = self.draw();
                        return Confirmation::Interrupted;
                    }
                    _ => {}
                },
                _ => {}
            }
        }
    }
}

/// Puts the terminal back in a usable state. Safe to call twice: the panic
/// hook and `Screen::drop` both use it.
fn restore_terminal() {
    let _ = disable_raw_mode();
    let _ = execute!(
        io::stdout(),
        LeaveAlternateScreen,
        DisableMouseCapture,
        Show
    );
}

impl Drop for Screen {
    fn drop(&mut self) {
        restore_terminal();
        let _ = self.terminal.show_cursor();
    }
}

/// Reads keys while a turn runs. Ctrl+C must reach the agent during the answer;
/// before, the key waited in the queue and the idle handler quit the app after
/// the turn. Mouse scrolling is forwarded to the screen on the next draw.
struct InterruptWatch {
    stop: Arc<AtomicBool>,
    scroll: Arc<AtomicIsize>,
    handle: Option<JoinHandle<()>>,
}

impl InterruptWatch {
    fn start() -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let scroll = Arc::new(AtomicIsize::new(0));
        let flag = Arc::clone(&stop);
        let pending = Arc::clone(&scroll);
        let handle = std::thread::spawn(move || {
            while !flag.load(Ordering::Relaxed) {
                match event::poll(Duration::from_millis(50)) {
                    Ok(true) => {
                        let Ok(event) = event::read() else {
                            break;
                        };
                        match event {
                            Event::Key(key)
                                if key.kind == KeyEventKind::Press
                                    && key.code == KeyCode::Char('c')
                                    && key.modifiers.contains(KeyModifiers::CONTROL) =>
                            {
                                agent::request_interrupt();
                            }
                            Event::Mouse(mouse) => match mouse.kind {
                                MouseEventKind::ScrollUp => {
                                    pending.fetch_add(1, Ordering::Relaxed);
                                }
                                MouseEventKind::ScrollDown => {
                                    pending.fetch_sub(1, Ordering::Relaxed);
                                }
                                _ => {}
                            },
                            _ => {}
                        }
                    }
                    Ok(false) => {}
                    Err(_) => break,
                }
            }
        });
        Self {
            stop,
            scroll,
            handle: Some(handle),
        }
    }

    fn take_scroll(&self) -> isize {
        self.scroll.swap(0, Ordering::Relaxed)
    }
}

impl Drop for InterruptWatch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl TurnUi for Screen {
    fn begin(&mut self) {
        self.interrupt = Some(InterruptWatch::start());
        let index = self.entries.len();
        self.entries.push(Entry {
            role: Role::Assistant,
            command: String::new(),
            text: String::new(),
            streaming: true,
        });
        self.current = Some(index);
        self.follow = true;
        self.reasoning.clear();
        self.activity.push("assistant: streaming".to_owned());
        let _ = self.draw();
    }

    fn stream(&mut self, event: StreamEvent<'_>, _started: Instant) {
        self.apply_pending_scroll();
        match event {
            StreamEvent::Reasoning(text) => {
                // Reasoning is not mixed into the answer; it is shown as its
                // own dim block once the turn ends, like the classic shell.
                self.reasoning.push_str(text);
                self.meta.status = "thinking…".to_owned();
                self.draw_throttled();
            }
            StreamEvent::Content(text) => {
                if let Some(entry) = self.current.and_then(|index| self.entries.get_mut(index)) {
                    entry.text.push_str(text);
                }
                self.follow = true;
                self.draw_throttled();
            }
        }
    }

    fn finish(&mut self) {
        self.interrupt = None;
        let mut removed = false;
        let mut kept = None;
        if let Some(index) = self.current.take() {
            if let Some(entry) = self.entries.get_mut(index) {
                entry.streaming = false;
                if entry.text.is_empty() {
                    self.entries.remove(index);
                    removed = true;
                } else {
                    kept = Some(index);
                }
            }
        }
        let reasoning = std::mem::take(&mut self.reasoning);
        if !reasoning.trim().is_empty() {
            let at = kept.unwrap_or(self.entries.len()).min(self.entries.len());
            self.entries
                .insert(at, Entry::new(Role::Reasoning, reasoning.trim()));
        }
        // The activity rail only lists finished work, never a stale
        // "streaming" marker left behind by a round that produced no text.
        match self.activity.last_mut() {
            Some(last) if last == "assistant: streaming" && removed => {
                self.activity.pop();
            }
            Some(last) if last == "assistant: streaming" => {
                *last = "assistant: reply".to_owned();
            }
            _ => {}
        }
        self.meta.status.clear();
        self.follow = true;
        let _ = self.draw();
    }

    fn tool(&mut self, command: &str, output: &str) {
        self.apply_pending_scroll();
        self.entries.push(Entry {
            role: Role::Tool,
            command: command.to_owned(),
            text: output.to_owned(),
            streaming: false,
        });
        self.activity.push(format!(
            "$ {}",
            command
                .lines()
                .next()
                .unwrap_or_default()
                .chars()
                .take(48)
                .collect::<String>()
        ));
        if self.activity.len() > 12 {
            self.activity.remove(0);
        }
        self.follow = true;
        let _ = self.draw();
    }

    fn reasoning_note(&mut self, text: &str, _started: Instant) {
        self.entries.push(Entry::new(Role::Reasoning, text.trim()));
        self.follow = true;
        let _ = self.draw();
    }

    fn error(&mut self, text: &str) {
        self.entries.push(Entry::new(Role::Error, text));
        self.follow = true;
        let _ = self.draw();
    }

    fn confirm(&mut self, command: &str) -> Confirmation {
        // The modal reads its own keys; stop the turn watcher first so the two
        // readers cannot steal each other's events, then resume it.
        self.interrupt = None;
        let answer = self.confirm_modal(command);
        self.interrupt = Some(InterruptWatch::start());
        answer
    }
}

#[allow(clippy::too_many_arguments)]
fn render(
    frame: &mut Frame,
    entries: &[Entry],
    activity: &[String],
    meta: &Meta,
    input: &str,
    cursor: usize,
    scroll: usize,
    modal: Option<&Modal>,
    theme: &theme::Theme,
    palette: Palette,
    theme_label: &str,
) {
    let root = frame.area();
    frame.render_widget(
        Block::default().style(Style::default().bg(palette.bg).fg(palette.text)),
        root,
    );
    let rows = Layout::vertical([
        Constraint::Min(5),
        Constraint::Length(PROMPT_HEIGHT),
        Constraint::Length(1),
    ])
    .split(root);
    let columns = Layout::horizontal([
        Constraint::Length(SIDEBAR_WIDTH),
        Constraint::Min(20),
        Constraint::Length(ACTIVITY_WIDTH),
    ])
    .split(rows[0]);

    render_sidebar(frame, columns[0], meta, palette, theme, theme_label);
    render_transcript(frame, columns[1], entries, scroll, palette);
    render_activity(frame, columns[2], meta, activity, palette, theme);
    render_prompt(frame, rows[1], input, cursor, meta, palette);
    render_status(frame, rows[2], meta, palette, theme_label);

    if let Some(modal) = modal {
        ScreenOverlay.render(frame, modal, palette, theme);
    }
}

fn pane(title: &str, palette: Palette) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(palette.border))
        .title(Span::styled(
            format!(" {title} "),
            Style::default()
                .fg(palette.accent)
                .add_modifier(Modifier::BOLD),
        ))
        .style(Style::default().bg(palette.bg).fg(palette.text))
}

fn render_sidebar(
    frame: &mut Frame,
    area: Rect,
    meta: &Meta,
    palette: Palette,
    theme: &theme::Theme,
    theme_label: &str,
) {
    let block = pane("HARNAIS", palette);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    // Labels follow the pane width: a fixed cut overflows when the terminal
    // narrows and the panel shrinks.
    let name_width = usize::from(inner.width).saturating_sub(4);
    let value_width = usize::from(inner.width).saturating_sub(8);
    let mut lines = vec![
        Line::from(vec![
            Span::styled("  ◈ ", Style::default().fg(palette.accent)),
            Span::styled(
                theme_label.to_owned(),
                Style::default()
                    .fg(palette.accent)
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(Span::styled(
            format!("  {}", theme.tagline),
            Style::default().fg(palette.muted),
        )),
        Line::from(""),
        Line::from(Span::styled(
            "SESSIONS",
            Style::default()
                .fg(palette.accent2)
                .add_modifier(Modifier::BOLD),
        )),
    ];
    if meta.sessions.is_empty() {
        lines.push(Line::from(Span::styled(
            "  no saved sessions",
            Style::default().fg(palette.muted),
        )));
    } else {
        for session in meta.sessions.iter().take(6) {
            lines.push(Line::from(Span::styled(
                format!("  · {}", truncate(session, name_width)),
                Style::default().fg(palette.muted),
            )));
        }
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "CONTEXT",
        Style::default()
            .fg(palette.accent2)
            .add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(vec![
        Span::styled("  model ", Style::default().fg(palette.muted)),
        Span::styled(
            truncate(&meta.model, value_width),
            Style::default().fg(palette.text),
        ),
    ]));
    lines.push(Line::from(vec![
        Span::styled("  cwd   ", Style::default().fg(palette.muted)),
        Span::styled(
            truncate(&meta.cwd, value_width),
            Style::default().fg(palette.text),
        ),
    ]));
    lines.push(Line::from(vec![
        Span::styled("  skill ", Style::default().fg(palette.muted)),
        Span::styled(
            truncate(meta.skill.as_deref().unwrap_or("none"), value_width),
            Style::default().fg(palette.text),
        ),
    ]));
    lines.push(Line::from(vec![
        Span::styled("  think ", Style::default().fg(palette.muted)),
        Span::styled(
            truncate(&meta.thinking, value_width),
            Style::default().fg(palette.text),
        ),
    ]));
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "SKILLS",
        Style::default()
            .fg(palette.accent2)
            .add_modifier(Modifier::BOLD),
    )));
    if meta.skills.is_empty() {
        lines.push(Line::from(Span::styled(
            "  none discovered",
            Style::default().fg(palette.muted),
        )));
    } else {
        for skill in meta.skills.iter().take(7) {
            lines.push(Line::from(Span::styled(
                format!("  · {}", truncate(skill, name_width)),
                Style::default().fg(palette.muted),
            )));
        }
    }
    frame.render_widget(
        Paragraph::new(lines)
            .block(Block::default().style(Style::default().bg(palette.surface)))
            .wrap(Wrap { trim: false }),
        inner,
    );
}

/// Converts assistant Markdown into styled transcript lines. The ANSI renderer
/// used by the classic REPL cannot be reused here: ratatui needs spans, not
/// escape sequences, so the common constructs are mapped directly.
fn markdown_lines(markdown: &str, palette: &Palette) -> Vec<Line<'static>> {
    struct Writer {
        lines: Vec<Line<'static>>,
        spans: Vec<Span<'static>>,
    }

    impl Writer {
        fn flush(&mut self) {
            if !self.spans.is_empty() {
                self.lines.push(Line::from(std::mem::take(&mut self.spans)));
            }
        }

        fn blank(&mut self) {
            self.flush();
            if self.lines.last().is_some_and(|line| !line.spans.is_empty()) {
                self.lines.push(Line::from(""));
            }
        }

        fn push(&mut self, text: &str, style: Style) {
            if !text.is_empty() {
                self.spans.push(Span::styled(text.to_owned(), style));
            }
        }
    }

    let style = |bold: u32, italic: u32, strike: u32, code: bool, heading: bool| {
        let mut style = Style::default().fg(if code { palette.muted } else { palette.text });
        if heading {
            style = style.fg(palette.accent).add_modifier(Modifier::BOLD);
        }
        if bold > 0 {
            style = style.add_modifier(Modifier::BOLD);
        }
        if italic > 0 {
            style = style.add_modifier(Modifier::ITALIC);
        }
        if strike > 0 {
            style = style.add_modifier(Modifier::CROSSED_OUT);
        }
        style
    };

    let mut writer = Writer {
        lines: Vec::new(),
        spans: Vec::new(),
    };
    let mut bold = 0u32;
    let mut italic = 0u32;
    let mut strike = 0u32;
    let mut heading = false;
    let mut code_block = false;
    let mut list_depth = 0usize;
    let mut link: Option<String> = None;
    let parser = Parser::new_ext(
        markdown,
        Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS,
    );
    for event in parser {
        match event {
            MdEvent::Start(Tag::Strong) => bold += 1,
            MdEvent::End(TagEnd::Strong) => bold = bold.saturating_sub(1),
            MdEvent::Start(Tag::Emphasis) => italic += 1,
            MdEvent::End(TagEnd::Emphasis) => italic = italic.saturating_sub(1),
            MdEvent::Start(Tag::Strikethrough) => strike += 1,
            MdEvent::End(TagEnd::Strikethrough) => strike = strike.saturating_sub(1),
            MdEvent::Start(Tag::Heading { .. }) => heading = true,
            MdEvent::End(TagEnd::Heading(_)) => {
                heading = false;
                writer.blank();
            }
            MdEvent::Start(Tag::CodeBlock(_)) => {
                writer.flush();
                code_block = true;
            }
            MdEvent::End(TagEnd::CodeBlock) => {
                writer.flush();
                code_block = false;
                writer.blank();
            }
            MdEvent::Start(Tag::List(_)) => list_depth += 1,
            MdEvent::End(TagEnd::List(_)) => {
                list_depth = list_depth.saturating_sub(1);
                writer.blank();
            }
            MdEvent::Start(Tag::Item) => {
                writer.flush();
                let marker = if list_depth > 1 { "    • " } else { "  • " };
                writer.push(marker, Style::default().fg(palette.muted));
            }
            MdEvent::End(TagEnd::Item) => writer.flush(),
            MdEvent::Start(Tag::Link { dest_url, .. }) => link = Some(dest_url.to_string()),
            MdEvent::End(TagEnd::Link) => {
                if let Some(url) = link.take() {
                    writer.push(&format!(" ({url})"), Style::default().fg(palette.accent2));
                }
            }
            MdEvent::End(TagEnd::Paragraph) => writer.blank(),
            MdEvent::End(TagEnd::TableCell) => {
                writer.push(" │ ", Style::default().fg(palette.muted));
            }
            MdEvent::End(TagEnd::TableRow) => writer.flush(),
            MdEvent::Text(text) => {
                let style = style(bold, italic, strike, code_block, heading);
                if code_block {
                    for (index, part) in text.split('\n').enumerate() {
                        if index > 0 {
                            writer.flush();
                        }
                        writer.push(part, style);
                    }
                } else {
                    writer.push(&text, style);
                }
            }
            MdEvent::Code(text) => {
                let style = Style::default().fg(palette.code).bg(palette.raised);
                writer.push(&text, style);
            }
            MdEvent::SoftBreak | MdEvent::HardBreak => writer.flush(),
            MdEvent::Rule => {
                writer.blank();
                writer.push("────", Style::default().fg(palette.muted));
                writer.blank();
            }
            _ => {}
        }
    }
    writer.flush();
    while writer
        .lines
        .last()
        .is_some_and(|line| line.spans.is_empty())
    {
        writer.lines.pop();
    }
    writer.lines
}

/// The transcript lines, wrapped by the pane at the same width the scroll range
/// uses. One source for what is drawn and how far it scrolls.
fn transcript_lines(entries: &[Entry], palette: Palette) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    if entries.is_empty() {
        lines.push(Line::from(Span::styled(
            "  Start a conversation with the agent.",
            Style::default().fg(palette.muted),
        )));
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "  /help lists commands · /theme switches Orbit, Atelier, Flux.",
            Style::default().fg(palette.muted),
        )));
        return lines;
    }
    for entry in entries {
        match entry.role {
            Role::User => lines.push(Line::from(vec![
                Span::styled("  ▸ ", Style::default().fg(palette.accent)),
                Span::styled(
                    entry.text.clone(),
                    Style::default()
                        .fg(palette.text)
                        .bg(palette.user)
                        .add_modifier(Modifier::BOLD),
                ),
            ])),
            Role::Assistant => {
                let rendered = markdown_lines(&entry.text, &palette);
                if rendered.is_empty() {
                    let mut spans = vec![Span::styled("  ".to_owned(), Style::default())];
                    if entry.streaming {
                        spans.push(Span::styled("▍", Style::default().fg(palette.accent)));
                    }
                    lines.push(Line::from(spans));
                } else {
                    let last = rendered.len() - 1;
                    for (index, line) in rendered.into_iter().enumerate() {
                        let mut spans = vec![Span::styled("  ".to_owned(), Style::default())];
                        spans.extend(line.spans);
                        if entry.streaming && index == last {
                            spans.push(Span::styled("▍", Style::default().fg(palette.accent)));
                        }
                        lines.push(Line::from(spans));
                    }
                }
            }
            Role::Tool => {
                let command = if entry.command.is_empty() {
                    "tool".to_owned()
                } else {
                    entry.command.clone()
                };
                lines.push(Line::from(vec![
                    Span::styled("  ⚙ ", Style::default().fg(palette.accent2)),
                    Span::styled(
                        command,
                        Style::default()
                            .fg(palette.accent2)
                            .add_modifier(Modifier::BOLD),
                    ),
                ]));
                for line in entry.text.lines().take(18) {
                    lines.push(Line::from(Span::styled(
                        format!("    {line}"),
                        Style::default().fg(palette.muted),
                    )));
                }
                if entry.text.lines().count() > 18 {
                    lines.push(Line::from(Span::styled(
                        "    … output truncated in the transcript (full output is in activity)",
                        Style::default().fg(palette.muted),
                    )));
                }
            }
            Role::Note => {
                for line in entry.text.lines() {
                    lines.push(Line::from(Span::styled(
                        format!("  {line}"),
                        Style::default().fg(palette.muted),
                    )));
                }
            }
            Role::Error => {
                for line in entry.text.lines() {
                    lines.push(Line::from(Span::styled(
                        format!("  {line}"),
                        Style::default().fg(palette.error),
                    )));
                }
            }
            Role::Reasoning => {
                for line in entry.text.lines() {
                    lines.push(Line::from(Span::styled(
                        format!("  ◌ {line}"),
                        Style::default()
                            .fg(palette.muted)
                            .add_modifier(Modifier::ITALIC),
                    )));
                }
            }
        }
        lines.push(Line::from(""));
    }
    lines
}

fn render_transcript(
    frame: &mut Frame,
    area: Rect,
    entries: &[Entry],
    scroll: usize,
    palette: Palette,
) {
    let block = pane("TRANSCRIPT", palette);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let paragraph = Paragraph::new(transcript_lines(entries, palette))
        .block(Block::default().style(Style::default().bg(palette.bg)))
        .wrap(Wrap { trim: false })
        .scroll((scroll.min(u16::MAX as usize) as u16, 0));
    frame.render_widget(paragraph, inner);
}

fn render_activity(
    frame: &mut Frame,
    area: Rect,
    meta: &Meta,
    activity: &[String],
    palette: Palette,
    theme: &theme::Theme,
) {
    let block = pane("ACTIVITY", palette);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let text_width = usize::from(inner.width).saturating_sub(2);
    let mut lines = Vec::new();
    lines.push(Line::from(vec![
        Span::styled(
            if meta.busy { "  ● " } else { "  ○ " },
            Style::default().fg(if meta.busy {
                palette.success
            } else {
                palette.muted
            }),
        ),
        Span::styled(
            if meta.busy {
                "agent working"
            } else {
                "agent idle"
            },
            Style::default().fg(if meta.busy {
                palette.success
            } else {
                palette.muted
            }),
        ),
    ]));
    if !meta.status.is_empty() {
        lines.push(Line::from(Span::styled(
            format!("  {}", truncate(&meta.status, text_width)),
            Style::default().fg(palette.accent2),
        )));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "TOOLS",
        Style::default()
            .fg(palette.accent2)
            .add_modifier(Modifier::BOLD),
    )));
    if activity.is_empty() {
        lines.push(Line::from(Span::styled(
            "  no tool calls yet",
            Style::default().fg(palette.muted),
        )));
    } else {
        for item in activity.iter().rev().take(7) {
            lines.push(Line::from(Span::styled(
                format!("  {}", truncate(item, text_width)),
                Style::default().fg(palette.muted),
            )));
        }
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "SUBAGENTS",
        Style::default()
            .fg(palette.accent2)
            .add_modifier(Modifier::BOLD),
    )));
    if meta.agents.is_empty() {
        lines.push(Line::from(Span::styled(
            "  none",
            Style::default().fg(palette.muted),
        )));
    } else {
        for agent in meta.agents.iter().take(4) {
            lines.push(Line::from(Span::styled(
                format!("  {}", truncate(agent, text_width)),
                Style::default().fg(if agent.contains("needs approval") {
                    palette.error
                } else {
                    palette.muted
                }),
            )));
        }
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "PERMISSIONS",
        Style::default()
            .fg(palette.accent2)
            .add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(Span::styled(
        format!("  {}", meta.permissions),
        Style::default().fg(palette.text),
    )));
    lines.push(Line::from(Span::styled(
        format!(
            "  {}",
            truncate(&format!("tokens: {}", meta.tokens), text_width)
        ),
        Style::default().fg(palette.muted),
    )));
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "LAYOUT",
        Style::default()
            .fg(palette.accent2)
            .add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(Span::styled(
        format!("  {} · rail / transcript / activity", theme.label),
        Style::default().fg(palette.muted),
    )));
    frame.render_widget(
        Paragraph::new(lines)
            .block(Block::default().style(Style::default().bg(palette.surface)))
            .wrap(Wrap { trim: false }),
        inner,
    );
}

fn render_prompt(
    frame: &mut Frame,
    area: Rect,
    input: &str,
    cursor: usize,
    meta: &Meta,
    palette: Palette,
) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(if meta.busy {
            palette.border
        } else {
            palette.accent
        }))
        .title(Span::styled(
            " PROMPT ",
            Style::default()
                .fg(palette.accent)
                .add_modifier(Modifier::BOLD),
        ))
        .style(Style::default().bg(palette.surface).fg(palette.text));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let (text, caret) = if meta.busy {
        (
            head_cells(
                "  ⏳ working…  Ctrl+C to interrupt",
                usize::from(inner.width),
            ),
            0,
        )
    } else {
        prompt_row(input, cursor, usize::from(inner.width))
    };
    let mut lines = vec![Line::from(Span::styled(
        text,
        Style::default().fg(if meta.busy {
            palette.muted
        } else {
            palette.text
        }),
    ))];
    if inner.height > 1 {
        // A half-typed slash command lists its matches below the input, like
        // the classic live menu. Narrow panes cut the list, not the layout.
        let menu = crate::ui::command_matches(input);
        let hint = if meta.busy {
            "agent is running".to_owned()
        } else if menu.is_empty() {
            PROMPT_HINT.to_owned()
        } else {
            menu.join("  ")
        };
        lines.push(Line::from(Span::styled(
            format!(
                "  {}",
                truncate(&hint, usize::from(inner.width).saturating_sub(2))
            ),
            Style::default().fg(palette.border),
        )));
    }
    frame.render_widget(
        Paragraph::new(lines)
            .style(Style::default().bg(palette.surface).fg(palette.text))
            .wrap(Wrap { trim: false }),
        inner,
    );
    if !meta.busy && inner.height > 0 {
        let x = inner
            .x
            .saturating_add(u16::try_from(caret).unwrap_or(u16::MAX))
            .min(inner.right().saturating_sub(1));
        frame.set_cursor_position((x, inner.y));
    }
}

fn render_status(frame: &mut Frame, area: Rect, meta: &Meta, palette: Palette, theme_label: &str) {
    let text = format!(
        " {}  ·  {}  ·  {}  ·  thinking {}  ·  {}  ·  {} ",
        theme_label,
        truncate(&meta.model, 24),
        truncate(&meta.cwd, 30),
        meta.thinking,
        meta.permissions,
        if meta.busy { "working" } else { "ready" },
    );
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            text,
            Style::default()
                .bg(palette.accent)
                .fg(palette.bg)
                .add_modifier(Modifier::BOLD),
        )))
        .alignment(Alignment::Left),
        area,
    );
}

struct ScreenOverlay;

impl ScreenOverlay {
    fn render(&self, frame: &mut Frame, modal: &Modal, palette: Palette, theme: &theme::Theme) {
        let preview_lines = modal
            .preview
            .as_deref()
            .map_or(0, |preview| preview.lines().count());
        let extra = if modal.preview.is_some() {
            u16::try_from(preview_lines)
                .unwrap_or(u16::MAX)
                .saturating_add(2)
        } else {
            0
        };
        let area = centered_rect(72, 9u16.saturating_add(extra), frame.area());
        frame.render_widget(Clear, area);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(palette.accent2))
            .title(Span::styled(
                " APPROVAL REQUIRED ",
                Style::default()
                    .fg(palette.accent2)
                    .add_modifier(Modifier::BOLD),
            ))
            .style(Style::default().bg(palette.raised).fg(palette.text));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let mut lines = vec![
            Line::from(Span::styled(
                modal.command.clone(),
                Style::default().fg(palette.code),
            )),
            Line::from(""),
        ];
        if let Some(preview) = modal.preview.as_deref() {
            lines.push(Line::from(Span::styled(
                "Pending changes (git diff --stat):",
                Style::default().fg(palette.muted),
            )));
            lines.extend(preview.lines().map(|line| {
                Line::from(Span::styled(
                    line.to_owned(),
                    Style::default().fg(palette.text),
                ))
            }));
            lines.push(Line::from(""));
        }
        lines.extend([
            Line::from(Span::styled(
                "Run this command?",
                Style::default().fg(palette.text),
            )),
            Line::from(Span::styled(
                "y yes · a always · n/Esc no",
                Style::default().fg(palette.muted),
            )),
            Line::from(Span::styled(
                format!("{} permissions", theme.label),
                Style::default().fg(palette.border),
            )),
        ]);
        frame.render_widget(
            Paragraph::new(lines)
                .wrap(Wrap { trim: false })
                .style(Style::default().bg(palette.raised).fg(palette.text)),
            inner,
        );
    }
}

fn centered_rect(width: u16, height: u16, area: Rect) -> Rect {
    let width = width.min(area.width.saturating_sub(4));
    let height = height.min(area.height.saturating_sub(2));
    Rect {
        x: area.x + (area.width.saturating_sub(width)) / 2,
        y: area.y + (area.height.saturating_sub(height)) / 2,
        width,
        height,
    }
}

/// Keeps the first `max` cells of `text`, never splitting a wide character.
fn head_cells(text: &str, max: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for character in text.chars() {
        let cells = character.width().unwrap_or(0);
        if used + cells > max {
            break;
        }
        out.push(character);
        used += cells;
    }
    out
}

/// Keeps the last `max` cells of `text`, never splitting a wide character.
fn tail_cells(text: &str, max: usize) -> String {
    let mut used = 0;
    let mut start = text.len();
    for (index, character) in text.char_indices().rev() {
        let cells = character.width().unwrap_or(0);
        if used + cells > max {
            break;
        }
        used += cells;
        start = index;
    }
    text[start..].to_owned()
}

/// The prompt on one visual row and the caret column in cells.
///
/// Typing past the pane used to wrap the line while the caret stayed on the
/// first row: the caret covered the wrong character and the extra rows hid the
/// hint below. The row now scrolls sideways, so the caret and the text agree
/// at any width.
fn prompt_row(input: &str, cursor: usize, cols: usize) -> (String, usize) {
    const PREFIX: &str = "  ❯ ";
    let prefix_cells = PREFIX.width();
    if cols <= prefix_cells {
        let text = head_cells(PREFIX, cols);
        let caret = text.width().saturating_sub(1).min(cols.saturating_sub(1));
        return (text, caret);
    }
    let available = cols - prefix_cells;
    let before: String = input.chars().take(cursor).collect();
    let after: String = input.chars().skip(cursor).collect();
    // One cell stays free for the caret itself.
    let max_caret = available.saturating_sub(1);
    let shown_before = if before.width() <= max_caret {
        before
    } else {
        tail_cells(&before, max_caret)
    };
    let caret_in = shown_before.width();
    let shown_after = head_cells(&after, available - caret_in);
    (
        format!("{PREFIX}{shown_before}{shown_after}"),
        prefix_cells + caret_in,
    )
}

fn truncate(text: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    if text.width() <= width {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut used = 0;
    for character in text.chars() {
        let cells = character.width().unwrap_or(0);
        if used + cells > width.saturating_sub(1) {
            out.push('…');
            break;
        }
        out.push(character);
        used += cells;
    }
    out
}

struct App {
    screen: Screen,
    config: Config,
    provider: Provider,
    subagents: SubagentManager,
    store: SessionStore,
    skills: SkillStore,
    active_skill: Option<Skill>,
    messages: Vec<Message>,
    autosave_name: Option<String>,
    save_warned: bool,
    directory: PathBuf,
    quit: bool,
    last_tick: Instant,
    last_agents: Vec<String>,
}

impl App {
    fn new(
        config: Config,
        directory: PathBuf,
        startup_resume: Option<Option<String>>,
    ) -> Result<Self> {
        let provider = Provider::new(config.clone())?;
        let subagents = SubagentManager::new(provider.clone(), config.clone(), false);
        let store = SessionStore::default();
        if startup_resume.is_none() {
            let _ = store.prune_autosaves(50);
        }
        let skills = SkillStore::discover(&directory);
        let screen = Screen::new()?;
        let mut app = Self {
            screen,
            config,
            provider,
            subagents,
            store,
            skills,
            active_skill: None,
            messages: vec![Message::system(SYSTEM)],
            autosave_name: None,
            save_warned: false,
            directory,
            quit: false,
            last_tick: Instant::now(),
            last_agents: Vec::new(),
        };
        app.refresh_meta();
        app.screen.note(format!(
            "{} shell ready · /theme switches Orbit, Atelier, Flux · /help lists commands",
            theme::current().label
        ));
        if let Some(name) = startup_resume {
            app.resume(name.as_deref().unwrap_or_default());
        }
        app.screen.draw()?;
        Ok(app)
    }

    fn refresh_meta(&mut self) {
        let cwd = std::env::current_dir().unwrap_or_else(|_| self.directory.clone());
        self.screen.meta.model = self.config.model.clone();
        self.screen.meta.cwd = cwd.display().to_string();
        self.screen.meta.thinking = self
            .config
            .thinking_level
            .clone()
            .unwrap_or_else(|| "off".to_owned());
        self.screen.meta.permissions = self.config.permissions.as_str().to_owned();
        self.screen.meta.skill = self.active_skill.as_ref().map(|skill| skill.name.clone());
        self.screen.meta.skills = self.skills.names();
        self.screen.meta.sessions = self
            .store
            .list()
            .into_iter()
            .take(6)
            .map(|(_, name)| name)
            .collect();
        let usage = self.provider.usage();
        self.screen.meta.tokens = format!(
            "{} in / {} out / {} total",
            usage.prompt_tokens, usage.completion_tokens, usage.total_tokens
        );
        self.screen.meta.agents = self.subagents.status_lines();
    }

    fn run(&mut self) -> Result<i32> {
        while !self.quit {
            self.pump_subagent_approvals();
            if event::poll(Duration::from_millis(80))? {
                let event = event::read()?;
                self.handle_event(event)?;
            }
            if self.last_tick.elapsed() >= Duration::from_millis(400) {
                self.last_tick = Instant::now();
                let agents = self.subagents.status_lines();
                if agents != self.last_agents {
                    self.last_agents = agents.clone();
                    self.screen.meta.agents = agents;
                    self.screen.draw()?;
                }
                let busy = self.subagents.busy_names();
                let status = if busy.is_empty() {
                    String::new()
                } else {
                    format!("subagents: {}", busy.join(", "))
                };
                // The status must be drawn, not only stored: a waiting
                // subagent was listed but invisible until the next keypress.
                if self.screen.meta.status != status {
                    self.screen.meta.status = status;
                    self.screen.draw()?;
                }
            }
        }
        Ok(0)
    }

    fn modal_allows(confirmation: Confirmation) -> bool {
        // `Always` remembers the command for the main agent only, but it is
        // still a yes for the subagent command in front of the user.
        matches!(confirmation, Confirmation::Yes | Confirmation::Always)
    }

    /// A subagent that needs a command approved asks through the same modal as
    /// the main agent. Without this the worker waits forever: the classic REPL
    /// pumped approvals on every prompt, the full-screen shell must too.
    fn pump_subagent_approvals(&mut self) {
        let App {
            screen, subagents, ..
        } = self;
        subagents.pump_permissions_ui(|name, command| {
            let preview = agent::diff_preview(command);
            Self::modal_allows(screen.confirm_modal_with(
                &format!("{name} (subagent) wants to run:\n\n$ {command}"),
                preview,
            ))
        });
        let agents = subagents.status_lines();
        if agents != screen.meta.agents {
            screen.meta.agents = agents;
            let _ = screen.draw();
        }
    }

    fn handle_event(&mut self, event: Event) -> Result<()> {
        match event {
            Event::Key(key) if key.kind == KeyEventKind::Press => {
                let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
                match key.code {
                    KeyCode::Char('c') if ctrl => {
                        if self.screen.input.is_empty() {
                            self.quit = true;
                        } else {
                            self.screen.set_input("");
                        }
                        self.screen.draw()?;
                    }
                    KeyCode::Char('q') | KeyCode::Char('d') if ctrl => {
                        self.quit = true;
                    }
                    KeyCode::Char('l') if ctrl => {
                        self.screen.clear();
                        self.screen.draw()?;
                    }
                    KeyCode::Enter => {
                        let line = self.screen.take_input();
                        self.screen.history.push(line.clone());
                        if !line.trim().is_empty() {
                            self.submit(&line)?;
                        }
                        self.screen.draw()?;
                    }
                    KeyCode::Tab => {
                        self.screen.complete();
                        self.screen.draw()?;
                    }
                    KeyCode::Backspace => {
                        self.screen.backspace();
                        self.screen.draw()?;
                    }
                    KeyCode::Delete => {
                        self.screen.delete();
                        self.screen.draw()?;
                    }
                    KeyCode::Left => {
                        self.screen.move_cursor(-1);
                        self.screen.draw()?;
                    }
                    KeyCode::Right => {
                        self.screen.move_cursor(1);
                        self.screen.draw()?;
                    }
                    KeyCode::Home => {
                        self.screen.cursor = 0;
                        self.screen.draw()?;
                    }
                    KeyCode::End if ctrl => {
                        self.screen.bottom();
                        self.screen.draw()?;
                    }
                    KeyCode::End => {
                        self.screen.cursor = self.screen.input.chars().count();
                        self.screen.draw()?;
                    }
                    KeyCode::Up => {
                        if self.screen.input.is_empty() {
                            self.screen.scroll_up(1);
                        } else {
                            self.screen.history(-1);
                        }
                        self.screen.draw()?;
                    }
                    KeyCode::Down => {
                        if self.screen.input.is_empty() {
                            self.screen.scroll_down(1);
                        } else {
                            self.screen.history(1);
                        }
                        self.screen.draw()?;
                    }
                    KeyCode::PageUp => {
                        self.screen.scroll_up(10);
                        self.screen.draw()?;
                    }
                    KeyCode::PageDown => {
                        self.screen.scroll_down(10);
                        self.screen.draw()?;
                    }
                    KeyCode::Char(character) if !ctrl => {
                        self.screen.insert_char(character);
                        self.screen.draw()?;
                    }
                    _ => {}
                }
            }
            Event::Paste(text) => {
                self.screen.insert_str(&text);
                self.screen.draw()?;
            }
            Event::Mouse(mouse) => match mouse.kind {
                MouseEventKind::ScrollUp => {
                    self.screen.scroll_up(3);
                    self.screen.draw()?;
                }
                MouseEventKind::ScrollDown => {
                    self.screen.scroll_down(3);
                    self.screen.draw()?;
                }
                _ => {}
            },
            Event::Resize(_, _) => self.screen.draw()?,
            _ => {}
        }
        Ok(())
    }

    fn submit(&mut self, line: &str) -> Result<()> {
        let line = line.trim().to_owned();
        if line.is_empty() {
            return Ok(());
        }
        match commands::parse(&line) {
            Command::Exit => self.quit = true,
            Command::Clear => {
                self.messages.clear();
                self.messages.push(Message::system(SYSTEM));
                self.autosave_name = None;
                self.screen.clear();
                self.screen.note("context cleared");
            }
            Command::Help => self.screen.note(HELP),
            Command::Model(name) => {
                let Some(name) = name else {
                    self.screen
                        .note(format!("model: {} · {MODEL_USAGE}", self.config.model));
                    return Ok(());
                };
                let saved = self.config.save_model(name, &self.directory);
                self.provider.update_config(self.config.clone())?;
                self.subagents.update_config(self.config.clone());
                match saved {
                    Ok(()) => self.screen.note(format!("model: {name} (saved)")),
                    Err(error) => self.screen.error(format!(
                        "cannot save model: {error:#}\nmodel: {name} (this session only)"
                    )),
                }
            }
            Command::Theme(name) => {
                let Some(name) = name else {
                    self.screen.note(format!(
                        "theme: {} · available: {} (saved in config.json)",
                        theme::current().slug,
                        theme::names()
                    ));
                    return Ok(());
                };
                let Some(selected) = theme::set(name) else {
                    self.screen.note(THEME_USAGE);
                    return Ok(());
                };
                let saved = self.config.save_theme(selected.slug, &self.directory);
                match saved {
                    Ok(()) => self
                        .screen
                        .note(format!("theme: {} (saved)", selected.label)),
                    Err(error) => self.screen.error(format!(
                        "cannot save theme: {error:#}\ntheme: {} (this session only)",
                        selected.label
                    )),
                }
            }
            Command::Cost => {
                let usage = self.provider.usage();
                self.screen.note(format!(
                    "tokens: prompt {} · completion {} · total {}",
                    usage.prompt_tokens, usage.completion_tokens, usage.total_tokens
                ));
            }
            Command::Compact => self.compact(),
            Command::Continue => self.chat("Continue."),
            Command::Think(level) => {
                let Some(level) = level.filter(|level| LEVELS.contains(level)) else {
                    self.screen.note(THINK_USAGE);
                    return Ok(());
                };
                self.config.thinking_level = (level != "off").then(|| level.to_owned());
                let saved = self.config.save_thinking(level, &self.directory);
                self.provider.update_config(self.config.clone())?;
                self.subagents.update_config(self.config.clone());
                match saved {
                    Ok(()) => self.screen.note(format!("thinking: {level} (saved)")),
                    Err(error) => self.screen.error(format!(
                        "cannot save thinking: {error:#}\nthinking: {level} (this session only)"
                    )),
                }
            }
            Command::Permissions(mode) => {
                let Some(mode) = mode.and_then(PermissionMode::parse) else {
                    self.screen.note(format!(
                        "permissions: {} · {PERMISSIONS_USAGE}",
                        self.config.permissions
                    ));
                    return Ok(());
                };
                let saved = self.config.save_permissions(mode, &self.directory);
                self.screen.meta.permissions = mode.as_str().to_owned();
                match saved {
                    Ok(()) => self.screen.note(format!("permissions: {mode} (saved)")),
                    Err(error) => self.screen.error(format!(
                        "cannot save permissions: {error:#}\npermissions: {mode} (this session only)"
                    )),
                }
            }
            Command::SubagentStatus => {
                let lines = self.subagents.status_lines();
                if lines.is_empty() {
                    self.screen.note("no subagents yet");
                } else {
                    self.screen.note(lines.join("\n"));
                }
                self.screen.note(format!(
                    "default permissions: {} · change with /subagents perm allow|excluded|override",
                    self.subagents.default_mode()
                ));
            }
            Command::SubagentResult(id) => match self.subagents.result(id) {
                Some(line) => self.screen.note(&line),
                None => self.screen.note(format!("no subagent with id '{id}'")),
            },
            Command::SubagentCancel(id) => {
                if self.subagents.cancel(id) {
                    self.screen
                        .note(format!("subagent {id}: cancellation requested"));
                } else {
                    // A finished worker is not cancellable either, so the
                    // message names the running set instead of claiming the
                    // id never existed.
                    self.screen
                        .note(format!("no running subagent with id '{id}'"));
                }
            }
            Command::SubagentPermissions(mode) => match mode.and_then(PermissionMode::parse) {
                Some(mode) => {
                    self.config = self.config.with_subagent_permissions(mode);
                    self.subagents.update_config(self.config.clone());
                    self.screen.note(format!("subagent permissions: {mode}"));
                }
                None => self.screen.note(SUBAGENTS_USAGE),
            },
            Command::Save(name) => {
                let name = if name.is_empty() {
                    CURRENT.to_owned()
                } else {
                    sessions::named(name)
                };
                match self
                    .store
                    .save(&self.messages, &name, &self.session_settings())
                {
                    Ok(_) => self.screen.note(format!("saved: {name}")),
                    Err(error) => self.screen.error(format!("cannot save: {error:#}")),
                }
            }
            Command::Resume(name) => self.resume(name),
            Command::Sessions(argument) => {
                if let Some(argument) = argument {
                    self.sessions_command(argument);
                } else {
                    self.list_sessions();
                }
            }
            Command::Session(argument) => self.session_command(argument),
            Command::Skills(argument) => self.skills_command(argument),
            Command::Skill(argument) => self.skill_command(argument),
            Command::Export(path) => {
                if path.is_empty() {
                    self.screen.note(EXPORT_USAGE);
                } else {
                    self.export(path);
                }
            }
            Command::Import(path) => {
                if path.is_empty() {
                    self.screen.note(IMPORT_USAGE);
                } else {
                    self.import(path);
                }
            }
            Command::Chat(text) => self.chat(text),
            Command::Empty => {}
        }
        self.refresh_meta();
        Ok(())
    }

    fn session_settings(&self) -> SessionSettings {
        ops::session_settings(&self.config, &ops::current_cwd(&self.directory))
    }

    fn chat(&mut self, text: &str) {
        self.screen.push_user(text);
        let reply = {
            let App {
                screen,
                messages,
                provider,
                config,
                subagents,
                active_skill,
                ..
            } = self;
            screen.meta.busy = true;
            screen.meta.status = "streaming answer".to_owned();
            match active_skill.as_ref() {
                Some(skill) => agent::chat_with_skill_ui(
                    messages,
                    Some(text),
                    provider,
                    config,
                    subagents,
                    Some(skill),
                    screen,
                ),
                None => agent::chat_with_skill_ui(
                    messages,
                    Some(text),
                    provider,
                    config,
                    subagents,
                    None,
                    screen,
                ),
            }
        };
        self.screen.meta.busy = false;
        self.screen.meta.status.clear();
        if let Some(prompt) = reply {
            self.screen.note(prompt);
        }
        self.autosave();
        self.refresh_meta();
        self.screen.follow = true;
        let _ = self.screen.draw();
    }

    fn autosave(&mut self) {
        let settings = self.session_settings();
        let result = ops::autosave(
            &self.store,
            &self.messages,
            &settings,
            &mut self.autosave_name,
        );
        if let Err(error) = result {
            if !self.save_warned {
                self.screen
                    .note(format!("session persistence unavailable: {error:#}"));
                self.save_warned = true;
            }
        }
    }

    fn resume(&mut self, name: &str) {
        let path = if name.is_empty() {
            self.store
                .list()
                .first()
                .map(|(_, name)| self.store.dir().join(name))
        } else {
            self.store.find(name)
        };
        let Some(path) = path else {
            self.screen.note(if name.is_empty() {
                "no saved sessions".to_owned()
            } else {
                format!("no saved session named '{name}'")
            });
            return;
        };
        let mut settings = SessionSettings::default();
        match self.store.load(&path, Some(&mut settings)) {
            Ok(messages) => {
                self.messages = messages;
                self.apply_settings(&settings);
                self.active_skill = None;
                self.autosave_name = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned());
                self.screen.load_messages(&self.messages);
                self.screen.note(format!(
                    "resumed: {} ({} messages)",
                    path.display(),
                    self.messages.len()
                ));
            }
            Err(error) => self.screen.error(format!("cannot resume: {error:#}")),
        }
    }

    fn apply_settings(&mut self, settings: &SessionSettings) {
        if let Err(error) =
            ops::apply_session_settings(&mut self.config, &self.provider, settings, true)
        {
            self.screen
                .error(format!("cannot apply session settings: {error:#}"));
        }
        self.subagents.update_config(self.config.clone());
    }

    fn list_sessions(&mut self) {
        let found = self.store.list();
        self.screen.note(sessions::numbered(&found).join("\n"));
        if !found.is_empty() {
            self.screen.note("use /sessions <number> to resume one");
        }
    }

    fn sessions_command(&mut self, argument: &str) {
        if let Some(number) = argument.strip_prefix("rm") {
            self.remove_session(number.trim());
        } else if let Ok(number) = argument.trim().parse::<usize>() {
            let found = self.store.list();
            if let Some((_, name)) = number.checked_sub(1).and_then(|index| found.get(index)) {
                let name = name.clone();
                self.resume(&name);
            } else {
                self.screen.note("usage: /sessions <number from /sessions>");
            }
        } else {
            self.list_sessions();
        }
    }

    fn remove_session(&mut self, number: &str) {
        let found = self.store.list();
        let Some((_, name)) = number
            .parse::<usize>()
            .ok()
            .filter(|index| (1..=found.len().min(15)).contains(index))
            .and_then(|index| found.get(index - 1))
        else {
            self.screen
                .note("usage: /sessions rm <number from /sessions>");
            return;
        };
        if self
            .screen
            .confirm_modal(&format!("delete session '{name}'?"))
            != Confirmation::Yes
        {
            return;
        }
        match self.store.remove(name) {
            Ok(()) => {
                if self.autosave_name.as_deref() == Some(name.as_str()) {
                    self.autosave_name = None;
                }
                self.screen.note(format!("removed: {name}"));
            }
            Err(error) => self
                .screen
                .error(format!("cannot remove session: {error:#}")),
        }
    }

    fn session_command(&mut self, argument: &str) {
        let (sub, rest) = argument.split_once(' ').unwrap_or((argument, ""));
        match sub {
            "resume" => self.resume(rest.trim()),
            "export" => {
                if rest.trim().is_empty() {
                    self.screen.note("usage: /session export <file>");
                } else {
                    self.export(rest.trim());
                }
            }
            "import" => {
                if rest.trim().is_empty() {
                    self.screen.note("usage: /session import <file>");
                } else {
                    self.import(rest.trim());
                }
            }
            "rename" => {
                if rest.trim().is_empty() {
                    self.screen.note("usage: /session rename <new name>");
                } else if let Some(current) = self.autosave_name.clone() {
                    match self.store.rename(&current, rest.trim()) {
                        Ok(path) => {
                            self.autosave_name = path
                                .file_name()
                                .map(|name| name.to_string_lossy().into_owned());
                            self.screen.note(format!("renamed to {}", path.display()));
                        }
                        Err(error) => self.screen.error(format!("cannot rename: {error:#}")),
                    }
                } else {
                    self.screen
                        .note("nothing to rename yet — save or run a turn first");
                }
            }
            "rm" => self.remove_session(rest.trim()),
            _ => self.screen.note(SESSION_USAGE),
        }
    }

    fn export(&mut self, path: &str) {
        let settings = self.session_settings();
        match ops::export(&self.messages, &settings, path) {
            Ok(target) => self.screen.note(format!("exported: {}", target.display())),
            Err(error) => self.screen.error(error),
        }
    }

    fn import(&mut self, path: &str) {
        let (loaded, settings, source) = match ops::load_session(&self.store, path) {
            Ok(value) => value,
            Err(error) => {
                self.screen.error(error);
                return;
            }
        };
        if self.screen.confirm_modal("replace current context?") != Confirmation::Yes {
            return;
        }
        self.messages = loaded;
        self.apply_settings(&settings);
        self.autosave_name = None;
        self.active_skill = None;
        self.screen.load_messages(&self.messages);
        self.screen.note(format!(
            "imported: {} ({} messages)",
            source.display(),
            self.messages.len()
        ));
    }

    fn skills_command(&mut self, argument: Option<&str>) {
        match argument {
            None => {
                let skills = self.skills.list();
                if skills.is_empty() {
                    self.screen.note("no skills discovered");
                } else {
                    let lines = skills
                        .iter()
                        .map(|skill| {
                            format!(
                                "{} · {}",
                                skill.name,
                                if skill.description.is_empty() {
                                    "(no description)".to_owned()
                                } else {
                                    skill.description.clone()
                                }
                            )
                        })
                        .collect::<Vec<_>>();
                    self.screen.note(lines.join("\n"));
                }
            }
            Some("show") => self.screen.note(SKILLS_USAGE),
            Some(argument) if argument.starts_with("show ") => {
                let name = argument.trim_start_matches("show ").trim();
                match self.skills.get(name) {
                    Some(skill) => self.screen.note(format!(
                        "{} · {}\ntools: {}\nallow: {}\npath: {}",
                        skill.name,
                        skill.description,
                        skill.tools_label(),
                        skill.allow_label(),
                        skill.path.display()
                    )),
                    None => self.screen.note(format!("no skill named '{name}'")),
                }
            }
            Some("rm") => self.screen.note(SKILLS_USAGE),
            Some(argument) if argument.starts_with("rm ") => {
                let name = argument.trim_start_matches("rm ").trim().to_owned();
                // Ask for a confirmation only when there is something to remove.
                if self.skills.get(&name).is_none() {
                    self.screen.note(format!("no skill named '{name}'"));
                    return;
                }
                if self
                    .screen
                    .confirm_modal(&format!("remove skill '{name}'?"))
                    != Confirmation::Yes
                {
                    return;
                }
                match self.skills.remove(&name) {
                    Ok(path) => {
                        // A removed skill must stop shaping the next request.
                        if self
                            .active_skill
                            .as_ref()
                            .is_some_and(|skill| skill.name == name)
                        {
                            self.active_skill = None;
                        }
                        self.screen.note(format!("removed: {}", path.display()));
                    }
                    Err(error) => self.screen.error(format!("cannot remove skill: {error:#}")),
                }
            }
            Some(argument) if argument.starts_with("export ") => {
                let rest = argument.trim_start_matches("export ");
                let Some((name, path)) = rest.split_once(' ') else {
                    self.screen.note(SKILLS_USAGE);
                    return;
                };
                let Some(skill) = self.skills.get(name) else {
                    self.screen.note(format!("no skill named '{name}'"));
                    return;
                };
                let target = match std::path::absolute(sessions::expand_user(path.trim())) {
                    Ok(target) => target,
                    Err(error) => {
                        self.screen.error(format!("cannot export skill: {error:#}"));
                        return;
                    }
                };
                match crate::skills::export(skill, &target) {
                    Ok(()) => self
                        .screen
                        .note(format!("exported skill: {}", target.display())),
                    Err(error) => self.screen.error(format!("cannot export skill: {error:#}")),
                }
            }
            Some(argument) if argument.starts_with("import ") => {
                let path = argument.trim_start_matches("import ").trim();
                let source = match std::path::absolute(sessions::expand_user(path)) {
                    Ok(source) => source,
                    Err(error) => {
                        self.screen.error(format!("cannot import skill: {error:#}"));
                        return;
                    }
                };
                let skill = match crate::skills::read_import(&source) {
                    Ok(skill) => skill,
                    Err(error) => {
                        self.screen.error(format!("cannot import skill: {error:#}"));
                        return;
                    }
                };
                let root = crate::skills::project_root(&self.directory);
                let exists = root.join(&skill.name).exists();
                if exists
                    && self
                        .screen
                        .confirm_modal(&format!("replace existing skill '{}'?", skill.name))
                        != Confirmation::Yes
                {
                    return;
                }
                match crate::skills::install(&skill, &root, exists) {
                    Ok(path) => {
                        self.skills = SkillStore::discover(&self.directory);
                        self.active_skill = None;
                        self.screen.note(format!(
                            "imported skill: {} ({}) — review it with /skills show {}",
                            skill.name,
                            path.display(),
                            skill.name
                        ));
                    }
                    Err(error) => self.screen.error(format!("cannot import skill: {error:#}")),
                }
            }
            Some("marketplace") | Some("catalog") => {
                self.screen.note(crate::skills::catalog_lines().join("\n"));
                self.screen.note("install one with /skills install <name>");
            }
            Some(argument) if argument.starts_with("scan ") => {
                let name = argument.trim_start_matches("scan ").trim();
                match self.skills.get(name) {
                    Some(skill) => self
                        .screen
                        .note(crate::skills::report_lines(&crate::skills::scan(skill)).join("\n")),
                    None => self.screen.note(format!("no skill named '{name}'")),
                }
            }
            Some(argument) if argument.starts_with("install ") => {
                let name = argument.trim_start_matches("install ").trim();
                let Some(entry) = crate::skills::catalog_entry(name) else {
                    self.screen
                        .note(format!("no marketplace skill named '{name}'"));
                    return;
                };
                let report = crate::skills::scan(&crate::skills::from_catalog(&entry));
                self.screen
                    .note(crate::skills::report_lines(&report).join("\n"));
                if report.is_dangerous()
                    && self.screen.confirm_modal(&format!(
                        "install '{}' despite the dangerous scan?",
                        entry.name
                    )) != Confirmation::Yes
                {
                    return;
                }
                let root = crate::skills::project_root(&self.directory);
                let exists = root.join(entry.name).exists();
                if exists
                    && self
                        .screen
                        .confirm_modal(&format!("replace existing skill '{}'?", entry.name))
                        != Confirmation::Yes
                {
                    return;
                }
                match crate::skills::install_catalog(name, &root, report.is_dangerous(), exists) {
                    Ok((path, _)) => {
                        self.skills = SkillStore::discover(&self.directory);
                        self.screen.note(format!(
                            "installed skill: {} ({}) — review it with /skills show {}",
                            entry.name,
                            path.display(),
                            entry.name
                        ));
                    }
                    Err(error) => self
                        .screen
                        .error(format!("cannot install skill: {error:#}")),
                }
            }
            Some(_) => self.screen.note(SKILLS_USAGE),
        }
        self.screen.meta.skills = self.skills.names();
    }

    fn skill_command(&mut self, argument: Option<&str>) {
        let Some(argument) = argument else {
            self.screen.note(SKILL_USAGE);
            return;
        };
        if argument == "off" {
            self.active_skill = None;
            self.screen.note("skill: off");
            return;
        }
        let (name, args) = argument
            .split_once(' ')
            .map_or((argument, ""), |(name, args)| (name, args.trim()));
        let Some(skill) = self.skills.get(name).cloned() else {
            self.screen
                .note(format!("no skill named '{name}' — /skills lists them"));
            return;
        };
        self.screen.note(format!(
            "skill: {} · {} tools",
            skill.name,
            skill.tools_label()
        ));
        self.active_skill = Some(skill);
        if !args.is_empty() {
            self.chat(args);
        }
    }

    fn compact(&mut self) {
        match ops::compact(&mut self.messages, &self.provider) {
            Ok(line) => {
                self.screen.load_messages(&self.messages);
                self.screen.note(line);
            }
            // "nothing to compact" is advice; a request failure is an error.
            Err(line) if line.starts_with("cannot") => self.screen.error(line),
            Err(line) => self.screen.note(line),
        }
    }
}

/// Enters the full-screen shell. Returns only after the terminal is restored.
pub fn run(
    config: Config,
    directory: PathBuf,
    startup_resume: Option<Option<String>>,
) -> Result<i32> {
    // A panic would leave the shell in raw mode on the alternate screen. Put
    // it back before the default hook prints the message.
    let previous_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal();
        previous_hook(info);
    }));
    let mut app = App::new(config, directory, startup_resume)
        .context("could not start the full-screen interface")?;
    app.run()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_prompt_keeps_the_caret_on_its_row() {
        let input = "abcdefghijklmnop";
        let (row, caret) = prompt_row(input, input.chars().count(), 12);
        assert!(
            row.width() <= 12,
            "the prompt wraps and hides the hint: {row:?} is {} cells",
            row.width()
        );
        assert!(caret < 12, "the caret is outside the pane: {caret}");
        assert!(
            row.ends_with("jklmnop"),
            "the tail around the caret is gone: {row:?}"
        );
    }

    #[test]
    fn a_short_prompt_does_not_scroll() {
        let (row, caret) = prompt_row("abcdef", 2, 20);
        assert_eq!(row, "  ❯ abcdef");
        assert_eq!(caret, 6, "the caret must sit after the second character");
    }

    #[test]
    fn a_wide_character_never_splits_at_the_edge() {
        let (row, caret) = prompt_row("模型模型", 4, 12);
        assert!(row.width() <= 12, "{row:?} is {} cells", row.width());
        assert_eq!(row, "  ❯ 型模型");
        assert_eq!(caret, 10);
        let (row, caret) = prompt_row("模型abc", 2, 20);
        assert_eq!(row, "  ❯ 模型abc");
        assert_eq!(caret, 8);
    }

    #[test]
    fn a_tiny_prompt_still_has_a_caret_inside_it() {
        for cols in 1..=5usize {
            let (row, caret) = prompt_row("typing", 3, cols);
            assert!(row.width() <= cols, "{row:?} is wider than {cols}");
            assert!(caret < cols, "caret {caret} is outside {cols} cells");
        }
    }

    #[test]
    fn a_typed_draft_survives_history_navigation() {
        let entries = vec!["one".to_owned(), "two".to_owned()];

        let (at, text) = history_step(&entries, None, "my draft", -1);
        assert_eq!(at, Some(1));
        assert_eq!(text.as_deref(), Some("two"));

        let (at, text) = history_step(&entries, at, "my draft", -1);
        assert_eq!(at, Some(0));
        assert_eq!(text.as_deref(), Some("one"));

        // Up past the oldest entry gives the draft back.
        let (at, text) = history_step(&entries, at, "my draft", -1);
        assert_eq!(at, None);
        assert_eq!(text.as_deref(), Some("my draft"));

        // Down with nothing browsed must keep the draft, not erase it.
        let (at, text) = history_step(&entries, None, "my draft", 1);
        assert_eq!(at, None);
        assert_eq!(text, None);

        // Down past the newest entry also gives the draft back.
        let (at, text) = history_step(&entries, Some(1), "my draft", 1);
        assert_eq!(at, None);
        assert_eq!(text.as_deref(), Some("my draft"));

        let (at, text) = history_step(&[], None, "my draft", -1);
        assert_eq!(at, None);
        assert_eq!(text, None);
    }

    fn plain(lines: &[Line<'static>]) -> String {
        lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn span<'a>(lines: &'a [Line<'static>], needle: &str) -> &'a Span<'static> {
        lines
            .iter()
            .flat_map(|line| &line.spans)
            .find(|span| span.content.contains(needle))
            .unwrap_or_else(|| panic!("no span contains {needle:?}"))
    }

    #[test]
    fn restoring_the_terminal_twice_is_safe() {
        restore_terminal();
        restore_terminal();
    }

    #[test]
    fn the_always_key_allows_a_subagent_command() {
        assert!(App::modal_allows(Confirmation::Yes));
        assert!(App::modal_allows(Confirmation::Always));
        assert!(!App::modal_allows(Confirmation::No));
        assert!(!App::modal_allows(Confirmation::Interrupted));
    }

    #[test]
    fn markdown_rendering_hides_inline_markers() {
        let palette = palette(&theme::current());
        let lines = markdown_lines("A **bold** item with `code` and *soft* text.", &palette);
        let text = plain(&lines);
        assert!(
            text.contains("A bold item with code and soft text."),
            "{text}"
        );
        assert!(!text.contains('*'), "{text}");
        assert!(span(&lines, "bold")
            .style
            .add_modifier
            .contains(Modifier::BOLD));
        assert_eq!(span(&lines, "code").style.fg, Some(palette.code));
        assert!(span(&lines, "soft")
            .style
            .add_modifier
            .contains(Modifier::ITALIC));
    }

    #[test]
    fn markdown_headings_lists_and_code_blocks_render() {
        let palette = palette(&theme::current());
        let lines = markdown_lines(
            "# Title\n\n- first\n- second\n\n```rust\nlet x = 1;\n```",
            &palette,
        );
        let text = plain(&lines);
        assert!(text.contains("Title"), "{text}");
        assert!(!text.contains('#'), "{text}");
        assert!(text.contains("• first"), "{text}");
        assert!(text.contains("• second"), "{text}");
        assert!(text.contains("let x = 1;"), "{text}");
        assert!(!text.contains("```"), "{text}");
        assert!(span(&lines, "Title")
            .style
            .add_modifier
            .contains(Modifier::BOLD));
    }

    #[test]
    fn truncation_keeps_the_width_budget() {
        assert_eq!(truncate("short", 10), "short");
        assert!(truncate("a long session name", 8).width() <= 8);
        // A zero-width column (a very narrow pane) must not emit the ellipsis.
        assert_eq!(truncate("anything", 0), "");
    }

    #[test]
    fn transcript_viewport_matches_the_pane_borders() {
        // 120 - rail 26 - activity 34 - the transcript's two borders.
        assert_eq!(transcript_viewport(120, 34), (58, 27));
        // A tiny terminal must not underflow.
        assert_eq!(transcript_viewport(10, 4), (1, 0));
    }

    #[test]
    fn scroll_range_counts_wrapped_lines_like_the_pane() {
        let palette = palette(&theme::parse("orbit").unwrap());
        let entries = vec![Entry::new(
            Role::Assistant,
            "a line that is much wider than the transcript pane on purpose",
        )];
        let lines = transcript_lines(&entries, palette);
        let width = 20;
        let expected: usize = lines
            .iter()
            .map(|line| {
                let cells: usize = line.spans.iter().map(|span| span.content.width()).sum();
                cells.max(1).div_ceil(width)
            })
            .sum();
        assert_eq!(max_scroll(&lines, width, 4), expected.saturating_sub(4));
        assert!(max_scroll(&lines, width, 4) > 0, "the long line must wrap");
        assert_eq!(max_scroll(&lines, 200, 4), 0);
    }

    #[test]
    fn palette_is_distinct_for_each_theme() {
        let orbit = palette(&theme::parse("orbit").unwrap());
        let atelier = palette(&theme::parse("atelier").unwrap());
        let flux = palette(&theme::parse("flux").unwrap());
        assert_ne!(orbit.bg, atelier.bg);
        assert_ne!(atelier.bg, flux.bg);
        assert_ne!(orbit.accent, flux.accent);
    }

    #[test]
    fn session_labels_do_not_overflow_the_rail() {
        // "  · " takes four cells of the 24 inside the rail border.
        let text = truncate("autosave-2026-12-06-a-very-long-conversation.json", 20);
        assert!(text.width() + 4 <= 24);
    }

    #[test]
    fn the_modal_shows_the_pending_git_diff_preview() {
        let available = std::process::Command::new("git")
            .arg("--version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
        if !available {
            return;
        }
        let dir = crate::test_support::temp_dir("tui-preview");
        let git = |arguments: &[&str]| {
            let output = std::process::Command::new("git")
                .args(arguments)
                .current_dir(&dir)
                .output()
                .expect("run git");
            assert!(
                output.status.success(),
                "git {arguments:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "-q"]);
        std::fs::write(dir.join("notes.txt"), "one\n").unwrap();
        git(&["add", "notes.txt"]);
        git(&[
            "-c",
            "user.name=Preview Test",
            "-c",
            "user.email=preview@example.com",
            "commit",
            "-q",
            "-m",
            "init",
        ]);
        std::fs::write(dir.join("notes.txt"), "one\ntwo\nthree\n").unwrap();
        let preview =
            agent::diff_preview_in("mkdir build", &dir).expect("pending changes must be shown");

        let render_modal = |modal: &Modal| {
            let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
            let current = theme::current();
            terminal
                .draw(|frame| {
                    render(
                        frame,
                        &[],
                        &[],
                        &Meta::default(),
                        "",
                        0,
                        0,
                        Some(modal),
                        &current,
                        palette(&current),
                        current.label,
                    );
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            let area = buffer.area;
            let mut text = String::new();
            for y in area.top()..area.bottom() {
                for x in area.left()..area.right() {
                    text.push_str(buffer[(x, y)].symbol());
                }
                text.push('\n');
            }
            text
        };

        let pending = Modal {
            command: "mkdir build".to_owned(),
            preview: Some(preview),
        };
        let text = render_modal(&pending);
        assert!(text.contains("mkdir build"), "{text}");
        assert!(text.contains("Pending changes"), "{text}");
        assert!(
            text.contains("notes.txt"),
            "the modal hides the changed file: {text}"
        );
        assert!(
            text.contains("2 ++"),
            "the modal hides git's line count: {text}"
        );

        let plain = Modal {
            command: "mkdir build".to_owned(),
            preview: None,
        };
        let text = render_modal(&plain);
        assert!(!text.contains("Pending changes"), "{text}");
        assert!(!text.contains("notes.txt"), "{text}");
        let _ = std::fs::remove_dir_all(dir);
    }
}
