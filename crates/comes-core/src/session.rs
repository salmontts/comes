//! Otwarta rozmowa: kto odpowiada, co widzi, jakie ma narzędzia.
//!
//! Model sam decyduje, co zrobić ze zdaniem użytkownika: dostaje tożsamość COMES, stan modeli,
//! instrukcje włączonych wtyczek i narzędzia, które może wołać w pętli. Sesja niczego nie zgaduje
//! z treści zdania. Jawne są tylko `/komendy`.
//!
//! Sesja nie zna interfejsu. Zdarzenia oddaje przez [`SessionSink`], więc ten sam kod obsługuje
//! okno TUI, tryb liniowy i testy.

use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use comes_graph::SessionInfo;
use comes_llm::{ChatMessage, ChatRequest, ModelConfig, ProviderKind, Readiness, Role, ToolCall, ToolDefinition, ToolResult};
use comes_system1::sanitize;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::clock;
use crate::engine::{tag_message, Said};
use crate::modules::{arg, required, tool, worktree, Ctx, DreamModule, Env, Exchange, Job, Plugins, ToolOutcome};
use crate::Engine;

/// Ile razy model może wywołać narzędzia w jednej turze, zanim musi odpowiedzieć tekstem.
pub const MAX_TOOL_ROUNDS: usize = 8;
const ANSWER_MAX_TOKENS: u32 = 16_000;
/// Ile znaków wyniku narzędzia zostaje w rozmowie na następne wypowiedzi.
const TOOL_LOG_CHARS: usize = 600;
/// Ile rozmów pokazuje `/resume list`.
const RESUME_LIST: usize = 10;
/// Dokumentacja COMES wkompilowana w program, żeby model mógł ją przeczytać.
const MANUAL: &str = include_str!("../../../README.md");

pub const HELP: &str = "\
Pisz zwykłymi zdaniami w dowolnym języku. Model sam używa narzędzi (modele, okna, pamięć, pliki).
Komendy:
  /models                      modele i ich stan
  /model <nazwa>               zmienia rozmówcę; rozmowa trwa dalej
  /new [model]                 nowa, pusta rozmowa (poprzednia zostaje zapisana)
  /resume [list|numer]         przywraca ostatnią rozmowę, pokazuje listę albo wczytuje wskazaną
  /retry                       ponawia ostatnią wiadomość po błędzie albo przerwaniu
  /key <dostawca|model> [nazwa-modelu]   klucz API w zamaskowanym polu; dodaje model, jeśli go nie ma
  /alias <model> <ksywka>      nadaje modelowi ksywkę
  /default <model>             model, z którym rozmowa zaczyna się następnym razem
  /split <model>               drugie, niezależne okno obok
  /talk <model>                drugie okno; modele rozmawiają ze sobą (/next: kolejna runda)
  /group <a> <b> ...           wszyscy odpowiadają po kolei w jednym oknie
  /council [a+b] <pytanie>     równoległa narada kilku modeli na wspólnej pamięci + synteza werdyktu
  /arena [a+b] [--verify <cmd>] <zadanie>  pojedynek modeli w izolowanych git worktree + Seatbelt testy + werdykt
  /dream                       cykl snu pamięci: audyt sprzeczności, synteza wglądów (Insight) i poranny Digest
  /single                      powrót do jednego rozmówcy
  @<nazwa> <treść>             wiadomość tylko do jednego modelu
  /memory [pytanie]            stan pamięci albo szukanie w niej
  /memory model <nazwa>        model pamięci; /memory auto on|off, /memory scout on|off
  /memory tidy                 porządki: łączenie węzłów opisujących to samo (za Twoją zgodą)
  /plugins                     wtyczki; /plugins enable|disable <nazwa>, /plugins reload
  /secret <NAZWA>              wartość dla wtyczki (np. token serwera MCP) w zamaskowanym polu
  /handoff <cel> <zadanie>     przekazuje zadanie z kontekstem z pamięci do innego narzędzia";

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
    /// Co COMES robi w tle, zanim model zacznie odpowiadać albo po jego odpowiedzi (np. praca pamięci).
    Status(String),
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
        /// Ile z wejścia dostawca wziął z pamięci podręcznej (gdy to podaje).
        cached_tokens: Option<u64>,
        elapsed: Duration,
    },
    /// Fakty, które pamięć sama zapisała po turze.
    Remembered(Vec<String>),
    /// Ostatnia wiadomość użytkownika jest wysyłana ponownie.
    Retry { text: String },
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

/// Jedna wypowiedź w rozmowie, w postaci zapisywanej w dzienniku.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Utterance {
    pub(crate) author: String,
    pub(crate) text: String,
    pub(crate) by_user: bool,
    /// W podzielonym oknie bez połączenia wypowiedź widzi tylko jeden model.
    #[serde(default)]
    only_for: Option<String>,
    /// Zapis tego, co narzędzia zwróciły w tej turze. Modele widzą go w kolejnych wypowiedziach,
    /// także po zmianie rozmówcy; użytkownikowi nie jest pokazywany.
    #[serde(default)]
    pub(crate) tool_log: bool,
    /// Do którego modelu użytkownik skierował wypowiedź (`@nazwa`).
    #[serde(default)]
    to: Option<String>,
    /// Kiedy użytkownik to powiedział (czas Unix). Zero w rozmowach zapisanych przed tym polem.
    #[serde(default, skip_serializing_if = "is_zero")]
    at: i64,
    /// To, co wtyczki dobrały do tej wypowiedzi, dokładnie tak, jak dostał to model. Zostaje w historii
    /// bez zmian: kolejne zapytania zaczynają się wtedy tak samo jak poprzednie i model (albo dostawca)
    /// nie musi przetwarzać rozmowy od nowa.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    context: String,
    /// Stan wtyczek (np. otwarte sprawy) w chwili tej wypowiedzi. Niepusty tylko wtedy, gdy różnił się
    /// od ostatniego, który model dostał.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    standing: String,
}

fn is_zero(value: &i64) -> bool {
    *value == 0
}

/// Od której wypowiedzi zaczyna się okno widziane przez model. Okno ma co najmniej `keep` wypowiedzi
/// i przesuwa się skokami o połowę tej liczby, a nie co turę: między skokami początek zapytania
/// się nie zmienia.
fn cut_point(len: usize, keep: usize) -> usize {
    let step = (keep / 2).max(1);
    (len.saturating_sub(keep) / step) * step
}

/// Część kontekstu oddzielona pustą linią: opcjonalny nagłówek i pozycje pod nim.
struct Section {
    header: Option<String>,
    items: Vec<String>,
}

/// Dzieli kontekst na części i pozycje. Pozycja to linia razem z wciętymi liniami pod nią.
fn sections(text: &str) -> Vec<Section> {
    text.split("\n\n")
        .filter(|part| !part.trim().is_empty())
        .map(|part| {
            let mut items: Vec<String> = Vec::new();
            for line in part.lines() {
                match items.last_mut() {
                    Some(last) if line.starts_with([' ', '\t']) => {
                        last.push('\n');
                        last.push_str(line);
                    }
                    _ => items.push(line.to_string()),
                }
            }
            let header = (items.len() > 1 && items[0].trim_end().ends_with(':')).then(|| items.remove(0));
            Section { header, items }
        })
        .collect()
}

/// Po czym poznać, że model już tę pozycję dostał. Samotna linia „Etykieta: treść” liczy się po
/// etykiecie, więc np. mapa obszarów pamięci idzie raz na okno, a nie po każdej zmianie licznika.
fn item_key(section: &Section, item: &str) -> String {
    match item.split_once(": ") {
        Some((label, _)) if section.header.is_none() && section.items.len() == 1 => label.to_string(),
        _ => item.to_string(),
    }
}

fn context_keys(context: &str) -> Vec<String> {
    sections(context).iter().flat_map(|section| section.items.iter().map(|item| item_key(section, item)).collect::<Vec<_>>()).collect()
}

/// Z tego, co wtyczki dobrały do wypowiedzi, zostawia to, czego model nie ma jeszcze w widocznej historii.
fn fresh_context(brief: &str, shown: &HashSet<String>) -> String {
    let mut parts = Vec::new();
    for section in sections(brief) {
        let fresh: Vec<&str> =
            section.items.iter().filter(|item| !shown.contains(&item_key(&section, item))).map(String::as_str).collect();
        if fresh.is_empty() {
            continue;
        }
        let header = section.header.as_ref().map(|header| format!("{header}\n")).unwrap_or_default();
        parts.push(format!("{header}{}", fresh.join("\n")));
    }
    parts.join("\n\n")
}

/// Wypowiedź użytkownika w postaci, w jakiej dostaje ją model: z blokiem kontekstu na początku.
fn with_context(utterance: &Utterance, content: String) -> String {
    let mut parts: Vec<String> = Vec::new();
    if utterance.at != 0 {
        parts.push(format!("Czas: {}", clock::today(utterance.at)));
    }
    parts.extend([&utterance.standing, &utterance.context].into_iter().filter(|part| !part.is_empty()).cloned());
    if !utterance.by_user || parts.is_empty() {
        return content;
    }
    format!("<kontekst>\n{}\n</kontekst>\n\n{content}", parts.join("\n\n"))
}

/// Streszczenie części rozmowy, która wypadła z okna, w chwili ostatniego przesunięcia okna.
struct Earlier {
    session: i64,
    alias: String,
    cut: usize,
    summary: String,
}

/// Stan jednej rozmowy. Każda rozmowa ma własny wiersz w dzienniku; nowa nigdy nie nadpisuje poprzedniej.
pub struct Session {
    layout: Layout,
    transcript: Vec<Utterance>,
    plugins: Plugins,
    /// Opis modeli i ich gotowości. Budowany raz i po każdej zmianie konfiguracji.
    models_block: Option<String>,
    /// Numer tej rozmowy w dzienniku. Powstaje przy pierwszej wypowiedzi.
    id: Option<i64>,
    /// Czy od ostatniego zapisu coś się zmieniło.
    dirty: bool,
    /// Wtyczki ładowane na żądanie, które model włączył w tej rozmowie.
    in_use: Vec<String>,
    /// Praca wtyczek po ostatniej turze, która jeszcze trwa.
    background: Vec<Job>,
    /// Tury, których praca w tle czeka na swoją kolej. Idą pojedynczo, bo każda korzysta z wyniku poprzedniej.
    waiting: VecDeque<Finished>,
    /// Streszczenia wcześniejszej części rozmowy, po jednym na model. Zmieniają się tylko wtedy,
    /// gdy okno się przesuwa; inaczej każda tura zmieniałaby początek zapytania.
    earlier: Vec<Earlier>,
    /// Wtyczki, których rozruch zawiódł. Nie próbujemy go przy każdej wypowiedzi od nowa.
    unprepared: Vec<String>,
    /// Katalog roboczy sesji (dla `/arena` i narzędzi plików).
    cwd: PathBuf,
}

/// Zakończona tura w postaci, która może poczekać na pracę w tle.
struct Finished {
    ctx: Ctx,
    said: Vec<(String, String, bool)>,
    tools: Vec<String>,
}

fn provider_kind(spoken: &str) -> Option<ProviderKind> {
    match spoken.to_lowercase().as_str() {
        "gemini" | "google" => Some(ProviderKind::Gemini),
        "anthropic" | "claude" => Some(ProviderKind::Anthropic),
        "ollama" | "local" | "lokalny" => Some(ProviderKind::Ollama),
        "openai" | "gpt" => Some(ProviderKind::Openai),
        _ => None,
    }
}

fn provider_name(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::Anthropic => "anthropic",
        ProviderKind::Gemini => "gemini",
        ProviderKind::Ollama => "ollama",
        ProviderKind::Openai => "openai",
    }
}

pub(crate) fn readiness_text(readiness: &Readiness) -> String {
    match readiness {
        Readiness::Ready => "gotowy".into(),
        Readiness::MissingApiKey(name) => format!("brak klucza API ({name})"),
        Readiness::Unreachable(url) => format!("Ollama nie odpowiada pod {url}"),
        Readiness::MissingModel { model, .. } => format!("w Ollamie nie ma modelu {model}"),
    }
}

fn on_off(word: &str) -> Option<bool> {
    match word.to_lowercase().as_str() {
        "on" | "tak" | "wl" | "włącz" | "wlacz" | "true" => Some(true),
        "off" | "nie" | "wyl" | "wyłącz" | "wylacz" | "false" => Some(false),
        _ => None,
    }
}

impl Session {
    /// Nowa rozmowa. Katalogiem roboczym wtyczek jest katalog, w którym uruchomiono program.
    pub fn new(engine: &Engine) -> Self {
        Self::new_in(engine, std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
    }

    /// Nowa rozmowa z podanym katalogiem roboczym.
    pub fn new_in(engine: &Engine, cwd: PathBuf) -> Self {
        let reserved = Self::core_tools().into_iter().map(|t| t.name).collect();
        Self {
            layout: Layout::Single(engine.config().default_model.clone()),
            transcript: Vec::new(),
            plugins: Plugins::load(Env { home: engine.home().map(PathBuf::from), cwd: cwd.clone() }, reserved),
            models_block: None,
            id: None,
            dirty: false,
            in_use: Vec::new(),
            background: Vec::new(),
            waiting: VecDeque::new(),
            earlier: Vec::new(),
            unprepared: Vec::new(),
            cwd,
        }
    }

    /// Co wtyczki robią teraz w tle, jeśli coś robią.
    pub fn background(&self) -> Option<&str> {
        self.background.first().map(|job| job.label.as_str())
    }

    /// Zaczyna pracę w tle dla następnej czekającej tury, jeśli nic nie trwa.
    fn start_background(&mut self, engine: &Engine) {
        while self.background.is_empty() {
            let Some(turn) = self.waiting.pop_front() else { return };
            let exchange = Exchange {
                said: turn.said.iter().map(|(author, text, by_user)| Said { author, text, by_user: *by_user }).collect(),
                tools: turn.tools.iter().map(String::as_str).collect(),
            };
            self.background = self.plugins.active().filter_map(|module| module.after_turn(engine, &turn.ctx, &exchange)).collect();
        }
    }

    /// Nakłada na silnik wyniki pracy w tle. `wait == false`: tylko to, co już gotowe, bez czekania.
    /// `wait == true`: czeka, aż skończy się wszystko (koniec programu, tryb liniowy).
    pub async fn settle(&mut self, engine: &mut Engine, sink: &mut dyn SessionSink, wait: bool) {
        loop {
            self.start_background(engine);
            if self.background.is_empty() || (!wait && !self.background.iter().all(Job::is_finished)) {
                return;
            }
            for job in std::mem::take(&mut self.background) {
                job.finish(engine, sink).await;
            }
        }
    }

    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    /// Włączone wtyczki ze stanem, np. `memory (węzłów: 12, …)`.
    pub fn modules(&self, engine: &Engine) -> Vec<String> {
        self.plugins
            .active()
            .map(|m| match m.status(engine) {
                status if status.is_empty() => m.name().to_string(),
                status => format!("{} ({status})", m.name()),
            })
            .collect()
    }

    /// Nazwy wszystkich wtyczek, także wyłączonych. Do podpowiedzi w interfejsie.
    pub fn plugin_names(&self) -> Vec<String> {
        self.plugins.items().iter().map(|p| p.name.clone()).collect()
    }

    /// Ostatnia odpowiedź modelu w tej rozmowie.
    pub fn last_reply(&self) -> Option<&str> {
        self.transcript.iter().rev().find(|u| !u.by_user && !u.tool_log).map(|u| u.text.as_str())
    }

    fn ctx(&self) -> Ctx {
        Ctx { session: self.id }
    }

    fn push(&mut self, utterance: Utterance) {
        self.transcript.push(utterance);
        self.dirty = true;
    }

    /// Czy w dzienniku jest wcześniejsza rozmowa do przywrócenia.
    pub fn has_saved(engine: &Engine) -> bool {
        engine.sessions().list(1).is_ok_and(|sessions| !sessions.is_empty())
    }

    /// Zapisuje rozmowę we własnym wierszu dziennika. Błąd zapisu nie przerywa rozmowy.
    fn save(&mut self, engine: &Engine) {
        if !self.dirty || self.transcript.is_empty() {
            return;
        }
        let now = clock::now();
        let Ok(layout) = serde_json::to_string(&self.layout) else { return };
        if self.id.is_none() {
            self.id = engine.sessions().create(now, &layout).ok();
        }
        let (Some(id), Ok(transcript)) = (self.id, serde_json::to_string(&self.transcript)) else { return };
        let messages = self.transcript.iter().filter(|u| !u.tool_log).count();
        if engine.sessions().save(id, now, &layout, &transcript, messages).is_ok() {
            self.dirty = false;
        }
    }

    fn session_line(info: &SessionInfo, now: i64) -> String {
        let summary = if info.summary.is_empty() { "bez streszczenia" } else { info.summary.as_str() };
        format!(
            "#{} · {} ({}) · wypowiedzi: {} · {summary}",
            info.id,
            clock::date_time(info.updated_at),
            clock::relative_day(info.updated_at, now),
            info.messages
        )
    }

    /// `/resume` przywraca ostatnią inną rozmowę, `/resume list` pokazuje listę, `/resume <numer>` wczytuje wskazaną.
    /// Bieżąca rozmowa zostaje w dzienniku pod własnym numerem.
    fn resume(&mut self, engine: &Engine, which: &str, sink: &mut dyn SessionSink) -> ToolOutcome {
        self.save(engine);
        let now = clock::now();
        let others: Vec<SessionInfo> = engine
            .sessions()
            .list(RESUME_LIST + 1)
            .map_err(|e| e.to_string())?
            .into_iter()
            .filter(|s| Some(s.id) != self.id)
            .take(RESUME_LIST)
            .collect();
        if matches!(which, "list" | "lista" | "ls") {
            if others.is_empty() {
                return Ok("Nie ma innych zapisanych rozmów.".into());
            }
            let lines: Vec<String> = others.iter().map(|s| Self::session_line(s, now)).collect();
            return Ok(format!("Zapisane rozmowy (wczytanie: /resume <numer>):\n{}", lines.join("\n")));
        }
        let id = match which {
            "" => others.first().map(|s| s.id).ok_or("Nie ma zapisanej rozmowy.")?,
            number => number.trim_start_matches('#').parse::<i64>().map_err(|_| "Podaj numer rozmowy z /resume list.")?,
        };
        if Some(id) == self.id {
            return Err("To jest bieżąca rozmowa.".into());
        }
        let record = engine.sessions().get(id).map_err(|e| e.to_string())?.filter(|r| r.info.messages > 0);
        let record = record.ok_or_else(|| format!("Nie ma rozmowy #{id}. Lista: /resume list."))?;
        let transcript: Vec<Utterance> =
            serde_json::from_str(&record.transcript).map_err(|e| format!("zapis rozmowy #{id} jest uszkodzony: {e}"))?;
        // Model z zapisanej rozmowy mógł zniknąć z konfiguracji.
        let layout = serde_json::from_str::<Layout>(&record.layout)
            .ok()
            .filter(|layout| layout.members().iter().all(|m| engine.config().models.contains_key(*m)));
        self.layout = layout.unwrap_or_else(|| Layout::Single(engine.config().default_model.clone()));
        self.transcript = transcript;
        self.id = Some(id);
        self.dirty = false;
        self.models_block = None;
        for utterance in self.transcript.iter().filter(|u| !u.tool_log) {
            sink.event(Event::Replayed { author: utterance.author.clone(), text: utterance.text.clone(), by_user: utterance.by_user });
        }
        Ok(format!(
            "Przywrócono rozmowę #{id} z {} ({} wypowiedzi). Rozmówca: {}.",
            clock::date_time(record.info.updated_at),
            record.info.messages,
            self.layout.describe()
        ))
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
                Ok((target, text)) => self.turn(engine, Some(text), target, sink).await,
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
            ("council" | "narada", []) => need("pytanie (opcjonalnie ze składem, np. /council local+claude Które rozwiązanie wybrać?)"),
            ("council" | "narada", _) => return self.council(engine, rest, sink).await,
            ("arena", []) => need("zadanie kodowe (np. /arena a+b --verify \"cargo test\" Napraw parser)"),
            ("arena", _) => return self.arena(engine, rest, sink).await,
            ("dream" | "sen", words) => {
                let dry_run = matches!(words, ["--dry-run" | "dry"]);
                DreamModule::run_dream(engine, !dry_run, Some(sink)).await
            }
            ("single", _) => Ok(self.single(engine)),
            ("next" | "dalej", _) => {
                if !matches!(self.layout, Layout::Split { linked: true, .. }) {
                    Err("Kolejna runda działa tylko w rozmowie modeli (/talk <model>).".into())
                } else {
                    return self.turn(engine, None, None, sink).await;
                }
            }
            ("retry" | "ponow" | "powtorz", _) => return self.retry(engine, sink).await,
            ("memory" | "pamiec", words) => self.memory_command(engine, sink, words, rest).await,
            ("plugins" | "wtyczki" | "modules" | "moduly", words) => self.plugins_command(words),
            ("secret" | "sekret", [name]) => self.secret(engine, sink, name).await,
            ("secret" | "sekret", _) => need("nazwę zmiennej, np. GITHUB_TOKEN"),
            ("resume" | "wznow", _) => self.resume(engine, rest, sink),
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
            if alias == config.memory_model() {
                marks.push_str(" [model pamięci]");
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
        self.dirty = true;
        self.models_block = None;
        Ok(format!("Rozmowę prowadzi teraz {}. Dotychczasowa rozmowa zostaje.", Self::model_label(engine, &alias)))
    }

    /// Zaczyna pustą rozmowę. Dotychczasowa zostaje w dzienniku pod swoim numerem.
    fn new_conversation(&mut self, engine: &Engine, spoken: Option<&str>) -> ToolOutcome {
        let alias = match spoken {
            Some(spoken) => Self::resolve(engine, spoken)?,
            None => self.layout.members()[0].to_string(),
        };
        self.save(engine);
        let previous = self.id.take().map(|id| format!(" Poprzednia jest zapisana jako #{id}.")).unwrap_or_default();
        self.layout = Layout::Single(alias.clone());
        self.transcript.clear();
        self.in_use.clear();
        self.dirty = false;
        self.models_block = None;
        Ok(format!("Nowa rozmowa z {}.{previous}", Self::model_label(engine, &alias)))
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
        self.dirty = true;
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
        self.dirty = true;
        self.models_block = None;
        Ok(format!("Utworzono: {}.", self.layout.describe()))
    }

    /// Wyznacza skład narady `/council` oraz właściwe pytanie użytkownika.
    async fn parse_council_input(&self, engine: &Engine, rest: &str) -> Result<(Vec<String>, String), String> {
        // Wariant 1: `/council a+b+c pytanie`
        if let Some((first, tail)) = rest.split_once(char::is_whitespace) {
            if first.contains('+') || first.contains(',') {
                let mut panel = Vec::new();
                for token in first.split(['+', ',']).map(str::trim).filter(|t| !t.is_empty()) {
                    let alias = Self::resolve(engine, token)?;
                    if !panel.contains(&alias) {
                        panel.push(alias);
                    }
                }
                let q = tail.trim();
                if panel.len() >= 2 && !q.is_empty() {
                    return Ok((panel, q.to_string()));
                }
            }
        }
        // Wariant 2: `/council a, b: pytanie`
        if let Some((left, right)) = rest.split_once(':') {
            let candidates: Vec<&str> = left.split([',', '+', ' ']).map(str::trim).filter(|t| !t.is_empty()).collect();
            if candidates.len() >= 2 && candidates.iter().all(|c| engine.config().resolve_model(c).is_some()) && !right.trim().is_empty() {
                let mut panel = Vec::new();
                for c in candidates {
                    let alias = Self::resolve(engine, c)?;
                    if !panel.contains(&alias) {
                        panel.push(alias);
                    }
                }
                if panel.len() >= 2 {
                    return Ok((panel, right.trim().to_string()));
                }
            }
        }

        // Wariant 3: bieżący układ wielomodelowy albo wszystkie gotowe modele.
        let current: Vec<String> = self.layout.members().into_iter().map(String::from).collect();
        if current.len() >= 2 {
            return Ok((current, rest.trim().to_string()));
        }
        let mut ready = Vec::new();
        for alias in engine.config().models.keys() {
            if matches!(engine.model_readiness(alias).await, Ok(Readiness::Ready)) && !ready.contains(alias) {
                ready.push(alias.clone());
            }
        }
        if ready.len() < 2 {
            return Err(
                "Narada (/council) wymaga co najmniej dwóch gotowych modeli (albo wskaż je wprost: /council model1+model2 <pytanie>)."
                    .into(),
            );
        }
        Ok((ready, rest.trim().to_string()))
    }

    /// `/council`: równoległe, niezależne odpytanie kilku modeli na wspólnym kontekście z grafu
    /// pamięci + automatyczna synteza zgody, rozbieżności i werdyktu.
    async fn council(&mut self, engine: &mut Engine, rest: &str, sink: &mut dyn SessionSink) {
        let (panel, question) = match self.parse_council_input(engine, rest).await {
            Ok(parsed) => parsed,
            Err(message) => return sink.event(Event::Error { author: None, message }),
        };
        let start_idx = self.transcript.len();
        self.push_user(engine, question.clone(), None, None);
        let brief = self.briefing(engine, &question, sink).await;
        let (shown, last_standing) = self.shown(engine);
        let fresh = fresh_context(&brief, &shown);
        let standing = self.standing(engine);
        if let Some(said) = self.transcript.last_mut().filter(|said| said.by_user) {
            said.context = fresh;
            if last_standing.as_deref() != Some(standing.as_str()) {
                said.standing = standing;
            }
            self.dirty = true;
        }

        sink.event(Event::Notice(format!("Narada równoległa: {}.", panel.join(" + "))));
        sink.event(Event::Status(format!("narada: {} odpowiadają równolegle", panel.join(", "))));

        // Przygotowujemy niezależne zapytania z tej samej migawki pamięci (brak efektu owczego pędu).
        let mut tasks = Vec::with_capacity(panel.len());
        for alias in &panel {
            let (history, user, preamble) = self.view_for(engine, alias);
            let council_note = match preamble {
                Some(p) => format!("{p}\n\nBierzesz udział w równoległej naradzie (/council). Przedstaw zwięźle własne, niezależne stanowisko techniczne, konkretne argumenty i ryzyka."),
                None => "Bierzesz udział w równoległej naradzie (/council). Przedstaw zwięźle własne, niezależne stanowisko techniczne, konkretne argumenty i ryzyka.".into(),
            };
            let system = self.system_for(engine, alias, Some(council_note)).await;
            let request = ChatRequest {
                system: Some(system),
                history,
                user,
                followup: Vec::new(),
                tools: Vec::new(),
                max_tokens: ANSWER_MAX_TOKENS,
                quick: false,
                cache: true,
            };
            match engine.spawn_complete(alias, request) {
                Ok((cloud, handle)) => tasks.push((alias.clone(), cloud, handle)),
                Err(e) => sink.event(Event::Error { author: Some(alias.clone()), message: e.to_string() }),
            }
        }

        let mut opinions: Vec<(String, String)> = Vec::new();
        for (alias, cloud, handle) in tasks {
            match handle.await {
                Ok((Ok(resp), elapsed)) => {
                    let text = if resp.text.trim().is_empty() { "(brak stanowiska)".to_string() } else { resp.text };
                    self.push(Utterance { author: alias.clone(), text: text.clone(), ..Default::default() });
                    sink.event(Event::Reply {
                        author: alias.clone(),
                        text: text.clone(),
                        model: resp.model,
                        cloud,
                        input_tokens: resp.input_tokens,
                        output_tokens: resp.output_tokens,
                        cached_tokens: resp.cached_tokens,
                        elapsed,
                    });
                    opinions.push((alias, text));
                }
                Ok((Err(e), _)) => sink.event(Event::Error { author: Some(alias), message: e.to_string() }),
                Err(e) => sink.event(Event::Error { author: Some(alias), message: format!("zadanie narady przerwane: {e}") }),
            }
        }

        // Automatyczna synteza werdyktu i różnic, gdy mamy co najmniej dwa stanowiska.
        if opinions.len() >= 2 {
            let chair = self
                .layout
                .members()
                .first()
                .copied()
                .filter(|m| opinions.iter().any(|(a, _)| a == *m))
                .map(String::from)
                .unwrap_or_else(|| opinions[0].0.clone());
            let author_label = format!("{chair} · werdykt");
            sink.event(Event::Speaking { author: author_label.clone() });

            let gathered: Vec<String> = opinions.iter().map(|(a, t)| tag_message(a, t, false)).collect();
            let synth_system = "Jesteś moderatorem narady modeli w systemie COMES. Otrzymujesz pytanie użytkownika oraz niezależne \
                odpowiedzi modeli zebrane równolegle na tej samej pamięci grafowej.\n\
                Przygotuj zwięzłą syntezę w języku pytania:\n\
                1. Krótką tabelę Markdown porównującą stanowiska modeli (Model | Stanowisko | Kluczowy argument / ryzyko).\n\
                2. **Punkty wspólne** i **kluczowe rozbieżności** (gdzie jeden model wyłapał coś, co pominął drugi).\n\
                3. **Werdykt**: konkretną rekomendację wykonawczą."
                .to_string();
            let synth_user = format!("Pytanie użytkownika:\n{question}\n\nNiezależne stanowiska modeli:\n{}", gathered.join("\n\n"));
            let synth_req = ChatRequest {
                system: Some(synth_system),
                user: synth_user,
                max_tokens: ANSWER_MAX_TOKENS,
                quick: false,
                cache: false,
                ..Default::default()
            };
            let synth_start = Instant::now();
            let (pieces, mut incoming) = tokio::sync::mpsc::unbounded_channel::<String>();
            let outcome = {
                let call = engine.complete(&chair, &synth_req, pieces);
                tokio::pin!(call);
                loop {
                    tokio::select! {
                        biased;
                        Some(delta) = incoming.recv() => sink.event(Event::Delta { author: author_label.clone(), text: delta }),
                        done = &mut call => break done,
                    }
                }
            };
            while let Ok(delta) = incoming.try_recv() {
                sink.event(Event::Delta { author: author_label.clone(), text: delta });
            }
            match outcome {
                Ok((resp, cloud)) => {
                    let text = if resp.text.trim().is_empty() { "(brak werdyktu)".to_string() } else { resp.text };
                    self.push(Utterance { author: author_label.clone(), text: text.clone(), ..Default::default() });
                    sink.event(Event::Reply {
                        author: author_label,
                        text,
                        model: resp.model,
                        cloud,
                        input_tokens: resp.input_tokens,
                        output_tokens: resp.output_tokens,
                        cached_tokens: resp.cached_tokens,
                        elapsed: synth_start.elapsed(),
                    });
                }
                Err(e) => sink.event(Event::Error { author: Some(author_label), message: e.to_string() }),
            }
        }

        self.save(engine);
        let fresh_turns = self.transcript.get(start_idx..).unwrap_or_default();
        let finished = Finished {
            ctx: self.ctx(),
            said: fresh_turns.iter().filter(|u| !u.tool_log).map(|u| (u.author.clone(), u.text.clone(), u.by_user)).collect(),
            tools: Vec::new(),
        };
        self.waiting.push_back(finished);
        self.start_background(engine);
    }

    /// Wyciąga opcjonalne `--verify "..."` z polecenia `/arena`.
    fn split_arena_verify(rest: &str) -> (Option<String>, String) {
        let trimmed = rest.trim();
        let Some(pos) = trimmed.find("--verify") else {
            return (None, trimmed.to_string());
        };
        let before = trimmed[..pos].trim();
        let after = trimmed[pos + "--verify".len()..].trim_start();
        if let Some(quoted) = after.strip_prefix('"') {
            if let Some(end_q) = quoted.find('"') {
                let cmd = quoted[..end_q].trim().to_string();
                let tail = quoted[end_q + 1..].trim();
                let joined = format!("{before} {tail}").trim().to_string();
                return ((!cmd.is_empty()).then_some(cmd), joined);
            }
        }
        if let Some(quoted) = after.strip_prefix('\'') {
            if let Some(end_q) = quoted.find('\'') {
                let cmd = quoted[..end_q].trim().to_string();
                let tail = quoted[end_q + 1..].trim();
                let joined = format!("{before} {tail}").trim().to_string();
                return ((!cmd.is_empty()).then_some(cmd), joined);
            }
        }
        let (cmd, tail) = after.split_once(char::is_whitespace).unwrap_or((after, ""));
        let joined = format!("{before} {}", tail.trim()).trim().to_string();
        ((!cmd.trim().is_empty()).then(|| cmd.trim().to_string()), joined)
    }

    /// Zbiera skrócony spis plików w repozytorium (plus podgląd małych plików wspomnianych w zadaniu),
    /// żeby zawodnicy w `/arena` znali dokładne ścieżki i kontekst kodu.
    fn arena_repo_context(repo: &std::path::Path, task: &str) -> String {
        let out = std::process::Command::new("git")
            .args(["ls-files"])
            .current_dir(repo)
            .output();
        let files: Vec<String> = match out {
            Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout)
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .take(120)
                .map(String::from)
                .collect(),
            _ => Vec::new(),
        };
        let mut ctx = format!("Pliki w repozytorium ({}):\n{}", repo.display(), files.join("\n"));
        let task_lower = task.to_lowercase();
        let mut budget = 10_000usize;
        for rel in &files {
            let file_name = std::path::Path::new(rel)
                .file_name()
                .map(|n| n.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            if (!file_name.is_empty() && task_lower.contains(&file_name)) || files.len() <= 4 {
                if let Ok(content) = std::fs::read_to_string(repo.join(rel)) {
                    if content.len() <= budget {
                        budget -= content.len();
                        ctx.push_str(&format!("\n\n--- Plik: {rel} ---\n{content}"));
                    }
                }
            }
        }
        ctx
    }

    /// `/arena`: równoległy pojedynek inżynieryjny modeli w odizolowanych `git worktree` pod Seatbelt.
    async fn arena(&mut self, engine: &mut Engine, rest: &str, sink: &mut dyn SessionSink) {
        let (explicit_verify, cleaned) = Self::split_arena_verify(rest);
        let (panel, task) = match self.parse_council_input(engine, &cleaned).await {
            Ok(parsed) => parsed,
            Err(message) => return sink.event(Event::Error { author: None, message }),
        };
        let Some(repo) = worktree::git_toplevel(&self.cwd) else {
            return sink.event(Event::Error {
                author: None,
                message: format!(
                    "Arena (/arena) wymaga repozytorium Git z co najmniej jednym commitem (bieżący katalog {} nie jest repozytorium Git).",
                    self.cwd.display()
                ),
            });
        };

        let verify_cmd = explicit_verify.or_else(|| {
            if repo.join("Cargo.toml").exists() {
                Some("cargo check --quiet".to_string())
            } else if repo.join("pytest.ini").exists() || repo.join("pyproject.toml").exists() {
                Some("python3 -m unittest discover".to_string())
            } else {
                None
            }
        });

        let start_idx = self.transcript.len();
        self.push_user(engine, format!("[ARENA] {task}"), None, None);
        let repo_ctx = Self::arena_repo_context(&repo, &task);
        let verify_label = verify_cmd.as_deref().unwrap_or("brak (tylko git diff)");
        sink.event(Event::Notice(format!(
            "Arena inżynieryjna: {} · izolowane git worktree + Seatbelt (weryfikacja: {verify_label}).",
            panel.join(" vs ")
        )));
        sink.event(Event::Status(format!("arena: {} przygotowują łatki równolegle", panel.join(", "))));

        let arena_prompt = format!(
            "Bierzesz udział w pojedynku inżynieryjnym (/arena) w systemie COMES.\n\
             Twoja propozycja zostanie nałożona w odizolowanym `git worktree` i przetestowana w piaskownicy Seatbelt (`{verify_label}`).\n\
             Zwróć WYŁĄCZNIE poprawny obiekt JSON w postaci:\n\
             {{\"rationale\": \"krótkie uzasadnienie techniczne (1-3 zdania)\", \"changes\": [{{\"path\": \"ścieżka/względna\", \"search\": \"dokładny istniejący fragment\", \"replace\": \"nowy fragment\"}}]}}\n\
             Dla nowego pliku albo pełnego nadpisania podaj {{\"path\": \"...\", \"content\": \"pełna treść pliku\"}}.\n\n\
             Kontekst repozytorium:\n{repo_ctx}"
        );

        let mut tasks = Vec::with_capacity(panel.len());
        for alias in &panel {
            let (history, user, _) = self.view_for(engine, alias);
            let system = self.system_for(engine, alias, Some(arena_prompt.clone())).await;
            let request = ChatRequest {
                system: Some(system),
                history,
                user,
                followup: Vec::new(),
                tools: Vec::new(),
                max_tokens: ANSWER_MAX_TOKENS,
                quick: false,
                cache: false,
            };
            match engine.spawn_complete(alias, request) {
                Ok((cloud, handle)) => tasks.push((alias.clone(), cloud, handle)),
                Err(e) => sink.event(Event::Error { author: Some(alias.clone()), message: e.to_string() }),
            }
        }

        let comes_home = engine.home().map(PathBuf::from);
        let mut runs: Vec<(worktree::WorktreeRun, worktree::ArenaProposal)> = Vec::new();
        for (alias, cloud, handle) in tasks {
            match handle.await {
                Ok((Ok(resp), llm_elapsed)) => match worktree::parse_proposal(&resp.text) {
                    Ok(proposal) => {
                        sink.event(Event::Status(format!("arena: testowanie łatki {alias} w git worktree")));
                        match worktree::evaluate_in_worktree(
                            &repo,
                            comes_home.as_deref(),
                            &alias,
                            &proposal,
                            verify_cmd.as_deref(),
                            Duration::from_secs(90),
                        )
                        .await
                        {
                            Ok(run) => {
                                let badge = match (run.verify_ran, run.verify_ok) {
                                    (true, true) => "PASS (zielone testy w Seatbelt)",
                                    (true, false) => "FAIL (testy oblane w Seatbelt)",
                                    (false, true) => "DIFF OK (bez testu)",
                                    (false, false) => "BŁĄD ŁATKI",
                                };
                                let mut summary = format!("**Status:** {badge}\n**Uzasadnienie:** {}\n", run.rationale);
                                if !run.patch_errors.is_empty() {
                                    summary.push_str(&format!("**Błędy nakładania:** {}\n", run.patch_errors.join("; ")));
                                }
                                if !run.git_diff.is_empty() {
                                    summary.push_str(&format!("\n```diff\n{}\n```\n", run.git_diff));
                                }
                                if run.verify_ran && !run.verify_output.is_empty() {
                                    summary.push_str(&format!("\n**Wyjście weryfikacji:**\n```text\n{}\n```", run.verify_output));
                                }
                                let author_tag = format!("{alias} · worktree");
                                self.push(Utterance { author: author_tag.clone(), text: summary.clone(), ..Default::default() });
                                sink.event(Event::Reply {
                                    author: author_tag,
                                    text: summary,
                                    model: resp.model,
                                    cloud,
                                    input_tokens: resp.input_tokens,
                                    output_tokens: resp.output_tokens,
                                    cached_tokens: resp.cached_tokens,
                                    elapsed: llm_elapsed + run.elapsed,
                                });
                                runs.push((run, proposal));
                            }
                            Err(e) => sink.event(Event::Error { author: Some(alias), message: e }),
                        }
                    }
                    Err(parse_err) => sink.event(Event::Error {
                        author: Some(alias),
                        message: format!("{parse_err} (odpowiedź: {})", resp.text.chars().take(200).collect::<String>()),
                    }),
                },
                Ok((Err(e), _)) => sink.event(Event::Error { author: Some(alias), message: e.to_string() }),
                Err(e) => sink.event(Event::Error { author: Some(alias), message: format!("zadanie areny przerwane: {e}") }),
            }
        }

        if runs.is_empty() {
            self.save(engine);
            return;
        }

        // Wybór zwycięzcy: pierwszeństwo mają zielone testy i niepusty diff.
        let mut winner_idx = runs
            .iter()
            .position(|(r, _)| r.verify_ok && !r.applied_files.is_empty())
            .unwrap_or(0);

        if runs.len() >= 2 {
            let judge = self.layout.members()[0].to_string();
            let judge_label = format!("{judge} · sędzia areny");
            sink.event(Event::Speaking { author: judge_label.clone() });

            let dossiers: Vec<String> = runs
                .iter()
                .map(|(r, _)| {
                    format!(
                        "=== Zawodnik: {} ===\nTesty OK: {}\nPliki: {}\nUzasadnienie: {}\nDiff:\n{}\nWyjście testów:\n{}",
                        r.alias,
                        r.verify_ok,
                        r.applied_files.join(", "),
                        r.rationale,
                        r.git_diff,
                        r.verify_output
                    )
                })
                .collect();

            let judge_sys = "Jesteś sędzią pojedynku inżynieryjnego (/arena) w COMES. Oceniasz rzeczywiste `git diff` oraz wyniki testów \
                z piaskownicy Seatbelt.\n\
                1. Przedstaw krótką tabelę Markdown (Zawodnik | Wynik testów | Jakość łatki i ryzyka).\n\
                2. Wskaż jednoznacznie zwycięzcę w linii `ZWYCIĘZCA: <alias>` (wygrywać może wyłącznie łatka z zielonymi testami, jeśli taka jest)."
                .to_string();
            let judge_req = ChatRequest {
                system: Some(judge_sys),
                user: format!("Zadanie:\n{task}\n\nWyniki z worktree:\n{}", dossiers.join("\n\n")),
                max_tokens: ANSWER_MAX_TOKENS,
                ..Default::default()
            };
            let judge_start = Instant::now();
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel::<String>();
            if let Ok((resp, cloud)) = engine.complete(&judge, &judge_req, tx).await {
                for (idx, (r, _)) in runs.iter().enumerate() {
                    if r.verify_ok && resp.text.to_lowercase().contains(&format!("zwycięzca: {}", r.alias.to_lowercase())) {
                        winner_idx = idx;
                        break;
                    }
                }
                self.push(Utterance { author: judge_label.clone(), text: resp.text.clone(), ..Default::default() });
                sink.event(Event::Reply {
                    author: judge_label,
                    text: resp.text,
                    model: resp.model,
                    cloud,
                    input_tokens: resp.input_tokens,
                    output_tokens: resp.output_tokens,
                    cached_tokens: resp.cached_tokens,
                    elapsed: judge_start.elapsed(),
                });
            }
        }

        let (winner_run, winner_proposal) = &runs[winner_idx];
        if winner_run.verify_ok && !winner_run.applied_files.is_empty() {
            let question = format!(
                "Nałożyć zwycięską łatkę od \"{}\" na główne drzewo robocze {}? (pliki: {})",
                winner_run.alias,
                repo.display(),
                winner_run.applied_files.join(", ")
            );
            if sink.confirm(&question).await {
                let (applied, errs) = worktree::apply_patches(&repo, &winner_proposal.changes);
                if errs.is_empty() {
                    sink.event(Event::Notice(format!(
                        "Nałożono zwycięską łatkę ({}) na repozytorium: {}.",
                        winner_run.alias,
                        applied.join(", ")
                    )));
                } else {
                    sink.event(Event::Error {
                        author: None,
                        message: format!("Część zmian nie weszła na główne repozytorium: {}", errs.join("; ")),
                    });
                }
            }
        }

        self.save(engine);
        let fresh_turns = self.transcript.get(start_idx..).unwrap_or_default();
        let finished = Finished {
            ctx: self.ctx(),
            said: fresh_turns.iter().filter(|u| !u.tool_log).map(|u| (u.author.clone(), u.text.clone(), u.by_user)).collect(),
            tools: Vec::new(),
        };
        self.waiting.push_back(finished);
        self.start_background(engine);
    }

    fn single(&mut self, engine: &Engine) -> String {
        let first = self.layout.members()[0].to_string();
        self.layout = Layout::Single(first.clone());
        self.dirty = true;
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

    /// `/memory`: stan, ustawienia modelu pamięci albo szukanie.
    async fn memory_command(&mut self, engine: &mut Engine, sink: &mut dyn SessionSink, words: &[&str], rest: &str) -> ToolOutcome {
        let flag = |on: bool| if on { "włączone" } else { "wyłączone" };
        match words {
            [] => {
                let memory = &engine.config().memory;
                let status = self.plugins.active().find(|m| m.name() == "memory").map(|m| m.status(engine));
                Ok(format!(
                    "Pamięć: {}. Dobieranie kontekstu przez model pamięci: {}, automatyczny zapis po turze: {}.\n\
                     /memory <pytanie> szuka · /memory model <nazwa> · /memory auto on|off · /memory scout on|off · /memory tidy",
                    status.unwrap_or_else(|| "wtyczka wyłączona (/plugins enable memory)".into()),
                    flag(memory.scout),
                    flag(memory.auto_extract)
                ))
            }
            ["model", name] => {
                let alias = Self::resolve(engine, name)?;
                engine.set_memory_model(&alias).map_err(|e| e.to_string())?;
                self.models_block = None;
                Ok(format!("Model pamięci: {}. Zapisano w config.toml.", Self::model_label(engine, &alias)))
            }
            ["tidy" | "porzadki"] => match self.plugins.enabled("memory") {
                Some(memory) => memory.call(engine, sink, &self.ctx(), "memory_tidy", &json!({})).await,
                None => Err("Wtyczka pamięci jest wyłączona (/plugins enable memory).".into()),
            },
            [key @ ("auto" | "scout"), state] => {
                let on = on_off(state).ok_or("Podaj on albo off.")?;
                let (setting, what) = if *key == "auto" { ("auto_extract", "Automatyczny zapis po turze") } else { ("scout", "Dobieranie kontekstu przez model pamięci") };
                engine.set_memory_flag(setting, on).map_err(|e| e.to_string())?;
                Ok(format!("{what}: {}. Zapisano w config.toml.", flag(on)))
            }
            _ => {
                let args = json!({"query": rest});
                self.module_call(engine, sink, "memory_search", &args)
                    .await
                    .unwrap_or_else(|| Err("Wtyczka pamięci jest wyłączona (/plugins enable memory).".into()))
            }
        }
    }

    /// `/plugins`: lista, przeładowanie, włączanie i wyłączanie. Wpisanie komendy jest zgodą użytkownika.
    fn plugins_command(&mut self, words: &[&str]) -> ToolOutcome {
        // Po każdej zmianie wtyczek rozruch tych, które wcześniej nie ruszyły, jest próbowany od nowa.
        if !matches!(words, [] | ["list" | "lista"]) {
            self.unprepared.clear();
        }
        match words {
            [] | ["list" | "lista"] => Ok(self.plugins.list()),
            ["reload" | "przeladuj"] => Ok(self.plugins.reload()),
            ["enable" | "wlacz", name] => self.plugins.set_enabled(name, true),
            ["disable" | "wylacz", name] => self.plugins.set_enabled(name, false),
            _ => Err("Składnia: /plugins, /plugins reload, /plugins enable <nazwa>, /plugins disable <nazwa>.".into()),
        }
    }

    /// `/secret NAZWA`: wartość dla wtyczki (np. token serwera MCP) wpisywana w zamaskowanym polu.
    /// Trafia do `.env` w katalogu danych. Nie przechodzi przez rozmowę, więc model jej nie widzi.
    async fn secret(&mut self, engine: &mut Engine, sink: &mut dyn SessionSink, name: &str) -> ToolOutcome {
        let starts_well = name.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
        if !starts_well || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err("Nazwa zmiennej może zawierać litery, cyfry i \"_\", na przykład GITHUB_TOKEN.".into());
        }
        let Some(value) = sink.secret(&format!("Wartość zmiennej {name} dla wtyczek")).await else {
            return Err("Nic nie zostało zapisane.".into());
        };
        engine.set_secret(name, &value).map_err(|e| e.to_string())?;
        self.models_block = None;
        Ok(format!("Zapisano {name} w .env w katalogu danych. Wtyczka, która wymienia tę zmienną w env, dostanie ją przy starcie serwera."))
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
                "Zamyka bieżącą rozmowę i zaczyna pustą. Tylko gdy użytkownik wprost prosi o nową albo czystą rozmowę. \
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
            tool(
                "plugins_use",
                "Przygotowuje do użycia w tej rozmowie wtyczkę z listy „czekają na użycie”. Po wywołaniu dostajesz jej narzędzia.",
                json!({"name": {"type": "string", "description": "Nazwa wtyczki"}}),
                &["name"],
            ),
            tool("plugins_list", "Pokazuje Twoje wtyczki: włączone, wyłączone i ich narzędzia.", json!({}), &[]),
            tool(
                "plugins_reload",
                "Ponownie wczytuje katalog wtyczek, bez restartu. Użyj po dodaniu albo zmianie wtyczki.",
                json!({}),
                &[],
            ),
            tool(
                "plugins_toggle",
                "Włącza albo wyłącza wtyczkę. Włączenie wtyczki zewnętrznej wymaga zgody użytkownika.",
                json!({"name": {"type": "string", "description": "Nazwa wtyczki"}, "enabled": {"type": "boolean"}}),
                &["name", "enabled"],
            ),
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
        tools.extend(self.plugins.loaded(&self.in_use).flat_map(|m| m.tools()));
        tools
    }

    /// Włącza w tej rozmowie wtyczkę ładowaną na żądanie: od następnego kroku model ma jej narzędzia.
    async fn use_plugin(&mut self, engine: &Engine, sink: &mut dyn SessionSink, name: &str) -> ToolOutcome {
        let Some(module) = self.plugins.enabled(name) else {
            let dormant: Vec<&str> = self.plugins.dormant(&self.in_use).into_iter().map(|(name, _)| name).collect();
            return Err(format!("Nie ma włączonej wtyczki \"{name}\". Do użycia czekają: {}.", dormant.join(", ")));
        };
        // Wtyczka może potrzebować rozruchu (serwer narzędzi); narzędzia zna dopiero po nim.
        sink.event(Event::Status(format!("przygotowuję wtyczkę {name}")));
        module.prepare(engine).await?;
        self.unprepared.retain(|failed| failed != name);
        let tools: Vec<String> = module.tools().into_iter().map(|t| t.name).collect();
        let instructions = module.instructions();
        if !self.in_use.iter().any(|used| used == name) {
            self.in_use.push(name.to_string());
        }
        Ok(format!("Wtyczka {name} jest gotowa. Narzędzia: {}. {instructions}", tools.join(", ")))
    }

    /// Woła narzędzie wtyczki, jeśli któraś włączona je ma.
    async fn module_call(&self, engine: &mut Engine, sink: &mut dyn SessionSink, name: &str, args: &Value) -> Option<ToolOutcome> {
        let module = self.plugins.owner_of(name)?;
        Some(module.call(engine, sink, &self.ctx(), name, args).await)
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
            "plugins_use" => self.use_plugin(engine, sink, required(args, "name")?).await,
            "plugins_list" => Ok(self.plugins.list()),
            "plugins_reload" => {
                self.unprepared.clear();
                Ok(self.plugins.reload())
            }
            "plugins_toggle" => {
                let name = required(args, "name")?;
                let on = args["enabled"].as_bool().ok_or("brak argumentu \"enabled\" (true albo false)")?;
                // Wtyczka zewnętrzna to kod uruchamiany z uprawnieniami użytkownika, więc model sam jej nie włączy.
                if let Some(question) = self.plugins.approval_question(name).filter(|_| on) {
                    if !sink.confirm(&question).await {
                        return Err("Użytkownik nie zgodził się na włączenie tej wtyczki.".into());
                    }
                }
                self.unprepared.clear();
                self.plugins.set_enabled(name, on)
            }
            "comes_manual" => Ok(MANUAL.to_string()),
            other => match self.module_call(engine, sink, other, args).await {
                Some(outcome) => outcome,
                None => Err(format!("Nie ma narzędzia \"{other}\".")),
            },
        }
    }

    // ---- Rozmowa ----

    fn push_user(&mut self, engine: &Engine, text: String, only_for: Option<String>, to: Option<String>) {
        let author = engine.config().user.name.clone();
        self.push(Utterance { author, text, by_user: true, only_for, to, at: clock::now(), ..Default::default() });
        // Pytanie trafia do dziennika od razu, żeby przetrwało przerwanie odpowiedzi.
        self.save(engine);
    }

    /// Jedna tura: rozmowa i zapis. Praca wtyczek nad tym, co padło, zaczyna się w tle;
    /// jej wynik nakłada [`settle`](Self::settle).
    async fn turn(&mut self, engine: &mut Engine, text: Option<String>, target: Option<String>, sink: &mut dyn SessionSink) {
        let start = self.transcript.len();
        self.converse(engine, text, target, sink).await;
        self.save(engine);
        // `/new` wywołane przez model w trakcie tury skraca rozmowę; wtedy nie ma czego podsumowywać.
        let fresh = self.transcript.get(start..).unwrap_or_default();
        let finished = Finished {
            ctx: self.ctx(),
            said: fresh.iter().filter(|u| !u.tool_log).map(|u| (u.author.clone(), u.text.clone(), u.by_user)).collect(),
            tools: fresh.iter().filter(|u| u.tool_log).flat_map(|u| u.text.lines().map(String::from)).collect(),
        };
        // Praca wtyczek nad tą turą (np. zapis ustaleń przez pamięć) nie zatrzymuje rozmowy.
        self.waiting.push_back(finished);
        self.start_background(engine);
    }

    /// Ponawia ostatnią wiadomość użytkownika: usuwa ją i wszystko po niej, a potem wysyła jeszcze raz.
    async fn retry(&mut self, engine: &mut Engine, sink: &mut dyn SessionSink) {
        let Some(index) = self.transcript.iter().rposition(|u| u.by_user) else {
            return sink.event(Event::Error { author: None, message: "Nie ma wiadomości do ponowienia.".into() });
        };
        let question = self.transcript[index].clone();
        self.transcript.truncate(index);
        self.dirty = true;
        // Adresat mógł w międzyczasie zniknąć z rozmowy.
        let members = self.layout.members();
        let target = question.to.or(question.only_for).filter(|t| members.contains(&t.as_str()));
        sink.event(Event::Retry { text: question.text.clone() });
        self.turn(engine, Some(question.text), target, sink).await;
    }

    /// Stan włączonych wtyczek, o którym model ma wiedzieć przez całą rozmowę.
    fn standing(&self, engine: &Engine) -> String {
        let ctx = self.ctx();
        self.plugins.active().filter_map(|module| module.standing(engine, &ctx)).collect::<Vec<_>>().join("\n\n")
    }

    /// To, co włączone wtyczki dobrały do wypowiedzi użytkownika. Liczone raz na turę, dla wszystkich modeli.
    async fn briefing(&self, engine: &Engine, query: &str, sink: &mut dyn SessionSink) -> String {
        let ctx = self.ctx();
        let mut parts = Vec::new();
        for module in self.plugins.active() {
            if let Some(part) = module.briefing(engine, &ctx, query, sink).await {
                parts.push(part);
            }
        }
        parts.join("\n\n")
    }

    /// Rozdaje wypowiedź modelom zgodnie z układem. `text == None` to kolejna runda rozmowy modeli.
    async fn converse(&mut self, engine: &mut Engine, text: Option<String>, target: Option<String>, sink: &mut dyn SessionSink) {
        let layout = self.layout.clone();
        if let Some(text) = text {
            // W podzielonym oknie bez połączenia zaadresowaną wypowiedź widzi tylko jej adresat.
            let only_for = target.clone().filter(|_| matches!(layout, Layout::Split { linked: false, .. }));
            self.push_user(engine, text.clone(), only_for, target.clone());
            // Kontekst dobieramy do tego, co powiedział użytkownik, i doklejamy do jego wypowiedzi.
            // W turach między modelami nowego kontekstu nie ma: ten z wypowiedzi użytkownika jest w historii.
            let brief = self.briefing(engine, &text, sink).await;
            let (shown, last_standing) = self.shown(engine);
            let fresh = fresh_context(&brief, &shown);
            let standing = self.standing(engine);
            if let Some(said) = self.transcript.last_mut().filter(|said| said.by_user) {
                said.context = fresh;
                // Stan idzie w całości, ale tylko gdy różni się od tego, który model już ma.
                if last_standing.as_deref() != Some(standing.as_str()) {
                    said.standing = standing;
                }
                self.dirty = true;
            }
        }
        match layout {
            Layout::Single(model) => {
                self.speak(engine, &model, false, sink).await;
            }
            Layout::Group(members) => {
                for member in members.iter().filter(|m| target.as_ref().is_none_or(|t| t == *m)) {
                    self.speak(engine, member, false, sink).await;
                }
            }
            Layout::Split { left, right, linked: false } => {
                for member in [&left, &right].into_iter().filter(|m| target.as_ref().is_none_or(|t| t == *m)) {
                    self.speak(engine, member, true, sink).await;
                }
            }
            Layout::Split { left, right, linked: true } => {
                if let Some(target) = target {
                    self.speak(engine, &target, false, sink).await;
                    return;
                }
                let turns = engine.config().session.ai_turns;
                for turn in 0..turns * 2 {
                    // Pierwsza odpowiedź jest reakcją na użytkownika; kolejne są automatyczne.
                    if turn > 0 && sink.user_is_typing() {
                        return sink.event(Event::Paused);
                    }
                    let speaker = if turn % 2 == 0 { &left } else { &right };
                    if !self.speak(engine, speaker, false, sink).await {
                        return;
                    }
                }
            }
        }
    }

    /// Wiadomość systemowa: tożsamość, stan modeli, instrukcje wtyczek. Nic w niej nie zależy od tury:
    /// czas i to, co wtyczki dobrały do wypowiedzi, idą w wypowiedzi użytkownika. Dzięki temu początek
    /// zapytania (ta wiadomość, narzędzia, wcześniejsza rozmowa) jest w kolejnych turach taki sam
    /// i model nie przetwarza go od nowa.
    async fn system_for(&mut self, engine: &Engine, alias: &str, preamble: Option<String>) -> String {
        let config = engine.config();
        let user = if config.user.name.trim().is_empty() { "użytkownik" } else { config.user.name.trim() };
        let mut system = format!(
            "Jesteś COMES: osobisty system AI, który działa na komputerze użytkownika ({user}) i jest jego towarzyszem w pracy. \
             Nie jesteś zewnętrznym projektem ani plikami na dysku. Gdy użytkownik mówi „COMES”, „ty”, „twoje modele” \
             albo „twoje ustawienia”, mówi o Tobie.\n\
             Sam zarządzasz swoimi modelami, konfiguracją, kluczami API, oknami rozmowy i wtyczkami. Robisz to narzędziami. \
             Gdy użytkownik o coś z tego prosi, użyj narzędzia, zamiast opisywać, co mógłby zrobić sam, i nie odsyłaj go \
             do ręcznej edycji plików. Mów o sobie w pierwszej osobie.\n\
             Klucza API nigdy nie przyjmuj w rozmowie i nie proś o wklejenie go tutaj. Wywołaj models_configure: \
             użytkownik wpisze klucz w zamaskowanym polu, a Ty dostaniesz tylko informację, czy się udało.\n\
             Odpowiadaj w języku użytkownika, zwięźle. Jeśli czegoś nie wiesz i narzędzia tego nie dają, powiedz to wprost.\n\
             Wypowiedź użytkownika może zaczynać się blokiem <kontekst>. Nie pisze go użytkownik, tylko program: \
             jest w nim czas wysłania wypowiedzi i to, co wtyczki do niej dobrały, na przykład fakty z pamięci. \
             Blok podaje tylko to, czego nie było we wcześniejszych blokach tej rozmowy, więc wcześniejsze nadal \
             obowiązują; gdy coś się różni, liczy się późniejszy. Odpowiadaj na to, co użytkownik napisał pod blokiem, \
             a samego bloku nie cytuj."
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
        for module in self.plugins.loaded(&self.in_use) {
            let status = match module.prompt_status(engine) {
                status if status.is_empty() => String::new(),
                status => format!(" ({status})"),
            };
            system.push_str(&format!("\n\nWtyczka {}{status}: {}", module.name(), module.instructions()));
        }
        // Wtyczki, które czekają, kosztują jedną linię zamiast pełnej instrukcji i opisów narzędzi.
        let dormant = self.plugins.dormant(&self.in_use);
        if !dormant.is_empty() {
            let lines: Vec<String> = dormant.iter().map(|(name, about)| format!("- {name}: {about}")).collect();
            system.push_str(&format!(
                "\n\nWtyczki, które czekają na użycie. Gdy są potrzebne, wywołaj plugins_use z nazwą wtyczki, a dostaniesz jej narzędzia:\n{}",
                lines.join("\n")
            ));
        }
        if let Some(preamble) = preamble {
            system.push_str(&format!("\n\n{preamble}"));
        }
        system
    }

    /// Rozruch wtyczek, których narzędzia model dostaje w tej turze (np. start serwera MCP). Wtyczka,
    /// która nie ruszyła, jest zgłaszana raz i nie wstrzymuje kolejnych wypowiedzi.
    async fn prepare_plugins(&mut self, engine: &Engine, sink: &mut dyn SessionSink) {
        let mut failed: Vec<(String, String)> = Vec::new();
        for module in self.plugins.loaded(&self.in_use) {
            if self.unprepared.iter().any(|name| name == module.name()) {
                continue;
            }
            if let Err(problem) = module.prepare(engine).await {
                failed.push((module.name().to_string(), problem));
            }
        }
        for (name, problem) in failed {
            sink.event(Event::Notice(format!("{problem}. Po poprawce: /plugins reload.")));
            self.unprepared.push(name);
        }
    }

    /// Jedna odpowiedź modelu, razem z pętlą narzędzi. Zwraca `false`, gdy model zawiódł.
    async fn speak(&mut self, engine: &mut Engine, alias: &str, private: bool, sink: &mut dyn SessionSink) -> bool {
        let (history, user, preamble) = self.view_for(engine, alias);
        self.prepare_plugins(engine, sink).await;
        sink.event(Event::Speaking { author: alias.to_string() });
        let start = Instant::now();
        let mut followup: Vec<ChatMessage> = Vec::new();
        let mut tool_log: Vec<String> = Vec::new();
        let (mut input_tokens, mut output_tokens, mut cached_tokens) = (None::<u64>, None::<u64>, None::<u64>);
        let add = |total: &mut Option<u64>, part: Option<u64>| {
            if let Some(part) = part {
                *total = Some(total.unwrap_or(0) + part);
            }
        };

        for round in 0..=MAX_TOOL_ROUNDS {
            // W każdej rundzie od nowa: model mógł przed chwilą włączyć wtyczkę albo zmienić konfigurację.
            let system = self.system_for(engine, alias, preamble.clone()).await;
            let tools = self.tools();
            let request = ChatRequest {
                system: Some(system),
                history: history.clone(),
                user: user.clone(),
                followup: followup.clone(),
                // W ostatniej rundzie model nie dostaje narzędzi, więc musi odpowiedzieć tekstem.
                tools: if round < MAX_TOOL_ROUNDS { tools } else { Vec::new() },
                max_tokens: ANSWER_MAX_TOKENS,
                quick: false,
                // Kolejne kroki i kolejne tury zaczynają się tak samo, więc opłaca się zapamiętać początek.
                cache: true,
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
                    sink.event(Event::Error { author: Some(alias.to_string()), message: format!("{e}. /retry ponawia wiadomość.") });
                    return false;
                }
            };
            add(&mut input_tokens, response.input_tokens);
            add(&mut output_tokens, response.output_tokens);
            add(&mut cached_tokens, response.cached_tokens);

            if response.tool_calls.is_empty() {
                let text = if response.text.trim().is_empty() { "(model nie dodał komentarza)".to_string() } else { response.text };
                let only_for = private.then(|| alias.to_string());
                if !tool_log.is_empty() {
                    self.push(Utterance {
                        author: alias.to_string(),
                        text: tool_log.join("\n"),
                        only_for: only_for.clone(),
                        tool_log: true,
                        ..Default::default()
                    });
                }
                self.push(Utterance { author: alias.to_string(), text: text.clone(), only_for, ..Default::default() });
                sink.event(Event::Reply { author: alias.to_string(), text, model: response.model, cloud, input_tokens, output_tokens, cached_tokens, elapsed: start.elapsed() });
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
                    tool_log.push(format!("{}({}) -> {}", call.name, call.arguments, short.replace('\n', " ")));
                }
                results.push(ToolResult { id: call.id.clone(), name: call.name.clone(), content, is_error });
            }
            followup.push(ChatMessage::tool_results(results));
        }
        false
    }

    /// Okno rozmowy z perspektywy jednego modelu: jego własne wypowiedzi mają rolę asystenta,
    /// wszystkie pozostałe rolę użytkownika, a przy wielu uczestnikach także znacznik nadawcy.
    fn view_for(&mut self, engine: &Engine, alias: &str) -> (Vec<ChatMessage>, String, Option<String>) {
        let cut = cut_point(self.visible(alias).len(), engine.config().session.history_messages);
        // Gdy starsze wypowiedzi wypadły z okna, ich miejsce zajmuje streszczenie rozmowy pisane przez pamięć.
        let earlier = self
            .earlier_summary(engine, alias, cut)
            .map(|summary| format!("[Wcześniejsza część tej rozmowy nie jest już widoczna. Jej streszczenie: {summary}]"));
        let visible = self.visible(alias);
        let visible = &visible[cut..];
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
                (false, true) => (Role::User, with_context(utterance, tag_message(&utterance.author, &utterance.text, false))),
                (false, false) => (Role::User, with_context(utterance, utterance.text.clone())),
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
        // Streszczenie stoi na początku historii, nie w wiadomości systemowej: po przesunięciu okna
        // zmienia się wtedy tylko rozmowa, a instrukcja i narzędzia zostają takie same.
        if let Some(note) = earlier {
            match turns.first_mut() {
                Some(first) => first.content = format!("{note}\n\n{}", first.content),
                None => turns.push(ChatMessage::user(note)),
            }
        }
        let user = match turns.last() {
            Some(last) if last.role == Role::User => turns.pop().map(|m| m.content).unwrap_or_default(),
            _ => "Kontynuuj.".to_string(),
        };
        let others_note = tagged.then(|| {
            format!(
                "W tej rozmowie biorą udział też inne modele: {}. Wypowiedzi użytkownika ({}) i tych modeli dostajesz \
                 w znacznikach <message from=\"nadawca\">. Odpowiadaj tylko we własnym imieniu i nie używaj tych znaczników w odpowiedzi.",
                others.join(", "),
                engine.config().user.name
            )
        });
        (turns, user, others_note)
    }

    /// Wypowiedzi, które widzi dany model.
    fn visible(&self, alias: &str) -> Vec<&Utterance> {
        self.transcript.iter().filter(|u| u.only_for.as_deref().is_none_or(|only| only == alias)).collect()
    }

    /// Streszczenie części rozmowy, która wypadła z okna. Pobierane raz na każde przesunięcie okna:
    /// pamięć poprawia streszczenie po każdej turze, a zmiana tekstu na początku historii kazałaby
    /// modelowi przetwarzać całą rozmowę od nowa.
    fn earlier_summary(&mut self, engine: &Engine, alias: &str, cut: usize) -> Option<String> {
        let id = self.id.filter(|_| cut > 0)?;
        if let Some(known) = self.earlier.iter().find(|e| e.session == id && e.alias == alias && e.cut == cut) {
            return Some(known.summary.clone());
        }
        let summary = engine.sessions().get(id).ok().flatten().map(|record| record.info.summary).filter(|s| !s.is_empty())?;
        self.earlier.retain(|e| e.alias != alias);
        self.earlier.push(Earlier { session: id, alias: alias.to_string(), cut, summary: summary.clone() });
        Some(summary)
    }

    /// Co każdy uczestnik rozmowy ma już w widocznej historii: pozycje kontekstu i ostatni stan wtyczek.
    fn shown(&self, engine: &Engine) -> (HashSet<String>, Option<String>) {
        let keep = engine.config().session.history_messages;
        let mut common: Option<(HashSet<String>, Option<String>)> = None;
        for alias in self.layout.members() {
            let visible = self.visible(alias);
            let window = &visible[cut_point(visible.len(), keep)..];
            let keys: HashSet<String> = window.iter().flat_map(|u| context_keys(&u.context)).collect();
            let standing = window.iter().rev().find(|u| !u.standing.is_empty()).map(|u| u.standing.clone());
            common = Some(match common {
                None => (keys, standing),
                // Liczy się tylko to, co widzą wszyscy: blok jest wspólny dla całej tury.
                Some((keys_so_far, standing_so_far)) => {
                    (keys_so_far.intersection(&keys).cloned().collect(), standing_so_far.filter(|s| Some(s) == standing.as_ref()))
                }
            });
        }
        common.unwrap_or_default()
    }
}

#[cfg(test)]
mod tests;
