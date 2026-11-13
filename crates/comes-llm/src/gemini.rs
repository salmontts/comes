use async_trait::async_trait;
use serde_json::{json, Value};

use crate::{http_client, post_json, ChatRequest, ChatResponse, LlmError, LlmProvider, RawTurn, Result, Role, ToolCall};

pub(crate) const DEFAULT_URL: &str = "https://generativelanguage.googleapis.com";
const PROVIDER: &str = "Gemini";

/// Gemini przez `generateContent`.
pub struct Gemini {
    pub api_key: String,
    pub model: String,
    pub base_url: String,
}

impl Gemini {
    fn body(&self, request: &ChatRequest) -> Value {
        let contents: Vec<Value> = request
            .turns()
            .iter()
            .map(|turn| match turn.role {
                Role::Assistant => {
                    let parts = match turn.raw_for(PROVIDER) {
                        Some(raw) => raw.clone(),
                        None => {
                            let mut parts = Vec::new();
                            if !turn.content.is_empty() || turn.tool_calls.is_empty() {
                                parts.push(json!({"text": turn.content}));
                            }
                            for call in &turn.tool_calls {
                                parts.push(json!({"functionCall": {"name": call.name, "args": call.arguments}}));
                            }
                            json!(parts)
                        }
                    };
                    json!({"role": "model", "parts": parts})
                }
                Role::User => {
                    let mut parts: Vec<Value> = turn
                        .tool_results
                        .iter()
                        .map(|r| json!({"functionResponse": {"name": r.name, "response": {"result": r.content}}}))
                        .collect();
                    if turn.tool_results.is_empty() || !turn.content.is_empty() {
                        parts.push(json!({"text": turn.content}));
                    }
                    json!({"role": "user", "parts": parts})
                }
            })
            .collect();
        let mut body = json!({
            "contents": contents,
            "generationConfig": {"maxOutputTokens": request.max_tokens},
        });
        if let Some(system) = &request.system {
            body["systemInstruction"] = json!({"parts": [{"text": system}]});
        }
        if !request.tools.is_empty() {
            let declarations: Vec<Value> = request
                .tools
                .iter()
                .map(|t| json!({"name": t.name, "description": t.description, "parameters": t.parameters}))
                .collect();
            body["tools"] = json!([{"functionDeclarations": declarations}]);
        }
        body
    }

    fn parse(&self, json: &Value) -> Result<ChatResponse> {
        let Some(candidate) = json.pointer("/candidates/0") else {
            // Brak kandydatów oznacza zwykle blokadę promptu.
            let reason = json.pointer("/promptFeedback/blockReason").and_then(Value::as_str);
            return match reason {
                Some(r) => Err(LlmError::Refusal(Some(r.to_string()))),
                None => Err(LlmError::Malformed { provider: PROVIDER, detail: "brak pola candidates".into() }),
            };
        };
        let parts: &[Value] = candidate.pointer("/content/parts").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
        // Części oznaczone jako rozumowanie nie są odpowiedzią.
        let text: String = parts.iter().filter(|p| p["thought"] != true).filter_map(|p| p["text"].as_str()).collect();
        let tool_calls: Vec<ToolCall> = parts
            .iter()
            .filter_map(|p| p.get("functionCall"))
            .enumerate()
            .filter_map(|(i, call)| {
                let arguments = if call["args"].is_object() { call["args"].clone() } else { json!({}) };
                Some(ToolCall { id: format!("call_{i}"), name: call["name"].as_str()?.to_string(), arguments })
            })
            .collect();
        if text.is_empty() && tool_calls.is_empty() && candidate["finishReason"] == "SAFETY" {
            return Err(LlmError::Refusal(Some("SAFETY".into())));
        }
        // Części odsyłamy bez zmian: nowsze modele dołączają do wywołań podpisy, których wymagają z powrotem.
        let raw = (!tool_calls.is_empty()).then(|| RawTurn { provider: PROVIDER, content: json!(parts) });
        Ok(ChatResponse {
            text,
            model: json["modelVersion"].as_str().unwrap_or(&self.model).to_string(),
            input_tokens: json.pointer("/usageMetadata/promptTokenCount").and_then(Value::as_u64),
            output_tokens: json.pointer("/usageMetadata/candidatesTokenCount").and_then(Value::as_u64),
            tool_calls,
            raw,
        })
    }
}

#[async_trait]
impl LlmProvider for Gemini {
    async fn complete(&self, request: &ChatRequest) -> Result<ChatResponse> {
        let url = format!(
            "{}/v1beta/models/{}:generateContent",
            self.base_url.trim_end_matches('/'),
            self.model
        );
        // Klucz idzie w nagłówku, nie w adresie, żeby nie trafiał do logów.
        let http = http_client().post(url).header("x-goog-api-key", &self.api_key);
        let json = post_json(PROVIDER, http, &self.body(request)).await?;
        self.parse(&json)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::serve_once;

    fn provider(base_url: String) -> Gemini {
        Gemini { api_key: "test-key".into(), model: "test-model".into(), base_url }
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
    fn tools_calls_and_results_use_the_gemini_shape() {
        let p = provider("http://x".into());
        let body = p.body(&tool_round());
        assert_eq!(body["tools"][0]["functionDeclarations"][0]["name"], "models_list");
        assert_eq!(
            body["contents"].as_array().unwrap()[1..],
            [
                json!({"role": "model", "parts": [{"text": "Sprawdzam."}, {"functionCall": {"name": "models_list", "args": {"all": true}}}]}),
                json!({"role": "user", "parts": [{"functionResponse": {"name": "models_list", "response": {"result": "local"}}}]}),
            ]
        );

        let parts = json!([
            {"text": "myślę", "thought": true},
            {"functionCall": {"name": "models_switch", "args": {"model": "local"}}, "thoughtSignature": "sig"}]);
        let answer = p.parse(&json!({"candidates": [{"content": {"role": "model", "parts": parts}}]})).unwrap();
        assert_eq!(answer.text, "");
        assert_eq!(answer.tool_calls, [ToolCall { id: "call_0".into(), name: "models_switch".into(), arguments: json!({"model": "local"}) }]);

        let mut request = request();
        request.followup = vec![crate::ChatMessage::tool_use(&answer)];
        assert_eq!(p.body(&request)["contents"][1]["parts"], parts, "części wracają bez zmian, z podpisem");
    }

    #[test]
    fn history_precedes_the_current_message() {
        let mut request = request();
        request.history = vec![crate::ChatMessage::user("Cześć"), crate::ChatMessage::assistant("Hej")];
        let body = provider("http://x".into()).body(&request);
        assert_eq!(
            body["contents"],
            json!([
                {"role": "user", "parts": [{"text": "Cześć"}]},
                {"role": "model", "parts": [{"text": "Hej"}]},
                {"role": "user", "parts": [{"text": "Pytanie"}]},
            ])
        );
    }

    #[tokio::test]
    async fn sends_expected_request_and_reads_answer() {
        let (url, server) = serve_once(
            200,
            r#"{"candidates":[{"content":{"role":"model","parts":[{"text":"Rust"}]},"finishReason":"STOP"}],
                "usageMetadata":{"promptTokenCount":9,"candidatesTokenCount":1},"modelVersion":"served-model"}"#,
        );
        let response = provider(url).complete(&request()).await.unwrap();
        assert_eq!(
            response,
            ChatResponse { text: "Rust".into(), model: "served-model".into(), input_tokens: Some(9), output_tokens: Some(1), ..Default::default() }
        );
        let seen = server.join().unwrap();
        assert_eq!(seen.path, "/v1beta/models/test-model:generateContent");
        assert_eq!(seen.header("x-goog-api-key"), Some("test-key"));
        assert_eq!(
            seen.body,
            json!({
                "systemInstruction": {"parts": [{"text": "Kontekst"}]},
                "contents": [{"role": "user", "parts": [{"text": "Pytanie"}]}],
                "generationConfig": {"maxOutputTokens": 500},
            })
        );
    }

    #[tokio::test]
    async fn blocked_prompt_is_a_refusal() {
        let (url, _server) = serve_once(200, r#"{"promptFeedback":{"blockReason":"SAFETY"}}"#);
        let err = provider(url).complete(&request()).await.unwrap_err();
        assert!(matches!(err, LlmError::Refusal(Some(ref r)) if r == "SAFETY"));
    }
}
