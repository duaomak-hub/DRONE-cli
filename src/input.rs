//! The line editor: coloured prompts, and Tab to complete commands.

use rustyline::completion::Completer;
use rustyline::highlight::Highlighter;
use rustyline::hint::Hinter;
use rustyline::history::DefaultHistory;
use rustyline::validate::Validator;
use rustyline::{Context, Helper};

use crate::ui::{BOLD, CYAN, RESET};

pub type Editor = rustyline::Editor<Commands, DefaultHistory>;

pub const HELP: &[(&str, &str)] = &[
    ("/model [id]", "show or change the model"),
    ("/models", "list the provider's models"),
    ("/provider [name] [id]", "show or change the provider"),
    ("/mode plan", "read only"),
    ("/mode ask", "approve edits and commands"),
    ("/mode edit", "approve commands"),
    ("/mode full", "approve nothing"),
    ("/compact", "summarize the conversation to free up space"),
    ("/clear", "start a new conversation"),
    ("/usage", "show the tokens used"),
    ("/exit", "leave (or Ctrl+D)"),
    ("Tab", "complete a command"),
    ("\\ at the end of a line", "continue on the next line"),
    ("Ctrl+C", "stop the model or the command"),
];

pub fn editor() -> rustyline::Result<Editor> {
    let mut editor = Editor::new()?;
    editor.set_helper(Some(Commands));
    Ok(editor)
}

/// A prompt without and with its style; the editor needs both to know the width.
pub fn prompt(text: &str) -> (String, String) {
    let plain = std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
    let styled = if plain { text.into() } else { format!("{CYAN}{BOLD}{text}{RESET}") };
    (text.into(), styled)
}

/// Without a helper, the editor shows prompts without their style on Linux.
pub struct Commands;

fn complete(line: &str) -> Vec<String> {
    if !line.starts_with('/') {
        return Vec::new();
    }
    HELP.iter()
        .map(|(command, _)| command.split(" [").next().unwrap_or(command))
        .filter(|command| command.starts_with(line))
        .map(Into::into)
        .collect()
}

impl Completer for Commands {
    type Candidate = String;

    fn complete(&self, line: &str, pos: usize, _: &Context<'_>) -> rustyline::Result<(usize, Vec<String>)> {
        Ok((0, complete(&line[..pos])))
    }
}

impl Hinter for Commands {
    type Hint = String;
}
impl Highlighter for Commands {}
impl Validator for Commands {}
impl Helper for Commands {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completes_commands_only() {
        assert_eq!(complete("/mod"), ["/model", "/models", "/mode plan", "/mode ask", "/mode edit", "/mode full"]);
        assert_eq!(complete("/mode e"), ["/mode edit"]);
        assert!(complete("mod").is_empty());
    }
}
