//! Every service that offers the OpenAI Chat Completions protocol.

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use reqwest::{RequestBuilder, Response, StatusCode};
use serde_json::{Map, Value, json};

use super::{Event, Reply, Request, Settings, Sink, Stop, Usage};
use crate::config::Provider;
use crate::history::{Item, ToolCall};

const ATTEMPTS: u32 = 4;

pub struct Backend {
    http: reqwest::Client,
    base_url: String,
    key: Option<String>,
    /// Mistral sends usage without being asked and rejects the option that asks for it.
    ask_usage: bool,
}

impl Backend {
    pub fn new(provider: &Provider) -> Result<Self> {
        let http = reqwest::Client::builder()
            .user_agent(concat!("drone-cli/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(20))
            // Reasoning models can stay silent for minutes.
            .read_timeout(Duration::from_secs(600))
            .build()?;
        Ok(Self {
            http,
            base_url: provider.base_url.clone(),
            key: provider.key.clone(),
            ask_usage: provider.name != "mistral",
        })
    }

    pub async fn models(&self) -> Result<Vec<String>> {
        let body: Value = self.call(|| self.http.get(format!("{}/models", self.base_url))).await?.json().await?;
        let list = body["data"].as_array().context("the provider did not return a list of models")?;
        Ok(list.iter().filter_map(|m| m["id"].as_str().map(Into::into)).collect())
    }

    /// Sends a request, trying again when the service is busy or out of reach.
    async fn call(&self, build: impl Fn() -> RequestBuilder) -> Result<Response> {
        for attempt in 1.. {
            let mut request = build();
            if let Some(key) = &self.key {
                request = request.bearer_auth(key);
            }
            let backoff = Duration::from_millis(500 * 2_u64.pow(attempt));
            let wait = match request.send().await {
                Ok(response) if response.status().is_success() => return Ok(response),
                Ok(response) => {
                    let status = response.status();
                    let retry_after = response
                        .headers()
                        .get("retry-after")
                        .and_then(|v| v.to_str().ok()?.parse().ok())
                        .map(Duration::from_secs);
                    let busy = matches!(status, StatusCode::TOO_MANY_REQUESTS | StatusCode::REQUEST_TIMEOUT)
                        || status.is_server_error();
                    let wait = retry_after.unwrap_or(backoff);
                    if !busy || attempt >= ATTEMPTS || wait > Duration::from_secs(60) {
                        let body = response.text().await.unwrap_or_default();
                        bail!("{status}: {}", error_text(&body));
                    }
                    wait
                }
                Err(e) if attempt >= ATTEMPTS || !(e.is_connect() || e.is_timeout()) => {
                    return Err(e).with_context(|| format!("could not reach {}", self.base_url));
                }
                Err(_) => backoff,
            };
            tokio::time::sleep(wait).await;
        }
        unreachable!("the loop only ends by returning")
    }

    pub async fn send(&self, settings: &Settings, request: Request<'_>, sink: Sink<'_>) -> Result<Reply> {
        let body = self.body(settings, &request);
        let mut response =
            self.call(|| self.http.post(format!("{}/chat/completions", self.base_url)).json(&body)).await?;
        let mut lines = Lines::default();
        let mut reply = Partial::default();
        while let Some(chunk) = response.chunk().await.context("the connection was lost during the reply")? {
            for line in lines.push(&chunk) {
                let Some(data) = line.strip_prefix("data:") else { continue };
                let data = data.trim();
                if data == "[DONE]" {
                    return reply.finish();
                }
                if !data.is_empty() {
                    let event = serde_json::from_str(data).context("the provider sent invalid JSON")?;
                    reply.add(&event, sink)?;
                }
            }
        }
        reply.finish()
    }

    fn body(&self, settings: &Settings, request: &Request<'_>) -> Value {
        let tools: Vec<_> = request
            .tools
            .iter()
            .map(|t| {
                json!({"type": "function", "function": {"name": t.name, "description": t.description, "parameters": t.schema}})
            })
            .collect();
        let mut body = json!({
            "model": settings.model,
            "messages": messages(request.system, request.items),
            "tools": tools,
            "stream": true,
        });
        if self.ask_usage {
            body["stream_options"] = json!({"include_usage": true});
        }
        if let Some(effort) = &settings.effort {
            body["reasoning_effort"] = json!(effort);
        }
        if let Some(max) = settings.max_tokens {
            // OpenAI's reasoning models reject the older name, which everyone else still uses.
            let name = if self.base_url.contains("api.openai.com") { "max_completion_tokens" } else { "max_tokens" };
            body[name] = json!(max);
        }
        body
    }
}

fn error_text(body: &str) -> String {
    let json: Value = serde_json::from_str(body).unwrap_or_default();
    // Gemini wraps the object in an array.
    let json = json.get(0).unwrap_or(&json);
    let error = &json["error"];
    let message = error["message"].as_str().or(error.as_str()).or(json["message"].as_str());
    match message {
        // OpenRouter hides the real reason in here.
        Some(message) => match error["metadata"]["raw"].as_str() {
            Some(raw) => format!("{message}: {raw}"),
            None => message.into(),
        },
        None => body.chars().take(500).collect(),
    }
}

fn messages(system: &str, items: &[Item]) -> Vec<Value> {
    let mut out = vec![json!({"role": "system", "content": system})];
    for item in items {
        match item {
            Item::User(text) => {
                // Some local models insist that roles alternate.
                if let Some(last) = out.last_mut().filter(|m| m["role"] == "user") {
                    last["content"] = json!(format!("{}\n\n{text}", last["content"].as_str().unwrap_or_default()));
                } else {
                    out.push(json!({"role": "user", "content": text}));
                }
            }
            Item::Assistant { raw, .. } => out.push(raw.clone()),
            Item::Tools(results) => out.extend(results.iter().map(|r| {
                let text = if r.is_error { format!("ERROR: {}", r.text) } else { r.text.clone() };
                json!({"role": "tool", "tool_call_id": r.id, "content": text})
            })),
        }
    }
    out
}

/// Splits a byte stream into lines. A chunk can end anywhere, even inside a character.
#[derive(Default)]
struct Lines(Vec<u8>);

impl Lines {
    fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        self.0.extend_from_slice(chunk);
        let Some(end) = self.0.iter().rposition(|b| *b == b'\n') else { return Vec::new() };
        let rest = self.0.split_off(end + 1);
        let done = std::mem::replace(&mut self.0, rest);
        String::from_utf8_lossy(&done).lines().map(Into::into).collect()
    }
}

/// A reply that is still arriving.
#[derive(Default)]
struct Partial {
    text: String,
    /// DeepSeek and others reject the next request unless they get this back.
    reasoning: String,
    /// The same, for OpenRouter.
    reasoning_details: Vec<Value>,
    calls: Vec<Value>,
    finish: Option<String>,
    usage: Usage,
}

impl Partial {
    fn add(&mut self, event: &Value, sink: &mut dyn FnMut(Event<'_>)) -> Result<()> {
        if event.get("error").is_some_and(|e| !e.is_null()) {
            bail!("{}", error_text(&event.to_string()));
        }
        let usage = &event["usage"];
        if usage.is_object() {
            let cached = usage["prompt_tokens_details"]["cached_tokens"]
                .as_u64()
                .or(usage["prompt_cache_hit_tokens"].as_u64());
            self.usage = Usage {
                input: usage["prompt_tokens"].as_u64().unwrap_or(0),
                cached: cached.unwrap_or(0),
                output: usage["completion_tokens"].as_u64().unwrap_or(0),
            };
        }
        let choice = &event["choices"][0];
        if let Some(reason) = choice["finish_reason"].as_str().filter(|r| !r.is_empty()) {
            self.finish = Some(reason.into());
        }
        let delta = &choice["delta"];
        let mut text = |part: &str| {
            if !part.is_empty() {
                self.text += part;
                sink(Event::Text(part));
            }
        };
        match &delta["content"] {
            Value::String(part) => text(part),
            // Mistral's reasoning models send a list of parts.
            Value::Array(parts) => parts.iter().filter_map(|p| p["text"].as_str()).for_each(text),
            _ => {}
        }
        if let Some(part) = delta["reasoning_content"].as_str() {
            self.reasoning += part;
        }
        for part in delta["reasoning_details"].as_array().into_iter().flatten() {
            self.add_reasoning_detail(part);
        }
        for part in delta["tool_calls"].as_array().into_iter().flatten() {
            self.add_call(part);
        }
        Ok(())
    }

    fn add_reasoning_detail(&mut self, part: &Value) {
        let same = |d: &&mut Value| !part["index"].is_null() && d["index"] == part["index"] && d["type"] == part["type"];
        let Some(detail) = self.reasoning_details.iter_mut().find(same) else {
            self.reasoning_details.push(part.clone());
            return;
        };
        for (key, value) in part.as_object().into_iter().flatten() {
            match (key.as_str(), detail[key].as_str(), value.as_str()) {
                ("text" | "summary" | "data", Some(old), Some(new)) => detail[key] = json!(format!("{old}{new}")),
                _ if value.is_null() => {}
                _ => detail[key] = value.clone(),
            }
        }
    }

    fn add_call(&mut self, part: &Value) {
        // Some services leave the index out; then a new ID starts a new call.
        let id = part["id"].as_str().filter(|id| !id.is_empty());
        let position = match part["index"].as_u64() {
            Some(index) => self.calls.iter().position(|c| c["index"].as_u64() == Some(index)),
            None => match id {
                Some(id) => self.calls.iter().position(|c| c["id"] == id),
                None => self.calls.len().checked_sub(1),
            },
        };
        let Some(call) = position.map(|p| &mut self.calls[p]) else {
            let mut call = part.clone();
            if !call["function"].is_object() {
                call["function"] = json!({});
            }
            self.calls.push(call);
            return;
        };
        for (key, value) in part.as_object().into_iter().flatten() {
            if key == "function" {
                if let Some(more) = value["arguments"].as_str() {
                    let old = call["function"]["arguments"].as_str().unwrap_or_default();
                    call["function"]["arguments"] = json!(format!("{old}{more}"));
                }
                if let Some(name) = value["name"].as_str().filter(|n| !n.is_empty()) {
                    call["function"]["name"] = json!(name);
                }
            } else if !value.is_null() && value != "" {
                // Includes Gemini's `extra_content`, whose signature it wants back.
                call[key] = value.clone();
            }
        }
    }

    fn finish(mut self) -> Result<Reply> {
        let finish = self.finish.take().ok_or_else(|| anyhow!("the reply ended early; please try again"))?;
        let mut calls = Vec::new();
        for (i, call) in self.calls.iter_mut().enumerate() {
            let object = call.as_object_mut().context("the provider sent an invalid tool call")?;
            object.remove("index");
            if object.get("id").and_then(Value::as_str).is_none_or(str::is_empty) {
                object.insert("id".into(), json!(format!("call_{i}")));
            }
            object.insert("type".into(), json!("function"));
            let function = &mut call["function"];
            let source = function["arguments"].as_str().unwrap_or_default().trim();
            let args = match source {
                "" => Ok(json!({})),
                source => match serde_json::from_str::<Value>(source) {
                    Ok(args) if args.is_object() => Ok(args),
                    Ok(_) => Err("the arguments must be a JSON object".to_string()),
                    Err(e) => Err(format!("the arguments are not valid JSON: {e}")),
                },
            };
            if source.is_empty() || args.is_err() {
                // Many services refuse a history that has broken arguments in it.
                function["arguments"] = json!("{}");
            }
            let name = function["name"].as_str().unwrap_or_default().to_string();
            calls.push(ToolCall { id: call["id"].as_str().unwrap_or_default().into(), name, args });
        }
        let stop = match finish.as_str() {
            "length" => Stop::Length,
            "content_filter" => Stop::Refused("the provider's content filter stopped the reply".into()),
            "error" => bail!("the provider reported an error during the reply"),
            // Several services say "stop" although there are calls.
            _ if !calls.is_empty() => Stop::ToolUse,
            _ => Stop::Done,
        };
        let mut raw = Map::new();
        raw.insert("role".into(), json!("assistant"));
        raw.insert("content".into(), json!(self.text));
        if !self.reasoning.is_empty() {
            raw.insert("reasoning_content".into(), json!(self.reasoning));
        }
        if !self.reasoning_details.is_empty() {
            raw.insert("reasoning_details".into(), json!(self.reasoning_details));
        }
        if !self.calls.is_empty() {
            raw.insert("tool_calls".into(), json!(self.calls));
        }
        Ok(Reply { raw: Value::Object(raw), text: self.text, calls, stop, usage: self.usage })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(events: &[Value]) -> Result<Reply> {
        let mut partial = Partial::default();
        for event in events {
            partial.add(event, &mut |_| {})?;
        }
        partial.finish()
    }

    fn delta(delta: Value) -> Value {
        json!({"choices": [{"delta": delta, "finish_reason": null}]})
    }

    fn end(reason: &str) -> Value {
        json!({"choices": [{"delta": {}, "finish_reason": reason}]})
    }

    #[test]
    fn lines_survive_split_characters() {
        let mut lines = Lines::default();
        let bytes = "data: é\r\ndata: x".as_bytes();
        assert!(lines.push(&bytes[..7]).is_empty());
        assert_eq!(lines.push(&bytes[7..]), ["data: é"]);
        assert_eq!(lines.push(b"\n"), ["data: x"]);
    }

    #[test]
    fn merges_parallel_calls_and_keeps_reasoning() {
        let reply = run(&[
            delta(json!({"reasoning_content": "hm"})),
            delta(json!({"reasoning_content": "m", "content": null})),
            delta(json!({"tool_calls": [{"index": 0, "id": "a", "function": {"name": "grep", "arguments": "{\"pat"}}]})),
            delta(json!({"tool_calls": [{"index": 1, "id": "b", "function": {"name": "glob", "arguments": ""}, "extra_content": {"google": {"thought_signature": "s"}}}]})),
            delta(json!({"tool_calls": [{"index": 0, "function": {"arguments": "tern\":1}"}}]})),
            end("tool_calls"),
            json!({"choices": [], "usage": {"prompt_tokens": 9, "completion_tokens": 2, "prompt_cache_hit_tokens": 4}}),
        ])
        .unwrap();
        assert_eq!(reply.stop, Stop::ToolUse);
        assert_eq!(reply.calls[0].args, Ok(json!({"pattern": 1})));
        assert_eq!(reply.calls[1].args, Ok(json!({})));
        assert_eq!(reply.raw["reasoning_content"], "hmm");
        assert_eq!(reply.raw["tool_calls"][1]["extra_content"]["google"]["thought_signature"], "s");
        assert!(reply.raw["tool_calls"][0].get("index").is_none());
        assert_eq!(reply.usage, Usage { input: 9, cached: 4, output: 2 });
    }

    #[test]
    fn calls_without_index() {
        let reply = run(&[
            delta(json!({"tool_calls": [{"id": "a", "function": {"name": "x", "arguments": "{}"}}]})),
            delta(json!({"tool_calls": [{"id": "b", "function": {"name": "y", "arguments": "{}"}}]})),
            end("stop"),
        ])
        .unwrap();
        assert_eq!(reply.calls.len(), 2);
        assert_eq!(reply.stop, Stop::ToolUse);
    }

    #[test]
    fn merges_reasoning_details() {
        let reply = run(&[
            delta(json!({"reasoning_details": [{"type": "reasoning.text", "index": 0, "text": "a"}]})),
            delta(json!({"reasoning_details": [{"type": "reasoning.text", "index": 0, "text": "b"}]})),
            delta(json!({"reasoning_details": [{"type": "reasoning.text", "index": 0, "signature": "s"}]})),
            end("stop"),
        ])
        .unwrap();
        assert_eq!(
            reply.raw["reasoning_details"],
            json!([{"type": "reasoning.text", "index": 0, "text": "ab", "signature": "s"}])
        );
    }

    #[test]
    fn broken_arguments_become_an_error_but_not_history() {
        let reply = run(&[
            delta(json!({"tool_calls": [{"index": 0, "id": "a", "function": {"name": "x", "arguments": "{\"a"}}]})),
            end("tool_calls"),
        ])
        .unwrap();
        assert!(reply.calls[0].args.is_err());
        assert_eq!(reply.raw["tool_calls"][0]["function"]["arguments"], "{}");
    }

    #[test]
    fn failures() {
        assert!(run(&[delta(json!({"content": "half"}))]).is_err());
        assert!(run(&[json!({"error": {"message": "boom"}})]).err().unwrap().to_string().contains("boom"));
        assert_eq!(error_text(r#"[{"error": {"message": "bad key"}}]"#), "bad key");
        assert_eq!(error_text("<html>"), "<html>");
    }

    #[test]
    fn joins_user_messages() {
        let items = [Item::User("a".into()), Item::User("b".into())];
        let out = messages("s", &items);
        assert_eq!(out.len(), 2);
        assert_eq!(out[1]["content"], "a\n\nb");
    }
}
