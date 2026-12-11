//! Three visual identities for the terminal UI.
//!
//! A theme is a small palette plus a few structural choices (banner shape,
//! panel border characters, tool title). Render code reads the current theme
//! through [`ACCENT`], [`DIM`] and friends, so switching `/theme` recolours the
//! prompt, Markdown, tool panels and the status bar without touching the agent
//! loop.

use std::{
    fmt,
    sync::{OnceLock, RwLock},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    pub slug: &'static str,
    pub label: &'static str,
    pub tagline: &'static str,
    pub accent: &'static str,
    pub accent2: &'static str,
    pub dim: &'static str,
    pub border: &'static str,
    pub code: &'static str,
    pub bar: &'static str,
    pub prompt: &'static str,
    pub error: &'static str,
    pub success: &'static str,
    pub top_left: &'static str,
    pub top_right: &'static str,
    pub bottom_left: &'static str,
    pub bottom_right: &'static str,
    pub horizontal: &'static str,
    pub vertical: &'static str,
    pub tool_title: &'static str,
}

pub const THEMES: [Theme; 3] = [
    Theme {
        slug: "orbit",
        label: "Orbit",
        tagline: "deep space cockpit",
        accent: "\x1b[38;2;103;232;249m",
        accent2: "\x1b[38;2;167;139;250m",
        dim: "\x1b[38;2;130;145;175m",
        border: "\x1b[38;2;52;68;102m",
        code: "\x1b[38;2;130;220;255m",
        bar: "\x1b[1;38;2;230;238;255;48;2;18;26;48m",
        prompt: "\x1b[38;2;103;232;249m",
        error: "\x1b[38;2;255;120;140m",
        success: "\x1b[38;2;120;240;180m",
        top_left: "╭",
        top_right: "╮",
        bottom_left: "╰",
        bottom_right: "╯",
        horizontal: "─",
        vertical: "│",
        tool_title: " ⚙ shell ",
    },
    Theme {
        slug: "atelier",
        label: "Atelier",
        tagline: "warm editorial notebook",
        accent: "\x1b[38;2;170;82;57m",
        accent2: "\x1b[38;2;106;112;74m",
        dim: "\x1b[38;2;128;118;102m",
        border: "\x1b[38;2;205;193;172m",
        code: "\x1b[38;2;120;85;65m",
        bar: "\x1b[1;38;2;45;40;34;48;2;235;226;210m",
        prompt: "\x1b[38;2;170;82;57m",
        error: "\x1b[38;2;150;50;45m",
        success: "\x1b[38;2;80;120;70m",
        top_left: "┌",
        top_right: "┐",
        bottom_left: "└",
        bottom_right: "┘",
        horizontal: "─",
        vertical: "│",
        tool_title: " shell ",
    },
    Theme {
        slug: "flux",
        label: "Flux",
        tagline: "phosphor terminal",
        accent: "\x1b[38;2;170;255;80m",
        accent2: "\x1b[38;2;90;240;170m",
        dim: "\x1b[38;2;100;120;95m",
        border: "\x1b[38;2;45;80;45m",
        code: "\x1b[38;2;190;255;120m",
        bar: "\x1b[1;38;2;8;12;8;48;2;170;255;80m",
        prompt: "\x1b[38;2;170;255;80m",
        error: "\x1b[38;2;255;90;90m",
        success: "\x1b[38;2;90;240;170m",
        top_left: "+",
        top_right: "+",
        bottom_left: "+",
        bottom_right: "+",
        horizontal: "-",
        vertical: "|",
        tool_title: " [ shell ] ",
    },
];

static CURRENT: OnceLock<RwLock<Theme>> = OnceLock::new();

fn current_lock() -> &'static RwLock<Theme> {
    CURRENT.get_or_init(|| RwLock::new(THEMES[0]))
}

pub fn current() -> Theme {
    match current_lock().read() {
        Ok(theme) => *theme,
        Err(poisoned) => *poisoned.into_inner(),
    }
}

/// Selects a theme by slug, returning it when the name is known.
pub fn set(name: &str) -> Option<Theme> {
    let theme = parse(name)?;
    match current_lock().write() {
        Ok(mut current) => *current = theme,
        Err(poisoned) => *poisoned.into_inner() = theme,
    }
    Some(theme)
}

pub fn parse(name: &str) -> Option<Theme> {
    let name = name.trim().to_ascii_lowercase();
    THEMES
        .iter()
        .copied()
        .find(|theme| theme.slug == name || theme.label.eq_ignore_ascii_case(&name))
}

pub fn names() -> String {
    THEMES
        .iter()
        .map(|theme| theme.slug)
        .collect::<Vec<_>>()
        .join(", ")
}

/// A palette slot that resolves when the format string is rendered. This lets
/// existing `println!("{DIM}…")` call sites follow `/theme` without threading a
/// palette through every function.
#[derive(Clone, Copy)]
pub struct Slot(SlotKind);

#[derive(Clone, Copy)]
enum SlotKind {
    Accent,
    Accent2,
    Dim,
    Border,
    Code,
    Bar,
}

impl fmt::Display for Slot {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let theme = current();
        let value = match self.0 {
            SlotKind::Accent => theme.accent,
            SlotKind::Accent2 => theme.accent2,
            SlotKind::Dim => theme.dim,
            SlotKind::Border => theme.border,
            SlotKind::Code => theme.code,
            SlotKind::Bar => theme.bar,
        };
        formatter.write_str(value)
    }
}

pub const ACCENT: Slot = Slot(SlotKind::Accent);
pub const ACCENT2: Slot = Slot(SlotKind::Accent2);
pub const DIM: Slot = Slot(SlotKind::Dim);
pub const BORDER: Slot = Slot(SlotKind::Border);
pub const CODE: Slot = Slot(SlotKind::Code);
pub const BAR: Slot = Slot(SlotKind::Bar);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_theme_has_a_stable_slug_and_label() {
        assert_eq!(parse("orbit").unwrap().slug, "orbit");
        assert_eq!(parse("Atelier").unwrap().slug, "atelier");
        assert_eq!(parse(" FLUX ").unwrap().slug, "flux");
        assert!(parse("missing").is_none());
        assert_eq!(names(), "orbit, atelier, flux");
    }

    #[test]
    fn slots_resolve_through_the_current_theme() {
        // Default is Orbit; do not switch the global theme here so the rest of
        // the suite keeps deterministic colours.
        assert_eq!(current().slug, "orbit");
        assert_eq!(format!("{ACCENT}"), current().accent);
        assert_eq!(format!("{DIM}"), current().dim);
    }
}
