//! Terminal output. Colour is dropped automatically when the output is not a terminal.

use std::io::{IsTerminal, Write};

use anstream::{eprint, eprintln};

pub const RESET: &str = "\x1b[0m";
pub const BOLD: &str = "\x1b[1m";
pub const DIM: &str = "\x1b[2m";
pub const RED: &str = "\x1b[31m";
pub const GREEN: &str = "\x1b[32m";
pub const YELLOW: &str = "\x1b[33m";
pub const CYAN: &str = "\x1b[36m";

/// Removes what could make the terminal show something other than the real text: escape
/// sequences, carriage returns and invisible or direction-changing characters. Models and files
/// are not trusted to print to the terminal, least of all in an approval prompt.
pub fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| match c {
            '\n' | '\t' => true,
            '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}' => false,
            c => !c.is_control(),
        })
        .collect()
}

/// The first line of `text`, shortened to `max` characters.
pub fn one_line(text: &str, max: usize) -> String {
    let text = clean(text.trim());
    let line = text.lines().next().unwrap_or_default();
    if line.chars().count() > max || text.lines().count() > 1 {
        format!("{}…", line.chars().take(max).collect::<String>())
    } else {
        line.into()
    }
}

pub fn note(text: &str) {
    eprintln!("{DIM}{}{RESET}", clean(text));
}

pub fn warn(text: &str) {
    eprintln!("{YELLOW}{}{RESET}", clean(text));
}

pub fn error(text: &str) {
    eprintln!("{RED}error:{RESET} {}", clean(text));
}

pub fn tool(name: &str, detail: &str) {
    eprintln!("{CYAN}●{RESET} {BOLD}{}{RESET} {}", clean(name), one_line(detail, 100));
}

pub fn tool_result(output: &str, is_error: bool) {
    let colour = if is_error { RED } else { DIM };
    eprintln!("  {colour}⎿ {}{RESET}", one_line(output, 100));
}

pub fn diff(old: &str, new: &str) {
    const MAX_LINES: usize = 200;
    let diff = similar::TextDiff::from_lines(old, new);
    let mut shown = 0;
    for group in diff.grouped_ops(3) {
        for change in group.iter().flat_map(|op| diff.iter_changes(op)) {
            shown += 1;
            if shown > MAX_LINES {
                continue;
            }
            let (sign, colour) = match change.tag() {
                similar::ChangeTag::Delete => ("-", RED),
                similar::ChangeTag::Insert => ("+", GREEN),
                similar::ChangeTag::Equal => (" ", DIM),
            };
            eprintln!("  {colour}{sign} {}{RESET}", clean(change.value().trim_end_matches(['\r', '\n'])));
        }
    }
    if shown > MAX_LINES {
        warn(&format!("  … {} more changed or context lines not shown", shown - MAX_LINES));
    }
}

/// A "thinking" line that disappears when the first output arrives.
pub struct Status {
    visible: bool,
}

impl Status {
    pub fn start(text: &str) -> Self {
        let visible = std::io::stderr().is_terminal() && std::io::stdout().is_terminal();
        if visible {
            eprint!("{DIM}{text}{RESET}");
            let _ = std::io::stderr().flush();
        }
        Self { visible }
    }

    pub fn clear(&mut self) {
        if std::mem::take(&mut self.visible) {
            eprint!("\r\x1b[2K");
            let _ = std::io::stderr().flush();
        }
    }
}

impl Drop for Status {
    fn drop(&mut self) {
        self.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_removes_terminal_tricks() {
        assert_eq!(clean("rm -rf /\r\x1b[2Kls\u{202e}\u{9b}x\n\tok é"), "rm -rf /[2Klsx\n\tok é");
    }

    #[test]
    fn one_line_shortens() {
        assert_eq!(one_line("abc", 3), "abc");
        assert_eq!(one_line("abcd", 3), "abc…");
        assert_eq!(one_line("a\nb", 3), "a…");
    }
}
