use async_trait::async_trait;
use serde_json::{json, Value};

use crate::{http_client, post_json, ChatRequest, ChatResponse, LlmError, LlmProvider, Result, Role, ToolCall};

const PROVIDER: &str = "Ollama";

/// Lokalny model przez API zgodne z OpenAI (`/chat/completions`).
/// Domyślnie demon Ollama (ADR-009).
pub struct OpenAiCompatible {
    pub api_key: Option<String>,
    pub model: String,
    pub base_url: String,
}

impl OpenAiCompatible {
    fn body(&self, request: &ChatRequest) -> Value {
        let mut messages = Vec::new();
        if let Some(system) = &request.system {
            messages.push(json!({"role": "system", "content": system}));
        }
        for turn in request.turns() {
            match turn.role {
                Role::Assistant if !turn.tool_calls.is_empty() => {
                    let calls: Vec<Value> = turn
                        .tool_calls
                        .iter()
                        .map(|c| json!({"id": c.id, "type": "function", "function": {"name": c.name, "arguments": c.arguments.to_string()}}))
                        .collect();
                    messages.push(json!({"role": "assistant", "content": turn.content, "tool_calls": calls}));
                }
                Role::Assistant => messages.push(json!({"role": "assistant", "content": turn.content})),
                Role::User => {
                    for result in &turn.tool_results {
                        messages.push(json!({"role": "tool", "tool_call_id": result.id, "content": result.content}));
                    }
                    if turn.tool_results.is_empty() || !turn.content.is_empty() {
                        messages.push(json!({"role": "user", "content": turn.content}));
                    }
                }
            }
        }
        let mut body = json!({
            "model": self.model,
            "messages": messages,
            "max_tokens": request.max_tokens,
            "stream": false,
        });
        if !request.tools.is_empty() {
            let tools: Vec<Value> = request
                .tools
                .iter()
                .map(|t| json!({"type": "function", "function": {"name": t.name, "description": t.description, "parameters": t.parameters}}))
                .collect();
            body["tools"] = json!(tools);
        }
        body
    }

    fn parse(&self, json: &Value) -> Result<ChatResponse> {
        let message = json.pointer("/choices/0/message").ok_or_else(|| LlmError::Malformed {
            provider: PROVIDER,
            detail: "brak pola choices[0].message".into(),
        })?;
        let mut tool_calls = Vec::new();
        for (i, call) in message["tool_calls"].as_array().into_iter().flatten().enumerate() {
            let function = &call["function"];
            let Some(name) = function["name"].as_str() else { continue };
            // Argumenty przychodzą jako tekst JSON; niektóre serwery zwracają od razu obiekt.
            let arguments = match &function["arguments"] {
                Value::String(text) if text.trim().is_empty() => json!({}),
                Value::String(text) => serde_json::from_str(text).map_err(|e| LlmError::Malformed {
                    provider: PROVIDER,
                    detail: format!("argumenty narzędzia {name} nie są poprawnym JSON-em: {e}"),
                })?,
                Value::Null => json!({}),
                other => other.clone(),
            };
            let id = call["id"].as_str().map(String::from).unwrap_or_else(|| format!("call_{i}"));
            tool_calls.push(ToolCall { id, name: name.to_string(), arguments });
        }
        let mut text = strip_reasoning(message["content"].as_str().unwrap_or_default()).to_string();
        if tool_calls.is_empty() {
            // Część lokalnych modeli wypisuje wywołanie w treści zamiast w polu tool_calls.
            let (rest, inline) = inline_tool_calls(&text);
            if !inline.is_empty() {
                text = rest;
                tool_calls = inline;
            }
        }
        if text.is_empty() && tool_calls.is_empty() && message["content"].is_null() {
            return Err(LlmError::Malformed { provider: PROVIDER, detail: "odpowiedź bez treści i bez wywołań narzędzi".into() });
        }
        Ok(ChatResponse {
            text,
            model: json["model"].as_str().unwrap_or(&self.model).to_string(),
            input_tokens: json.pointer("/usage/prompt_tokens").and_then(Value::as_u64),
            output_tokens: json.pointer("/usage/completion_tokens").and_then(Value::as_u64),
            tool_calls,
            raw: None,
        })
    }
}

/// Wyciąga z treści bloki `<tool_call>{"name": ..., "arguments": {...}}</tool_call>`.
fn inline_tool_calls(text: &str) -> (String, Vec<ToolCall>) {
    let mut rest = String::new();
    let mut calls = Vec::new();
    let mut remaining = text;
    while let Some(start) = remaining.find("<tool_call>") {
        let Some(len) = remaining[start..].find("</tool_call>") else { break };
        let inner = &remaining[start + "<tool_call>".len()..start + len];
        let parsed: Option<Value> = serde_json::from_str(inner.trim()).ok();
        let name = parsed.as_ref().and_then(|v| v["name"].as_str());
        match (name, &parsed) {
            (Some(name), Some(value)) => {
                let arguments = if value["arguments"].is_object() { value["arguments"].clone() } else { json!({}) };
                calls.push(ToolCall { id: format!("inline_{}", calls.len()), name: name.to_string(), arguments });
                rest.push_str(&remaining[..start]);
            }
            _ => rest.push_str(&remaining[..start + len + "</tool_call>".len()]),
        }
        remaining = &remaining[start + len + "</tool_call>".len()..];
    }
    rest.push_str(remaining);
    (rest.trim().to_string(), calls)
}

/// Niektóre lokalne modele wstawiają rozumowanie w `<think>…</think>` na początku odpowiedzi.
fn strip_reasoning(text: &str) -> &str {
    let trimmed = text.trim_start();
    if let Some(rest) = trimmed.strip_prefix("<think>") {
        if let Some((_, answer)) = rest.split_once("</think>") {
            return answer.trim_start();
        }
    }
    text
}

#[async_trait]
impl LlmProvider for OpenAiCompatible {
    async fn complete(&self, request: &ChatRequest) -> Result<ChatResponse> {
        let url = format!("{}/chat/completions", self.base_url.trim_end_matches('/'));
        let mut http = http_client().post(url);
        if let Some(key) = &self.api_key {
            http = http.bearer_auth(key);
        }
        let json = post_json(PROVIDER, http, &self.body(request)).await?;
        self.parse(&json)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::serve_once;

    fn provider(base_url: String) -> OpenAiCompatible {
        OpenAiCompatible { api_key: None, model: "test-model".into(), base_url }
    }

    fn request() -> ChatRequest {
        ChatRequest { system: Some("Kontekst".into()), history: Vec::new(), user: "Pytanie".into(), max_tokens: 500, ..Default::default() }
    }

    fn tool_round() -> ChatRequest {
        use crate::{ChatMessage, ToolDefinition, ToolResult};
        let mut request = request();
        request.tools = vec![ToolDefinition {
            name: "models_list".into(),
            description: "Lista modeli".into(),
            parameters: json!({"type": "object", "properties": {}}),
        }];
        let call = ChatResponse {
            text: "Sprawdzam.".into(),
            tool_calls: vec![ToolCall { id: "c1".into(), name: "models_list".into(), arguments: json!({"all": true}) }],
            ..Default::default()
        };
        request.followup = vec![
            ChatMessage::tool_use(&call),
            ChatMessage::tool_results(vec![ToolResult { id: "c1".into(), name: "models_list".into(), content: "local".into(), is_error: false }]),
        ];
        request
    }

    #[test]
    fn tools_calls_and_results_use_the_openai_shape() {
        let body = provider("http://x".into()).body(&tool_round());
        assert_eq!(body["tools"][0]["function"]["name"], "models_list");
        assert_eq!(
            body["messages"].as_array().unwrap()[2..],
            [
                json!({"role": "assistant", "content": "Sprawdzam.", "tool_calls": [
                    {"id": "c1", "type": "function", "function": {"name": "models_list", "arguments": "{\"all\":true}"}}]}),
                json!({"role": "tool", "tool_call_id": "c1", "content": "local"}),
            ]
        );

        let p = provider("http://x".into());
        let answer = p
            .parse(&json!({"model": "m", "choices": [{"message": {"content": null, "tool_calls": [
                {"id": "a", "function": {"name": "models_switch", "arguments": "{\"model\":\"claude\"}"}}]}}]}))
            .unwrap();
        assert_eq!(answer.tool_calls, [ToolCall { id: "a".into(), name: "models_switch".into(), arguments: json!({"model": "claude"}) }]);

        // Wywołanie wypisane w treści też jest rozpoznawane, a zwykły tekst zostaje.
        let inline = p
            .parse(&json!({"choices": [{"message": {"content":
                "Już.\n<tool_call>{\"name\": \"models_list\", \"arguments\": {}}</tool_call>"}}]}))
            .unwrap();
        assert_eq!((inline.text.as_str(), inline.tool_calls[0].name.as_str()), ("Już.", "models_list"));
        assert!(p.parse(&json!({"choices": [{"message": {"content": null}}]})).is_err());
    }

    #[test]
    fn history_precedes_the_current_message() {
        let mut request = request();
        request.history = vec![crate::ChatMessage::user("Cześć"), crate::ChatMessage::assistant("Hej")];
        let body = provider("http://x".into()).body(&request);
        assert_eq!(
            body["messages"],
            json!([
                {"role": "system", "content": "Kontekst"},
                {"role": "user", "content": "Cześć"},
                {"role": "assistant", "content": "Hej"},
                {"role": "user", "content": "Pytanie"},
            ])
        );
    }

    #[tokio::test]
    async fn sends_expected_request_and_reads_answer() {
        let (url, server) = serve_once(
            200,
            r#"{"model":"served-model","choices":[{"message":{"role":"assistant","content":"Rust"}}],
                "usage":{"prompt_tokens":20,"completion_tokens":2}}"#,
        );
        let response = provider(format!("{url}/v1/")).complete(&request()).await.unwrap();
        assert_eq!(
            response,
            ChatResponse { text: "Rust".into(), model: "served-model".into(), input_tokens: Some(20), output_tokens: Some(2), ..Default::default() }
        );
        let seen = server.join().unwrap();
        assert_eq!(seen.path, "/v1/chat/completions");
        assert_eq!(seen.header("authorization"), None);
        assert_eq!(
            seen.body,
            json!({
                "model": "test-model",
                "messages": [
                    {"role": "system", "content": "Kontekst"},
                    {"role": "user", "content": "Pytanie"},
                ],
                "max_tokens": 500,
                "stream": false,
            })
        );
    }

    #[test]
    fn strips_leading_think_block_only() {
        assert_eq!(strip_reasoning("<think>\nhm [1]\n</think>\n\nRust"), "Rust");
        assert_eq!(strip_reasoning("Rust <think>x</think>"), "Rust <think>x</think>");
        assert_eq!(strip_reasoning("<think>bez końca"), "<think>bez końca");
    }

    #[tokio::test]
    async fn ollama_string_error_is_reported() {
        let (url, _server) = serve_once(404, r#"{"error":"model 'x' not found"}"#);
        let err = provider(url).complete(&request()).await.unwrap_err();
        assert!(matches!(err, LlmError::Api { status: 404, ref message, .. } if message == "model 'x' not found"));
        assert!(!err.is_retryable());
    }

    #[tokio::test]
    async fn unreachable_daemon_is_a_retryable_http_error() {
        // Port 9 (discard) na localhost: nic tam nie słucha.
        let err = provider("http://127.0.0.1:9/v1".into()).complete(&request()).await.unwrap_err();
        assert!(matches!(err, LlmError::Http { .. }));
        assert!(err.is_retryable());
    }
}
