use async_trait::async_trait;
use serde_json::{json, Value};

use crate::{http_client, post_json, ChatRequest, ChatResponse, LlmError, LlmProvider, RawTurn, Result, Role, ToolCall};

pub(crate) const DEFAULT_URL: &str = "https://api.anthropic.com";
const API_VERSION: &str = "2026-10-21";
const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";
const PROVIDER: &str = "Anthropic";

/// Claude przez Messages API (`POST /v1/messages`).
pub struct Anthropic {
    pub api_key: String,
    pub model: String,
    pub base_url: String,
    pub fallbacks: bool,
    pub effort: Option<String>,
}

impl Anthropic {
    fn body(&self, request: &ChatRequest) -> Value {
        let messages: Vec<Value> = request
            .turns()
            .iter()
            .map(|turn| match turn.role {
                Role::Assistant => {
                    let content = match turn.raw_for(PROVIDER) {
                        Some(raw) => raw.clone(),
                        None if turn.tool_calls.is_empty() => json!(turn.content),
                        None => {
                            let mut blocks = Vec::new();
                            if !turn.content.is_empty() {
                                blocks.push(json!({"type": "text", "text": turn.content}));
                            }
                            for call in &turn.tool_calls {
                                blocks.push(json!({"type": "tool_use", "id": call.id, "name": call.name, "input": call.arguments}));
                            }
                            json!(blocks)
                        }
                    };
                    json!({"role": "assistant", "content": content})
                }
                Role::User if turn.tool_results.is_empty() => json!({"role": "user", "content": turn.content}),
                Role::User => {
                    let mut blocks: Vec<Value> = turn
                        .tool_results
                        .iter()
                        .map(|r| json!({"type": "tool_result", "tool_use_id": r.id, "content": r.content, "is_error": r.is_error}))
                        .collect();
                    if !turn.content.is_empty() {
                        blocks.push(json!({"type": "text", "text": turn.content}));
                    }
                    json!({"role": "user", "content": blocks})
                }
            })
            .collect();
        let mut body = json!({
            "model": self.model,
            "max_tokens": request.max_tokens,
            "messages": messages,
        });
        match &request.system {
            // Znacznik na końcu wiadomości systemowej: narzędzia i instrukcja są wspólne dla wszystkich
            // rozmów, więc mają własny punkt odczytu, niezależny od tego, co dzieje się w wypowiedziach.
            Some(system) if request.cache => {
                body["system"] = json!([{"type": "text", "text": system, "cache_control": {"type": "ephemeral"}}]);
            }
            Some(system) => body["system"] = json!(system),
            None => {}
        }
        if request.cache {
            // Znacznik na poziomie zapytania przesuwa się sam na koniec rosnącej rozmowy.
            body["cache_control"] = json!({"type": "ephemeral"});
        }
        if !request.tools.is_empty() {
            let tools: Vec<Value> = request
                .tools
                .iter()
                .map(|t| json!({"name": t.name, "description": t.description, "input_schema": t.parameters}))
                .collect();
            body["tools"] = json!(tools);
        }
        if let Some(effort) = &self.effort {
            body["output_config"] = json!({"effort": effort});
        }
        if self.fallbacks {
            body["fallbacks"] = json!("default");
        }
        body
    }
}

fn parse(json: &Value) -> Result<ChatResponse> {
    // Odmowa przychodzi jako HTTP 200, więc trzeba ją sprawdzić przed czytaniem treści.
    if json["stop_reason"] == "refusal" {
        let category = json.pointer("/stop_details/category").and_then(Value::as_str);
        return Err(LlmError::Refusal(category.map(str::to_string)));
    }
    let blocks = json["content"].as_array().ok_or_else(|| LlmError::Malformed {
        provider: PROVIDER,
        detail: "brak pola content".into(),
    })?;
    let text: String = blocks
        .iter()
        .filter(|b| b["type"] == "text")
        .filter_map(|b| b["text"].as_str())
        .collect();
    let tool_calls: Vec<ToolCall> = blocks
        .iter()
        .filter(|b| b["type"] == "tool_use")
        .filter_map(|b| {
            Some(ToolCall { id: b["id"].as_str()?.to_string(), name: b["name"].as_str()?.to_string(), arguments: b["input"].clone() })
        })
        .collect();
    // Przy wywołaniu narzędzi bloki trzeba odesłać bez zmian, razem z blokami rozumowania.
    let raw = (!tool_calls.is_empty()).then(|| RawTurn { provider: PROVIDER, content: json!(blocks) });
    let usage = |field: &str| json.pointer(&format!("/usage/{field}")).and_then(Value::as_u64);
    let (written, read) = (usage("cache_creation_input_tokens"), usage("cache_read_input_tokens"));
    Ok(ChatResponse {
        text,
        model: json["model"].as_str().unwrap_or_default().to_string(),
        // `input_tokens` to tylko część poza pamięcią podręczną; całe wejście jest sumą trzech pól.
        input_tokens: usage("input_tokens").map(|rest| rest + written.unwrap_or(0) + read.unwrap_or(0)),
        output_tokens: usage("output_tokens"),
        cached_tokens: read,
        tool_calls,
        raw,
    })
}

#[async_trait]
impl LlmProvider for Anthropic {
    async fn complete(&self, request: &ChatRequest) -> Result<ChatResponse> {
        let url = format!("{}/v1/messages", self.base_url.trim_end_matches('/'));
        let mut http = http_client()
            .post(url)
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", API_VERSION);
        if self.fallbacks {
            http = http.header("anthropic-beta", FALLBACK_BETA);
        }
        let json = post_json(PROVIDER, http, &self.body(request)).await?;
        parse(&json)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::serve_once;

    fn provider(base_url: String, fallbacks: bool) -> Anthropic {
        Anthropic {
            api_key: "test-key".into(),
            model: "test-model".into(),
            base_url,
            fallbacks,
            effort: Some("low".into()),
        }
    }

    fn request() -> ChatRequest {
        ChatRequest { system: Some("Kontekst".into()), history: Vec::new(), user: "Pytanie".into(), max_tokens: 1000, ..Default::default() }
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
    fn tools_calls_and_results_use_the_messages_shape() {
        let body = provider("http://x".into(), false).body(&tool_round());
        assert_eq!(body["tools"], json!([{"name": "models_list", "description": "Lista modeli", "input_schema": {"type": "object", "properties": {}}}]));
        assert_eq!(
            body["messages"].as_array().unwrap()[1..],
            [
                json!({"role": "assistant", "content": [
                    {"type": "text", "text": "Sprawdzam."},
                    {"type": "tool_use", "id": "c1", "name": "models_list", "input": {"all": true}}]}),
                json!({"role": "user", "content": [{"type": "tool_result", "tool_use_id": "c1", "content": "local", "is_error": false}]}),
            ]
        );

        let blocks = json!([
            {"type": "thinking", "thinking": "", "signature": "sig"},
            {"type": "tool_use", "id": "t1", "name": "models_switch", "input": {"model": "local"}}]);
        let answer = parse(&json!({"model": "m", "stop_reason": "tool_use", "content": blocks})).unwrap();
        assert_eq!(answer.tool_calls, [ToolCall { id: "t1".into(), name: "models_switch".into(), arguments: json!({"model": "local"}) }]);

        // Bloki wracają do API bez zmian, razem z rozumowaniem.
        let mut request = request();
        request.followup = vec![crate::ChatMessage::tool_use(&answer)];
        let body = provider("http://x".into(), false).body(&request);
        assert_eq!(body["messages"][1]["content"], blocks);
    }

    #[test]
    fn history_precedes_the_current_message() {
        let mut request = request();
        request.history = vec![crate::ChatMessage::user("Cześć"), crate::ChatMessage::assistant("Hej")];
        let body = provider("http://x".into(), false).body(&request);
        assert_eq!(
            body["messages"],
            json!([
                {"role": "user", "content": "Cześć"},
                {"role": "assistant", "content": "Hej"},
                {"role": "user", "content": "Pytanie"},
            ])
        );
    }

    #[test]
    fn a_growing_conversation_asks_for_caching_and_counts_cached_input() {
        let plain = provider("http://x".into(), false).body(&request());
        assert_eq!(plain["system"], json!("Kontekst"));
        assert!(plain.get("cache_control").is_none(), "pojedyncze zapytanie nie płaci za zapis do pamięci podręcznej");

        let body = provider("http://x".into(), false).body(&ChatRequest { cache: true, ..request() });
        assert_eq!(body["system"], json!([{"type": "text", "text": "Kontekst", "cache_control": {"type": "ephemeral"}}]));
        assert_eq!(body["cache_control"], json!({"type": "ephemeral"}));

        let answer = parse(&json!({"model": "m", "stop_reason": "end_turn", "content": [{"type": "text", "text": "ok"}],
            "usage": {"input_tokens": 40, "cache_creation_input_tokens": 60, "cache_read_input_tokens": 3000, "output_tokens": 5}}))
        .unwrap();
        assert_eq!((answer.input_tokens, answer.cached_tokens, answer.output_tokens), (Some(3100), Some(3000), Some(5)));
    }

    #[tokio::test]
    async fn sends_expected_request_and_joins_text_blocks() {
        let (url, server) = serve_once(
            200,
            r#"{"model":"served-model","stop_reason":"end_turn",
                "content":[{"type":"thinking","thinking":""},{"type":"text","text":"Ru"},{"type":"text","text":"st"}],
                "usage":{"input_tokens":12,"output_tokens":3}}"#,
        );
        let response = provider(url, true).complete(&request()).await.unwrap();
        assert_eq!(
            response,
            ChatResponse { text: "Rust".into(), model: "served-model".into(), input_tokens: Some(12), output_tokens: Some(3), ..Default::default() }
        );

        let seen = server.join().unwrap();
        assert_eq!(seen.path, "/v1/messages");
        assert_eq!(seen.header("x-api-key"), Some("test-key"));
        assert_eq!(seen.header("anthropic-version"), Some("2026-10-21"));
        assert_eq!(seen.header("anthropic-beta"), Some("server-side-fallback-2026-07-01"));
        assert_eq!(
            seen.body,
            json!({
                "model": "test-model",
                "max_tokens": 1000,
                "system": "Kontekst",
                "messages": [{"role": "user", "content": "Pytanie"}],
                "output_config": {"effort": "low"},
                "fallbacks": "default",
            })
        );
    }

    #[tokio::test]
    async fn omits_fallback_fields_when_disabled() {
        let (url, server) = serve_once(200, r#"{"model":"m","stop_reason":"end_turn","content":[]}"#);
        provider(url, false).complete(&request()).await.unwrap();
        let seen = server.join().unwrap();
        assert_eq!(seen.header("anthropic-beta"), None);
        assert!(seen.body.get("fallbacks").is_none());
    }

    #[tokio::test]
    async fn refusal_is_an_error_not_an_empty_answer() {
        let (url, _server) = serve_once(
            200,
            r#"{"model":"m","stop_reason":"refusal","stop_details":{"type":"refusal","category":"cyber"},"content":[]}"#,
        );
        let err = provider(url, false).complete(&request()).await.unwrap_err();
        assert!(matches!(err, LlmError::Refusal(Some(ref c)) if c == "cyber"));
        assert!(!err.is_retryable());
    }

    #[tokio::test]
    async fn api_errors_carry_status_and_message() {
        let (url, _server) = serve_once(
            429,
            r#"{"type":"error","error":{"type":"rate_limit_error","message":"Za dużo zapytań"}}"#,
        );
        let err = provider(url, false).complete(&request()).await.unwrap_err();
        assert!(matches!(err, LlmError::Api { status: 429, ref message, .. } if message == "Za dużo zapytań"));
        assert!(err.is_retryable());
    }
}
