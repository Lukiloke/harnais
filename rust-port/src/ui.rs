use rustyline::{
    completion::{Completer, Pair},
    config::{CompletionType, Config as ReadlineConfig},
    error::ReadlineError,
    highlight::Highlighter,
    hint::Hinter,
    validate::Validator,
    Cmd, ConditionalEventHandler, Context, Editor, Event, EventContext, EventHandler, Helper,
    KeyCode, KeyEvent, Modifiers, Movement, RepeatCount,
};

use std::{
    borrow::Cow,
    fs,
    path::Path,
    sync::{Mutex, OnceLock},
};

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
    "/sessions",
    "/skills",
    "/skill",
    "/model",
    "/theme",
    "/cost",
    "/compact",
    "/save",
    "/resume",
    "/export",
    "/import",
];

const SESSION_SUBCOMMANDS: &[&str] = &["resume", "export", "import", "rename", "rm"];
const THEME_SUBCOMMANDS: &[&str] = &["orbit", "atelier", "flux"];
const SKILLS_SUBCOMMANDS: &[&str] = &[
    "show",
    "rm",
    "export",
    "import",
    "marketplace",
    "catalog",
    "scan",
    "install",
];

/// Skill slugs are loaded after the editor helper type is defined, so the
/// completer reads them from one process-wide registry instead of carrying a
/// second generic parameter through `Editor`.
static SKILL_NAMES: OnceLock<Mutex<Vec<String>>> = OnceLock::new();

pub fn set_skill_names(names: Vec<String>) {
    let registry = SKILL_NAMES.get_or_init(|| Mutex::new(Vec::new()));
    match registry.lock() {
        Ok(mut current) => *current = names,
        Err(poisoned) => *poisoned.into_inner() = names,
    }
}

fn skill_names() -> Vec<String> {
    SKILL_NAMES
        .get()
        .and_then(|registry| registry.lock().ok().map(|names| names.clone()))
        .unwrap_or_default()
}

#[derive(Clone, Copy)]
pub struct CommandCompleter;

impl Helper for CommandCompleter {}
impl Hinter for CommandCompleter {
    type Hint = String;

    /// Shows the matching slash commands as grey text right after the cursor,
    /// recalculated on every keystroke: typing `/` reveals the whole list and
    /// typing more letters narrows it down.
    fn hint(&self, line: &str, pos: usize, _ctx: &Context<'_>) -> Option<String> {
        (pos == line.len()).then(|| command_hint(line)).flatten()
    }
}

/// Slash commands whose name starts with `line`, alphabetically sorted.
/// Arguments (`/think h`) and ordinary text have no menu.
pub fn command_matches(line: &str) -> Vec<&'static str> {
    if !line.starts_with('/') || line.contains(' ') {
        return Vec::new();
    }
    let mut matches: Vec<&'static str> = COMMANDS
        .iter()
        .copied()
        .filter(|command| command.starts_with(line))
        .collect();
    // A single exact command needs no suggestion.
    if matches.len() == 1 && matches[0] == line {
        return Vec::new();
    }
    matches.sort_unstable();
    matches
}

fn command_hint(line: &str) -> Option<String> {
    let matches = command_matches(line);
    (!matches.is_empty()).then(|| format!("   {}", matches.join("   ")))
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
        Cow::Owned(format!("{}{prompt}\x1b[0m", crate::theme::current().prompt))
    }

    fn highlight_hint<'h>(&self, hint: &'h str) -> Cow<'h, str> {
        if !crate::statusbar::ansi_enabled() {
            return Cow::Borrowed(hint);
        }
        Cow::Owned(format!("{}{hint}\x1b[0m", crate::theme::current().dim))
    }
}
impl Validator for CommandCompleter {}

/// One completion result: the byte offset where the replacement starts and
/// the candidate strings. Shared by rustyline and the full-screen prompt.
pub struct Completion {
    pub start: usize,
    pub candidates: Vec<String>,
}

/// Completes whatever word sits before the cursor: a slash command, one of its
/// arguments, or a path. One implementation for both interfaces, so Tab means
/// the same thing in `--classic` and in the full-screen shell.
pub fn complete_line(before_cursor: &str) -> Completion {
    // A leading slash begins a command only when it is a single command word.
    // On Unix an absolute filesystem path also begins with '/', so a token
    // with a nested slash (or one that is not a command prefix) is completed
    // as a path instead.
    let first_token = before_cursor
        .split_whitespace()
        .next()
        .unwrap_or(before_cursor);
    let is_command = first_token.starts_with('/')
        && !first_token[1..].contains('/')
        && COMMANDS
            .iter()
            .any(|command| command.starts_with(first_token) || first_token.starts_with(command));
    if !is_command {
        let (start, candidates) = path_candidates(before_cursor);
        return Completion { start, candidates };
    }
    complete_command(before_cursor)
}

fn complete_command(before_cursor: &str) -> Completion {
    for prefix in [
        "/session export ",
        "/session import ",
        "/skills import ",
        "/export ",
        "/import ",
    ] {
        if let Some(rest) = before_cursor.strip_prefix(prefix) {
            let (start, candidates) = path_candidates(rest);
            return Completion {
                start: prefix.len() + start,
                candidates,
            };
        }
    }
    let (word, candidates): (&str, Vec<String>) =
        if let Some(arg) = before_cursor.strip_prefix("/subagents ") {
            (
                arg,
                std::iter::once("perm".to_owned())
                    .chain(PermissionMode::ALL.into_iter().map(|mode| mode.to_string()))
                    .collect(),
            )
        } else if let Some(arg) = before_cursor.strip_prefix("/session ") {
            (arg, subcommands(SESSION_SUBCOMMANDS))
        } else if before_cursor.starts_with("/session") {
            return command_completion(before_cursor);
        } else if let Some(arg) = [
            "/skills show ",
            "/skills rm ",
            "/skills scan ",
            "/skills export ",
        ]
        .iter()
        .find_map(|prefix| before_cursor.strip_prefix(prefix))
        {
            // These subcommands take a local skill name; completing paths
            // there used to offer files that cannot be installed.
            (arg, skill_names())
        } else if let Some(arg) = before_cursor.strip_prefix("/skills ") {
            (arg, subcommands(SKILLS_SUBCOMMANDS))
        } else if let Some(arg) = before_cursor.strip_prefix("/skill ") {
            (arg, skill_names())
        } else if before_cursor.starts_with("/skills") || before_cursor.starts_with("/skill") {
            return command_completion(before_cursor);
        } else if let Some(arg) = before_cursor.strip_prefix("/theme ") {
            (arg, subcommands(THEME_SUBCOMMANDS))
        } else if let Some(arg) = before_cursor.strip_prefix("/think ") {
            (arg, subcommands(&LEVELS))
        } else if let Some(arg) = before_cursor.strip_prefix("/permissions ") {
            (
                arg,
                PermissionMode::ALL
                    .into_iter()
                    .map(|mode| mode.to_string())
                    .collect(),
            )
        } else {
            return command_completion(before_cursor);
        };
    let start = before_cursor.len() - word.len();
    Completion {
        start,
        candidates: candidates
            .into_iter()
            .filter(|candidate| candidate.starts_with(word))
            .collect(),
    }
}

fn subcommands(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

fn command_completion(before_cursor: &str) -> Completion {
    Completion {
        start: 0,
        candidates: COMMANDS
            .iter()
            .filter(|command| command.starts_with(before_cursor))
            .map(|command| (*command).to_owned())
            .collect(),
    }
}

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
        let completion = complete_line(&line[..pos]);
        let pairs = completion
            .candidates
            .into_iter()
            .map(|candidate| Pair {
                display: candidate.clone(),
                replacement: candidate,
            })
            .collect();
        Ok((completion.start, pairs))
    }
}

/// Completes the last word of a line as a path, shell-style.
///
/// Several matches that still share characters beyond what was typed are
/// reduced to their common prefix, so a first Tab extends the fragment and a
/// second Tab opens the candidate list.
pub fn path_candidates(before_cursor: &str) -> (usize, Vec<String>) {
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
        return (start, vec![common]);
    }
    let names = matches.into_iter().map(|(name, _)| name).collect();
    (start, names)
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
    // The command-list hint is informational; accepting it with Right would
    // paste the whole list into the line, so Right only moves the cursor.
    editor.bind_sequence(
        KeyEvent(KeyCode::Right, Modifiers::NONE),
        Cmd::Move(Movement::ForwardChar(1)),
    );
    // Ctrl+J inserts a newline, so a prompt can span several lines without a
    // second editor mode; Enter still submits.
    editor.bind_sequence(KeyEvent::ctrl('J'), Cmd::Insert(1, "\n".to_owned()));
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
            assert!(
                colored.starts_with(crate::theme::current().prompt),
                "{colored:?}"
            );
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
    fn the_live_hint_lists_and_filters_slash_commands() {
        assert_eq!(command_matches("/").len(), COMMANDS.len());
        assert_eq!(command_matches("/h"), vec!["/help"]);
        assert_eq!(
            command_matches("/s"),
            vec![
                "/save",
                "/session",
                "/sessions",
                "/skill",
                "/skills",
                "/subagents"
            ]
        );
        assert!(command_matches("/x").is_empty());
        // Arguments and ordinary text keep no menu.
        assert!(command_matches("/think ").is_empty());
        assert!(command_matches("hello").is_empty());
        assert!(command_hint("/help").is_none());

        let hint = command_hint("/").unwrap();
        assert!(hint.starts_with("   /clear"), "{hint}");
        assert!(hint.contains("/permissions"), "{hint}");
        assert_eq!(command_hint("/h").unwrap().trim(), "/help");

        // The hint only appears with the cursor at the end of the line.
        let history = rustyline::history::DefaultHistory::new();
        let context = Context::new(&history);
        assert!(CommandCompleter.hint("/h", 2, &context).is_some());
        assert!(CommandCompleter.hint("/h", 1, &context).is_none());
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
            vec!["resume", "export", "import", "rename", "rm"]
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
    fn complete_line_serves_the_full_screen_prompt_too() {
        // The shell calls this same function, so Tab cannot drift from the
        // classic REPL again.
        let completion = complete_line("/the");
        assert_eq!(completion.start, 0);
        assert_eq!(completion.candidates, vec!["/theme"]);

        let completion = complete_line("/theme at");
        assert_eq!(completion.start, "/theme ".len());
        assert_eq!(completion.candidates, vec!["atelier"]);

        let dir = crate::test_support::temp_dir("ui-shared");
        fs::write(dir.join("notes.md"), "").unwrap();
        let line = format!("/export {}{}", dir.display(), std::path::MAIN_SEPARATOR);
        let completion = complete_line(&line);
        assert_eq!(
            completion.start,
            "/export ".len() + dir.display().to_string().len() + 1
        );
        assert_eq!(completion.candidates, vec!["notes.md"]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn completion_offers_every_real_subcommand() {
        for sub in crate::commands::SESSION_SUBCOMMANDS {
            assert!(
                SESSION_SUBCOMMANDS.contains(sub),
                "/session completion misses {sub}"
            );
        }
        for sub in crate::commands::SKILLS_SUBCOMMANDS {
            assert!(
                SKILLS_SUBCOMMANDS.contains(sub),
                "/skills completion misses {sub}"
            );
        }
    }

    #[test]
    fn every_help_command_is_offered_by_completion() {
        for part in crate::commands::HELP.split('\u{b7}') {
            let token = part.split_whitespace().next().unwrap_or_default();
            if token.starts_with('/') {
                assert!(
                    COMMANDS.contains(&token),
                    "{token} is listed in HELP but completion does not know it"
                );
            }
        }
    }

    #[test]
    fn completion_finds_commands_and_subcommands_that_exist() {
        assert_eq!(complete_line("/sa").candidates, vec!["/save"]);
        assert_eq!(complete_line("/session ren").candidates, vec!["rename"]);
        assert_eq!(complete_line("/skills sc").candidates, vec!["scan"]);
    }

    #[test]
    fn completion_offers_skill_names_for_show_rm_scan_and_export() {
        let previous = skill_names();
        set_skill_names(vec!["alpha".to_owned(), "beta".to_owned()]);
        assert_eq!(complete_line("/skills show al").candidates, vec!["alpha"]);
        assert_eq!(
            complete_line("/skills rm ").candidates,
            vec!["alpha", "beta"]
        );
        assert_eq!(complete_line("/skills scan be").candidates, vec!["beta"]);
        assert_eq!(
            complete_line("/skills export ").candidates,
            vec!["alpha", "beta"]
        );
        set_skill_names(previous);
    }

    #[test]
    fn common_prefix_is_character_wise() {
        let names = vec!["alpha.txt".to_owned(), "alpine.txt".to_owned()];
        assert_eq!(common_prefix(&names), "alp");
        assert_eq!(common_prefix(&[]), "");
    }
}
