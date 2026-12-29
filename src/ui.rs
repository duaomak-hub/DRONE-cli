//! Terminal output. Colour is dropped automatically when the output is not a terminal.

use std::io::{IsTerminal, Write};
use std::sync::mpsc;
use std::time::{Duration, Instant};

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

/// What the model is doing, such as `● Edit src/main.rs`.
pub fn tool(label: &str, detail: &str) {
    eprintln!("{CYAN}●{RESET} {BOLD}{}{RESET} {}", clean(label), one_line(detail, 100));
}

pub fn tool_result(output: &str, is_error: bool) {
    let colour = if is_error { RED } else { DIM };
    eprintln!("  {colour}└ {}{RESET}", one_line(output, 100));
}

/// Shows the end of a command's output, which is where the result and the errors are.
pub fn command_result(output: &str, is_error: bool) {
    let colour = if is_error { RED } else { DIM };
    for (i, line) in last_lines(output, 6).iter().enumerate() {
        eprintln!("  {colour}{} {line}{RESET}", if i == 0 { "└" } else { " " });
    }
}

fn last_lines(output: &str, max: usize) -> Vec<String> {
    let lines: Vec<&str> = output.lines().filter(|l| !l.trim().is_empty()).collect();
    let hidden = lines.len().saturating_sub(max);
    let more = (hidden > 0).then(|| format!("… {hidden} more lines"));
    more.into_iter().chain(lines[hidden..].iter().map(|l| shorten(&clean(l.trim_end()), 100))).collect()
}

fn shorten(line: &str, max: usize) -> String {
    if line.chars().count() > max { format!("{}…", line.chars().take(max).collect::<String>()) } else { line.into() }
}

pub fn diff(old: &str, new: &str) {
    const MAX_LINES: usize = 200;
    let diff = similar::TextDiff::from_lines(old, new);
    let digits = old.lines().count().max(new.lines().count()).to_string().len();
    let mut shown = 0;
    for (i, group) in diff.grouped_ops(3).iter().enumerate() {
        if i > 0 && shown < MAX_LINES {
            eprintln!("  {DIM}{:>digits$}{RESET}", "⋮");
        }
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
            let number = change.new_index().or(change.old_index()).unwrap_or(0) + 1;
            let text = clean(change.value().trim_end_matches(['\r', '\n']));
            eprintln!("  {DIM}{number:>digits$}{RESET} {colour}{sign} {text}{RESET}");
        }
    }
    if shown > MAX_LINES {
        warn(&format!("  … {} more changed or context lines not shown", shown - MAX_LINES));
    }
}

/// How many lines were added and removed, such as `+3 -1`.
pub fn diff_size(old: &str, new: &str) -> String {
    let diff = similar::TextDiff::from_lines(old, new);
    let count = |tag| diff.iter_all_changes().filter(|c| c.tag() == tag).count();
    format!("+{} -{}", count(similar::ChangeTag::Insert), count(similar::ChangeTag::Delete))
}

/// The width for text: that of the terminal, but not so wide that it is hard to read.
pub fn width() -> usize {
    terminal_size::terminal_size().map_or(80, |(w, _)| usize::from(w.0)).min(100)
}

pub fn banner(model: &str, provider: &str, dir: &str, mode: &str) {
    let version = env!("CARGO_PKG_VERSION");
    let (model, provider, dir) = (clean(model), clean(provider), clean(dir));
    eprintln!();
    eprintln!("  {CYAN}═╦═   ═╦═{RESET}   {BOLD}DRONE{RESET} {DIM}v{version}{RESET}");
    eprintln!("  {CYAN} ╚══{BOLD}█{RESET}{CYAN}══╝ {RESET}   {model} {DIM}via{RESET} {provider}");
    eprintln!("  {CYAN}   ┘ └   {RESET}   {DIM}{dir}{RESET}");
    eprintln!();
    eprintln!("  {DIM}mode{RESET} {mode}   {CYAN}/help{RESET} {DIM}commands   {RESET}{CYAN}Ctrl+C{RESET} {DIM}stop{RESET}");
    eprintln!();
}

/// `1234` as `1.2k`.
pub fn short_number(n: u64) -> String {
    match n {
        0..1000 => n.to_string(),
        1000..999_950 => format!("{:.1}k", n as f64 / 1e3),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

/// An animated line with the time so far. It disappears when it is cleared or dropped.
pub struct Status {
    running: Option<(mpsc::Sender<()>, std::thread::JoinHandle<()>)>,
}

impl Status {
    pub fn start(text: &'static str) -> Self {
        if !std::io::stderr().is_terminal() || !std::io::stdout().is_terminal() {
            return Self { running: None };
        }
        // The fonts of the old Windows console have no Braille.
        let old_console = cfg!(windows) && std::env::var_os("WT_SESSION").is_none();
        let frames: Vec<char> = if old_console { "-\\|/" } else { "⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏" }.chars().collect();
        let (stop, stopped) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            let started = Instant::now();
            for frame in frames.iter().cycle() {
                let seconds = started.elapsed().as_secs();
                eprint!("\r\x1b[2K{CYAN}{frame}{RESET} {DIM}{text} {seconds}s{RESET}");
                let _ = std::io::stderr().flush();
                if stopped.recv_timeout(Duration::from_millis(100)) != Err(mpsc::RecvTimeoutError::Timeout) {
                    break;
                }
            }
            eprint!("\r\x1b[2K");
            let _ = std::io::stderr().flush();
        });
        Self { running: Some((stop, thread)) }
    }

    /// Returns once the line is gone, so that it can not mix with what is shown next.
    pub fn clear(&mut self) {
        if let Some((stop, thread)) = self.running.take() {
            drop(stop);
            let _ = thread.join();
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
    fn numbers() {
        assert_eq!([999, 1234, 999_949, 999_950].map(short_number), ["999", "1.2k", "999.9k", "1.0M"]);
        assert_eq!(diff_size("a\nb\n", "a\nc\nd\n"), "+2 -1");
    }

    #[test]
    fn last_lines_keeps_the_end() {
        assert_eq!(last_lines("a\n\n  b\n", 2), ["a", "  b"]);
        assert_eq!(last_lines("a\nb\nc\n[exit code 1]", 2), ["… 2 more lines", "c", "[exit code 1]"]);
    }

    #[test]
    fn one_line_shortens() {
        assert_eq!(one_line("abc", 3), "abc");
        assert_eq!(one_line("abcd", 3), "abc…");
        assert_eq!(one_line("a\nb", 3), "a…");
    }
}
