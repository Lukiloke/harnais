//! Slash-command parsing for the interactive REPL.
//!
//! The REPL used to open-code a fifteen-branch `if` chain, so every new command
//! had to repeat the `== "/x" || starts_with("/x ")` dance and the usage
//! strings lived next to the printing. Parsing is now one function that can be
//! tested on its own, and the loop is a single `match`.

/// One line of user input, classified.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Command<'a> {
    /// Nothing but whitespace: no turn, but pending approvals may be answered.
    Empty,
    Exit,
    Clear,
    Help,
    Continue,
    /// `None` when the level argument is missing or unknown (print the usage).
    Think(Option<&'a str>),
    Permissions(Option<&'a str>),
    SubagentStatus,
    SubagentPermissions(Option<&'a str>),
    /// An empty name means the autosave slot.
    Save(&'a str),
    /// An empty name means the newest saved session.
    Resume(&'a str),
    Sessions,
    /// `/session resume|export|import`; the argument is the rest of the line.
    Session(&'a str),
    /// An empty path means the command was typed without its argument.
    Export(&'a str),
    Import(&'a str),
    /// Plain text for the model.
    Chat(&'a str),
}

pub const THINK_USAGE: &str = "usage: /think off|low|medium|high";
pub const PERMISSIONS_USAGE: &str = "usage: /permissions allow|excluded|override";
pub const SUBAGENTS_USAGE: &str = "usage: /subagents perm allow|excluded|override";
pub const EXPORT_USAGE: &str = "usage: /export <file>";
pub const IMPORT_USAGE: &str = "usage: /import <file>";
pub const SESSION_USAGE: &str =
    "usage: /session resume [name] | export <file> | import <file> · autosaved every turn";
pub const HELP: &str = "/exit quit · /clear screen · /continue resume · /think off|low|medium|high · /permissions allow|excluded|override · /subagents · /session resume|export|import · /save [name] · /resume [name] · /sessions · /export <file> · /import <file> · ↑↓ history · Tab complete";

/// The argument of `keyword`, when the line is the keyword alone or followed
/// by a space. Anything else (`/exported`) is ordinary chat text.
fn argument<'a>(line: &'a str, keyword: &str) -> Option<&'a str> {
    if line == keyword {
        return Some("");
    }
    line.strip_prefix(keyword)?.strip_prefix(' ').map(str::trim)
}

/// Classifies one line of input, with surrounding whitespace removed.
pub fn parse(line: &str) -> Command<'_> {
    let line = line.trim();
    if line.is_empty() {
        return Command::Empty;
    }
    match line {
        "/exit" => return Command::Exit,
        "/clear" => return Command::Clear,
        "/help" => return Command::Help,
        "/continue" => return Command::Continue,
        "/sessions" => return Command::Sessions,
        "/subagents" => return Command::SubagentStatus,
        _ => {}
    }
    if let Some(argument) = argument(line, "/think") {
        let level = (!argument.is_empty()).then_some(argument);
        return Command::Think(level);
    }
    if let Some(argument) = argument(line, "/permissions") {
        let mode = (!argument.is_empty()).then_some(argument);
        return Command::Permissions(mode);
    }
    if let Some(argument) = argument(line, "/subagents") {
        return match argument.strip_prefix("perm") {
            Some(mode) => {
                let mode = mode.trim();
                Command::SubagentPermissions((!mode.is_empty()).then_some(mode))
            }
            None => Command::SubagentStatus,
        };
    }
    if let Some(argument) = argument(line, "/session") {
        return Command::Session(argument);
    }
    if let Some(argument) = argument(line, "/save") {
        return Command::Save(argument);
    }
    if let Some(argument) = argument(line, "/resume") {
        return Command::Resume(argument);
    }
    if let Some(argument) = argument(line, "/export") {
        return Command::Export(argument);
    }
    if let Some(argument) = argument(line, "/import") {
        return Command::Import(argument);
    }
    Command::Chat(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_and_blank_lines_are_classified() {
        assert_eq!(parse("  "), Command::Empty);
        assert_eq!(parse("fix the bug"), Command::Chat("fix the bug"));
        // Unknown or nearly-matching keywords stay chat text.
        assert_eq!(parse("/exported file"), Command::Chat("/exported file"));
        assert_eq!(parse("/thinkhard"), Command::Chat("/thinkhard"));
        assert_eq!(parse("/subagentsx"), Command::Chat("/subagentsx"));
        assert_eq!(parse("/sessionless"), Command::Chat("/sessionless"));
    }

    #[test]
    fn bare_commands_are_recognized() {
        assert_eq!(parse("/exit"), Command::Exit);
        assert_eq!(parse("/clear "), Command::Clear);
        assert_eq!(parse("/help"), Command::Help);
        assert_eq!(parse("/continue"), Command::Continue);
        assert_eq!(parse("/sessions"), Command::Sessions);
        assert_eq!(parse("/subagents"), Command::SubagentStatus);
    }

    #[test]
    fn arguments_are_trimmed_and_may_be_absent() {
        assert_eq!(parse("/think high"), Command::Think(Some("high")));
        assert_eq!(parse("/think  high"), Command::Think(Some("high")));
        assert_eq!(parse("/think"), Command::Think(None));
        assert_eq!(parse("/permissions off"), Command::Permissions(Some("off")));
        assert_eq!(parse("/permissions"), Command::Permissions(None));
        assert_eq!(parse("/save"), Command::Save(""));
        assert_eq!(parse("/save my notes"), Command::Save("my notes"));
        assert_eq!(parse("/resume"), Command::Resume(""));
        assert_eq!(parse("/session"), Command::Session(""));
        assert_eq!(parse("/session resume"), Command::Session("resume"));
        assert_eq!(
            parse("/session export notes.json"),
            Command::Session("export notes.json")
        );
        assert_eq!(parse("/export notes.json"), Command::Export("notes.json"));
        assert_eq!(parse("/import notes.json"), Command::Import("notes.json"));
    }

    #[test]
    fn export_and_import_without_a_path_are_not_chat_turns() {
        // Python forwarded these lines to the model because it only matched
        // `/export ` with a trailing space; a lost command is a worse fate than
        // a printed usage line.
        assert_eq!(parse("/export"), Command::Export(""));
        assert_eq!(parse("/import"), Command::Import(""));
    }

    #[test]
    fn subagent_arguments_keep_the_original_prefix_matching() {
        assert_eq!(parse("/subagents perm"), Command::SubagentPermissions(None));
        assert_eq!(
            parse("/subagents perm excluded"),
            Command::SubagentPermissions(Some("excluded"))
        );
        // A word that merely starts with `perm` still reaches the usage line,
        // exactly as the Python `arg.startswith("perm")` slice did.
        assert_eq!(
            parse("/subagents permanent"),
            Command::SubagentPermissions(Some("anent"))
        );
        assert_eq!(parse("/subagents all"), Command::SubagentStatus);
    }
}
