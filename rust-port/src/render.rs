use crate::width::{display_rows as display_rows_shared, display_width as display_width_shared};
use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use std::{
    io::{self, IsTerminal, Write},
    time::{Duration, Instant},
};

pub use crate::theme::{ACCENT, ACCENT2, BORDER, CODE, DIM};
const RESET: &str = "\x1b[0m";

/// Prints a compact, theme-specific header and the selected model name.
pub fn show_banner(model: &str) {
    for line in banner_for(crate::theme::current(), model) {
        println!("{line}");
    }
    crate::statusbar::repaint();
}

/// Builds the banner separately from printing it so every theme's wordmark is
/// testable without switching the process-wide palette.
fn banner_for(theme: crate::theme::Theme, model: &str) -> Vec<String> {
    match theme.slug {
        "atelier" => vec![
            String::new(),
            format!("  {ACCENT}HARNAIS{RESET}  {DIM}· {}{RESET}", theme.tagline),
            format!(
                "  {BORDER}────────────────────────────────────────────────────────────{RESET}"
            ),
            format!("  {DIM}{model} · /help for commands · /theme{RESET}"),
            String::new(),
        ],
        "flux" => vec![
            String::new(),
            format!(
                "  {ACCENT}[ HΛRNAIS ]{RESET}  {DIM}// {}{RESET}",
                theme.tagline
            ),
            format!("  {BORDER}>>>{RESET} {DIM}{model} · /help · /theme{RESET}"),
            String::new(),
        ],
        _ => vec![
            String::new(),
            format!(
                "  {BORDER}╭──────────────────────────────────────────────────────────────╮{RESET}"
            ),
            format!(
                "  {BORDER}│{RESET}  {ACCENT}h a r n a i s{RESET}   {DIM}{}{RESET}",
                theme.label
            ),
            format!("  {BORDER}│{RESET}  {DIM}{model} · /help for commands · /theme{RESET}"),
            format!(
                "  {BORDER}╰──────────────────────────────────────────────────────────────╯{RESET}"
            ),
            String::new(),
        ],
    }
}

/// Output shown in a command panel: at most six lines, then a count of the rest.
fn tool_preview(output: &str) -> String {
    let lines: Vec<&str> = output.lines().collect();
    if lines.is_empty() {
        "(no output)".to_owned()
    } else if lines.len() <= 6 {
        output.to_owned()
    } else {
        format!(
            "{}\n  … {} more lines",
            lines[..6].join("\n"),
            lines.len() - 6
        )
    }
}

/// Draws a compact command panel, showing no more than six output lines.
pub fn show_tool(command: &str, output: &str) {
    let preview = tool_preview(output);
    let width = command
        .lines()
        .chain(preview.lines())
        .map(display_width)
        .max()
        .unwrap_or(0)
        .min(100);
    let theme = crate::theme::current();
    let title = theme.tool_title;
    let dashes = (width + 4).max(title.chars().count() + 1);
    let fill = theme.horizontal.repeat(dashes - title.chars().count() - 1);
    let rule = theme.horizontal.repeat(dashes);
    println!(
        "{BORDER}{}{}{title}{fill}{}{RESET}",
        theme.top_left, theme.horizontal, theme.top_right
    );
    let mut command_lines = command.lines();
    println!(
        "{BORDER}{}{RESET} {ACCENT}\x1b[3m$ {}{RESET}",
        theme.vertical,
        command_lines.next().unwrap_or_default()
    );
    for line in command_lines {
        println!("{BORDER}{}{RESET}   {line}", theme.vertical);
    }
    for line in preview.lines() {
        println!("{BORDER}{}{RESET} {line}", theme.vertical);
    }
    println!(
        "{BORDER}{}{rule}{}{RESET}",
        theme.bottom_left, theme.bottom_right
    );
    crate::statusbar::repaint();
}

/// Displays reasoning separately from the final answer, as the Python renderer does.
pub fn note_thinking(text: &str, started: Instant) {
    let text = text.trim();
    if !text.is_empty() {
        println!("\n{DIM}◌ {text}{RESET}");
        println!(
            "{DIM}◌ thought for {:.0}s{RESET}\n",
            started.elapsed().as_secs_f64()
        );
    }
    crate::statusbar::repaint();
}

/// Handles streamed text and replaces the temporary live display with final Markdown.
pub struct LiveAnswer {
    started: bool,
    is_terminal: bool,
    content: String,
    reasoning: String,
    last_render: Instant,
    /// Number of terminal rows the live frame currently occupies.
    shown_rows: Option<usize>,
    /// Set once a frame would outgrow the screen: stop drawing live, print once at the end.
    overflowed: bool,
}

impl LiveAnswer {
    pub fn new() -> Self {
        Self {
            started: false,
            is_terminal: io::stdout().is_terminal(),
            content: String::new(),
            reasoning: String::new(),
            last_render: Instant::now(),
            shown_rows: None,
            overflowed: false,
        }
    }

    pub fn reasoning(&mut self, text: &str) {
        self.reasoning.push_str(text);
    }

    pub fn content(&mut self, text: &str, started: Instant) {
        if !self.started {
            note_thinking(&self.reasoning, started);
            self.started = true;
        }
        self.content.push_str(text);
        // Like Python's Live view: render padded Markdown, but at ~15 fps
        // rather than re-parsing the whole answer for every chunk.
        if self.is_terminal
            && !self.overflowed
            && self.last_render.elapsed() >= Duration::from_millis(66)
        {
            self.render_live();
            self.last_render = Instant::now();
        }
    }

    fn render_live(&mut self) {
        let Some((cols, max_rows)) = live_capacity() else {
            self.hide_live();
            self.overflowed = true;
            return;
        };
        let frame = live_frame(&self.content);
        let rows = display_rows(&frame, cols);
        if rows > max_rows {
            // A frame taller than the viewport cannot be erased reliably after
            // it scrolls. Clear the last small frame, then print once at the end.
            self.hide_live();
            self.overflowed = true;
            return;
        }
        if self.shown_rows.is_some() {
            self.clear_live();
        } else {
            print!("\r");
        }
        print!("{frame}");
        let _ = io::stdout().flush();
        self.shown_rows = Some(rows);
    }

    /// Moves to the first row of the last live frame, clears it, and leaves the cursor there.
    fn clear_live(&mut self) {
        if let Some(rows) = self.shown_rows.take() {
            if rows > 1 {
                print!("\x1b[{}A", rows - 1);
            }
            print!("\r\x1b[J");
        }
    }

    fn hide_live(&mut self) {
        if self.shown_rows.is_some() {
            self.clear_live();
            let _ = io::stdout().flush();
        }
    }

    /// Finishes the live area and prints the final rendered response once,
    /// indented by two spaces like Python's `Padding(Markdown(...), (0, 0, 0, 2))`.
    pub fn finish(mut self) -> bool {
        if self.content.is_empty() {
            return false;
        }
        if self.is_terminal {
            self.hide_live();
        }
        print!("{}", live_frame(&self.content));
        println!();
        let _ = io::stdout().flush();
        crate::statusbar::repaint();
        true
    }
}

/// Terminal size available to a live frame, leaving the prompt and status bar out.
fn live_capacity() -> Option<(usize, usize)> {
    let (cols, rows) = terminal_size::terminal_size()
        .map(|(width, height)| (usize::from(width.0), usize::from(height.0)))
        .filter(|(cols, rows)| *cols > 0 && *rows > 0)
        .unwrap_or((80, 24));
    let available = rows.saturating_sub(crate::statusbar::reserved_rows() + 2);
    (available > 0).then_some((cols, available))
}

fn display_rows(text: &str, cols: usize) -> usize {
    display_rows_shared(text, cols)
}

fn display_width(line: &str) -> usize {
    display_width_shared(line)
}

/// The live and final views share one padded Markdown frame.
fn live_frame(content: &str) -> String {
    let rendered = indent_block(&render_markdown(content));
    format!("{}{RESET}", rendered.trim_end_matches('\n'))
}

/// Adds the two-space left padding that Python applies to the final answer.
fn indent_block(text: &str) -> String {
    text.lines()
        .map(|line| format!("  {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Renders common Markdown constructs as ANSI terminal text.
pub fn render_markdown(markdown: &str) -> String {
    let mut output = String::new();
    let mut links = Vec::<String>::new();
    let mut first_cell = true;
    let parser = Parser::new_ext(
        markdown,
        Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES,
    );
    for event in parser {
        match event {
            Event::Start(Tag::Heading { level, .. }) => {
                output.push_str(&format!("\n\x1b[1m{ACCENT}"));
                if level == HeadingLevel::H1 {
                    output.push_str("# ");
                }
            }
            Event::End(TagEnd::Heading(_)) => output.push_str(&format!("{RESET}\n")),
            Event::Start(Tag::Paragraph) => {}
            Event::End(TagEnd::Paragraph) => output.push_str("\n\n"),
            Event::Start(Tag::Strong) => output.push_str("\x1b[1m"),
            Event::End(TagEnd::Strong) => output.push_str(RESET),
            Event::Start(Tag::Emphasis) => output.push_str("\x1b[3m"),
            Event::End(TagEnd::Emphasis) => output.push_str(RESET),
            Event::Start(Tag::Strikethrough) => output.push_str("\x1b[9m"),
            Event::End(TagEnd::Strikethrough) => output.push_str(RESET),
            Event::Start(Tag::CodeBlock(_)) => {
                output.push_str(&format!("\n{DIM}"));
            }
            Event::End(TagEnd::CodeBlock) => output.push_str(&format!("{RESET}\n")),
            Event::Start(Tag::Table(_)) => {}
            Event::End(TagEnd::Table) => output.push('\n'),
            Event::Start(Tag::TableHead) => output.push_str("\x1b[1m"),
            Event::End(TagEnd::TableHead) => output.push_str(&format!("{RESET}\n")),
            Event::Start(Tag::TableRow) => first_cell = true,
            Event::End(TagEnd::TableRow) => output.push('\n'),
            Event::Start(Tag::TableCell) => {
                if !first_cell {
                    output.push_str(" │ ");
                }
                first_cell = false;
            }
            Event::End(TagEnd::TableCell) => {}
            Event::Start(Tag::List(_)) => {}
            Event::End(TagEnd::List(_)) => output.push('\n'),
            Event::Start(Tag::Item) => output.push_str("\n  • "),
            Event::End(TagEnd::Item) => {}
            Event::Start(Tag::Link { dest_url, .. }) => {
                output.push_str(&format!("\x1b[4m{ACCENT2}"));
                links.push(dest_url.to_string());
            }
            Event::End(TagEnd::Link) => {
                output.push_str(RESET);
                if let Some(url) = links.pop() {
                    output.push_str(&format!(" ({url})"));
                }
            }
            Event::Start(Tag::BlockQuote(_)) => {
                output.push_str(&format!("{DIM}│ "));
            }
            Event::End(TagEnd::BlockQuote(_)) => output.push_str(RESET),
            Event::Rule => output.push_str("\n────────────────────────\n"),
            Event::Text(text) | Event::Html(text) | Event::InlineHtml(text) => {
                output.push_str(&text)
            }
            Event::Code(text) | Event::InlineMath(text) | Event::DisplayMath(text) => {
                output.push_str(&format!("{CODE}{text}{RESET}"));
            }
            Event::SoftBreak | Event::HardBreak => output.push('\n'),
            Event::FootnoteReference(text) => output.push_str(&text),
            Event::TaskListMarker(checked) => {
                output.push_str(if checked { "[x] " } else { "[ ] " })
            }
            Event::Start(_) | Event::End(_) => {}
        }
    }
    output.trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn final_answer_is_indented_like_python_padding() {
        assert_eq!(indent_block("a\n\nb"), "  a\n  \n  b");
    }

    #[test]
    fn markdown_rendering_keeps_content_and_applies_terminal_styles() {
        let output =
            render_markdown("# Title\n\nA **bold** item with `code`.\n\n- first\n- second");
        assert!(output.contains("Title"));
        assert!(output.contains("\x1b[1m"));
        assert!(output.contains("code"));
        assert!(output.contains("• first"));
    }

    #[test]
    fn each_theme_gets_its_own_banner_shape() {
        let banner = |index| banner_for(crate::theme::THEMES[index], "gpt-test").join("\n");
        assert!(banner(0).contains("h a r n a i s"));
        assert!(banner(0).contains("Orbit"));
        assert!(banner(1).contains("HARNAIS"));
        assert!(banner(1).contains("warm editorial notebook"));
        assert!(banner(2).contains("HΛRNAIS"));
        assert!(banner(2).contains(">>>"));
    }

    #[test]
    fn live_frame_uses_padded_markdown() {
        let frame = live_frame("**bold** text");
        assert!(frame.starts_with("  "));
        assert!(frame.contains("\x1b[1m"));
        assert!(!frame.contains("**"));
        assert!(!frame.ends_with('\n'));
    }

    #[test]
    fn live_rows_ignore_ansi_and_account_for_wrapping() {
        assert_eq!(display_width("\x1b[1mabc\x1b[0m"), 3);
        assert_eq!(display_width("café"), 4);
        assert_eq!(display_width("漢"), 2);
        assert_eq!(display_rows("abc\ndef", 80), 2);
        assert_eq!(display_rows(&"a".repeat(81), 80), 2);
        assert_eq!(display_rows("", 80), 1);
    }

    #[test]
    fn markdown_tables_keep_cell_boundaries() {
        let output = render_markdown("| a | b |\n|---|---|\n| 1 | 2 |");
        assert!(output.contains("a │ b"));
        assert!(output.contains("1 │ 2"));
    }

    #[test]
    fn markdown_links_include_their_destination() {
        assert!(render_markdown("[site](https://example.com)").contains("https://example.com"));
    }

    #[test]
    fn markdown_code_blocks_are_printed_without_fence_markers() {
        let output = render_markdown("```rust\nlet x = 1;\n```");
        assert!(output.contains("let x = 1;"));
        assert!(!output.contains("```"));
    }

    #[test]
    fn markdown_headings_and_rules_keep_their_text() {
        let output = render_markdown("## Steps\n\n---\n\n> note");
        assert!(output.contains("Steps"));
        assert!(output.contains("────"));
        assert!(output.contains("note"));
    }

    #[test]
    fn tool_preview_matches_the_python_panel_rules() {
        assert_eq!(tool_preview(""), "(no output)");
        assert_eq!(tool_preview("a\nb"), "a\nb");
        let seven: String = (1..=7).map(|n| format!("l{n}\n")).collect();
        assert_eq!(
            tool_preview(&seven),
            "l1\nl2\nl3\nl4\nl5\nl6\n  … 1 more lines"
        );
    }
}
