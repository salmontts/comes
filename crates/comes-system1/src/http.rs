//! Warstwa 1: klient API modeli decyzyjnych w kształcie TypeSafe Jev.
//!
//! `POST {base_url}/decisions` z polami `model`, `state` i `questions`.
//! Ten sam kontrakt wystawiają lokalne runtime'y, więc zmiana dostawcy to
//! zmiana `base_url`.

use std::collections::BTreeMap;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Map, Value};

use crate::{Answer, Decider, DeciderError, Question, Result};

pub struct HttpDecider {
    base_url: String,
    model: String,
    api_key: Option<String>,
    client: reqwest::Client,
}

impl HttpDecider {
    /// `timeout` obejmuje całe zapytanie. Po jego przekroczeniu kaskada idzie dalej bez tej warstwy.
    pub fn new(base_url: &str, model: &str, api_key: Option<String>, timeout: Duration) -> Result<Self> {
        let client = reqwest::Client::builder().timeout(timeout).build()?;
        Ok(Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            model: model.to_string(),
            api_key,
            client,
        })
    }

    /// Czy adres wskazuje na tę samą maszynę (ADR-001).
    pub fn is_local(&self) -> bool {
        let rest = self.base_url.split_once("://").map_or(self.base_url.as_str(), |(_, r)| r);
        let authority = rest.split('/').next().unwrap_or("");
        let host = match authority.strip_prefix('[') {
            Some(v6) => v6.split(']').next().unwrap_or(""),
            None => authority.rsplit_once(':').map_or(authority, |(h, _)| h),
        };
        host == "localhost" || host == "::1" || host.ends_with(".localhost") || host.starts_with("127.")
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    fn body(&self, state: &str, questions: &[&Question]) -> Value {
        let questions: Map<String, Value> = questions
            .iter()
            .map(|q| {
                let criteria: Map<String, Value> =
                    q.choices.iter().map(|c| (c.key.clone(), json!(c.description))).collect();
                (q.key.clone(), json!({ "type": "choice", "instructions": q.instructions, "criteria": criteria }))
            })
            .collect();
        json!({ "model": self.model, "state": state, "questions": questions })
    }
}

#[async_trait]
impl Decider for HttpDecider {
    fn name(&self) -> &str {
        "model decyzyjny"
    }

    async fn decide(&self, state: &str, questions: &[&Question]) -> Result<BTreeMap<String, Answer>> {
        let mut request = self.client.post(format!("{}/decisions", self.base_url));
        if let Some(key) = &self.api_key {
            request = request.bearer_auth(key);
        }
        let response = request.json(&self.body(state, questions)).send().await?;
        let status = response.status();
        let text = response.text().await?;
        let parsed: Option<Value> = serde_json::from_str(&text).ok();
        if !status.is_success() {
            let message = parsed
                .as_ref()
                .and_then(|j| j.pointer("/error/message").or_else(|| j.get("error")).or_else(|| j.get("message")))
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| text.chars().take(300).collect());
            return Err(DeciderError::Api { status: status.as_u16(), message });
        }
        let answers = parsed
            .as_ref()
            .and_then(|j| j.get("answers"))
            .and_then(Value::as_object)
            .ok_or_else(|| DeciderError::Malformed("brak pola answers".into()))?;

        // Odpowiedzi innego typu niż choice albo niekompletne są pomijane;
        // kaskada potraktuje takie pytanie jako nierozstrzygnięte.
        Ok(answers
            .iter()
            .filter_map(|(key, answer)| {
                let choice = answer.get("choice")?.as_str()?.to_string();
                let confidence = answer.get("confidence")?.as_f64()? as f32;
                Some((key.clone(), Answer { choice, confidence }))
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread::JoinHandle;

    use super::*;

    /// Jednorazowy serwer: zwraca surowe zapytanie, które zobaczył.
    fn serve_once(status: u16, body: &'static str) -> (String, JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut raw = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let n = stream.read(&mut chunk).unwrap();
                raw.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&raw);
                if let Some((head, rest)) = text.split_once("\r\n\r\n") {
                    let length = head
                        .lines()
                        .filter_map(|l| l.split_once(':'))
                        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                        .map_or(0, |(_, v)| v.trim().parse::<usize>().unwrap());
                    if rest.len() >= length {
                        break;
                    }
                }
                assert!(n > 0, "klient zamknął połączenie");
            }
            let reply = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(reply.as_bytes()).unwrap();
            String::from_utf8_lossy(&raw).to_string()
        });
        (url, handle)
    }

    fn question() -> Question {
        Question::new("intent", "Czego chce użytkownik?", &[("ask", "pytanie"), ("remember", "zapis faktu")])
    }

    fn decider(url: &str, key: Option<&str>) -> HttpDecider {
        HttpDecider::new(url, "typesafe/jev", key.map(str::to_string), Duration::from_secs(5)).unwrap()
    }

    #[tokio::test]
    async fn sends_choice_question_and_reads_answer() {
        let (url, server) = serve_once(
            200,
            r#"{"model":"jev-1.14.0","answers":{
                "intent":{"type":"choice","choice":"remember","confidence":0.93,"probabilities":{"ask":0.07,"remember":0.93}},
                "inne":{"type":"noul","noul":0.2}},
              "usage":{"input_tokens":40,"output_tokens":1}}"#,
        );
        let answers = decider(&url, Some("sekret")).decide("Zapamiętaj to", &[&question()]).await.unwrap();
        assert_eq!(answers.len(), 1);
        assert_eq!(answers["intent"].choice, "remember");
        assert!((answers["intent"].confidence - 0.93).abs() < 1e-6);

        let raw = server.join().unwrap();
        assert!(raw.starts_with("POST /v1/decisions "), "{raw}");
        assert!(raw.to_lowercase().contains("authorization: bearer sekret"));
        let body: Value = serde_json::from_str(raw.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(body["model"], "typesafe/jev");
        assert_eq!(body["state"], "Zapamiętaj to");
        assert_eq!(body["questions"]["intent"]["type"], "choice");
        assert_eq!(body["questions"]["intent"]["criteria"]["remember"], "zapis faktu");
    }

    #[tokio::test]
    async fn api_error_and_dead_server_are_errors_not_panics() {
        let (url, server) = serve_once(429, r#"{"error":{"message":"za szybko"}}"#);
        let err = decider(&url, None).decide("x", &[&question()]).await.unwrap_err();
        assert!(matches!(&err, DeciderError::Api { status: 429, message } if message == "za szybko"), "{err}");
        assert!(!server.join().unwrap().to_lowercase().contains("authorization"));

        // Port, na którym nikt nie słucha.
        let free = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        let err = decider(&format!("http://{free}/v1"), None).decide("x", &[&question()]).await.unwrap_err();
        assert!(matches!(err, DeciderError::Http(_)));
    }

    #[test]
    fn recognises_local_addresses() {
        for local in ["http://localhost:8080/v1", "http://127.0.0.1:1/v1", "http://[::1]:9/v1", "http://comes.localhost/v1"] {
            assert!(decider(local, None).is_local(), "{local}");
        }
        for remote in ["https://api.aimlapi.com/v1", "http://localhost.evil.com/v1", "http://10.0.0.5:80/v1"] {
            assert!(!decider(remote, None).is_local(), "{remote}");
        }
    }
}
