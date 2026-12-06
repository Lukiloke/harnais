use rustyline::{
    completion::{Completer, Pair},
    config::{CompletionType, Config as ReadlineConfig},
    error::ReadlineError,
    highlight::Highlighter,
    hint::Hinter,
    validate::Validator,
    Cmd, ConditionalEventHandler, Context, Editor, Event, EventContext, EventHandler, Helper,
    KeyEvent, Movement, RepeatCount,
};

use std::{borrow::Cow, fs, path::Path};

use crate::config::LEVELS;
use crate::tools::PermissionMode;

/// The typing prompt: a purple play-triangle in the Python harness.
///
/// It is kept free of escape sequences on purpose. Rustyline measures the
/// prompt by counting its characters (`calculate_position`), so an ANSI
/// prefix is charged as visible width: with `\x1b[35m▸\x1b[0m ` (11
/// characters) the typed text started nine cells to the right of where the
/// triangle actually ends. The colour comes from `highlight_prompt`, whose
/// escapes rustyline skips when it measures.
pub const PROMPT: &str = "▸ ";

const COMMANDS: &[&str] = &[
    "/exit",
    "/clear",
    "/continue",
    "/help",
    "/think",
    "/permissions",
    "/subagents",
    "/session",
];

const SESSION_SUBCOMMANDS: &[&str] = &["resume", "export", "import"];

#[derive(Clone, Copy)]
pub struct CommandCompleter;

impl Helper for CommandCompleter {}
impl Hinter for CommandCompleter {
    type Hint = String;
}
impl Highlighter for CommandCompleter {
    /// Colours the prompt without changing its width: the escapes travel
    /// through a string rustyline measures with an ANSI-aware scanner.
    fn highlight_prompt<'b, 's: 'b, 'p: 'b>(
        &'s self,
        prompt: &'p str,
        _default: bool,
    ) -> Cow<'b, str> {
        if prompt.is_empty() || !crate::statusbar::ansi_enabled() {
            return Cow::Borrowed(prompt);
        }
        Cow::Owned(format!("\x1b[35m{prompt}\x1b[0m"))
    }
}
impl Validator for CommandCompleter {}

impl Completer for CommandCompleter {
    type Candidate = Pair;

    fn complete(
        &self,
        line: &str,
        pos: usize,
        _context: &Context<'_>,
    ) -> rustyline::Result<(usize, Vec<Pair>)> {
        let pos = pos.min(line.len());
        if !line.is_char_boundary(pos) {
            return Ok((pos, Vec::new()));
        }
        let before_cursor = &line[..pos];
        if !before_cursor.starts_with('/') {
            return Ok(complete_paths(before_cursor));
        }
        let (prefix, candidates): (&str, Vec<String>) =
            if let Some(arg) = before_cursor.strip_prefix("/subagents ") {
                (
                    arg,
                    std::iter::once("perm".to_owned())
                        .chain(PermissionMode::ALL.into_iter().map(|mode| mode.to_string()))
                        .collect(),
                )
            } else if let Some(arg) = before_cursor.strip_prefix("/session ") {
                (
                    arg,
                    SESSION_SUBCOMMANDS
                        .iter()
                        .map(|value| (*value).to_owned())
                        .collect(),
                )
            } else if before_cursor.starts_with("/session") {
                return Ok((
                    0,
                    COMMANDS
                        .iter()
                        .filter(|command| command.starts_with(before_cursor))
                        .map(|command| Pair {
                            display: (*command).to_owned(),
                            replacement: (*command).to_owned(),
                        })
                        .collect(),
                ));
            } else if let Some(arg) = before_cursor.strip_prefix("/think ") {
                (
                    arg,
                    LEVELS.iter().map(|value| (*value).to_owned()).collect(),
                )
            } else if let Some(arg) = before_cursor.strip_prefix("/permissions ") {
                (
                    arg,
                    PermissionMode::ALL
                        .into_iter()
                        .map(|mode| mode.to_string())
                        .collect(),
                )
            } else {
                return Ok((
                    0,
                    COMMANDS
                        .iter()
                        .filter(|command| command.starts_with(before_cursor))
                        .map(|command| Pair {
                            display: (*command).to_owned(),
                            replacement: (*command).to_owned(),
                        })
                        .collect(),
                ));
            };
        let start = before_cursor.len() - prefix.len();
        let pairs = candidates
            .into_iter()
            .filter(|candidate| candidate.starts_with(prefix))
            .map(|candidate| Pair {
                display: candidate.clone(),
                replacement: candidate,
            })
            .collect();
        Ok((start, pairs))
    }
}

/// Completes the last word of a line as a path, shell-style.
///
/// Several matches that still share characters beyond what was typed are
/// reduced to their common prefix, so a first Tab extends the fragment and a
/// second Tab opens the candidate list.
fn complete_paths(before_cursor: &str) -> (usize, Vec<Pair>) {
    let char_boundary = before_cursor
        .char_indices()
        .rev()
        .find(|(_, character)| character.is_whitespace())
        .map_or(0, |(index, character)| index + character.len_utf8());
    let fragment = &before_cursor[char_boundary..];
    if fragment.is_empty() {
        return (before_cursor.len(), Vec::new());
    }
    let (dirname, prefix) = split_fragment(fragment);
    let base = if dirname.is_empty() {
        "."
    } else {
        dirname.as_str()
    };
    let start = char_boundary + fragment.len() - prefix.len();
    if !Path::new(base).is_dir() {
        return (start, Vec::new());
    }
    let Ok(entries) = fs::read_dir(base) else {
        return (start, Vec::new());
    };
    let mut matches = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with(&prefix) {
            continue;
        }
        let is_dir = entry.path().is_dir();
        let display = if is_dir {
            format!("{name}{}", std::path::MAIN_SEPARATOR)
        } else {
            name
        };
        matches.push((display, is_dir));
    }
    if matches.is_empty() {
        return (start, Vec::new());
    }
    matches.sort_by(|left, right| {
        (!left.1, left.0.to_lowercase()).cmp(&(!right.1, right.0.to_lowercase()))
    });
    let names: Vec<String> = matches.iter().map(|(name, _)| name.clone()).collect();
    let common = common_prefix(&names);
    if names.len() > 1 && common.len() > prefix.len() {
        return (
            start,
            vec![Pair {
                display: common.clone(),
                replacement: common,
            }],
        );
    }
    let pairs = matches
        .into_iter()
        .map(|(name, _)| Pair {
            display: name.clone(),
            replacement: name,
        })
        .collect();
    (start, pairs)
}

fn split_fragment(fragment: &str) -> (String, String) {
    #[cfg(windows)]
    let separator = fragment.rfind(['/', '\\']);
    #[cfg(not(windows))]
    let separator = fragment.rfind('/');
    match separator {
        Some(index) => (
            fragment[..=index].to_owned(),
            fragment[index + 1..].to_owned(),
        ),
        None => (String::new(), fragment.to_owned()),
    }
}

fn common_prefix(names: &[String]) -> String {
    let Some(first) = names.first() else {
        return String::new();
    };
    let shortest = names
        .iter()
        .map(|name| name.chars().count())
        .min()
        .unwrap_or(0);
    let mut prefix = String::new();
    for index in 0..shortest {
        let Some(character) = first.chars().nth(index) else {
            break;
        };
        if names
            .iter()
            .skip(1)
            .all(|name| name.chars().nth(index) == Some(character))
        {
            prefix.push(character);
        } else {
            break;
        }
    }
    prefix
}

/// Ctrl+C with typed text clears the line; on an empty line it falls through to
/// the default interrupt, which quits the REPL (same as the Python prompt).
struct CtrlCClearsLine;

impl ConditionalEventHandler for CtrlCClearsLine {
    fn handle(
        &self,
        _evt: &Event,
        _n: RepeatCount,
        _positive: bool,
        ctx: &EventContext,
    ) -> Option<Cmd> {
        ctrl_c_command(ctx.line())
    }
}

/// What Ctrl+C runs on the current line, or `None` to fall through to the
/// default interrupt (the empty-line quit).
///
/// `Cmd::Replace(Movement::WholeLine, None)` reads like the obvious command,
/// but in rustyline 17 it only moves the cursor home: after Ctrl+C on `hello`,
/// typing `Z` and pressing Enter submitted `Zhello`. `Cmd::Kill` is what
/// rustyline binds to its own delete keys and really empties the buffer.
fn ctrl_c_command(line: &str) -> Option<Cmd> {
    if line.trim().is_empty() {
        None
    } else {
        Some(Cmd::Kill(Movement::WholeLine))
    }
}

/// Readline behaviour: the first Tab lists every candidate.
///
/// Rustyline only lists ambiguous completions on a *second* Tab by default
/// (`completion_show_all_if_ambiguous` is off), so typing `/` and pressing Tab
/// looked like nothing happened. The reference prompt opens its menu on the
/// first Tab, so ask rustyline for the same.
fn readline_config() -> ReadlineConfig {
    ReadlineConfig::builder()
        .completion_type(CompletionType::List)
        .completion_show_all_if_ambiguous(true)
        .build()
}

/// The interactive line editor shared by the REPL and the approval panels.
pub type Session = Editor<CommandCompleter, rustyline::history::DefaultHistory>;

pub fn editor() -> rustyline::Result<Session> {
    let mut editor = Editor::with_config(readline_config())?;
    editor.set_helper(Some(CommandCompleter));
    editor.bind_sequence(
        KeyEvent::ctrl('C'),
        EventHandler::Conditional(Box::new(CtrlCClearsLine)),
    );
    Ok(editor)
}

/// Reads one prompt-toolkit style input line; rustyline provides history and command completion.
pub fn read_prompt(editor: &mut Session) -> Result<String, ReadlineError> {
    crate::statusbar::sync();
    let line = editor.readline(PROMPT);
    crate::statusbar::repaint();
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustyline::highlight::Highlighter;
    use unicode_width::UnicodeWidthChar;

    /// Width of `text` as a terminal shows it, ANSI sequences ignored.
    fn visible_width(text: &str) -> usize {
        let mut width = 0;
        let mut in_sequence = false;
        for character in text.chars() {
            if in_sequence {
                if character.is_ascii_alphabetic() {
                    in_sequence = false;
                }
            } else if character == '\x1b' {
                in_sequence = true;
            } else {
                width += character.width().unwrap_or(0);
            }
        }
        width
    }

    #[test]
    fn the_prompt_is_two_plain_cells_wide() {
        // Rustyline charges every character of the prompt, escape bytes
        // included: `\x1b[35m▸\x1b[0m ` moved the typed text nine cells to
        // the right of the triangle. The colour now comes from
        // `highlight_prompt`, whose escapes are skipped when measuring.
        assert!(!PROMPT.contains('\x1b'));
        assert_eq!(PROMPT.chars().count(), 2);
        assert_eq!(PROMPT.len(), 4);
        assert_eq!(visible_width(PROMPT), 2);
    }

    #[test]
    fn highlighting_the_prompt_keeps_its_width() {
        let colored = CommandCompleter.highlight_prompt(PROMPT, true);
        assert_eq!(visible_width(&colored), visible_width(PROMPT));
        if crate::statusbar::ansi_enabled() {
            assert!(colored.starts_with("\x1b[35m"), "{colored:?}");
            assert!(colored.ends_with("\x1b[0m"), "{colored:?}");
        } else {
            assert_eq!(colored, PROMPT);
        }
    }

    #[test]
    fn ctrl_c_clears_a_typed_line_instead_of_moving_the_cursor() {
        assert!(matches!(
            ctrl_c_command("hello"),
            Some(Cmd::Kill(Movement::WholeLine))
        ));
        // An empty box keeps the reference's quit: fall through to the default
        // interrupt instead of clearing nothing.
        assert!(ctrl_c_command("   ").is_none());
    }

    #[test]
    fn the_first_tab_already_lists_ambiguous_completions() {
        let config = readline_config();
        assert!(matches!(config.completion_type(), CompletionType::List));
        assert!(config.completion_show_all_if_ambiguous());
        // A bare `/` matches every command, so it is exactly the case where
        // rustyline used to stay silent until a second Tab.
        let history = rustyline::history::DefaultHistory::new();
        let context = Context::new(&history);
        let (_, candidates) = CommandCompleter.complete("/", 1, &context).unwrap();
        assert_eq!(candidates.len(), COMMANDS.len());
    }

    #[test]
    fn completes_slash_commands_and_their_arguments() {
        let completer = CommandCompleter;
        let history = rustyline::history::DefaultHistory::new();
        let context = Context::new(&history);
        let (_, commands) = completer.complete("/thi", 4, &context).unwrap();
        assert_eq!(commands[0].replacement, "/think");
        let (_, session_command) = completer.complete("/sess", 5, &context).unwrap();
        assert_eq!(session_command[0].replacement, "/session");
        let (_, session_subcommands) = completer.complete("/session res", 12, &context).unwrap();
        assert_eq!(session_subcommands[0].replacement, "resume");
        let (start, all_subcommands) = completer.complete("/session ", 9, &context).unwrap();
        assert_eq!(start, 9);
        assert_eq!(
            all_subcommands
                .iter()
                .map(|pair| pair.replacement.as_str())
                .collect::<Vec<_>>(),
            vec!["resume", "export", "import"]
        );
        // A cursor in the middle of a command line completes only the prefix
        // it sits in and leaves the text after it in place.
        let (start, commands) = completer.complete("/thi and more", 4, &context).unwrap();
        assert_eq!(start, 0);
        assert_eq!(commands[0].replacement, "/think");
        let (_, levels) = completer.complete("/think me", 9, &context).unwrap();
        assert_eq!(levels[0].replacement, "medium");
        let (_, modes) = completer
            .complete("/permissions exc", 16, &context)
            .unwrap();
        assert_eq!(modes[0].replacement, "excluded");
    }

    #[test]
    fn path_completion_starts_after_whitespace_and_accepts_trailing_space() {
        let dir = crate::test_support::temp_dir("ui-prefix");
        fs::write(dir.join("notes.md"), "").unwrap();
        let history = rustyline::history::DefaultHistory::new();
        let context = Context::new(&history);
        let line = format!("--context {}{}", dir.display(), std::path::MAIN_SEPARATOR);
        let (_, candidates) = CommandCompleter
            .complete(&line, line.len(), &context)
            .unwrap();
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].replacement, "notes.md");

        let line = format!("--context {} ", dir.display());
        let (_, candidates) = CommandCompleter
            .complete(&line, line.len(), &context)
            .unwrap();
        assert!(candidates.is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn completes_paths_with_a_shared_prefix_then_a_directory_slash() {
        let dir = crate::test_support::temp_dir("ui");
        fs::create_dir(dir.join("records")).unwrap();
        fs::write(dir.join("readme.md"), "").unwrap();
        fs::write(dir.join("other.txt"), "").unwrap();
        fs::write(dir.join("alpha.txt"), "").unwrap();
        fs::write(dir.join("alpine.txt"), "").unwrap();
        let history = rustyline::history::DefaultHistory::new();
        let context = Context::new(&history);
        let base = format!("{}{}", dir.display(), std::path::MAIN_SEPARATOR);

        let line = format!("{base}al");
        let (start, pairs) = CommandCompleter
            .complete(&line, line.len(), &context)
            .unwrap();
        assert_eq!(start, line.len() - 2);
        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].replacement, "alp");

        let line = format!("{base}rec");
        let (_, pairs) = CommandCompleter
            .complete(&line, line.len(), &context)
            .unwrap();
        assert_eq!(pairs.len(), 1);
        assert_eq!(
            pairs[0].replacement,
            format!("records{}", std::path::MAIN_SEPARATOR)
        );

        let (_, pairs) = CommandCompleter
            .complete(&base, base.len(), &context)
            .unwrap();
        assert_eq!(pairs.len(), 5);
        assert_eq!(
            pairs[0].replacement,
            format!("records{}", std::path::MAIN_SEPARATOR)
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn common_prefix_is_character_wise() {
        let names = vec!["alpha.txt".to_owned(), "alpine.txt".to_owned()];
        assert_eq!(common_prefix(&names), "alp");
        assert_eq!(common_prefix(&[]), "");
    }
}
