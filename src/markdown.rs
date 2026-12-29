//! Turns the Markdown of a reply into styled terminal text while it streams in.
//!
//! Text appears word by word. Only the start of a line is held back, until it is clear whether it
//! is a heading, a list and so on. It covers what models use in short answers, not all of Markdown.

use unicode_width::UnicodeWidthStr;

use crate::ui::{BOLD, CYAN, DIM, RESET};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Line {
    /// Nothing but the start of the line has arrived.
    Start,
    Text,
    Heading,
    Quote,
    /// Shown as it is, because wrapping would destroy the layout.
    Table,
}

pub struct Markdown {
    width: usize,
    line: Line,
    /// Text that can not be shown yet.
    held: String,
    in_block: bool,
    bold: bool,
    code: bool,
    column: usize,
    indent: usize,
    /// Spaces that are only written if another word follows on the same line.
    space: usize,
    out: String,
}

impl Markdown {
    pub fn new(width: usize) -> Self {
        Self {
            width: width.max(20),
            line: Line::Start,
            held: String::new(),
            in_block: false,
            bold: false,
            code: false,
            column: 0,
            indent: 0,
            space: 0,
            out: String::new(),
        }
    }

    /// Takes more text, without escape sequences, and returns what can be shown now.
    pub fn push(&mut self, text: &str) -> String {
        for c in text.chars() {
            if c == '\n' {
                self.end_line();
            } else {
                self.held.push(c);
                if self.line == Line::Start && !self.in_block {
                    self.start_line();
                }
                if matches!(self.line, Line::Text | Line::Heading | Line::Quote) && c == ' ' {
                    self.word();
                }
            }
        }
        std::mem::take(&mut self.out)
    }

    /// Returns what is left. The output then ends with a line break, unless there was no text.
    pub fn finish(&mut self) -> String {
        if !self.held.is_empty() || self.column > 0 || self.space > 0 {
            self.end_line();
        }
        std::mem::take(&mut self.out)
    }

    /// Finds out what kind of line this is, if enough of it is there.
    fn start_line(&mut self) {
        let text = self.held.trim_start();
        let depth = self.held.len() - text.len();
        let marker = text.split(' ').next().unwrap_or_default();
        let complete = text.len() > marker.len();
        let digits = marker.trim_end_matches(['.', ')']);
        let numbered = !digits.is_empty() && digits.len() <= 3 && digits.bytes().all(|b| b.is_ascii_digit());

        if text.is_empty() || text.starts_with("```") || "```".starts_with(text) {
            return;
        }
        let (line, shown) = if !marker.is_empty() && marker.len() <= 6 && marker.bytes().all(|b| b == b'#') {
            (Line::Heading, String::new())
        } else if matches!(marker, "-" | "*" | "+") {
            (Line::Text, format!("{CYAN}•{RESET} "))
        } else if numbered && marker.len() <= digits.len() + 1 && (!complete || marker.len() > digits.len()) {
            (Line::Text, format!("{CYAN}{marker}{RESET} "))
        } else if marker == ">" {
            (Line::Quote, format!("{DIM}│{RESET} "))
        } else if text.bytes().all(|b| b == b'-') {
            return;
        } else {
            self.line = if text.starts_with('|') { Line::Table } else { Line::Text };
            self.indent = depth;
            self.out += &" ".repeat(depth);
            self.column = depth;
            self.held = text.into();
            return;
        };
        if !complete {
            return;
        }
        let shown_width = match line {
            Line::Heading => 0,
            _ if numbered => marker.len() + 1,
            _ => 2,
        };
        self.line = line;
        self.indent = depth + shown_width;
        self.column = self.indent;
        self.out += &" ".repeat(depth);
        self.out += &shown;
        self.held.clear();
    }

    fn end_line(&mut self) {
        let trimmed = self.held.trim();
        if self.line == Line::Start && trimmed.starts_with("```") {
            self.in_block = !self.in_block;
        } else if self.in_block {
            self.out += &format!("  {CYAN}{}{RESET}\n", self.held);
        } else if self.line == Line::Start && trimmed.len() >= 3 && trimmed.bytes().all(|b| b == b'-') {
            self.out += &format!("{DIM}{}{RESET}\n", "─".repeat(self.width.min(40)));
        } else if self.line == Line::Table {
            self.out += &self.held;
            self.out.push('\n');
        } else {
            self.word();
            self.out.push('\n');
        }
        self.held.clear();
        self.line = Line::Start;
        (self.bold, self.code) = (false, false);
        (self.column, self.indent, self.space) = (0, 0, 0);
    }

    /// Writes the held word, on a new line if there is no room for it.
    fn word(&mut self) {
        let word = std::mem::take(&mut self.held);
        let text = word.trim_end_matches(' ');
        let (styled, width) = self.style(text);
        if width > 0 {
            if self.column > self.indent && self.column + self.space + width > self.width {
                self.out.push('\n');
                self.out += &" ".repeat(self.indent);
                self.column = self.indent;
            } else {
                self.out += &" ".repeat(self.space);
                self.column += self.space;
            }
            self.column += width;
            self.space = 0;
        }
        self.out += &styled;
        self.space += word.len() - text.len();
    }

    /// Replaces the marks in a word with styles. Every word stands alone, so that a line break or
    /// other output in between never carries a style along.
    fn style(&mut self, word: &str) -> (String, usize) {
        let mut out = String::new();
        let mut plain = String::new();
        let mut rest = word;
        while !rest.is_empty() {
            // `2**3` is not bold, and neither are marks inside of code.
            let inside = plain.chars().last().is_some_and(char::is_alphanumeric);
            if let Some(after) = rest.strip_prefix('`') {
                self.code = !self.code;
                rest = after;
            } else if let Some(after) = rest.strip_prefix("**").filter(|after| {
                !self.code && (self.bold || (!inside && after.chars().next().is_some_and(|c| c != '*')))
            }) {
                self.bold = !self.bold;
                rest = after;
            } else {
                let next = rest.char_indices().skip(1).find(|(_, c)| matches!(c, '`' | '*'));
                let (part, after) = rest.split_at(next.map_or(rest.len(), |(i, _)| i));
                let mut style = String::new();
                if self.bold || self.line == Line::Heading {
                    style += BOLD;
                }
                if self.line == Line::Quote {
                    style += DIM;
                }
                if self.code || self.line == Line::Heading {
                    style += CYAN;
                }
                if style.is_empty() {
                    out += part;
                } else {
                    out += &format!("{style}{part}{RESET}");
                }
                plain += part;
                rest = after;
            }
        }
        (out, plain.width())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Renders and drops the styles. Every way of cutting the input must give the same result.
    fn render(text: &str, width: usize) -> String {
        let mut whole = Markdown::new(width);
        let expected = whole.push(text) + &whole.finish();
        let mut single = Markdown::new(width);
        let mut out = String::new();
        for c in text.chars() {
            out += &single.push(&c.to_string());
        }
        assert_eq!(out + &single.finish(), expected);
        [BOLD, DIM, CYAN, RESET].iter().fold(expected, |s, code| s.replace(code, ""))
    }

    #[test]
    fn blocks() {
        assert_eq!(render("# Title\n\ntext", 80), "Title\n\ntext\n");
        assert_eq!(render("- a\n  * b\n12. c\n> d", 80), "• a\n  • b\n12. c\n│ d\n");
        assert_eq!(render("```rust\nlet a = **b;\n\n  # c\n```\nok", 80), "  let a = **b;\n  \n    # c\nok\n");
        assert_eq!(render("| a | b |\n|---|---|", 20), "| a | b |\n|---|---|\n");
        assert_eq!(render("---", 20), "────────────────────\n");
    }

    #[test]
    fn lookalikes_stay() {
        for text in ["2**3 a * b\n", "#hash\n", "-flag\n", "1.5 x\n", "2024 was\n", "42\n", "**\n", "a_b\n", ">=\n"] {
            assert_eq!(render(text, 80), text);
        }
        assert_eq!(render("", 80), "");
    }

    #[test]
    fn inline() {
        let mut md = Markdown::new(80);
        let out = md.push("**a b** `**c**`, d") + &md.finish();
        assert_eq!(
            out,
            format!("{BOLD}a{RESET} {BOLD}b{RESET} {CYAN}**c{RESET}{CYAN}**{RESET}, d\n")
                .replace(&format!("**c{RESET}{CYAN}**"), &format!("*{RESET}{CYAN}*c{RESET}{CYAN}*{RESET}{CYAN}*"))
        );
    }

    #[test]
    fn wraps_with_indent() {
        assert_eq!(render("- one two three four five six", 20), "• one two three four\n  five six\n");
        let long = "x".repeat(30);
        assert_eq!(render(&format!("a {long} b"), 20), format!("a\n{long}\nb\n"));
    }
}
