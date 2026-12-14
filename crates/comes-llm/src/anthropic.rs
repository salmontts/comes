use async_trait::async_trait;
use serde_json::{json, Value};

use crate::{
    http_client, post_json, post_stream, ChatRequest, ChatResponse, LlmError, LlmProvider, RawTurn, Result, Role, SseLines, TextSink,
    ToolCall,
};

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

/// Składa zdarzenia strumienia Messages API w jedną wiadomość, taką jak z `complete`.
#[derive(Default)]
struct Assembler {
    message: Value,
    blocks: Vec<Value>,
    /// Surowy JSON argumentów narzędzia, przychodzący kawałkami (`input_json_delta`).
    partial_json: Vec<String>,
}

impl Assembler {
    /// Przyjmuje jedno zdarzenie. Zwraca fragment tekstu do pokazania od razu.
    fn push(&mut self, event: &Value) -> Result<Option<String>> {
        let index = event["index"].as_u64().unwrap_or(0) as usize;
        match event["type"].as_str().unwrap_or_default() {
            "message_start" => self.message = event["message"].clone(),
            "content_block_start" => {
                while self.blocks.len() <= index {
                    self.blocks.push(Value::Null);
                    self.partial_json.push(String::new());
                }
                self.blocks[index] = event["content_block"].clone();
            }
            "content_block_delta" => {
                let Some(block) = self.blocks.get_mut(index) else { return Ok(None) };
                let delta = &event["delta"];
                let append = |block: &mut Value, field: &str, piece: &str| {
                    let joined = format!("{}{piece}", block[field].as_str().unwrap_or_default());
                    block[field] = json!(joined);
                };
                match delta["type"].as_str().unwrap_or_default() {
                    "text_delta" => {
                        let piece = delta["text"].as_str().unwrap_or_default();
                        append(block, "text", piece);
                        return Ok(Some(piece.to_string()));
                    }
                    "thinking_delta" => append(block, "thinking", delta["thinking"].as_str().unwrap_or_default()),
                    "signature_delta" => append(block, "signature", delta["signature"].as_str().unwrap_or_default()),
                    "input_json_delta" => self.partial_json[index].push_str(delta["partial_json"].as_str().unwrap_or_default()),
                    _ => {}
                }
            }
            "content_block_stop" => {
                let raw = self.partial_json.get(index).map(String::as_str).unwrap_or_default();
                if let Some(block) = self.blocks.get_mut(index).filter(|_| !raw.is_empty()) {
                    block["input"] = serde_json::from_str(raw).map_err(|e| LlmError::Malformed {
                        provider: PROVIDER,
                        detail: format!("argumenty narzędzia nie są JSON-em: {e}"),
                    })?;
                }
            }
            "message_delta" => {
                for (key, value) in event["delta"].as_object().into_iter().flatten() {
                    self.message[key] = value.clone();
                }
                // `usage` w message_delta jest skumulowane; nadpisujemy tylko podane pola.
                for (key, value) in event["usage"].as_object().into_iter().flatten() {
                    if !value.is_null() {
                        self.message["usage"][key] = value.clone();
                    }
                }
            }
            "error" => {
                let message = event.pointer("/error/message").and_then(Value::as_str).unwrap_or("błąd w trakcie strumienia");
                let status = if event.pointer("/error/type").and_then(Value::as_str) == Some("overloaded_error") { 529 } else { 500 };
                return Err(LlmError::Api { provider: PROVIDER, status, message: message.to_string() });
            }
            _ => {}
        }
        Ok(None)
    }

    fn finish(mut self) -> Result<ChatResponse> {
        if self.message.is_null() {
            return Err(LlmError::Malformed { provider: PROVIDER, detail: "strumień bez message_start".into() });
        }
        self.message["content"] = json!(self.blocks.into_iter().filter(|b| !b.is_null()).collect::<Vec<_>>());
        parse(&self.message)
    }
}

impl Anthropic {
    fn http(&self) -> reqwest::RequestBuilder {
        let url = format!("{}/v1/messages", self.base_url.trim_end_matches('/'));
        let mut http = http_client()
            .post(url)
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", API_VERSION);
        if self.fallbacks {
            http = http.header("anthropic-beta", FALLBACK_BETA);
        }
        http
    }

    async fn stream(&self, request: &ChatRequest, text: &TextSink, sent_any: &mut bool) -> Result<ChatResponse> {
        let mut body = self.body(request);
        body["stream"] = json!(true);
        let mut response = post_stream(PROVIDER, self.http(), &body).await?;
        let mut assembler = Assembler::default();
        let mut lines = SseLines::default();
        while let Some(chunk) = response.chunk().await.map_err(|source| LlmError::Http { provider: PROVIDER, source })? {
            for data in lines.push(&chunk) {
                let Ok(event) = serde_json::from_str::<Value>(&data) else { continue };
                if let Some(piece) = assembler.push(&event)? {
                    *sent_any = true;
                    let _ = text.send(piece);
                }
            }
        }
        assembler.finish()
    }
}

#[async_trait]
impl LlmProvider for Anthropic {
    async fn complete(&self, request: &ChatRequest) -> Result<ChatResponse> {
        let json = post_json(PROVIDER, self.http(), &self.body(request)).await?;
        parse(&json)
    }

    async fn complete_stream(&self, request: &ChatRequest, text: TextSink) -> Result<ChatResponse> {
        let mut sent_any = false;
        match self.stream(request, &text, &mut sent_any).await {
            // Strumień w nieznanym kształcie, a nic jeszcze nie pokazaliśmy: pytamy zwykłą drogą.
            Err(LlmError::Malformed { .. }) if !sent_any => self.complete(request).await,
            outcome => outcome,
        }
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
    async fn streaming_delivers_text_and_assembles_tool_calls_and_thinking() {
        let (url, server) = serve_once(
            200,
            "event: message_start\n\
             data: {\"type\":\"message_start\",\"message\":{\"model\":\"served\",\"content\":[],\"stop_reason\":null,\"usage\":{\"input_tokens\":10,\"cache_read_input_tokens\":90,\"output_tokens\":1}}}\n\n\
             data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n\n\
             data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"hm\"}}\n\n\
             data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"si\"}}\n\n\
             data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"g\"}}\n\n\
             data: {\"type\":\"content_block_stop\",\"index\":0}\n\n\
             data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n\
             data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"Ru\"}}\n\n\
             data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"st\"}}\n\n\
             data: {\"type\":\"content_block_stop\",\"index\":1}\n\n\
             data: {\"type\":\"content_block_start\",\"index\":2,\"content_block\":{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"shell\",\"input\":{}}}\n\n\
             data: {\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"command\\\": \"}}\n\n\
             data: {\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"\\\"ls\\\"}\"}}\n\n\
             data: {\"type\":\"content_block_stop\",\"index\":2}\n\n\
             data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":7}}\n\n\
             data: {\"type\":\"message_stop\"}\n\n",
        );
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let answer = provider(url, false).complete_stream(&request(), tx).await.unwrap();
        let seen = server.join().unwrap();
        assert_eq!(seen.body["stream"], json!(true));
        assert_eq!((rx.try_recv().unwrap(), rx.try_recv().unwrap()), ("Ru".to_string(), "st".to_string()));
        assert!(rx.try_recv().is_err(), "rozumowanie nie trafia na ekran");
        assert_eq!((answer.text.as_str(), answer.model.as_str()), ("Rust", "served"));
        assert_eq!((answer.input_tokens, answer.cached_tokens, answer.output_tokens), (Some(100), Some(90), Some(7)));
        assert_eq!(answer.tool_calls, [ToolCall { id: "t1".into(), name: "shell".into(), arguments: json!({"command": "ls"}) }]);
        // Blok rozumowania z podpisem wraca do API bez zmian.
        let raw = answer.raw.unwrap().content;
        assert_eq!(raw[0], json!({"type": "thinking", "thinking": "hm", "signature": "sig"}));
    }

    #[tokio::test]
    async fn streaming_refusal_and_midstream_errors_are_errors() {
        let (url, _server) = serve_once(
            200,
            "data: {\"type\":\"message_start\",\"message\":{\"model\":\"m\",\"content\":[],\"usage\":{}}}\n\n\
             data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"refusal\"},\"usage\":{\"output_tokens\":1}}\n\n",
        );
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        assert!(matches!(provider(url, false).complete_stream(&request(), tx).await, Err(LlmError::Refusal(_))));

        let (url, _server) = serve_once(
            200,
            "data: {\"type\":\"message_start\",\"message\":{\"model\":\"m\",\"content\":[],\"usage\":{}}}\n\n\
             data: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n",
        );
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let err = provider(url, false).complete_stream(&request(), tx).await.unwrap_err();
        assert!(matches!(err, LlmError::Api { status: 529, .. }) && err.is_retryable());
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
