//! Claude, through Anthropic's official SDK.

use anthropic::types::beta::messages::{
    BetaCacheControl, BetaContentBlock, BetaContentBlockDelta, BetaEffortLevel, BetaFallbacksParam,
    BetaMessage, BetaMessageParam, BetaMessageStreamEvent, BetaOutputConfig, BetaStopReason,
    BetaThinkingConfigAdaptive, BetaThinkingDisplayMode, BetaTool, BetaToolInputSchema,
    MessageCreateParams,
};
use anthropic::types::models::ModelListParams;
use anthropic::{Client, ClientBuilder};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use super::{Event, Reply, Request, Settings, Sink, Stop, Usage};
use crate::config::{ANTHROPIC_URL, Provider};
use crate::history::{Item, ToolCall};

pub struct Backend {
    client: Client,
    /// Beta features only go to Anthropic itself; compatible services may reject them.
    official: bool,
}

impl Backend {
    pub fn new(provider: &Provider) -> Result<Self> {
        let official = provider.base_url == ANTHROPIC_URL;
        // For Anthropic itself the SDK can also find an `ant auth login` sign-in by itself. Its
        // environment credentials must not go to somebody else's server.
        let mut builder =
            if provider.name == "anthropic" { ClientBuilder::from_env() } else { ClientBuilder::new() };
        builder = builder.base_url(&provider.base_url);
        if let Some(key) = &provider.key {
            builder = builder.api_key(key);
            if !official {
                // The SDK sends the key as a bearer token; many compatible services read this header.
                builder = builder.default_header("x-api-key", key);
            }
        }
        Ok(Self { client: builder.build()?, official })
    }

    pub async fn models(&self) -> Result<Vec<String>> {
        let mut pager = self.client.models().list(ModelListParams::new()).auto_pager();
        let mut models = Vec::new();
        while let Some(model) = pager.try_next().await? {
            models.push(model.id.to_string());
        }
        Ok(models)
    }

    pub async fn send(&self, settings: &Settings, request: Request<'_>, sink: Sink<'_>) -> Result<Reply> {
        let params = self.params(settings, &request)?;
        let mut stream = self.client.beta().messages().create_stream(params).accumulate().await?;
        while let Some(event) = stream.try_next().await? {
            match &event {
                BetaMessageStreamEvent::ContentBlockDelta(event) => match &event.delta {
                    BetaContentBlockDelta::Text(delta) => sink(Event::Text(&delta.text)),
                    BetaContentBlockDelta::Thinking(delta) => sink(Event::Progress(&delta.thinking)),
                    _ => {}
                },
                BetaMessageStreamEvent::ContentBlockStart(event) if event.content_block.kind() == "fallback" => {
                    sink(Event::Notice(format!(
                        "{} declined this request, so another Claude model is answering.",
                        settings.model
                    )));
                }
                _ => {}
            }
        }
        read_reply(stream.final_message().await?)
    }

    fn params(&self, settings: &Settings, request: &Request<'_>) -> Result<MessageCreateParams> {
        let messages: Vec<_> = messages(request.items).into_iter().map(BetaMessageParam::from_raw).collect();
        let max_tokens = i64::from(settings.max_tokens.unwrap_or(64_000));
        let mut params =
            MessageCreateParams::new(settings.model.as_str(), messages, max_tokens).system(request.system);
        for spec in request.tools {
            let mut tool = BetaTool::new(spec.name, BetaToolInputSchema::try_from(spec.schema.clone())?)
                .description(&spec.description);
            if self.official {
                tool = tool.eager_input_streaming(true);
            }
            params = params.add_tool(tool);
        }
        if let Some(effort) = &settings.effort {
            params = params.output_config(BetaOutputConfig::new().effort(BetaEffortLevel::from_raw(effort)));
        }
        if self.official {
            let features = Features::of(&settings.model);
            params = params.cache_control(BetaCacheControl::ephemeral());
            if features.adaptive {
                let mut thinking = BetaThinkingConfigAdaptive::new();
                if features.updates {
                    thinking = thinking.display(BetaThinkingDisplayMode::Updates);
                    params = params.add_beta("thinking-display-updates-2026-08-18");
                }
                params = params.thinking(thinking);
            }
            if features.fallback {
                params = params.fallbacks(BetaFallbacksParam::Default).add_beta("server-side-fallback-2026-07-01");
            }
        }
        Ok(params)
    }
}

/// What a model accepts. An unknown model is taken to be a new one.
#[derive(Debug, PartialEq, Eq)]
struct Features {
    adaptive: bool,
    updates: bool,
    fallback: bool,
}

impl Features {
    fn of(model: &str) -> Self {
        let any = |prefixes: &[&str]| prefixes.iter().any(|p| model.starts_with(p));
        let updates = any(&[
            "claude-fable-5", "claude-mythos-5-1", "claude-mythos-5-2", "claude-opus-5-5", "claude-opus-5-6",
            "claude-sonnet-5-5", "claude-sonnet-5-6",
        ]);
        Self {
            adaptive: !any(&[
                "claude-3", "claude-haiku-4", "claude-sonnet-4-5", "claude-sonnet-4-0", "claude-sonnet-4-2",
                "claude-opus-4-0", "claude-opus-4-1", "claude-opus-4-2", "claude-opus-4-5",
            ]),
            updates,
            fallback: model == "claude-opus-5" || (updates && !model.starts_with("claude-mythos") && model != "claude-fable-5"),
        }
    }
}

fn messages(items: &[Item]) -> Vec<Value> {
    items
        .iter()
        .map(|item| match item {
            Item::User(text) => json!({"role": "user", "content": text}),
            Item::Assistant { raw, .. } => raw.clone(),
            Item::Tools(results) => {
                let blocks: Vec<_> = results
                    .iter()
                    .map(|r| {
                        json!({"type": "tool_result", "tool_use_id": r.id, "content": r.text, "is_error": r.is_error})
                    })
                    .collect();
                json!({"role": "user", "content": blocks})
            }
        })
        .collect()
}

fn read_reply(mut message: BetaMessage) -> Result<Reply> {
    let usage = Usage {
        input: count(Some(message.usage.input_tokens))
            + count(message.usage.cache_read_input_tokens)
            + count(message.usage.cache_creation_input_tokens),
        cached: count(message.usage.cache_read_input_tokens),
        output: count(Some(message.usage.output_tokens)),
    };
    let stop = match &message.stop_reason {
        Some(BetaStopReason::ToolUse) => Stop::ToolUse,
        Some(BetaStopReason::EndTurn | BetaStopReason::StopSequence) => Stop::Done,
        Some(BetaStopReason::MaxTokens) => Stop::Length,
        Some(BetaStopReason::ModelContextWindowExceeded) => {
            bail!("the conversation no longer fits the model's context window; run /compact or /clear")
        }
        Some(BetaStopReason::Refusal) => {
            let details = message.stop_details.as_ref().and_then(|d| serde_json::to_value(d).ok());
            let explanation = details.as_ref().and_then(|d| d["explanation"].as_str());
            Stop::Refused(explanation.unwrap_or("no reason given").into())
        }
        other => bail!("the reply stopped unexpectedly: {other:?}"),
    };

    // Reasoning and calls before the last fallback block belong to the model that declined.
    if let Some(boundary) = message.content.iter().rposition(|b| b.kind() == "fallback") {
        let mut index = 0;
        message.content.retain(|block| {
            index += 1;
            index > boundary || matches!(block.kind(), "text" | "fallback")
        });
    }
    // The API rejects empty text blocks in a request.
    message.content.retain(|b| !matches!(b, BetaContentBlock::Text(t) if t.text.is_empty()));

    let calls = message
        .tool_uses()
        .map(|call| ToolCall {
            id: call.id.clone(),
            name: call.name.clone(),
            args: call.parse_input::<Value>().map_err(|e| e.to_string()),
        })
        .collect::<Vec<_>>();
    let text = message.text().to_string();
    let mut raw = serde_json::to_value(BetaMessageParam::from(message)).context("could not store the reply")?;
    // Input that was cut off is reported to the model as a failed call; the API still wants an object.
    if let Some(blocks) = raw["content"].as_array_mut() {
        for block in blocks.iter_mut().filter(|b| b["type"] == "tool_use" && !b["input"].is_object()) {
            block["input"] = json!({});
        }
    }
    Ok(Reply { raw, text, calls, stop, usage })
}

fn count(tokens: Option<i64>) -> u64 {
    tokens.and_then(|n| n.try_into().ok()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(content: Value, stop: &str) -> BetaMessage {
        serde_json::from_value(json!({
            "id": "m", "type": "message", "role": "assistant", "model": "claude-opus-5-6", "content": content,
            "stop_reason": stop, "stop_sequence": null,
            "usage": {"input_tokens": 5, "output_tokens": 7, "cache_read_input_tokens": 100, "cache_creation_input_tokens": 20}
        }))
        .unwrap()
    }

    #[test]
    fn keeps_thinking_and_reads_calls() {
        let reply = read_reply(message(
            json!([
                {"type": "thinking", "thinking": "", "signature": "sig"},
                {"type": "text", "text": ""},
                {"type": "tool_use", "id": "t1", "name": "read_file", "input": {"path": "a"}}
            ]),
            "tool_use",
        ))
        .unwrap();
        assert_eq!(reply.stop, Stop::ToolUse);
        assert_eq!(reply.usage, Usage { input: 125, cached: 100, output: 7 });
        assert_eq!(reply.calls[0].args.as_ref().unwrap()["path"], "a");
        assert_eq!(reply.raw["role"], "assistant");
        assert_eq!(reply.raw["content"].as_array().unwrap().len(), 2);
        assert_eq!(reply.raw["content"][0]["signature"], "sig");
    }

    #[test]
    fn drops_what_the_declining_model_left() {
        let reply = read_reply(message(
            json!([
                {"type": "thinking", "thinking": "", "signature": "old"},
                {"type": "text", "text": "partial"},
                {"type": "tool_use", "id": "t0", "name": "read_file", "input": {}},
                {"type": "fallback", "from": {"model": "claude-opus-5-6"}, "to": {"model": "claude-opus-4-8"}, "trigger": {"type": "refusal", "category": null}},
                {"type": "text", "text": "answer"}
            ]),
            "end_turn",
        ))
        .unwrap();
        assert!(reply.calls.is_empty());
        let kinds: Vec<_> =
            reply.raw["content"].as_array().unwrap().iter().map(|b| b["type"].as_str().unwrap()).collect();
        assert_eq!(kinds, ["text", "fallback", "text"]);
    }

    #[test]
    fn features_by_model() {
        let f = |m| Features::of(m);
        assert_eq!(f("claude-opus-5-6"), Features { adaptive: true, updates: true, fallback: true });
        assert_eq!(f("claude-haiku-4-5"), Features { adaptive: false, updates: false, fallback: false });
        assert_eq!(f("claude-haiku-5-5"), Features { adaptive: true, updates: false, fallback: false });
        assert_eq!(f("claude-opus-5"), Features { adaptive: true, updates: false, fallback: true });
    }
}
