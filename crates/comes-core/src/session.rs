//! Otwarta rozmowa: kto odpowiada, co widzi, jakie ma narzędzia.
//!
//! Model sam decyduje, co zrobić ze zdaniem użytkownika: dostaje tożsamość COMES, stan modeli,
//! instrukcje wpiętych modułów i narzędzia, które może wołać w pętli. Sesja niczego nie zgaduje
//! z treści zdania. Jawne są tylko `/komendy`.
//!
//! Sesja nie zna interfejsu. Zdarzenia oddaje przez [`SessionSink`], więc ten sam kod obsługuje
//! okno TUI, tryb liniowy i testy.

use std::time::{Duration, Instant};

use async_trait::async_trait;
use comes_llm::{ChatMessage, ChatRequest, ModelConfig, ProviderKind, Readiness, Role, ToolCall, ToolDefinition, ToolResult};
use comes_system1::sanitize;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::engine::tag_message;
use crate::modules::{arg, required, tool, MemoryModule, Module, ToolOutcome};
use crate::Engine;

/// Ile razy model może wywołać narzędzia w jednej turze, zanim musi odpowiedzieć tekstem.
pub const MAX_TOOL_ROUNDS: usize = 8;
const ANSWER_MAX_TOKENS: u32 = 16_000;
/// Ile znaków wyniku narzędzia zostaje w rozmowie na następne wypowiedzi.
const TOOL_LOG_CHARS: usize = 600;
/// Plik z ostatnią rozmową w katalogu danych.
const SESSION_FILE: &str = "session.json";
/// Dokumentacja COMES wkompilowana w program, żeby model mógł ją przeczytać.
const MANUAL: &str = include_str!("../../../README.md");

pub const HELP: &str = "\
Pisz zwykłymi zdaniami w dowolnym języku. Model sam używa narzędzi (modele, okna, pamięć).
Komendy:
  /models                      modele i ich stan
  /model <nazwa>               zmienia rozmówcę; rozmowa trwa dalej
  /new [model]                 nowa, pusta rozmowa
  /key <dostawca|model> [nazwa-modelu]   klucz API w zamaskowanym polu; dodaje model, jeśli go nie ma
  /alias <model> <ksywka>      nadaje modelowi ksywkę
  /default <model>             model, z którym rozmowa zaczyna się następnym razem
  /split <model>               drugie, niezależne okno obok
  /talk <model>                drugie okno; modele rozmawiają ze sobą (/next: kolejna runda)
  /group <a> <b> ...           wszyscy odpowiadają po kolei w jednym oknie
  /single                      powrót do jednego rozmówcy
  @<nazwa> <treść>             wiadomość tylko do jednego modelu
  /memory <słowa>              szukanie w pamięci
  /handoff <cel> <zadanie>     przekazuje zadanie z kontekstem z pamięci do innego narzędzia
  /modules                     wpięte moduły
  /resume                      przywraca ostatnią zapisaną rozmowę";

/// Układ rozmowy. Wartościami są aliasy modeli z konfiguracji.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Layout {
    Single(String),
    /// `linked`: modele widzą nawzajem swoje odpowiedzi i rozmawiają ze sobą.
    Split { left: String, right: String, linked: bool },
    Group(Vec<String>),
}

impl Layout {
    pub fn members(&self) -> Vec<&str> {
        match self {
            Layout::Single(model) => vec![model],
            Layout::Split { left, right, .. } => vec![left, right],
            Layout::Group(members) => members.iter().map(String::as_str).collect(),
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Layout::Single(model) => model.clone(),
            Layout::Split { left, right, linked: true } => format!("{left} ⇄ {right}"),
            Layout::Split { left, right, linked: false } => format!("{left} | {right}"),
            Layout::Group(members) => format!("grupa: {}", members.join(" + ")),
        }
    }
}

#[derive(Clone, Debug)]
pub enum Event {
    /// Komunikat od samego COMES (zmiana układu, wynik komendy).
    Notice(String),
    /// Model zaczyna odpowiadać; odpowiedź przyjdzie jako `Reply`.
    Speaking { author: String },
    /// Kolejny fragment odpowiedzi, która jeszcze trwa. Cała odpowiedź przyjdzie jako `Reply`.
    Delta { author: String, text: String },
    /// Wypowiedź z przywróconej rozmowy.
    Replayed { author: String, text: String, by_user: bool },
    /// Model wywołał narzędzie.
    ToolUse { author: String, tool: String, args: String },
    Reply {
        author: String,
        text: String,
        model: String,
        cloud: bool,
        input_tokens: Option<u64>,
        output_tokens: Option<u64>,
        elapsed: Duration,
    },
    Error { author: Option<String>, message: String },
    /// Rozmowa modeli wstrzymana, bo użytkownik zaczął pisać.
    Paused,
}

/// Odbiorca zdarzeń sesji, czyli interfejs. Przez niego sesja także pyta użytkownika.
#[async_trait(?Send)]
pub trait SessionSink {
    fn event(&mut self, event: Event);
    /// Czy użytkownik ma niewysłany szkic. Wtedy modele nie zaczynają kolejnej tury same.
    fn user_is_typing(&self) -> bool {
        false
    }
    /// Pytanie tak/nie przed działaniem, którego nie da się cofnąć albo które wysyła dane poza maszynę.
    /// Interfejs, który nie umie zapytać, odmawia.
    async fn confirm(&mut self, _question: &str) -> bool {
        false
    }
    /// Prośba o sekret (klucz API) w polu, które nie pokazuje wpisywanych znaków.
    /// Wartość nigdy nie przechodzi przez rozmowę z modelem.
    async fn secret(&mut self, _prompt: &str) -> Option<String> {
        None
    }
}

#[async_trait(?Send)]
impl<F: FnMut(Event)> SessionSink for F {
    fn event(&mut self, event: Event) {
        self(event)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Utterance {
    author: String,
    text: String,
    by_user: bool,
    /// W podzielonym oknie bez połączenia wypowiedź widzi tylko jeden model.
    only_for: Option<String>,
    /// Zapis tego, co narzędzia zwróciły w tej turze. Modele widzą go w kolejnych wypowiedziach,
    /// także po zmianie rozmówcy; użytkownikowi nie jest pokazywany.
    #[serde(default)]
    tool_log: bool,
}

#[derive(Serialize, Deserialize)]
struct Saved {
    layout: Layout,
    transcript: Vec<Utterance>,
}

/// Stan jednej rozmowy. Żyje tak długo, jak okno; trwałe jest tylko to, co trafi do pamięci.
pub struct Session {
    layout: Layout,
    transcript: Vec<Utterance>,
    modules: Vec<Box<dyn Module>>,
    /// Opis modeli i ich gotowości. Budowany raz i po każdej zmianie konfiguracji.
    models_block: Option<String>,
}

fn provider_kind(spoken: &str) -> Option<ProviderKind> {
    match spoken.to_lowercase().as_str() {
        "gemini" | "google" => Some(ProviderKind::Gemini),
        "anthropic" | "claude" => Some(ProviderKind::Anthropic),
        "ollama" | "local" | "lokalny" => Some(ProviderKind::Ollama),
        _ => None,
    }
}

fn provider_name(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::Anthropic => "anthropic",
        ProviderKind::Gemini => "gemini",
        ProviderKind::Ollama => "ollama",
    }
}

fn readiness_text(readiness: &Readiness) -> String {
    match readiness {
        Readiness::Ready => "gotowy".into(),
        Readiness::MissingApiKey(name) => format!("brak klucza API ({name})"),
        Readiness::Unreachable(url) => format!("Ollama nie odpowiada pod {url}"),
        Readiness::MissingModel { model, .. } => format!("w Ollamie nie ma modelu {model}"),
    }
}

impl Session {
    pub fn new(engine: &Engine) -> Self {
        Self {
            layout: Layout::Single(engine.config().default_model.clone()),
            transcript: Vec::new(),
            modules: vec![Box::new(MemoryModule)],
            models_block: None,
        }
    }

    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    /// Wpięte moduły ze stanem, np. `memory (węzłów: 12)`.
    pub fn modules(&self, engine: &Engine) -> Vec<String> {
        self.modules.iter().map(|m| format!("{} ({})", m.name(), m.status(engine))).collect()
    }

    /// Ostatnia odpowiedź modelu w tej rozmowie.
    pub fn last_reply(&self) -> Option<&str> {
        self.transcript.iter().rev().find(|u| !u.by_user && !u.tool_log).map(|u| u.text.as_str())
    }

    fn file(engine: &Engine) -> Option<std::path::PathBuf> {
        engine.home().map(|home| home.join(SESSION_FILE))
    }

    /// Czy w katalogu danych jest zapisana wcześniejsza rozmowa.
    pub fn has_saved(engine: &Engine) -> bool {
        Self::file(engine).is_some_and(|path| path.exists())
    }

    /// Zapisuje rozmowę na dysk po każdej turze. Błąd zapisu nie przerywa rozmowy.
    fn save(&self, engine: &Engine) {
        let Some(path) = Self::file(engine).filter(|_| !self.transcript.is_empty()) else { return };
        let saved = Saved { layout: self.layout.clone(), transcript: self.transcript.clone() };
        let Ok(body) = serde_json::to_vec(&saved) else { return };
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // Rozmowa jest prywatna tak samo jak pamięć.
            options.mode(0o600);
        }
        if let Ok(mut file) = options.open(path) {
            let _ = std::io::Write::write_all(&mut file, &body);
        }
    }

    fn resume(&mut self, engine: &Engine, sink: &mut dyn SessionSink) -> ToolOutcome {
        let path = Self::file(engine).filter(|p| p.exists()).ok_or("Nie ma zapisanej rozmowy.")?;
        let body = std::fs::read(&path).map_err(|e| e.to_string())?;
        let saved: Saved = serde_json::from_slice(&body).map_err(|e| format!("zapisana rozmowa jest uszkodzona: {e}"))?;
        // Model z zapisanej rozmowy mógł zniknąć z konfiguracji.
        let known = saved.layout.members().iter().all(|m| engine.config().models.contains_key(*m));
        self.layout = if known { saved.layout } else { Layout::Single(engine.config().default_model.clone()) };
        self.transcript = saved.transcript;
        self.models_block = None;
        for utterance in self.transcript.iter().filter(|u| !u.tool_log) {
            sink.event(Event::Replayed { author: utterance.author.clone(), text: utterance.text.clone(), by_user: utterance.by_user });
        }
        Ok(format!("Przywrócono rozmowę ({} wypowiedzi). Rozmówca: {}.", self.transcript.iter().filter(|u| !u.tool_log).count(), self.layout.describe()))
    }

    /// Obsługuje jedną linię od użytkownika. Błędy modeli nie przerywają sesji: przychodzą jako zdarzenia.
    pub async fn handle(&mut self, engine: &mut Engine, line: &str, sink: &mut dyn SessionSink) {
        let line = sanitize(line);
        if line.is_empty() {
            return;
        }
        if let Some(command) = line.strip_prefix('/') {
            self.command(engine, command, sink).await;
        } else {
            match self.addressed(engine, &line) {
                Ok((target, text)) => self.converse(engine, Some(text), target, sink).await,
                Err(message) => sink.event(Event::Error { author: None, message }),
            }
        }
        self.save(engine);
    }

    /// `@nazwa treść` kieruje wypowiedź do jednego z modeli w bieżącym układzie.
    fn addressed(&self, engine: &Engine, line: &str) -> Result<(Option<String>, String), String> {
        let Some(rest) = line.strip_prefix('@') else {
            return Ok((None, line.to_string()));
        };
        let (name, text) = rest.split_once(' ').unwrap_or((rest, ""));
        let members = self.layout.members();
        let alias = engine.config().resolve_model(name).filter(|alias| members.contains(alias));
        match alias {
            Some(alias) if !text.trim().is_empty() => Ok((Some(alias.to_string()), text.trim().to_string())),
            Some(_) => Err("Po nazwie modelu podaj treść wiadomości.".into()),
            None => Err(format!("W tej rozmowie nie ma modelu \"{name}\" (są: {}).", members.join(", "))),
        }
    }

    async fn command(&mut self, engine: &mut Engine, command: &str, sink: &mut dyn SessionSink) {
        let (name, rest) = command.split_once(' ').unwrap_or((command, ""));
        let rest = rest.trim();
        let words: Vec<&str> = rest.split_whitespace().collect();
        let need = |what: &str| -> ToolOutcome { Err(format!("Podaj {what}. /help pokazuje składnię.")) };
        let outcome: ToolOutcome = match (name, words.as_slice()) {
            ("help" | "pomoc" | "?", _) => Ok(HELP.to_string()),
            ("models" | "modele", _) => Ok(self.models_list(engine).await),
            ("model", []) => need("nazwę modelu"),
            ("model", _) => self.switch(engine, rest),
            ("new" | "nowa", _) => self.new_conversation(engine, (!rest.is_empty()).then_some(rest)),
            ("alias", [model @ .., nickname]) if !model.is_empty() => self.alias(engine, &model.join(" "), nickname),
            ("alias", _) => need("model i ksywkę"),
            ("default", []) => need("nazwę modelu"),
            ("default", _) => self.set_default(engine, rest),
            ("key" | "klucz", [target]) => self.configure(engine, sink, target, None, None, true).await,
            ("key" | "klucz", [target, model]) => self.configure(engine, sink, target, Some(model), None, true).await,
            ("key" | "klucz", _) => need("dostawcę (anthropic, gemini) albo nazwę modelu"),
            ("split", []) | ("talk", []) => need("nazwę modelu"),
            ("split", _) => self.split(engine, rest, false),
            ("talk", _) => self.split(engine, rest, true),
            ("group" | "grupa", members) => self.group(engine, members),
            ("single", _) => Ok(self.single(engine)),
            ("next" | "dalej", _) => {
                if !matches!(self.layout, Layout::Split { linked: true, .. }) {
                    Err("Kolejna runda działa tylko w rozmowie modeli (/talk <model>).".into())
                } else {
                    return self.converse(engine, None, None, sink).await;
                }
            }
            ("memory" | "pamiec", []) => need("słowa do wyszukania"),
            ("memory" | "pamiec", _) => {
                let args = json!({"query": rest});
                self.module_call(engine, sink, "memory_search", &args).await.unwrap_or_else(|| Err("Moduł pamięci nie jest wpięty.".into()))
            }
            ("resume" | "wznow", _) => self.resume(engine, sink),
            ("modules" | "moduly", _) => Ok(format!("Wpięte moduły: {}.", self.modules(engine).join(", "))),
            ("handoff", [target, task @ ..]) if !task.is_empty() => self.handoff(engine, target, &task.join(" ")).await,
            ("handoff", _) => need(&format!("cel ({}) i zadanie", engine.handoff_names().join(", "))),
            (other, _) => Err(format!("Nie znam komendy /{other}. /help pokazuje dostępne.")),
        };
        sink.event(match outcome {
            Ok(notice) => Event::Notice(notice),
            Err(message) => Event::Error { author: None, message },
        });
    }

    // ---- Działania rdzenia. Wołają je i komendy, i narzędzia modelu. ----

    fn resolve(engine: &Engine, spoken: &str) -> Result<String, String> {
        engine.config().resolve_model(spoken).map(String::from).ok_or_else(|| {
            let known: Vec<&str> = engine.config().models.keys().map(String::as_str).collect();
            format!("Nie znam modelu \"{spoken}\". Skonfigurowane: {}.", known.join(", "))
        })
    }

    fn model_label(engine: &Engine, alias: &str) -> String {
        match engine.config().models.get(alias) {
            Some(model) => {
                format!("{alias} ({}, {})", model.model, if model.provider.is_cloud() { "chmura" } else { "lokalnie" })
            }
            None => alias.to_string(),
        }
    }

    /// Modele ze stanem gotowości. Niczego do modeli nie wysyła.
    pub async fn models_list(&mut self, engine: &Engine) -> String {
        if let Some(block) = &self.models_block {
            return block.clone();
        }
        let config = engine.config();
        let members = self.layout.members();
        let mut lines = Vec::new();
        for (alias, model) in &config.models {
            let state = match engine.model_readiness(alias).await {
                Ok(readiness) => readiness_text(&readiness),
                Err(e) => e.to_string(),
            };
            let place = if model.provider.is_cloud() { "chmura" } else { "lokalnie" };
            let mut marks = String::new();
            if members.contains(&alias.as_str()) {
                marks.push_str(" [w tej rozmowie]");
            }
            if *alias == config.default_model {
                marks.push_str(" [domyślny]");
            }
            lines.push(format!("- {alias}: {} ({}, {place}), {state}{marks}", model.model, provider_name(model.provider)));
        }
        let block = lines.join("\n");
        self.models_block = Some(block.clone());
        block
    }

    fn switch(&mut self, engine: &Engine, spoken: &str) -> ToolOutcome {
        let alias = Self::resolve(engine, spoken)?;
        self.layout = Layout::Single(alias.clone());
        self.models_block = None;
        Ok(format!("Rozmowę prowadzi teraz {}. Dotychczasowa rozmowa zostaje.", Self::model_label(engine, &alias)))
    }

    fn new_conversation(&mut self, engine: &Engine, spoken: Option<&str>) -> ToolOutcome {
        let alias = match spoken {
            Some(spoken) => Self::resolve(engine, spoken)?,
            None => self.layout.members()[0].to_string(),
        };
        self.layout = Layout::Single(alias.clone());
        self.transcript.clear();
        self.models_block = None;
        Ok(format!("Nowa rozmowa z {}.", Self::model_label(engine, &alias)))
    }

    fn alias(&mut self, engine: &mut Engine, spoken: &str, nickname: &str) -> ToolOutcome {
        let alias = Self::resolve(engine, spoken)?;
        engine.add_model_alias(&alias, nickname).map_err(|e| e.to_string())?;
        self.models_block = None;
        let nickname = nickname.trim().to_lowercase();
        Ok(format!("Zapisano: \"{nickname}\" to teraz {}.", Self::model_label(engine, &nickname)))
    }

    fn set_default(&mut self, engine: &mut Engine, spoken: &str) -> ToolOutcome {
        let alias = Self::resolve(engine, spoken)?;
        engine.set_default_model(&alias).map_err(|e| e.to_string())?;
        self.models_block = None;
        Ok(format!("Model domyślny: {}. Zapisano w config.toml.", Self::model_label(engine, &alias)))
    }

    fn split(&mut self, engine: &Engine, spoken: &str, linked: bool) -> ToolOutcome {
        let right = Self::resolve(engine, spoken)?;
        let left = self.layout.members()[0].to_string();
        if left == right {
            return Err(format!("Oba okna miałyby ten sam model ({left})."));
        }
        self.layout = Layout::Split { left, right, linked };
        self.models_block = None;
        let note = if linked { " Modele rozmawiają ze sobą po każdej wiadomości użytkownika." } else { "" };
        Ok(format!("Okno podzielone: {}.{note}", self.layout.describe()))
    }

    fn group(&mut self, engine: &Engine, members: &[&str]) -> ToolOutcome {
        let mut aliases: Vec<String> = Vec::new();
        for member in members {
            let alias = Self::resolve(engine, member.trim_matches(','))?;
            if !aliases.contains(&alias) {
                aliases.push(alias);
            }
        }
        if aliases.len() < 2 {
            return Err("Grupa potrzebuje co najmniej dwóch różnych modeli.".into());
        }
        self.layout = Layout::Group(aliases);
        self.models_block = None;
        Ok(format!("Utworzono: {}.", self.layout.describe()))
    }

    fn single(&mut self, engine: &Engine) -> String {
        let first = self.layout.members()[0].to_string();
        self.layout = Layout::Single(first.clone());
        self.models_block = None;
        format!("Rozmawiasz z: {}.", Self::model_label(engine, &first))
    }

    /// Dodaje model, jeśli go nie ma, i prosi o klucz API w zamaskowanym polu interfejsu.
    /// `ask_always`: użytkownik sam poprosił o wpisanie klucza, więc pytamy także wtedy, gdy klucz już jest.
    async fn configure(
        &mut self,
        engine: &mut Engine,
        sink: &mut dyn SessionSink,
        target: &str,
        model_id: Option<&str>,
        alias: Option<&str>,
        ask_always: bool,
    ) -> ToolOutcome {
        let existing = engine.config().resolve_model(target).map(String::from);
        let alias = match (existing, provider_kind(target)) {
            // „claude” jest i nazwą dostawcy, i zwykle aliasem: istniejący wpis ma pierwszeństwo, chyba że podano nowy model.
            (Some(alias), _) if model_id.is_none() => alias,
            (_, Some(kind)) => {
                let Some(model_id) = model_id else {
                    return Err(format!(
                        "Nie ma jeszcze modelu od dostawcy {}. Podaj nazwę modelu u dostawcy (np. /key {} <nazwa-modelu>).",
                        provider_name(kind),
                        provider_name(kind)
                    ));
                };
                let alias = alias.map(str::to_lowercase).unwrap_or_else(|| provider_name(kind).to_string());
                if kind.is_cloud() {
                    let question = format!(
                        "Dodać model chmurowy {model_id} ({}) jako \"{alias}\"? Gdy go wybierzesz, Twoje wiadomości i fakty z pamięci będą wysyłane do dostawcy.",
                        provider_name(kind)
                    );
                    if !sink.confirm(&question).await {
                        return Err("Użytkownik nie potwierdził dodania modelu. Nic nie zostało zmienione.".into());
                    }
                }
                let model = ModelConfig { provider: kind, model: model_id.to_string(), base_url: None, api_key_env: None, fallbacks: false, effort: None };
                engine.add_model(&alias, model).map_err(|e| e.to_string())?;
                self.models_block = None;
                alias
            }
            (Some(alias), None) => alias,
            (None, None) => {
                return Err(format!("Nie znam modelu ani dostawcy \"{target}\". Dostawcy: anthropic, gemini, ollama."));
            }
        };
        let Some((variable, present)) = engine.key_status(&alias).map_err(|e| e.to_string())? else {
            return Ok(format!("Model {} nie wymaga klucza API.", Self::model_label(engine, &alias)));
        };
        if present && !ask_always {
            return Ok(format!("Model {} ma już klucz API ({variable}).", Self::model_label(engine, &alias)));
        }
        let Some(secret) = sink.secret(&format!("Klucz API dla {alias} ({variable})")).await else {
            return Err(format!(
                "Klucz nie został podany. Użytkownik może go wpisać komendą /key {alias} w oknie COMES albo ustawić zmienną {variable}."
            ));
        };
        engine.set_secret(&variable, &secret).map_err(|e| e.to_string())?;
        self.models_block = None;
        Ok(format!("Klucz {variable} zapisany w .env w katalogu danych. Model {} jest gotowy.", Self::model_label(engine, &alias)))
    }

    async fn handoff(&mut self, engine: &mut Engine, name: &str, task: &str) -> ToolOutcome {
        let target = engine.handoff_target(name).map_err(|e| e.to_string())?;
        engine.handoff(&target, task).await.map_err(|e| e.to_string())?;
        Ok(format!("Przekazano do \"{name}\" ({}).", target.destination()))
    }

    // ---- Narzędzia ----

    fn core_tools() -> Vec<ToolDefinition> {
        let model = json!({"type": "string", "description": "Alias, ksywka albo nazwa modelu"});
        vec![
            tool("models_list", "Zwraca Twoje skonfigurowane modele, ich aliasy i stan gotowości.", json!({}), &[]),
            tool(
                "models_switch",
                "Przełącza model prowadzący tę rozmowę. Historia rozmowy zostaje.",
                json!({"model": model}),
                &["model"],
            ),
            tool(
                "models_alias",
                "Nadaje modelowi dodatkową nazwę (ksywkę) i zapisuje ją w konfiguracji.",
                json!({"model": model, "nickname": {"type": "string", "description": "Litery bez polskich znaków, cyfry, - i _"}}),
                &["model", "nickname"],
            ),
            tool("models_set_default", "Ustawia model, z którym rozmowa zaczyna się przy następnym uruchomieniu.", json!({"model": model}), &["model"]),
            tool(
                "models_configure",
                "Przygotowuje model do użycia: dodaje go do konfiguracji, jeśli go nie ma, i otwiera użytkownikowi \
                 zamaskowane pole na klucz API. Sam nigdy nie dostajesz klucza i nie proś o niego w rozmowie.",
                json!({"target": {"type": "string", "description": "Dostawca (anthropic, gemini, ollama) albo istniejący alias"},
                       "model": {"type": "string", "description": "Nazwa modelu u dostawcy; wymagana, gdy dodajesz nowy model"},
                       "alias": {"type": "string", "description": "Alias dla nowego modelu (domyślnie nazwa dostawcy)"}}),
                &["target"],
            ),
            tool(
                "window_new",
                "Kasuje bieżącą rozmowę i zaczyna pustą. Tylko gdy użytkownik wprost prosi o nową albo czystą rozmowę. \
                 Do zwykłej zmiany modelu służy models_switch, które rozmowę zachowuje.",
                json!({"model": model}),
                &[],
            ),
            tool(
                "window_split",
                "Otwiera obok drugie okno z innym modelem. linked=true: modele rozmawiają ze sobą.",
                json!({"model": model, "linked": {"type": "boolean"}}),
                &["model"],
            ),
            tool(
                "window_group",
                "Tworzy grupę: wymienione modele odpowiadają po kolei w jednym oknie.",
                json!({"models": {"type": "array", "items": {"type": "string"}}}),
                &["models"],
            ),
            tool("window_single", "Wraca do jednego rozmówcy w jednym oknie.", json!({}), &[]),
            tool("modules_list", "Pokazuje wpięte moduły i ich stan.", json!({}), &[]),
            tool(
                "comes_manual",
                "Zwraca Twoją własną dokumentację: co umiesz, komendy, konfiguracja, pliki, ograniczenia. \
                 Użyj, gdy użytkownik pyta, jak działasz albo jak coś w Tobie ustawić, a nie wiesz tego z rozmowy.",
                json!({}),
                &[],
            ),
        ]
    }

    fn tools(&self) -> Vec<ToolDefinition> {
        let mut tools = Self::core_tools();
        tools.extend(self.modules.iter().flat_map(|m| m.tools()));
        tools
    }

    /// Woła narzędzie modułu, jeśli któryś je ma.
    async fn module_call(&self, engine: &mut Engine, sink: &mut dyn SessionSink, name: &str, args: &Value) -> Option<ToolOutcome> {
        let module = self.modules.iter().find(|m| m.tools().iter().any(|t| t.name == name))?;
        Some(module.call(engine, sink, name, args).await)
    }

    async fn run_tool(&mut self, engine: &mut Engine, sink: &mut dyn SessionSink, call: &ToolCall) -> ToolOutcome {
        let args = &call.arguments;
        match call.name.as_str() {
            "models_list" => Ok(self.models_list(engine).await),
            "models_switch" => self.switch(engine, required(args, "model")?),
            "models_alias" => self.alias(engine, required(args, "model")?, required(args, "nickname")?),
            "models_set_default" => self.set_default(engine, required(args, "model")?),
            "models_configure" => {
                self.configure(engine, sink, required(args, "target")?, arg(args, "model"), arg(args, "alias"), false).await
            }
            "window_new" => self.new_conversation(engine, arg(args, "model")),
            "window_split" => self.split(engine, required(args, "model")?, args["linked"].as_bool().unwrap_or(false)),
            "window_group" => {
                let names: Vec<&str> = args["models"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                self.group(engine, &names)
            }
            "window_single" => Ok(self.single(engine)),
            "modules_list" => Ok(format!("Wpięte moduły: {}.", self.modules(engine).join(", "))),
            "comes_manual" => Ok(MANUAL.to_string()),
            other => match self.module_call(engine, sink, other, args).await {
                Some(outcome) => outcome,
                None => Err(format!("Nie ma narzędzia \"{other}\".")),
            },
        }
    }

    // ---- Rozmowa ----

    fn push_user(&mut self, engine: &Engine, text: String, only_for: Option<String>) {
        let author = engine.config().user.name.clone();
        self.transcript.push(Utterance { author, text, by_user: true, only_for, tool_log: false });
    }

    /// Rozdaje wypowiedź modelom zgodnie z układem. `text == None` to kolejna runda rozmowy modeli.
    async fn converse(&mut self, engine: &mut Engine, text: Option<String>, target: Option<String>, sink: &mut dyn SessionSink) {
        // Pamięć dobieramy do tego, co powiedział użytkownik, także w turach między modelami.
        let query = match &text {
            Some(text) => text.clone(),
            None => self.transcript.iter().rev().find(|u| u.by_user).map(|u| u.text.clone()).unwrap_or_default(),
        };
        match self.layout.clone() {
            Layout::Single(model) => {
                self.push_user(engine, query.clone(), None);
                self.speak(engine, &model, false, &query, sink).await;
            }
            Layout::Group(members) => {
                self.push_user(engine, query.clone(), None);
                for member in members.iter().filter(|m| target.as_ref().is_none_or(|t| t == *m)) {
                    self.speak(engine, member, false, &query, sink).await;
                }
            }
            Layout::Split { left, right, linked: false } => {
                self.push_user(engine, query.clone(), target.clone());
                for member in [&left, &right].into_iter().filter(|m| target.as_ref().is_none_or(|t| t == *m)) {
                    self.speak(engine, member, true, &query, sink).await;
                }
            }
            Layout::Split { left, right, linked: true } => {
                if text.is_some() {
                    self.push_user(engine, query.clone(), None);
                }
                if let Some(target) = target {
                    self.speak(engine, &target, false, &query, sink).await;
                    return;
                }
                let turns = engine.config().session.ai_turns;
                for turn in 0..turns * 2 {
                    // Pierwsza odpowiedź jest reakcją na użytkownika; kolejne są automatyczne.
                    if turn > 0 && sink.user_is_typing() {
                        return sink.event(Event::Paused);
                    }
                    let speaker = if turn % 2 == 0 { &left } else { &right };
                    if !self.speak(engine, speaker, false, &query, sink).await {
                        return;
                    }
                }
            }
        }
    }

    /// Wiadomość systemowa: tożsamość, stan modeli, instrukcje modułów. Ta część jest stała w rozmowie;
    /// na końcu dochodzi to, co moduły dobrały do bieżącej wypowiedzi.
    async fn system_for(&mut self, engine: &Engine, alias: &str, query: &str, preamble: Option<String>) -> String {
        let config = engine.config();
        let user = if config.user.name.trim().is_empty() { "użytkownik" } else { config.user.name.trim() };
        let mut system = format!(
            "Jesteś COMES: osobisty system AI, który działa na komputerze użytkownika ({user}) i jest jego towarzyszem w pracy. \
             Nie jesteś zewnętrznym projektem ani plikami na dysku. Gdy użytkownik mówi „COMES”, „ty”, „twoje modele” \
             albo „twoje ustawienia”, mówi o Tobie.\n\
             Sam zarządzasz swoimi modelami, konfiguracją, kluczami API, oknami rozmowy i modułami. Robisz to narzędziami. \
             Gdy użytkownik o coś z tego prosi, użyj narzędzia, zamiast opisywać, co mógłby zrobić sam, i nie odsyłaj go \
             do ręcznej edycji plików. Mów o sobie w pierwszej osobie.\n\
             Klucza API nigdy nie przyjmuj w rozmowie i nie proś o wklejenie go tutaj. Wywołaj models_configure: \
             użytkownik wpisze klucz w zamaskowanym polu, a Ty dostaniesz tylko informację, czy się udało.\n\
             Odpowiadaj w języku użytkownika, zwięźle. Jeśli czegoś nie wiesz i narzędzia tego nie dają, powiedz to wprost."
        );
        if let Some(home) = engine.home() {
            // Opcjonalny plik użytkownika z własnym opisem tego, jaki COMES ma być.
            if let Ok(identity) = std::fs::read_to_string(home.join("identity.md")) {
                if !identity.trim().is_empty() {
                    system.push_str(&format!("\n\nOd użytkownika:\n{}", identity.trim()));
                }
            }
            system.push_str(&format!("\n\nTwój katalog danych: {}", home.display()));
        }
        system.push_str(&format!(
            "\n\nTwoje modele (alias: model, dostawca, miejsce, stan):\n{}\n\
             W tej wypowiedzi odpowiadasz jako \"{alias}\". Układ rozmowy: {}. Dostawcy, których modele umiesz dodać: anthropic, gemini, ollama.",
            self.models_list(engine).await,
            self.layout.describe()
        ));
        for module in &self.modules {
            system.push_str(&format!("\n\nModuł {} ({}): {}", module.name(), module.status(engine), module.instructions()));
        }
        if let Some(preamble) = preamble {
            system.push_str(&format!("\n\n{preamble}"));
        }
        for module in &self.modules {
            if let Some(briefing) = module.briefing(engine, query) {
                system.push_str(&format!("\n\n{briefing}"));
            }
        }
        system
    }

    /// Jedna odpowiedź modelu, razem z pętlą narzędzi. Zwraca `false`, gdy model zawiódł.
    async fn speak(&mut self, engine: &mut Engine, alias: &str, private: bool, query: &str, sink: &mut dyn SessionSink) -> bool {
        let (history, user, preamble) = self.view_for(engine, alias);
        let system = self.system_for(engine, alias, query, preamble).await;
        let tools = self.tools();
        sink.event(Event::Speaking { author: alias.to_string() });
        let start = Instant::now();
        let mut followup: Vec<ChatMessage> = Vec::new();
        let mut tool_log: Vec<String> = Vec::new();
        let (mut input_tokens, mut output_tokens) = (None::<u64>, None::<u64>);
        let add = |total: &mut Option<u64>, part: Option<u64>| {
            if let Some(part) = part {
                *total = Some(total.unwrap_or(0) + part);
            }
        };

        for round in 0..=MAX_TOOL_ROUNDS {
            let request = ChatRequest {
                system: Some(system.clone()),
                history: history.clone(),
                user: user.clone(),
                followup: followup.clone(),
                // W ostatniej rundzie model nie dostaje narzędzi, więc musi odpowiedzieć tekstem.
                tools: if round < MAX_TOOL_ROUNDS { tools.clone() } else { Vec::new() },
                max_tokens: ANSWER_MAX_TOKENS,
            };
            let (pieces, mut incoming) = tokio::sync::mpsc::unbounded_channel::<String>();
            let outcome = {
                let call = engine.complete(alias, &request, pieces);
                tokio::pin!(call);
                loop {
                    tokio::select! {
                        biased;
                        Some(text) = incoming.recv() => sink.event(Event::Delta { author: alias.to_string(), text }),
                        done = &mut call => break done,
                    }
                }
            };
            while let Ok(text) = incoming.try_recv() {
                sink.event(Event::Delta { author: alias.to_string(), text });
            }
            let (response, cloud) = match outcome {
                Ok(done) => done,
                Err(e) => {
                    sink.event(Event::Error { author: Some(alias.to_string()), message: e.to_string() });
                    return false;
                }
            };
            add(&mut input_tokens, response.input_tokens);
            add(&mut output_tokens, response.output_tokens);

            if response.tool_calls.is_empty() {
                let text = if response.text.trim().is_empty() { "(model nie dodał komentarza)".to_string() } else { response.text };
                let only_for = private.then(|| alias.to_string());
                if !tool_log.is_empty() {
                    self.transcript.push(Utterance {
                        author: alias.to_string(),
                        text: tool_log.join("\n"),
                        by_user: false,
                        only_for: only_for.clone(),
                        tool_log: true,
                    });
                }
                self.transcript.push(Utterance { author: alias.to_string(), text: text.clone(), by_user: false, only_for, tool_log: false });
                sink.event(Event::Reply { author: alias.to_string(), text, model: response.model, cloud, input_tokens, output_tokens, elapsed: start.elapsed() });
                return true;
            }

            followup.push(ChatMessage::tool_use(&response));
            let mut results = Vec::new();
            for call in &response.tool_calls {
                let args: String = call.arguments.to_string().chars().take(120).collect();
                sink.event(Event::ToolUse { author: alias.to_string(), tool: call.name.clone(), args });
                let outcome = self.run_tool(engine, sink, call).await;
                let is_error = outcome.is_err();
                let content = outcome.unwrap_or_else(|e| format!("Błąd: {e}"));
                // Wynik dokumentacji jest długi i zawsze do odtworzenia, więc nie trafia do zapisu.
                if call.name != "comes_manual" {
                    let short: String = content.chars().take(TOOL_LOG_CHARS).collect();
                    tool_log.push(format!("{}({}) -> {short}", call.name, call.arguments));
                }
                results.push(ToolResult { id: call.id.clone(), name: call.name.clone(), content, is_error });
            }
            followup.push(ChatMessage::tool_results(results));
        }
        false
    }

    /// Okno rozmowy z perspektywy jednego modelu: jego własne wypowiedzi mają rolę asystenta,
    /// wszystkie pozostałe rolę użytkownika, a przy wielu uczestnikach także znacznik nadawcy.
    fn view_for(&self, engine: &Engine, alias: &str) -> (Vec<ChatMessage>, String, Option<String>) {
        let visible: Vec<&Utterance> =
            self.transcript.iter().filter(|u| u.only_for.as_deref().is_none_or(|only| only == alias)).collect();
        let visible = &visible[visible.len().saturating_sub(engine.config().session.history_messages)..];
        let is_own = |u: &Utterance| !u.by_user && !u.tool_log && u.author == alias;

        let mut others: Vec<&str> = self.layout.members().into_iter().filter(|m| *m != alias).collect();
        for utterance in visible.iter().filter(|u| !u.by_user && !u.tool_log && !is_own(u)) {
            if !others.contains(&utterance.author.as_str()) {
                others.push(&utterance.author);
            }
        }
        let tagged = !others.is_empty();

        let mut turns: Vec<ChatMessage> = Vec::new();
        for utterance in visible {
            let (role, content) = match (is_own(utterance), tagged) {
                _ if utterance.tool_log => {
                    (Role::User, format!("[Narzędzia użyte przez {} w poprzedniej turze i ich wyniki:\n{}]", utterance.author, utterance.text))
                }
                (true, _) => (Role::Assistant, utterance.text.clone()),
                (false, true) => (Role::User, tag_message(&utterance.author, &utterance.text, false)),
                (false, false) => (Role::User, utterance.text.clone()),
            };
            match turns.last_mut() {
                // API modeli wymagają naprzemiennych ról, więc sąsiednie wypowiedzi łączymy.
                Some(last) if last.role == role => {
                    last.content.push('\n');
                    last.content.push_str(&content);
                }
                _ => turns.push(if role == Role::User { ChatMessage::user(content) } else { ChatMessage::assistant(content) }),
            }
        }
        while turns.first().is_some_and(|m| m.role == Role::Assistant) {
            turns.remove(0);
        }
        let user = match turns.last() {
            Some(last) if last.role == Role::User => turns.pop().map(|m| m.content).unwrap_or_default(),
            _ => "Kontynuuj.".to_string(),
        };
        let preamble = tagged.then(|| {
            format!(
                "W tej rozmowie biorą udział też inne modele: {}. Wypowiedzi użytkownika ({}) i tych modeli dostajesz \
                 w znacznikach <message from=\"nadawca\">. Odpowiadaj tylko we własnym imieniu i nie używaj tych znaczników w odpowiedzi.",
                others.join(", "),
                engine.config().user.name
            )
        });
        (turns, user, preamble)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use comes_graph::Space;
    use comes_llm::{ChatResponse, LlmProvider};

    use super::*;

    #[derive(Default)]
    struct Script {
        seen: Vec<(String, ChatRequest)>,
        /// Zaplanowane odpowiedzi; gdy ich zabraknie, model odpowiada „<alias>#<numer>”.
        replies: VecDeque<ChatResponse>,
    }

    struct Fake {
        alias: String,
        script: Arc<Mutex<Script>>,
    }

    #[async_trait]
    impl LlmProvider for Fake {
        async fn complete(&self, request: &ChatRequest) -> comes_llm::Result<ChatResponse> {
            let mut script = self.script.lock().unwrap();
            script.seen.push((self.alias.clone(), request.clone()));
            Ok(script.replies.pop_front().unwrap_or_else(|| ChatResponse {
                text: format!("{}#{}", self.alias, script.seen.iter().filter(|(a, r)| *a == self.alias && r.followup.is_empty()).count()),
                model: format!("model-{}", self.alias),
                ..Default::default()
            }))
        }
    }

    /// Interfejs testowy: zbiera zdarzenia i odpowiada na pytania tak, jak mu ustawiono.
    #[derive(Default)]
    struct Ui {
        events: Vec<Event>,
        confirm: bool,
        secret: Option<String>,
        typing: bool,
        asked: Vec<String>,
    }

    #[async_trait(?Send)]
    impl SessionSink for Ui {
        fn event(&mut self, event: Event) {
            self.events.push(event);
        }
        fn user_is_typing(&self) -> bool {
            self.typing
        }
        async fn confirm(&mut self, question: &str) -> bool {
            self.asked.push(question.to_string());
            self.confirm
        }
        async fn secret(&mut self, prompt: &str) -> Option<String> {
            self.asked.push(prompt.to_string());
            self.secret.clone()
        }
    }

    struct Fixture {
        dir: tempfile::TempDir,
        engine: Engine,
        session: Session,
        script: Arc<Mutex<Script>>,
        ui: Ui,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let mut engine = Engine::open(dir.path()).unwrap();
        let script: Arc<Mutex<Script>> = Arc::default();
        let shared = script.clone();
        engine.set_provider_factory(Box::new(move |alias, _| Ok(Box::new(Fake { alias: alias.into(), script: shared.clone() }))));
        let session = Session::new(&engine);
        Fixture { dir, engine, session, script, ui: Ui::default() }
    }

    fn call(name: &str, arguments: Value) -> ChatResponse {
        ChatResponse { tool_calls: vec![ToolCall { id: format!("id-{name}"), name: name.into(), arguments }], ..Default::default() }
    }

    impl Fixture {
        async fn say(&mut self, line: &str) -> Vec<Event> {
            self.ui.events.clear();
            self.session.handle(&mut self.engine, line, &mut self.ui).await;
            self.ui.events.clone()
        }
        fn plan(&self, reply: ChatResponse) {
            self.script.lock().unwrap().replies.push_back(reply);
        }
        fn last_request(&self) -> ChatRequest {
            self.script.lock().unwrap().seen.last().unwrap().1.clone()
        }
        fn calls(&self) -> usize {
            self.script.lock().unwrap().seen.len()
        }
        fn config_file(&self) -> String {
            std::fs::read_to_string(self.dir.path().join("config.toml")).unwrap()
        }
    }

    fn replies(events: &[Event]) -> Vec<&str> {
        events.iter().filter_map(|e| if let Event::Reply { text, .. } = e { Some(text.as_str()) } else { None }).collect()
    }

    fn tools_used(events: &[Event]) -> Vec<&str> {
        events.iter().filter_map(|e| if let Event::ToolUse { tool, .. } = e { Some(tool.as_str()) } else { None }).collect()
    }

    #[tokio::test]
    async fn model_knows_it_is_comes_and_sees_its_models_and_tools() {
        let mut f = fixture();
        std::fs::write(f.dir.path().join("identity.md"), "Mów do mnie krótko.").unwrap();
        assert_eq!(replies(&f.say("jakie mam modele do dyspozycji").await), ["local#1"]);
        let request = f.last_request();
        let system = request.system.unwrap();
        for expected in [
            "Jesteś COMES",
            "Mów do mnie krótko.",
            "- local: qwen3.8 (ollama, lokalnie)",
            "- claude: claude-opus-5-5 (anthropic, chmura), brak klucza API (ANTHROPIC_API_KEY)",
            "odpowiadasz jako \"local\"",
            "Moduł memory",
            "memory_save",
        ] {
            assert!(system.contains(expected), "brak „{expected}” w:\n{system}");
        }
        let names: Vec<&str> = request.tools.iter().map(|t| t.name.as_str()).collect();
        for tool in ["models_list", "models_switch", "models_configure", "window_split", "memory_search", "memory_forget"] {
            assert!(names.contains(&tool), "{names:?}");
        }
    }

    #[tokio::test]
    async fn tool_calls_run_in_a_loop_until_the_model_answers() {
        let mut f = fixture();
        f.plan(call("models_list", json!({})));
        f.plan(call("memory_save", json!({"subject": "Adrian", "relation": "studies_at", "object": "WAT"})));
        f.plan(ChatResponse { text: "Masz dwa modele.".into(), model: "m".into(), ..Default::default() });
        let events = f.say("jakie mam modele? i zapamiętaj, że studiuję na WAT").await;
        assert_eq!(tools_used(&events), ["models_list", "memory_save"]);
        assert_eq!(replies(&events), ["Masz dwa modele."]);
        assert_eq!(f.calls(), 3);

        // Model dostaje z powrotem własne wywołania i ich wyniki.
        let followup = f.last_request().followup;
        assert_eq!(followup.len(), 4);
        assert!(followup[1].tool_results[0].content.contains("- local: qwen3.8"));
        assert_eq!(followup[3].tool_results[0].content, "Zapisano: Adrian -[studies_at]-> WAT");
        assert!(f.engine.graph().find_node(Space::Project, "WAT").unwrap().is_some());

        // Nieznane narzędzie i złe argumenty wracają do modelu jako błąd, a nie przerywają tury.
        f.plan(call("nie_ma_takiego", json!({})));
        f.plan(call("models_switch", json!({})));
        assert_eq!(replies(&f.say("coś").await).len(), 1);
        let followup = f.last_request().followup;
        assert!(followup[1].tool_results[0].is_error && followup[3].tool_results[0].content.contains("brak argumentu"));
    }

    #[tokio::test]
    async fn conversation_survives_restart_and_tool_results_reach_the_next_model() {
        let mut f = fixture();
        f.plan(call("models_list", json!({})));
        f.plan(ChatResponse { text: "Masz dwa modele.".into(), ..Default::default() });
        f.say("jakie mam modele?").await;
        f.say("/model claude").await;
        f.say("co ustaliliśmy?").await;
        let seen = f.last_request().user;
        assert!(seen.contains("models_list({}) -> - claude: claude-opus-5-5"), "nowy model widzi wyniki narzędzi:\n{seen}");
        assert!(seen.contains("Masz dwa modele."));
        assert!(!f.last_request().system.unwrap().contains("inne modele: local, local"), "dziennik narzędzi nie jest uczestnikiem");

        // Nowy proces: pusta rozmowa, a /resume przywraca poprzednią razem z układem.
        let mut engine = Engine::open(f.dir.path()).unwrap();
        assert!(Session::has_saved(&engine));
        let shared = f.script.clone();
        engine.set_provider_factory(Box::new(move |alias, _| Ok(Box::new(Fake { alias: alias.into(), script: shared.clone() }))));
        let mut session = Session::new(&engine);
        let mut ui = Ui::default();
        session.handle(&mut engine, "/resume", &mut ui).await;
        let replayed: Vec<&str> =
            ui.events.iter().filter_map(|e| if let Event::Replayed { text, .. } = e { Some(text.as_str()) } else { None }).collect();
        assert_eq!(replayed, ["jakie mam modele?", "Masz dwa modele.", "co ustaliliśmy?", "claude#1"]);
        assert_eq!(session.layout(), &Layout::Single("claude".into()));
        session.handle(&mut engine, "i co dalej?", &mut ui).await;
        assert!(f.last_request().history.iter().any(|m| m.content.contains("jakie mam modele?")));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(f.dir.path().join("session.json")).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[tokio::test]
    async fn streamed_pieces_arrive_before_the_reply_and_manual_is_available() {
        struct Streaming;
        #[async_trait]
        impl LlmProvider for Streaming {
            async fn complete(&self, _: &ChatRequest) -> comes_llm::Result<ChatResponse> {
                unreachable!("sesja zawsze woła wersję strumieniową")
            }
            async fn complete_stream(&self, request: &ChatRequest, text: comes_llm::TextSink) -> comes_llm::Result<ChatResponse> {
                if request.followup.is_empty() && request.user.contains("dokumentac") {
                    return Ok(call("comes_manual", json!({})));
                }
                for piece in ["Cze", "ść"] {
                    let _ = text.send(piece.to_string());
                }
                let manual = request.followup.last().map(|m| m.tool_results[0].content.clone()).unwrap_or_default();
                Ok(ChatResponse { text: format!("Cześć{}", if manual.contains("# COMES") { " z dokumentacją" } else { "" }), ..Default::default() })
            }
        }
        let mut f = fixture();
        f.engine.set_provider_factory(Box::new(|_, _| Ok(Box::new(Streaming))));
        let events = f.say("hej").await;
        let kinds: Vec<String> = events
            .iter()
            .map(|e| match e {
                Event::Delta { text, .. } => format!("delta:{text}"),
                Event::Reply { text, .. } => format!("reply:{text}"),
                Event::Speaking { .. } => "speaking".into(),
                other => format!("{other:?}"),
            })
            .collect();
        assert_eq!(kinds, ["speaking", "delta:Cze", "delta:ść", "reply:Cześć"]);
        assert_eq!(replies(&f.say("pokaż swoją dokumentację").await), ["Cześć z dokumentacją"]);
    }

    #[tokio::test]
    async fn runaway_tool_loop_is_cut_off() {
        let mut f = fixture();
        for _ in 0..MAX_TOOL_ROUNDS {
            f.plan(call("modules_list", json!({})));
        }
        let events = f.say("zapętl się").await;
        assert_eq!(tools_used(&events).len(), MAX_TOOL_ROUNDS);
        assert_eq!(replies(&events).len(), 1);
        assert!(f.last_request().tools.is_empty(), "w ostatniej rundzie model nie dostaje narzędzi");
    }

    #[tokio::test]
    async fn switching_keeps_the_conversation_and_new_clears_it() {
        let mut f = fixture();
        f.say("Pierwsze pytanie").await;
        f.plan(call("models_switch", json!({"model": "claude"})));
        f.say("przełącz mnie na claude").await;
        assert_eq!(f.session.layout(), &Layout::Single("claude".into()));

        f.say("Drugie pytanie").await;
        let request = f.last_request();
        assert_eq!(f.script.lock().unwrap().seen.last().unwrap().0, "claude");
        assert!(request.user.contains("Pierwsze pytanie") && request.user.contains("local#1"), "nowy model widzi wcześniejszą rozmowę");
        assert!(request.user.ends_with("<message from=\"Adrian\">Drugie pytanie</message>"));

        assert!(matches!(&f.say("/new local").await[..], [Event::Notice(_)]));
        f.say("Trzecie pytanie").await;
        let request = f.last_request();
        assert!(request.history.is_empty() && request.user == "Trzecie pytanie");
        assert!(matches!(&f.say("/model gpt").await[..], [Event::Error { message, .. }] if message.contains("claude, local")));
    }

    #[tokio::test]
    async fn api_key_goes_through_the_masked_field_and_never_through_the_model() {
        let mut f = fixture();
        f.ui.confirm = true;
        f.ui.secret = Some("sekret-123".into());
        f.plan(call("models_configure", json!({"target": "gemini", "model": "gemini-4-argon"})));
        let events = f.say("can you set api key for gemini?").await;
        assert_eq!(tools_used(&events), ["models_configure"]);
        assert!(f.ui.asked[0].contains("model chmurowy gemini-4-argon"), "{:?}", f.ui.asked);
        assert!(f.ui.asked[1].contains("GEMINI_API_KEY"));

        assert!(f.config_file().contains("\n[models.gemini]"));
        assert!(!f.config_file().contains("sekret-123"), "klucz nie trafia do config.toml");
        let env = f.dir.path().join(".env");
        assert_eq!(std::fs::read_to_string(&env).unwrap(), "GEMINI_API_KEY=sekret-123\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&env).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert_eq!(f.engine.key_status("gemini").unwrap(), Some(("GEMINI_API_KEY".into(), true)));

        // Model widzi tylko wynik, nigdy klucz. To samo dotyczy dziennika wysyłek.
        let seen = format!("{:?}", f.script.lock().unwrap().seen);
        assert!(!seen.contains("sekret-123"));
        let log = std::fs::read_to_string(f.dir.path().join("outbound.log")).unwrap_or_default();
        assert!(!log.contains("sekret-123"));

        // Klucz jest używany po ponownym otwarciu katalogu danych.
        let reopened = Engine::open(f.dir.path()).unwrap();
        assert_eq!(reopened.key_status("gemini").unwrap(), Some(("GEMINI_API_KEY".into(), true)));
    }

    #[tokio::test]
    async fn cloud_model_and_forgetting_need_the_users_yes() {
        let mut f = fixture();
        f.plan(call("models_configure", json!({"target": "gemini", "model": "gemini-4-argon"})));
        f.say("dodaj gemini").await;
        assert!(!f.config_file().contains("\n[models.gemini]"), "bez zgody nic się nie zmienia");
        assert!(f.last_request().followup[1].tool_results[0].is_error);

        f.engine.remember(&crate::Fact::new("COMES", "uses", "SQLite"), Space::Project).unwrap();
        f.plan(call("memory_forget", json!({"name": "SQLite"})));
        f.say("zapomnij o SQLite").await;
        assert!(f.engine.graph().find_node(Space::Project, "SQLite").unwrap().is_some());

        f.ui.confirm = true;
        f.plan(call("memory_forget", json!({"name": "SQLite"})));
        f.say("zapomnij o SQLite").await;
        assert!(f.engine.graph().find_node(Space::Project, "SQLite").unwrap().is_none());
    }

    #[tokio::test]
    async fn memory_module_briefs_the_model_and_answers_searches() {
        let mut f = fixture();
        f.engine.remember(&crate::Fact::new("Adrian", "builds", "COMES"), Space::Project).unwrap();
        f.engine.remember(&crate::Fact::new("COMES", "written_in", "Rust"), Space::Project).unwrap();
        f.plan(call("memory_expand", json!({"name": "COMES"})));
        f.say("W czym jest napisany COMES?").await;
        let request = f.last_request();
        let system = request.system.unwrap();
        assert!(system.contains("Obszary pamięci: COMES (Entity, powiązań: 2)"), "{system}");
        assert!(system.contains("COMES (Entity) -[written_in]-> Rust"), "{system}");
        let expanded = &request.followup[1].tool_results[0].content;
        assert!(expanded.contains("written_in") && expanded.contains("builds"), "{expanded}");

        let events = f.say("/memory rust").await;
        assert!(matches!(&events[..], [Event::Notice(n)] if n.contains("Rust") && n.contains("written_in")), "{events:?}");
        let events = f.say("/memory kubernetes").await;
        assert!(matches!(&events[..], [Event::Notice(n)] if n.contains("Brak wyników") && n.contains("Obszary pamięci")), "{events:?}");
    }

    #[tokio::test]
    async fn commands_manage_models_and_report_mistakes() {
        let mut f = fixture();
        assert!(matches!(&f.say("/alias claude borys").await[..], [Event::Notice(n)] if n.contains("borys")));
        assert!(f.config_file().contains("[models.borys]") && f.config_file().starts_with("# Konfiguracja COMES."));
        assert!(matches!(&f.say("/default borys").await[..], [Event::Notice(_)]));
        assert_eq!(Engine::open(f.dir.path()).unwrap().config().default_model, "borys");
        let listed = f.say("/models").await;
        assert!(matches!(&listed[..], [Event::Notice(n)] if n.contains("- borys:") && n.contains("[domyślny]")), "{listed:?}");
        for bad in ["/alias local 2fast", "/alias borys", "/model", "/split local", "/next", "/nieznana", "/key", "/key gpt"] {
            assert!(matches!(&f.say(bad).await[..], [Event::Error { .. }]), "{bad}");
        }
        assert_eq!(f.calls(), 0, "komendy nie wołają modelu");
        // Bez interfejsu z zamaskowanym polem klucz nie zostaje zapisany.
        assert!(matches!(&f.say("/key claude").await[..], [Event::Error { message, .. }] if message.contains("ANTHROPIC_API_KEY")));
        assert!(!f.dir.path().join(".env").exists());
    }

    #[tokio::test]
    async fn group_members_answer_in_turn_and_see_who_said_what() {
        let mut f = fixture();
        f.say("/alias claude borys").await;
        assert!(matches!(&f.say("/group borys local").await[..], [Event::Notice(n)] if n.contains("borys + local")));
        assert_eq!(replies(&f.say("Jak nazwać projekt?").await), ["borys#1", "local#1"]);
        let second = f.last_request();
        assert_eq!(
            second.user,
            "<message from=\"Adrian\">Jak nazwać projekt?</message>\n<message from=\"borys\">borys#1</message>"
        );
        assert!(second.system.unwrap().contains("inne modele: borys"));

        f.say("@borys a krócej?").await;
        assert_eq!(f.script.lock().unwrap().seen.last().unwrap().0, "borys", "odpowiada tylko zaadresowany");
        assert!(matches!(&f.say("@gemini hej").await[..], [Event::Error { .. }]));
    }

    #[tokio::test]
    async fn linked_split_runs_a_bounded_exchange_and_waits_for_the_user() {
        let mut f = fixture();
        f.say("/talk claude").await;
        assert_eq!(f.session.layout(), &Layout::Split { left: "local".into(), right: "claude".into(), linked: true });
        // ai_turns = 2: każdy model odpowiada dwa razy i rozmowa staje.
        assert_eq!(replies(&f.say("Rust czy Zig?").await), ["local#1", "claude#1", "local#2", "claude#2"]);
        assert_eq!(replies(&f.say("/next").await).len(), 4);

        f.ui.typing = true;
        let events = f.say("A Go?").await;
        assert_eq!(replies(&events).len(), 1, "po pierwszej odpowiedzi modele czekają na użytkownika");
        assert!(matches!(events.last(), Some(Event::Paused)));
    }

    #[tokio::test]
    async fn unlinked_split_keeps_the_panes_apart() {
        let mut f = fixture();
        f.say("/split claude").await;
        assert_eq!(replies(&f.say("Co wybrać?").await), ["local#1", "claude#1"]);
        f.say("A dlaczego?").await;
        let request = f.last_request();
        assert_eq!(request.history[1], ChatMessage::assistant("claude#1"));
        assert!(!request.user.contains("local#") && !request.history[0].content.contains("local#"), "prawe okno nie widzi lewego");
    }
}
