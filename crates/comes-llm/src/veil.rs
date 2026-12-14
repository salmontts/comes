//! Privacy Veil: odwracalna pseudonimizacja danych wysyłanych do modeli chmurowych.
//!
//! Przed wysyłką wrażliwe fragmenty (sekrety, klucze API, maile, adresy IP, nazwa
//! użytkownika w ścieżkach `/Users/<nazwa>`, numery kart) są podmieniane na znaczniki
//! `[VEIL:RODZAJ_xxxxxx]`. Znacznik zależy tylko od wartości (FNV-1a), więc ta sama
//! wartość daje ten sam znacznik w każdym zapytaniu. Dzięki temu historia rozmowy
//! i pamięć podręczna dostawcy pozostają spójne. W odpowiedzi (tekst, strumień,
//! argumenty narzędzi) znaczniki są zamieniane z powrotem na oryginały.
//!
//! Surowe tury dostawcy (`RawTurn`) przechodzą bez zmian w obie strony: wracają tylko
//! do tego samego dostawcy, który i tak zna wyłącznie znaczniki, a zmiana ich treści
//! unieważniłaby podpisy bloków rozumowania.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, OnceLock};

use async_trait::async_trait;
use regex::Regex;

use crate::{ChatMessage, ChatRequest, ChatResponse, LlmProvider, Result, TextSink};

const PREFIX: &str = "[VEIL:";
/// Najdłuższy możliwy znacznik, np. `[VEIL:SECRET_0123ab]` z zapasem na dłuższe rodzaje.
const MAX_TAG: usize = 32;

/// Rodzaj zamaskowanej wartości. Nazwa trafia do znacznika i do licznika w `outbound.log`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    Secret,
    Email,
    Ip,
    User,
    Card,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Secret => "secret",
            Kind::Email => "email",
            Kind::Ip => "ip",
            Kind::User => "user",
            Kind::Card => "card",
        }
    }
    fn tag(self) -> &'static str {
        match self {
            Kind::Secret => "SECRET",
            Kind::Email => "EMAIL",
            Kind::Ip => "IP",
            Kind::User => "USER",
            Kind::Card => "CARD",
        }
    }
}

/// Wzorzec: wyrażenie, numer grupy z wartością do zamaskowania (0 = całe dopasowanie) i rodzaj.
struct Pattern {
    re: Regex,
    group: usize,
    kind: Kind,
    accept: fn(&str) -> bool,
}

fn always(_: &str) -> bool {
    true
}

fn not_loopback(ip: &str) -> bool {
    !(ip.starts_with("127.") || ip == "0.0.0.0" || ip.starts_with("255."))
}

fn real_user(name: &str) -> bool {
    !matches!(name, "Shared" | "Guest" | "root" | "user" | "username" | "me")
}

/// Algorytm Luhna, żeby nie maskować dowolnego długiego ciągu cyfr.
fn luhn(text: &str) -> bool {
    let digits: Vec<u32> = text.chars().filter_map(|c| c.to_digit(10)).collect();
    if !(13..=19).contains(&digits.len()) {
        return false;
    }
    let sum: u32 = digits
        .iter()
        .rev()
        .enumerate()
        .map(|(i, &d)| if i % 2 == 1 { if d * 2 > 9 { d * 2 - 9 } else { d * 2 } } else { d })
        .sum();
    sum.is_multiple_of(10)
}

/// Kolejność ma znaczenie: przy nakładaniu się dopasowań wygrywa wcześniejszy wzorzec.
fn patterns() -> &'static [Pattern] {
    static PATTERNS: OnceLock<Vec<Pattern>> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        let p = |re: &str, group: usize, kind: Kind, accept: fn(&str) -> bool| Pattern {
            re: Regex::new(re).expect("wzorzec Privacy Veil"),
            group,
            kind,
            accept,
        };
        vec![
            p(r"-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z ]*PRIVATE KEY-----", 0, Kind::Secret, always),
            p(
                r"\b(?:sk-ant-[A-Za-z0-9_\-]{20,}|sk-[A-Za-z0-9_\-]{20,}|AIza[0-9A-Za-z_\-]{35}|gh[pousr]_[A-Za-z0-9]{36,}|github_pat_[A-Za-z0-9_]{40,}|xox[abprs]-[A-Za-z0-9\-]{10,}|AKIA[0-9A-Z]{16}|eyJ[A-Za-z0-9_\-]{10,}\.[A-Za-z0-9_\-]{10,}\.[A-Za-z0-9_\-]{10,})",
                0,
                Kind::Secret,
                always,
            ),
            p(r"(?i)\bbearer\s+([A-Za-z0-9._\-~+/]{16,}=*)", 1, Kind::Secret, always),
            p(
                r#"(?i)\b(?:api[_-]?key|secret|token|password|passwd|pwd|hasło|haslo)\b\s*[:=]\s*["']?([^\s"'`,;]{6,})"#,
                1,
                Kind::Secret,
                always,
            ),
            p(r"[A-Za-z0-9._%+\-]+@[A-Za-z0-9\-]+(?:\.[A-Za-z0-9\-]+)*\.[A-Za-z]{2,}", 0, Kind::Email, always),
            p(r"(?:/Users|/home)/([A-Za-z0-9._\-]+)", 1, Kind::User, real_user),
            p(
                r"\b(?:25[0-5]|2[0-4]\d|1?\d?\d)(?:\.(?:25[0-5]|2[0-4]\d|1?\d?\d)){3}\b",
                0,
                Kind::Ip,
                not_loopback,
            ),
            p(r"\b\d(?:[ \-]?\d){12,18}\b", 0, Kind::Card, luhn),
        ]
    })
}

fn tag_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\[VEIL:[A-Z]+_[0-9a-f]{6}(?:_\d+)?\]").expect("wzorzec znacznika"))
}

fn fnv1a(text: &str) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for byte in text.bytes() {
        hash ^= byte as u32;
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

/// Słownik znaczników jednego zapytania (albo jednego adaptera).
#[derive(Default, Debug)]
pub struct Veil {
    /// Znane sekrety (np. klucze z `.env`), maskowane zawsze, niezależnie od wzorców.
    known: Vec<String>,
    by_tag: HashMap<String, String>,
    by_value: HashMap<(Kind, String), String>,
    counts: BTreeMap<Kind, usize>,
}

impl Veil {
    /// `known`: wartości, które trzeba zamaskować zawsze (krótsze niż 8 znaków są pomijane).
    pub fn new(known: impl IntoIterator<Item = String>) -> Self {
        let mut known: Vec<String> = known.into_iter().filter(|s| s.trim().len() >= 8).collect();
        // Dłuższe najpierw, żeby sekret zawierający inny sekret nie został pocięty.
        known.sort_by_key(|s| std::cmp::Reverse(s.len()));
        known.dedup();
        Self { known, ..Default::default() }
    }

    fn tag_for(&mut self, kind: Kind, value: &str) -> String {
        if let Some(tag) = self.by_value.get(&(kind, value.to_string())) {
            return tag.clone();
        }
        let base = format!("{}_{:06x}", kind.tag(), fnv1a(value) & 0x00ff_ffff);
        let mut tag = format!("{PREFIX}{base}]");
        let mut n = 2;
        while self.by_tag.get(&tag).is_some_and(|v| v != value) {
            tag = format!("{PREFIX}{base}_{n}]");
            n += 1;
        }
        self.by_tag.insert(tag.clone(), value.to_string());
        self.by_value.insert((kind, value.to_string()), tag.clone());
        *self.counts.entry(kind).or_default() += 1;
        tag
    }

    /// Podmienia wrażliwe fragmenty na znaczniki.
    pub fn mask(&mut self, text: &str) -> String {
        if text.is_empty() {
            return String::new();
        }
        // (początek, koniec, rodzaj); dopasowania nakładające się na wcześniejsze są pomijane.
        let mut spans: Vec<(usize, usize, Kind)> = Vec::new();
        let overlaps = |spans: &[(usize, usize, Kind)], s: usize, e: usize| spans.iter().any(|&(a, b, _)| s < b && a < e);
        for secret in &self.known {
            for (start, _) in text.match_indices(secret.as_str()) {
                let end = start + secret.len();
                if !overlaps(&spans, start, end) {
                    spans.push((start, end, Kind::Secret));
                }
            }
        }
        for pattern in patterns() {
            for caps in pattern.re.captures_iter(text) {
                let Some(m) = caps.get(pattern.group) else { continue };
                // Nie maskujemy ponownie istniejących znaczników.
                if m.as_str().contains(PREFIX) || !(pattern.accept)(m.as_str()) {
                    continue;
                }
                if !overlaps(&spans, m.start(), m.end()) {
                    spans.push((m.start(), m.end(), pattern.kind));
                }
            }
        }
        if spans.is_empty() {
            return text.to_string();
        }
        spans.sort_by_key(|s| s.0);
        let mut out = String::with_capacity(text.len());
        let mut last = 0;
        for (start, end, kind) in spans {
            out.push_str(&text[last..start]);
            out.push_str(&self.tag_for(kind, &text[start..end]));
            last = end;
        }
        out.push_str(&text[last..]);
        out
    }

    /// Zamienia znaczniki z tego słownika z powrotem na oryginały. Obce znaczniki zostają.
    pub fn unmask(&self, text: &str) -> String {
        if self.by_tag.is_empty() || !text.contains(PREFIX) {
            return text.to_string();
        }
        tag_regex()
            .replace_all(text, |caps: &regex::Captures| {
                self.by_tag.get(&caps[0]).cloned().unwrap_or_else(|| caps[0].to_string())
            })
            .into_owned()
    }

    fn map_json(&mut self, value: &serde_json::Value, unmask: bool) -> serde_json::Value {
        use serde_json::Value;
        match value {
            Value::String(s) => Value::String(if unmask { self.unmask(s) } else { self.mask(s) }),
            Value::Array(items) => Value::Array(items.iter().map(|v| self.map_json(v, unmask)).collect()),
            Value::Object(map) => Value::Object(map.iter().map(|(k, v)| (k.clone(), self.map_json(v, unmask))).collect()),
            other => other.clone(),
        }
    }

    fn mask_message(&mut self, message: &ChatMessage) -> ChatMessage {
        let mut out = message.clone();
        out.content = self.mask(&message.content);
        for call in &mut out.tool_calls {
            call.arguments = self.map_json(&call.arguments, false);
        }
        for result in &mut out.tool_results {
            result.content = self.mask(&result.content);
        }
        out
    }

    /// Kopia zapytania z zamaskowaną treścią (system, historia, pytanie, narzędzia i ich wyniki).
    pub fn mask_request(&mut self, request: &ChatRequest) -> ChatRequest {
        let mut out = request.clone();
        out.system = request.system.as_deref().map(|s| self.mask(s));
        out.history = request.history.iter().map(|m| self.mask_message(m)).collect();
        out.user = self.mask(&request.user);
        out.followup = request.followup.iter().map(|m| self.mask_message(m)).collect();
        out
    }

    /// Odpowiedź z przywróconymi oryginałami w tekście i argumentach narzędzi.
    pub fn unmask_response(&mut self, mut response: ChatResponse) -> ChatResponse {
        response.text = self.unmask(&response.text);
        for call in &mut response.tool_calls {
            call.arguments = self.map_json(&call.arguments, true);
        }
        response
    }

    /// Ile różnych wartości każdego rodzaju zamaskowano.
    pub fn counts(&self) -> BTreeMap<&'static str, usize> {
        self.counts.iter().map(|(k, v)| (k.as_str(), *v)).collect()
    }

    pub fn total(&self) -> usize {
        self.counts.values().sum()
    }
}

/// Liczniki dla wpisu w `outbound.log`: `{"total": N, "email": 2, ...}` albo `None`, gdy nic nie zamaskowano.
pub fn audit(known: impl IntoIterator<Item = String>, text: &str) -> Option<serde_json::Value> {
    let mut veil = Veil::new(known);
    veil.mask(text);
    if veil.total() == 0 {
        return None;
    }
    let mut map = serde_json::Map::new();
    map.insert("total".into(), veil.total().into());
    for (kind, n) in veil.counts() {
        map.insert(kind.into(), n.into());
    }
    Some(serde_json::Value::Object(map))
}

/// Odmaskowuje strumień kawałek po kawałku. Znacznik może być rozcięty między kawałkami,
/// więc niedokończona końcówka zaczynająca się od `[` czeka na następny kawałek.
struct StreamUnmasker {
    pending: String,
}

impl StreamUnmasker {
    fn push(&mut self, veil: &Veil, chunk: &str) -> String {
        self.pending.push_str(chunk);
        let hold = match self.pending.rfind('[') {
            Some(i) => {
                let tail = &self.pending[i..];
                let could_be_tag = !tail.contains(']')
                    && tail.len() < MAX_TAG
                    && (PREFIX.starts_with(tail) || tail.starts_with(PREFIX));
                if could_be_tag { i } else { self.pending.len() }
            }
            None => self.pending.len(),
        };
        let ready: String = self.pending.drain(..hold).collect();
        veil.unmask(&ready)
    }

    fn finish(&mut self, veil: &Veil) -> String {
        veil.unmask(&std::mem::take(&mut self.pending))
    }
}

/// Adapter, który maskuje każde zapytanie i odmaskowuje odpowiedź. Słownik jest wspólny
/// dla wszystkich zapytań tego adaptera.
pub struct Veiled {
    inner: Box<dyn LlmProvider>,
    veil: Mutex<Veil>,
}

impl Veiled {
    pub fn new(inner: Box<dyn LlmProvider>, known: impl IntoIterator<Item = String>) -> Self {
        Self { inner, veil: Mutex::new(Veil::new(known)) }
    }

    fn mask(&self, request: &ChatRequest) -> ChatRequest {
        self.veil.lock().unwrap_or_else(|e| e.into_inner()).mask_request(request)
    }

    fn unmask(&self, response: ChatResponse) -> ChatResponse {
        self.veil.lock().unwrap_or_else(|e| e.into_inner()).unmask_response(response)
    }
}

#[async_trait]
impl LlmProvider for Veiled {
    async fn complete(&self, request: &ChatRequest) -> Result<ChatResponse> {
        let masked = self.mask(request);
        let response = self.inner.complete(&masked).await?;
        Ok(self.unmask(response))
    }

    async fn complete_stream(&self, request: &ChatRequest, text: TextSink) -> Result<ChatResponse> {
        let masked = self.mask(request);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let call = self.inner.complete_stream(&masked, tx);
        let forward = async {
            let mut unmasker = StreamUnmasker { pending: String::new() };
            while let Some(chunk) = rx.recv().await {
                let ready = {
                    let veil = self.veil.lock().unwrap_or_else(|e| e.into_inner());
                    unmasker.push(&veil, &chunk)
                };
                if !ready.is_empty() {
                    let _ = text.send(ready);
                }
            }
            let rest = unmasker.finish(&self.veil.lock().unwrap_or_else(|e| e.into_inner()));
            if !rest.is_empty() {
                let _ = text.send(rest);
            }
        };
        let (response, ()) = tokio::join!(call, forward);
        Ok(self.unmask(response?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ToolCall, ToolResult};

    const KEY: &str = "sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789";

    #[test]
    fn masks_and_restores_all_kinds() {
        let mut veil = Veil::new([]);
        let text = format!(
            "Mail: jan.kowalski@example.com, klucz {KEY}, serwer 10.0.0.12, plik /Users/jedrocha/claude/x.rs, karta 4111 1111 1111 1111, password=hunter22!"
        );
        let masked = veil.mask(&text);
        for leak in ["jan.kowalski", KEY, "10.0.0.12", "jedrocha", "4111", "hunter22"] {
            assert!(!masked.contains(leak), "wyciekło {leak}: {masked}");
        }
        assert!(masked.contains("/Users/[VEIL:USER_"), "{masked}");
        assert!(masked.contains("password=[VEIL:SECRET_"), "{masked}");
        assert_eq!(veil.unmask(&masked), text);
        let counts = veil.counts();
        assert_eq!(counts["secret"], 2);
        assert_eq!((counts["email"], counts["ip"], counts["user"], counts["card"]), (1, 1, 1, 1));
    }

    #[test]
    fn leaves_harmless_text_alone() {
        let mut veil = Veil::new([]);
        let text = "Wersja 1.2.3, localhost 127.0.0.1, numer zamówienia 1234567890123, /Users/Shared/x";
        assert_eq!(veil.mask(text), text);
        assert_eq!(veil.total(), 0);
    }

    #[test]
    fn tags_are_stable_and_known_secrets_win() {
        let known = vec!["moj-tajny-token-123".to_string()];
        let a = Veil::new(known.clone()).mask("token: moj-tajny-token-123 i a@b.pl");
        let b = Veil::new(known).mask("token: moj-tajny-token-123 i a@b.pl");
        assert_eq!(a, b);
        assert!(!a.contains("moj-tajny"));
        // Ponowne maskowanie znaczników nic nie zmienia.
        let mut veil = Veil::new([]);
        let once = veil.mask("x@y.com");
        assert_eq!(veil.mask(&once), once);
    }

    #[test]
    fn foreign_tags_survive_unmask() {
        let veil = Veil::new([]);
        assert_eq!(veil.unmask("[VEIL:EMAIL_abcdef]"), "[VEIL:EMAIL_abcdef]");
    }

    #[test]
    fn stream_unmasker_handles_split_tags() {
        let mut veil = Veil::new([]);
        let masked = veil.mask("pisz do ala@kot.pl teraz");
        let mut s = StreamUnmasker { pending: String::new() };
        let mut out = String::new();
        // Tniemy po każdym znaku: znacznik zawsze jest rozcięty.
        for ch in masked.chars() {
            out.push_str(&s.push(&veil, &ch.to_string()));
        }
        out.push_str(&s.finish(&veil));
        assert_eq!(out, "pisz do ala@kot.pl teraz");
        // Zwykły nawias kwadratowy nie blokuje strumienia.
        let mut s = StreamUnmasker { pending: String::new() };
        assert_eq!(s.push(&veil, "tablica [1, 2]"), "tablica [1, 2]");
        assert_eq!(s.push(&veil, "lista [x"), "lista [x");
    }

    /// Adapter-echo: zwraca to, co dostał, i woła narzędzie z tym samym tekstem.
    struct Echo(std::sync::Mutex<Option<ChatRequest>>);

    #[async_trait]
    impl LlmProvider for Echo {
        async fn complete(&self, request: &ChatRequest) -> Result<ChatResponse> {
            *self.0.lock().unwrap() = Some(request.clone());
            Ok(ChatResponse {
                text: request.user.clone(),
                tool_calls: vec![ToolCall {
                    id: "1".into(),
                    name: "read".into(),
                    arguments: serde_json::json!({ "path": request.user.clone() }),
                }],
                ..Default::default()
            })
        }
        async fn complete_stream(&self, request: &ChatRequest, text: TextSink) -> Result<ChatResponse> {
            for ch in request.user.chars() {
                let _ = text.send(ch.to_string());
            }
            self.complete(request).await
        }
    }

    #[tokio::test]
    async fn veiled_provider_round_trip() {
        let echo = std::sync::Arc::new(Echo(std::sync::Mutex::new(None)));
        struct Shared(std::sync::Arc<Echo>);
        #[async_trait]
        impl LlmProvider for Shared {
            async fn complete(&self, r: &ChatRequest) -> Result<ChatResponse> {
                self.0.complete(r).await
            }
            async fn complete_stream(&self, r: &ChatRequest, t: TextSink) -> Result<ChatResponse> {
                self.0.complete_stream(r, t).await
            }
        }
        let veiled = Veiled::new(Box::new(Shared(echo.clone())), [KEY.to_string()]);
        let request = ChatRequest {
            system: Some("klucz: ".to_string() + KEY),
            user: "/Users/jedrocha/notes.md".into(),
            followup: vec![ChatMessage::tool_results(vec![ToolResult {
                id: "1".into(),
                name: "read".into(),
                content: "kontakt: ola@firma.pl".into(),
                is_error: false,
            }])],
            ..Default::default()
        };
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let response = veiled.complete_stream(&request, tx).await.unwrap();
        let sent = echo.0.lock().unwrap().clone().unwrap();
        assert!(!sent.system.unwrap().contains(KEY));
        assert!(!sent.user.contains("jedrocha"));
        assert!(!sent.followup[0].tool_results[0].content.contains("ola@"));
        assert_eq!(response.text, "/Users/jedrocha/notes.md");
        assert_eq!(response.tool_calls[0].arguments["path"], "/Users/jedrocha/notes.md");
        let mut streamed = String::new();
        while let Ok(piece) = rx.try_recv() {
            streamed.push_str(&piece);
        }
        assert_eq!(streamed, "/Users/jedrocha/notes.md");
    }

    #[test]
    fn audit_counts() {
        assert!(audit([], "nic tu nie ma").is_none());
        let a = audit([], "a@b.pl, c@d.pl, 8.8.8.8").unwrap();
        assert_eq!(a["total"], 3);
        assert_eq!(a["email"], 2);
    }
}
