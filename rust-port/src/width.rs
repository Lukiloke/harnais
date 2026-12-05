//! Display-width accounting shared by the live renderer and the status bar.
//!
//! Both need to know how many cells a string occupies on screen, and both must
//! ignore ANSI escape sequences: counting them as text is what made the old
//! typing prompt push the input line nine cells to the right.

use unicode_width::UnicodeWidthChar;

/// Cells a character occupies, or `None` for control characters, which the
/// terminal either consumes (ANSI) or renders as nothing movable.
fn char_cells(character: char) -> Option<usize> {
    character.width()
}

/// Visible width of one line, ANSI sequences skipped and tabs advanced to the
/// next multiple of eight.
pub(crate) fn display_width(line: &str) -> usize {
    let mut width = 0;
    let mut chars = line.chars().peekable();
    while let Some(character) = chars.next() {
        if character == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            // A CSI sequence ends with a byte in the range '@'..='~'.
            for next in chars.by_ref() {
                if ('@'..='~').contains(&next) {
                    break;
                }
            }
        } else if character == '\t' {
            width += 8 - (width % 8);
        } else {
            width += char_cells(character).unwrap_or(0);
        }
    }
    width
}

/// Rows `text` needs once wrapped at `cols` cells, at least one.
pub(crate) fn display_rows(text: &str, cols: usize) -> usize {
    let cols = cols.max(1);
    text.lines()
        .map(|line| display_width(line).saturating_add(cols - 1) / cols)
        .map(|rows| rows.max(1))
        .sum::<usize>()
        .max(1)
}

/// Truncates and right-pads `text` to exactly `cols` cells.
///
/// Control characters are dropped rather than counted: a stray escape or a
/// tab would move the cursor and break a bar that is supposed to be one
/// fixed-height row.
pub(crate) fn fit(text: &str, cols: usize) -> String {
    let mut line = String::new();
    let mut used = 0;
    for character in text.chars() {
        let Some(cells) = char_cells(character) else {
            continue;
        };
        if used + cells > cols {
            break;
        }
        line.push(character);
        used += cells;
    }
    line.extend(std::iter::repeat_n(' ', cols.saturating_sub(used)));
    line
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ansi_sequences_take_no_cells() {
        assert_eq!(display_width("\x1b[35m▸\x1b[0m "), 2);
        assert_eq!(display_width("plain"), 5);
        assert_eq!(display_width("a\x1b[1;31mb\x1b[0mc"), 3);
    }

    #[test]
    fn wide_characters_and_tabs_are_counted_as_the_terminal_shows_them() {
        assert_eq!(display_width("模型"), 4);
        assert_eq!(display_width("a\tb"), 9);
    }

    #[test]
    fn rows_account_for_wrapping_without_being_fooled_by_sgr() {
        assert_eq!(display_rows("abc", 80), 1);
        assert_eq!(display_rows("\x1b[1mabc\x1b[0m", 2), 2);
        // An empty or blank block still needs one row.
        assert_eq!(display_rows("", 10), 1);
        assert_eq!(display_rows("\n\n", 10), 2);
    }

    #[test]
    fn fit_pads_truncates_and_drops_control_characters() {
        assert_eq!(fit("ab", 4), "ab  ");
        assert_eq!(fit("abcdef", 3), "abc");
        assert_eq!(fit("模型", 3), "模 ");
        assert_eq!(fit("a\tb", 3), "ab ");
        // A bell or another control character must not take a cell either.
        assert_eq!(fit("a\u{7}b", 3), "ab ");
    }
}
