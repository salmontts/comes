//! Adaptery modeli językowych (System 2).
//!
//! Core zna tylko trait [`LlmProvider`]. Konkretny model wybiera się
//! w konfiguracji przez [`ModelConfig`], nigdy na sztywno w kodzie (ADR-007).

mod anthropic;
mod gemini;
mod openai;
pub mod veil;
#[cfg(test)]
mod testutil;

use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

pub use anthropic::Anthropic;
pub use gemini::Gemini;
pub use openai::OpenAiCompatible;
pub use veil::{Veil, Veiled};

pub const DEFAULT_OLLAMA_URL: &str = "http://localhost:11434/v1";

#[derive(Debug, thiserror::Error)]
pub enum LlmError {
    #[error("brak klucza API: ustaw zmienną środowiskową {0}")]
    MissingApiKey(String),
    #[error("błąd połączenia z {provider}: {source}")]
    Http {
        provider: &'static str,
        #[source]
        source: reqwest::Error,
    },
    #[error("{provider} zwrócił błąd {status}: {message}")]
    Api { provider: &'static str, status: u16, message: String },
    #[error("model odmówił odpowiedzi{}", .0.as_deref().map(|c| format!(" (kategoria: {c})")).unwrap_or_default())]
    Refusal(Option<String>),
    #[error("nieoczekiwana odpowiedź od {provider}: {detail}")]
    Malformed { provider: &'static str, detail: String },
}

impl LlmError {
    /// Czy ponowienie tego samego zapytania ma sens (limit, przeciążenie, sieć).
    pub fn is_retryable(&self) -> bool {
        match self {
            LlmError::Http { .. } => true,
            LlmError::Api { status, .. } => matches!(status, 408 | 409 | 429) || *status >= 500,
            _ => false,
        }
    }
}

pub type Result<T> = std::result::Result<T, LlmError>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
}

/// Narzędzie, które model może wywołać. `parameters` to JSON Schema obiektu z argumentami.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub parameters: serde_json::Value,
}

/// Wywołanie narzędzia zwrócone przez model.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: serde_json::Value,
}

/// Wynik wywołania, odsyłany modelowi.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolResult {
    pub id: String,
    pub name: String,
    pub content: String,
    pub is_error: bool,
}

/// Odpowiedź modelu w postaci, w jakiej przyszła od dostawcy. Odsyłana bez zmian temu samemu
/// dostawcy, bo niektóre API wymagają zwrotu bloków, których nie rozumiemy (np. rozumowania).
#[derive(Clone, Debug, PartialEq)]
pub struct RawTurn {
    pub provider: &'static str,
    pub content: serde_json::Value,
}

/// Wypowiedź w rozmowie. Wiadomość asystenta może nieść wywołania narzędzi,
/// a wiadomość użytkownika ich wyniki.
#[derive(Clone, Debug, PartialEq)]
pub struct ChatMessage {
    pub role: Role,
    pub content: String,
    pub tool_calls: Vec<ToolCall>,
    pub tool_results: Vec<ToolResult>,
    pub raw: Option<RawTurn>,
}

impl ChatMessage {
    fn new(role: Role, content: String) -> Self {
        Self { role, content, tool_calls: Vec::new(), tool_results: Vec::new(), raw: None }
    }
    pub fn user(content: impl Into<String>) -> Self {
        Self::new(Role::User, content.into())
    }
    pub fn assistant(content: impl Into<String>) -> Self {
        Self::new(Role::Assistant, content.into())
    }
    /// Tura modelu, w której wywołał narzędzia.
    pub fn tool_use(response: &ChatResponse) -> Self {
        Self { tool_calls: response.tool_calls.clone(), raw: response.raw.clone(), ..Self::assistant(response.text.clone()) }
    }
    pub fn tool_results(results: Vec<ToolResult>) -> Self {
        Self { tool_results: results, ..Self::user("") }
    }
    /// Surowa treść, jeśli pochodzi od tego samego dostawcy.
    pub(crate) fn raw_for(&self, provider: &str) -> Option<&serde_json::Value> {
        self.raw.as_ref().filter(|raw| raw.provider == provider).map(|raw| &raw.content)
    }
}

/// Jedno zapytanie. Trwały kontekst pochodzi z grafu (w `system`);
/// `history` to najwyżej kilka ostatnich wypowiedzi z otwartej sesji.
#[derive(Clone, Debug, Default)]
pub struct ChatRequest {
    pub system: Option<String>,
    /// Wypowiedzi poprzedzające `user`, od najstarszej. Zwykle puste.
    pub history: Vec<ChatMessage>,
    pub user: String,
    /// To, co nastąpiło po `user` w tej samej turze: wywołania narzędzi i ich wyniki.
    pub followup: Vec<ChatMessage>,
    /// Narzędzia dostępne modelowi w tym zapytaniu.
    pub tools: Vec<ToolDefinition>,
    pub max_tokens: u32,
    /// Krótkie zadanie pomocnicze (np. praca pamięci): model ma odpowiedzieć od razu, bez rozumowania.
    /// Adapter, który nie umie tego wyłączyć, ignoruje to pole.
    pub quick: bool,
    /// Zapytanie należy do rozmowy, która będzie rosła: jego początek powtórzy się w kolejnych.
    /// Dostawca, u którego trzeba o to poprosić, zapamiętuje wtedy przetworzony początek.
    pub cache: bool,
}

impl ChatRequest {
    /// Wszystkie wypowiedzi w kolejności wysyłki.
    pub(crate) fn turns(&self) -> Vec<ChatMessage> {
        let mut turns = self.history.clone();
        turns.push(ChatMessage::user(self.user.clone()));
        turns.extend(self.followup.iter().cloned());
        turns
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChatResponse {
    pub text: String,
    /// Model, który faktycznie odpowiedział.
    pub model: String,
    /// Całe wejście, razem z częścią wziętą z pamięci podręcznej dostawcy.
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    /// Ile tokenów wejścia dostawca wziął z pamięci podręcznej. `None`, gdy tego nie podaje.
    pub cached_tokens: Option<u64>,
    /// Niepuste, gdy model zamiast odpowiedzi prosi o wywołanie narzędzi.
    pub tool_calls: Vec<ToolCall>,
    pub raw: Option<RawTurn>,
}

/// Kanał, którym adapter oddaje kolejne fragmenty odpowiedzi, zanim będzie gotowa cała.
pub type TextSink = tokio::sync::mpsc::UnboundedSender<String>;

#[async_trait]
pub trait LlmProvider: Send + Sync {
    async fn complete(&self, request: &ChatRequest) -> Result<ChatResponse>;

    /// Jak [`complete`](Self::complete), ale fragmenty tekstu trafiają do `text` na bieżąco.
    /// Wynik jest taki sam. Adapter bez strumieniowania po prostu nie wysyła fragmentów.
    async fn complete_stream(&self, request: &ChatRequest, _text: TextSink) -> Result<ChatResponse> {
        self.complete(request).await
    }
}

/// Składa zdarzenia SSE z kawałków odpowiedzi HTTP. Zwraca treść kolejnych linii `data:`.
#[derive(Default)]
pub(crate) struct SseLines {
    buffer: Vec<u8>,
}

impl SseLines {
    pub(crate) fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        self.buffer.extend_from_slice(chunk);
        let mut events = Vec::new();
        while let Some(end) = self.buffer.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.buffer.drain(..=end).collect();
            let line = String::from_utf8_lossy(&line);
            if let Some(data) = line.trim_end().strip_prefix("data:") {
                events.push(data.trim_start().to_string());
            }
        }
        events
    }
}

/// Wysyła zapytanie strumieniowe i zwraca odpowiedź do czytania kawałkami albo błąd z komunikatem serwera.
pub(crate) async fn post_stream(
    provider: &'static str,
    request: reqwest::RequestBuilder,
    body: &serde_json::Value,
) -> Result<reqwest::Response> {
    let response = request.json(body).send().await.map_err(|source| LlmError::Http { provider, source })?;
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let text = response.text().await.map_err(|source| LlmError::Http { provider, source })?;
    let json: Option<serde_json::Value> = serde_json::from_str(&text).ok();
    let message = json
        .as_ref()
        .and_then(|j| j.pointer("/error/message").or_else(|| j.get("error")))
        .and_then(|m| m.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| text.chars().take(300).collect());
    Err(LlmError::Api { provider, status: status.as_u16(), message })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderKind {
    Anthropic,
    Gemini,
    /// Lokalny serwer z API zgodnym z OpenAI: Ollama (ADR-009), LM Studio, llama.cpp.
    /// `provider = "local"` znaczy to samo.
    #[serde(alias = "local")]
    Ollama,
    /// Chmurowe API zgodne z OpenAI: OpenAI, OpenRouter, DeepSeek, Groq. Adres w `base_url`.
    Openai,
}

impl ProviderKind {
    /// Dostawcy chmurowi dostają dane poza maszynę (ADR-001).
    pub fn is_cloud(self) -> bool {
        !matches!(self, ProviderKind::Ollama)
    }
}

/// Wpis `[models.<alias>]` w `config.toml`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelConfig {
    pub provider: ProviderKind,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Nazwa zmiennej środowiskowej z kluczem. Sam klucz nigdy nie trafia do pliku.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    /// Tylko Anthropic: gdy model odmówi, API ponawia zapytanie na modelu zastępczym.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fallbacks: bool,
    /// Ile rozumowania przed odpowiedzią. Anthropic: `low`, `medium`, `high`, `xhigh` albo `max`.
    /// Ollama (modele z rozumowaniem): `none`, `low`, `medium` albo `high`; `none` daje najszybsze odpowiedzi.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

/// Nazwa zmiennej z kluczem API dla wpisu z konfiguracji. Ollama bez `api_key_env` klucza nie potrzebuje.
pub fn key_env(config: &ModelConfig) -> Option<String> {
    let default = match config.provider {
        ProviderKind::Anthropic => Some("ANTHROPIC_API_KEY"),
        ProviderKind::Gemini => Some("GEMINI_API_KEY"),
        ProviderKind::Openai => Some("OPENAI_API_KEY"),
        ProviderKind::Ollama => None,
    };
    config.api_key_env.clone().or(default.map(String::from))
}

/// Klucz ze zmiennej środowiskowej procesu.
pub fn env_key(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

/// Buduje adapter dla wpisu z konfiguracji. Klucz API czyta ze środowiska.
pub fn build(config: &ModelConfig) -> Result<Box<dyn LlmProvider>> {
    build_with(config, &env_key)
}

/// Jak [`build`], ale klucze podaje wywołujący (np. z pliku `.env` w katalogu danych).
pub fn build_with(config: &ModelConfig, lookup: &dyn Fn(&str) -> Option<String>) -> Result<Box<dyn LlmProvider>> {
    let key = |_: &str| -> Result<String> {
        let name = key_env(config).unwrap_or_default();
        lookup(&name).ok_or(LlmError::MissingApiKey(name))
    };
    Ok(match config.provider {
        ProviderKind::Anthropic => Box::new(Anthropic {
            api_key: key("ANTHROPIC_API_KEY")?,
            model: config.model.clone(),
            base_url: config.base_url.clone().unwrap_or_else(|| anthropic::DEFAULT_URL.into()),
            fallbacks: config.fallbacks,
            effort: config.effort.clone(),
        }),
        ProviderKind::Gemini => Box::new(Gemini {
            api_key: key("GEMINI_API_KEY")?,
            model: config.model.clone(),
            base_url: config.base_url.clone().unwrap_or_else(|| gemini::DEFAULT_URL.into()),
        }),
        ProviderKind::Openai => Box::new(OpenAiCompatible {
            provider: openai::OPENAI,
            api_key: Some(key("OPENAI_API_KEY")?),
            model: config.model.clone(),
            base_url: config.base_url.clone().unwrap_or_else(|| openai::DEFAULT_OPENAI_URL.into()),
            effort: config.effort.clone(),
        }),
        ProviderKind::Ollama => Box::new(OpenAiCompatible {
            provider: openai::OLLAMA,
            // Ollama nie wymaga klucza; zmienna jest opcjonalna.
            api_key: config.api_key_env.as_deref().and_then(lookup),
            model: config.model.clone(),
            base_url: config.base_url.clone().unwrap_or_else(|| DEFAULT_OLLAMA_URL.into()),
            effort: config.effort.clone(),
        }),
    })
}

/// Czy model z konfiguracji da się teraz wywołać.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Readiness {
    Ready,
    /// Brakuje zmiennej środowiskowej z kluczem.
    MissingApiKey(String),
    /// Lokalny demon nie odpowiada pod tym adresem.
    Unreachable(String),
    /// Demon działa, ale nie ma w nim tego modelu.
    MissingModel { model: String, available: Vec<String> },
}

/// Sprawdza gotowość modelu bez wysyłania mu czegokolwiek. Dla dostawców chmurowych
/// patrzy tylko, czy jest klucz w środowisku; dla Ollamy pyta lokalnego demona o listę modeli.
pub async fn check(config: &ModelConfig) -> Readiness {
    check_with(config, &env_key).await
}

/// Jak [`check`], ale klucze podaje wywołujący.
pub async fn check_with(config: &ModelConfig, lookup: &dyn Fn(&str) -> Option<String>) -> Readiness {
    match config.provider {
        ProviderKind::Anthropic | ProviderKind::Gemini | ProviderKind::Openai => {
            let name = key_env(config).unwrap_or_default();
            match lookup(&name) {
                Some(_) => Readiness::Ready,
                None => Readiness::MissingApiKey(name),
            }
        }
        ProviderKind::Ollama => {
            let base = config.base_url.clone().unwrap_or_else(|| DEFAULT_OLLAMA_URL.into());
            let url = format!("{}/models", base.trim_end_matches('/'));
            let client = reqwest::Client::builder().timeout(Duration::from_secs(2)).build().expect("statyczna konfiguracja");
            let listed = async { client.get(&url).send().await?.json::<serde_json::Value>().await }.await;
            let Ok(json) = listed else {
                return Readiness::Unreachable(base);
            };
            let available: Vec<String> = json["data"]
                .as_array()
                .map(|models| models.iter().filter_map(|m| m["id"].as_str()).map(String::from).collect())
                .unwrap_or_default();
            // Ollama podaje nazwy z etykietą, np. "qwen3.8:latest".
            let wanted = &config.model;
            if available.iter().any(|id| id == wanted || id.strip_suffix(":latest") == Some(wanted)) {
                Readiness::Ready
            } else {
                Readiness::MissingModel { model: wanted.clone(), available }
            }
        }
    }
}

/// Lokalne modele bywają wolne, więc limit czasu jest długi.
pub(crate) fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(600))
        .build()
        .expect("konfiguracja klienta HTTP jest statyczna")
}

/// Wysyła JSON i zwraca sparsowaną odpowiedź albo błąd z komunikatem serwera.
pub(crate) async fn post_json(
    provider: &'static str,
    request: reqwest::RequestBuilder,
    body: &serde_json::Value,
) -> Result<serde_json::Value> {
    let response = request
        .json(body)
        .send()
        .await
        .map_err(|source| LlmError::Http { provider, source })?;
    let status = response.status();
    let text = response
        .text()
        .await
        .map_err(|source| LlmError::Http { provider, source })?;
    let json: Option<serde_json::Value> = serde_json::from_str(&text).ok();
    if !status.is_success() {
        // Anthropic i OpenAI: {"error": {"message": ...}}; Ollama czasem {"error": "..."}.
        let message = json
            .as_ref()
            .and_then(|j| j.pointer("/error/message").or_else(|| j.get("error")))
            .and_then(|m| m.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| text.chars().take(300).collect());
        return Err(LlmError::Api { provider, status: status.as_u16(), message });
    }
    json.ok_or_else(|| LlmError::Malformed {
        provider,
        detail: "odpowiedź nie jest poprawnym JSON-em".into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(toml_text: &str) -> ModelConfig {
        let value: serde_json::Value = serde_json::from_str(toml_text).unwrap();
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn openai_provider_is_cloud_and_needs_a_key() {
        let config = parse(r#"{"provider": "openai", "model": "deepseek-chat", "base_url": "https://api.deepseek.com/v1", "api_key_env": "DEEPSEEK_API_KEY"}"#);
        assert_eq!(config.provider, ProviderKind::Openai);
        assert!(config.provider.is_cloud());
        assert_eq!(key_env(&config).as_deref(), Some("DEEPSEEK_API_KEY"));
        assert!(matches!(build_with(&config, &|_| None), Err(LlmError::MissingApiKey(ref n)) if n == "DEEPSEEK_API_KEY"));
        assert!(build_with(&config, &|_| Some("k".into())).is_ok());

        let default = parse(r#"{"provider": "openai", "model": "gpt"}"#);
        assert_eq!(key_env(&default).as_deref(), Some("OPENAI_API_KEY"));
    }

    #[test]
    fn local_is_an_alias_for_a_local_openai_compatible_server() {
        let config = parse(r#"{"provider": "local", "model": "qwen", "base_url": "http://localhost:1234/v1"}"#);
        assert_eq!(config.provider, ProviderKind::Ollama);
        assert!(!config.provider.is_cloud());
        assert!(build_with(&config, &|_| None).is_ok(), "lokalny serwer nie wymaga klucza");
    }
}
