use async_trait::async_trait;
use serde_json::{json, Value};

use crate::{http_client, post_json, post_stream, ChatRequest, ChatResponse, LlmError, LlmProvider, Result, Role, SseLines, TextSink, ToolCall};

pub(crate) const OLLAMA: &str = "Ollama";
pub(crate) const OPENAI: &str = "OpenAI";
pub(crate) const DEFAULT_OPENAI_URL: &str = "https://api.openai.com/v1";

/// Model przez API zgodne z OpenAI (`/chat/completions`): lokalny demon Ollama (ADR-009),
/// LM Studio, llama.cpp, albo chmura (OpenAI, OpenRouter, DeepSeek, Groq).
pub struct OpenAiCompatible {
    /// Nazwa dostawcy w komunikatach błędów.
    pub provider: &'static str,
    pub api_key: Option<String>,
    pub model: String,
    pub base_url: String,
    /// Wartość `reasoning_effort` dla modeli z rozumowaniem. Bez niej decyduje serwer.
    pub effort: Option<String>,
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
            "stream": false,
        });
        // Oficjalne API OpenAI odrzuca `max_tokens` przy modelach z rozumowaniem; reszta zna tylko `max_tokens`.
        let limit = if self.base_url.contains("api.openai.com") { "max_completion_tokens" } else { "max_tokens" };
        body[limit] = json!(request.max_tokens);
        if !request.tools.is_empty() {
            let tools: Vec<Value> = request
                .tools
                .iter()
                .map(|t| json!({"type": "function", "function": {"name": t.name, "description": t.description, "parameters": t.parameters}}))
                .collect();
            body["tools"] = json!(tools);
        }
        // Zadanie pomocnicze ma odpowiedzieć od razu: model z rozumowaniem potrafi inaczej zużyć na nie cały limit tokenów.
        if request.quick {
            body["reasoning_effort"] = json!("none");
        } else if let Some(effort) = &self.effort {
            body["reasoning_effort"] = json!(effort);
        }
        body
    }

    fn parse(&self, json: &Value) -> Result<ChatResponse> {
        let message = json.pointer("/choices/0/message").ok_or_else(|| LlmError::Malformed {
            provider: self.provider,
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
                    provider: self.provider,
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
            return Err(LlmError::Malformed { provider: self.provider, detail: "odpowiedź bez treści i bez wywołań narzędzi".into() });
        }
        Ok(ChatResponse {
            text,
            model: json["model"].as_str().unwrap_or(&self.model).to_string(),
            input_tokens: json.pointer("/usage/prompt_tokens").and_then(Value::as_u64),
            output_tokens: json.pointer("/usage/completion_tokens").and_then(Value::as_u64),
            cached_tokens: json.pointer("/usage/prompt_tokens_details/cached_tokens").and_then(Value::as_u64),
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
        let provider = self.provider;
        let request_to = |http: reqwest::RequestBuilder, body: Value| async move { post_json(provider, http, &body).await };
        let mut body = self.body(request);
        let json = match request_to(http.try_clone().expect("zapytanie bez strumienia da się powtórzyć"), body.clone()).await {
            // Serwer, który nie zna wyłączania rozumowania, odrzuca zapytanie; wtedy pytamy bez tego pola.
            Err(LlmError::Api { status: 400, .. }) if request.quick => {
                body.as_object_mut().expect("treść zapytania jest obiektem").remove("reasoning_effort");
                request_to(http, body).await?
            }
            other => other?,
        };
        self.parse(&json)
    }

    async fn complete_stream(&self, request: &ChatRequest, text: TextSink) -> Result<ChatResponse> {
        let url = format!("{}/chat/completions", self.base_url.trim_end_matches('/'));
        let mut http = http_client().post(url);
        if let Some(key) = &self.api_key {
            http = http.bearer_auth(key);
        }
        let mut body = self.body(request);
        body["stream"] = json!(true);
        body["stream_options"] = json!({"include_usage": true});
        let mut response = post_stream(self.provider, http, &body).await?;

        let mut stream = StreamState::default();
        let mut lines = SseLines::default();
        while let Some(chunk) = response.chunk().await.map_err(|source| LlmError::Http { provider: self.provider, source })? {
            for data in lines.push(&chunk) {
                if let Some(delta) = stream.accept(&data) {
                    let _ = text.send(delta);
                }
            }
        }
        // Złożona całość przechodzi przez ten sam parser, co odpowiedź bez strumieniowania.
        self.parse(&stream.finish())
    }
}

/// Odpowiedź składana z fragmentów strumienia.
#[derive(Default)]
struct StreamState {
    content: String,
    calls: Vec<(String, String, String)>,
    model: Value,
    usage: Value,
    seen: bool,
}

impl StreamState {
    /// Przyjmuje jedno zdarzenie. Zwraca fragment tekstu do pokazania, jeśli jakiś przyszedł.
    fn accept(&mut self, data: &str) -> Option<String> {
        let chunk: Value = serde_json::from_str(data).ok()?;
        self.seen = true;
        if chunk["model"].is_string() {
            self.model = chunk["model"].clone();
        }
        if chunk["usage"].is_object() {
            self.usage = chunk["usage"].clone();
        }
        let delta = chunk.pointer("/choices/0/delta")?;
        for call in delta["tool_calls"].as_array().into_iter().flatten() {
            let index = call["index"].as_u64().unwrap_or(self.calls.len() as u64) as usize;
            if self.calls.len() <= index {
                self.calls.resize(index + 1, Default::default());
            }
            let slot = &mut self.calls[index];
            slot.0.push_str(call["id"].as_str().unwrap_or_default());
            slot.1.push_str(call.pointer("/function/name").and_then(Value::as_str).unwrap_or_default());
            slot.2.push_str(call.pointer("/function/arguments").and_then(Value::as_str).unwrap_or_default());
        }
        let piece = delta["content"].as_str().filter(|p| !p.is_empty())?;
        self.content.push_str(piece);
        // Rozumowania w <think>…</think> nie pokazujemy.
        let thinking = self.content.trim_start().starts_with("<think>") && !self.content.contains("</think>");
        (!thinking).then(|| piece.to_string())
    }

    fn finish(self) -> Value {
        if !self.seen {
            return json!({});
        }
        let calls: Vec<Value> = self
            .calls
            .iter()
            .filter(|(_, name, _)| !name.is_empty())
            .enumerate()
            .map(|(i, (id, name, arguments))| {
                let id = if id.is_empty() { format!("call_{i}") } else { id.clone() };
                json!({"id": id, "function": {"name": name, "arguments": arguments}})
            })
            .collect();
        let mut message = json!({"content": self.content});
        if !calls.is_empty() {
            message["tool_calls"] = json!(calls);
        }
        json!({"model": self.model, "usage": self.usage, "choices": [{"message": message}]})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::serve_once;

    fn provider(base_url: String) -> OpenAiCompatible {
        OpenAiCompatible { provider: OLLAMA, api_key: None, model: "test-model".into(), base_url, effort: None }
    }

#[tokio::test]
    async fn streaming_delivers_text_as_it_arrives_and_assembles_tool_calls() {
        let (url, _server) = serve_once(
            200,
            "data: {\"model\":\"m\",\"choices\":[{\"delta\":{\"content\":\"Cze\"}}]}\n\n\
             data: {\"choices\":[{\"delta\":{\"content\":\"ść\"}}]}\n\n\
             data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"a\",\"function\":{\"name\":\"models_switch\",\"arguments\":\"{\\\"model\\\":\"}}]}}]}\n\n\
             data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"claude\\\"}\"}}]}}]}\n\n\
             data: {\"choices\":[],\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":3,\"prompt_tokens_details\":{\"cached_tokens\":4}}}\n\n\
             data: [DONE]\n\n",
        );
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let answer = provider(format!("{url}/v1")).complete_stream(&request(), tx).await.unwrap();
        let mut pieces = Vec::new();
        while let Ok(piece) = rx.try_recv() {
            pieces.push(piece);
        }
        assert_eq!(pieces, ["Cze", "ść"]);
        assert_eq!(answer.text, "Cześć");
        assert_eq!(answer.tool_calls, [ToolCall { id: "a".into(), name: "models_switch".into(), arguments: json!({"model": "claude"}) }]);
        assert_eq!((answer.input_tokens, answer.output_tokens, answer.cached_tokens), (Some(7), Some(3), Some(4)));
    }

    #[test]
    fn quick_requests_turn_reasoning_off_and_configured_effort_is_passed() {
        let mut p = provider("http://x".into());
        assert!(p.body(&request()).get("reasoning_effort").is_none(), "bez ustawienia decyduje serwer");
        let quick = ChatRequest { quick: true, ..request() };
        assert_eq!(p.body(&quick)["reasoning_effort"], "none");
        p.effort = Some("low".into());
        assert_eq!(p.body(&request())["reasoning_effort"], "low");
        assert_eq!(p.body(&quick)["reasoning_effort"], "none", "zadanie pomocnicze zawsze bez rozumowania");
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
