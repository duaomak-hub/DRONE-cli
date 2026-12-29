//! One interface over the two protocols that DRONE speaks.

mod anthropic;
mod openai;

use anyhow::Result;
use serde_json::Value;

use crate::config::{Kind, Provider};
use crate::history::{Item, ToolCall};

pub struct ToolSpec {
    pub name: &'static str,
    pub description: String,
    pub schema: Value,
}

pub struct Request<'a> {
    pub system: &'a str,
    pub items: &'a [Item],
    pub tools: &'a [ToolSpec],
}

#[derive(Clone, Debug, Default)]
pub struct Settings {
    pub model: String,
    pub effort: Option<String>,
    pub max_tokens: Option<u32>,
}

/// What a reply shows while it streams in.
pub enum Event<'a> {
    Text(&'a str),
    /// A progress note that is not part of the answer.
    Progress(&'a str),
    Notice(String),
}

pub type Sink<'a> = &'a mut dyn FnMut(Event<'_>);

#[derive(Debug, PartialEq, Eq)]
pub enum Stop {
    Done,
    ToolUse,
    /// The output limit cut the reply off.
    Length,
    Refused(String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    /// All input, cached or not.
    pub input: u64,
    pub cached: u64,
    pub output: u64,
}

pub struct Reply {
    pub raw: Value,
    pub text: String,
    pub calls: Vec<ToolCall>,
    pub stop: Stop,
    pub usage: Usage,
}

pub enum Backend {
    Anthropic(anthropic::Backend),
    Openai(openai::Backend),
}

impl Backend {
    pub fn new(provider: &Provider) -> Result<Self> {
        Ok(match provider.kind {
            Kind::Anthropic => Self::Anthropic(anthropic::Backend::new(provider)?),
            Kind::Openai => Self::Openai(openai::Backend::new(provider)?),
        })
    }

    /// Names the backend for [`History::adopt`](crate::history::History::adopt).
    pub fn origin(&self, provider: &Provider, model: &str) -> String {
        match self {
            // The Claude API itself skips the reasoning blocks that a model can not read.
            Self::Anthropic(_) => format!("{}|{}", provider.name, provider.base_url),
            Self::Openai(_) => format!("{}|{}|{model}", provider.name, provider.base_url),
        }
    }

    pub async fn send(&self, settings: &Settings, request: Request<'_>, sink: Sink<'_>) -> Result<Reply> {
        match self {
            Self::Anthropic(b) => b.send(settings, request, sink).await,
            Self::Openai(b) => b.send(settings, request, sink).await,
        }
    }

    pub async fn models(&self) -> Result<Vec<String>> {
        match self {
            Self::Anthropic(b) => b.models().await,
            Self::Openai(b) => b.models().await,
        }
    }
}
