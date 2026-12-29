//! The conversation, and how it is stored between runs.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// The arguments, or why they could not be read.
    pub args: Result<Value, String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolOutput {
    pub id: String,
    pub name: String,
    pub text: String,
    pub is_error: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Item {
    User(String),
    Assistant {
        /// Which backend wrote `raw`; see [`History::adopt`].
        origin: String,
        /// The message exactly as the provider wants it back, reasoning included. Providers
        /// reject a conversation whose reasoning blocks were dropped or changed.
        raw: Value,
        text: String,
        calls: Vec<ToolCall>,
    },
    Tools(Vec<ToolOutput>),
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct History {
    pub items: Vec<Item>,
}

impl History {
    /// Prepares the conversation for another backend. Reasoning, signatures and call IDs only
    /// mean something to the backend that wrote them, so a conversation that has any from
    /// elsewhere becomes a plain transcript.
    pub fn adopt(&mut self, origin: &str) {
        let foreign = |item: &Item| matches!(item, Item::Assistant { origin: o, .. } if o != origin);
        if self.items.iter().any(foreign) {
            let text = format!("Here is our conversation so far, as a transcript.\n\n{}", self.transcript());
            self.items = vec![Item::User(text)];
        }
    }

    fn transcript(&self) -> String {
        const MAX: usize = 4000;
        let mut out = String::new();
        for item in &self.items {
            match item {
                Item::User(text) => out += &format!("## User\n{text}\n\n"),
                Item::Assistant { text, calls, .. } => {
                    out += &format!("## Assistant\n{text}\n");
                    for call in calls {
                        let args = call.args.as_ref().map(Value::to_string).unwrap_or_default();
                        out += &format!("[called {} with {}]\n", call.name, clip(&args, MAX));
                    }
                    out.push('\n');
                }
                Item::Tools(results) => {
                    for r in results {
                        out += &format!("## Result of {}\n{}\n\n", r.name, clip(&r.text, MAX));
                    }
                }
            }
        }
        out
    }
}

/// Shortens `text` to about `max` bytes by cutting out the middle.
pub fn clip(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.into();
    }
    let head = text.floor_char_boundary(max / 2);
    let tail = text.ceil_char_boundary(text.len() - max / 2);
    format!("{}\n[… {} bytes left out …]\n{}", &text[..head], tail - head, &text[tail..])
}

/// One saved conversation per file, grouped by workspace.
pub struct Session {
    path: PathBuf,
}

fn sessions_dir(workspace: &Path) -> Result<PathBuf> {
    // FNV-1a: std's hasher is not guaranteed to stay the same between Rust releases.
    let hash = workspace
        .to_string_lossy()
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3));
    Ok(config::home()?.join("sessions").join(format!("{hash:016x}")))
}

impl Session {
    pub fn new(workspace: &Path) -> Result<Self> {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis();
        Ok(Self { path: sessions_dir(workspace)?.join(format!("{now:015}-{}.json", std::process::id())) })
    }

    pub fn latest(workspace: &Path) -> Result<Option<(Self, History)>> {
        let Ok(entries) = std::fs::read_dir(sessions_dir(workspace)?) else { return Ok(None) };
        let newest = entries
            .filter_map(|e| Some(e.ok()?.path()))
            .filter(|p| p.extension().is_some_and(|e| e == "json"))
            .max();
        let Some(path) = newest else { return Ok(None) };
        let history = serde_json::from_str(&std::fs::read_to_string(&path)?)
            .with_context(|| format!("{} is damaged", path.display()))?;
        Ok(Some((Self { path }, history)))
    }

    pub fn save(&self, history: &History) -> Result<()> {
        config::write_private(&self.path, &serde_json::to_string(history)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adopt_flattens_only_foreign_history() {
        let mut history = History {
            items: vec![
                Item::User("hi".into()),
                Item::Assistant { origin: "a".into(), raw: Value::Null, text: "hello".into(), calls: vec![] },
                Item::User("again".into()),
            ],
        };
        history.adopt("a");
        assert_eq!(history.items.len(), 3);
        history.adopt("b");
        let [Item::User(text)] = &history.items[..] else { panic!() };
        assert!(text.contains("hello") && text.contains("again"));
    }

    #[test]
    fn clip_respects_char_boundaries() {
        let text = "é".repeat(100);
        assert!(clip(&text, 51).contains("left out"));
        assert_eq!(clip("short", 51), "short");
    }
}
