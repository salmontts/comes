use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use comes_graph::{activate_from, render, ActivationParams, GraphStore, NodeId, SessionLog, Space, SqliteGraph, Subgraph};
use comes_llm::{ChatRequest, ChatResponse, LlmProvider, ModelConfig};

use comes_system1::{cascade, sanitize, Answer as Verdict, Decider, DeciderError, HttpDecider, Question, RuleDecider};

use crate::extract::{parse_facts, EXTRACTION_PROMPT};
use crate::handoff::{ConfiguredTarget, HandoffTarget};
use crate::router::{self, Depth, Route, Q_DEPTH, Q_INTENT, Q_MEMORY};
use crate::{system, Config, CoreError, Result};

/// Aktywacja węzła użytkownika dołączanego do każdego zapytania.
const USER_SEED: f32 = 0.6;
/// Minimalna ocena dopasowania, przy której węzeł z przestrzeni `system` startuje aktywację.
const SYSTEM_MIN_MATCH: f32 = 1.0;
/// Szacunek: jeden token to około trzech znaków polskiego tekstu.
const CHARS_PER_TOKEN: usize = 3;
/// Limit długości odpowiedzi modelu.
const ANSWER_MAX_TOKENS: u32 = 16_000;

const SYSTEM_PROMPT: &str = "\
Jesteś COMES, osobistym asystentem. Nie masz historii rozmowy. Twoją pamięcią jest graf wiedzy, \
z którego dostajesz tylko fakty dobrane do bieżącego pytania. Opieraj się na nich, gdy są istotne. \
Jeśli fakty nie wystarczają do odpowiedzi, powiedz to wprost zamiast zgadywać. \
Odpowiadaj zwięźle, w języku pytania.";

/// Tworzy adapter dla aliasu z konfiguracji. Podmieniany w testach.
pub type ProviderFactory =
    Box<dyn Fn(&str, &ModelConfig) -> comes_llm::Result<Box<dyn LlmProvider>> + Send + Sync>;

/// Wypowiedź przekazywana do ekstrakcji faktów.
pub struct Said<'a> {
    pub author: &'a str,
    pub text: &'a str,
    /// Tylko wypowiedzi użytkownika są źródłem faktów.
    pub by_user: bool,
}

/// Opakowuje wypowiedź w znacznik nadawcy. Treść nie może zamknąć znacznika sama.
pub fn tag_message(author: &str, text: &str, target: bool) -> String {
    let author = author.replace(['"', '<', '>'], "");
    let text = text.replace("</message>", "&lt;/message>");
    let target = if target { " target=\"true\"" } else { "" };
    format!("<message from=\"{author}\"{target}>{text}</message>")
}

/// Fakt w postaci trójki: podmiot, relacja, obiekt.
#[derive(Clone, Debug, PartialEq)]
pub struct Fact {
    pub subject: String,
    pub subject_kind: String,
    pub relation: String,
    pub object: String,
    pub object_kind: String,
    pub weight: f32,
}

impl Fact {
    pub fn new(subject: &str, relation: &str, object: &str) -> Self {
        Self {
            subject: subject.into(),
            subject_kind: String::new(),
            relation: relation.into(),
            object: object.into(),
            object_kind: String::new(),
            weight: 1.0,
        }
    }
}

/// To, co model dostaje z pamięci: tekst oraz podgraf, z którego powstał.
#[derive(Clone, Debug)]
pub struct Context {
    pub text: String,
    pub subgraph: Subgraph,
}

#[derive(Clone, Debug)]
pub struct Answer {
    pub response: ChatResponse,
    pub context: Context,
    pub alias: String,
    /// Czy zapytanie wyszło poza maszynę.
    pub cloud: bool,
}

/// Uchwyt równoległego wywołania modelu (`spawn_complete`): odpowiedź i czas trwania.
pub type SpawnedCompletion = tokio::task::JoinHandle<(comes_llm::Result<ChatResponse>, std::time::Duration)>;

/// Wynik polecenia handoff: co zostało (albo zostałoby) przekazane.
#[derive(Clone, Debug)]
pub struct Handoff {
    /// Treść po sformatowaniu przez cel.
    pub payload: String,
    pub context: Context,
}

pub struct Engine {
    config: Config,
    graph: Box<dyn GraphStore>,
    home: Option<PathBuf>,
    rules: RuleDecider,
    /// Model decyzyjny, jeśli jest skonfigurowany.
    system1: Option<HttpDecider>,
    /// Własna fabryka adapterów; bez niej adaptery powstają z konfiguracji i kluczy.
    providers: Option<ProviderFactory>,
    /// Klucze API z pliku `.env` w katalogu danych. Nigdy nie trafiają do `config.toml` ani do logów.
    secrets: std::collections::BTreeMap<String, String>,
    /// Historia rozmów. Leży w tym samym pliku co graf, ale ma własne połączenie.
    sessions: SessionLog,
}

/// Ustawia `klucz = wartość` w tekście `config.toml`, zachowując komentarze i resztę pliku.
/// `section == None` oznacza klucz najwyższego poziomu. Brakująca sekcja jest dopisywana na końcu.
fn edit_config_text(text: &str, section: Option<&str>, key: &str, value: &str) -> String {
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    let is_header = |line: &str| line.trim_start().starts_with('[');
    let entry = format!("{key} = {value}");
    let start = match section {
        None => 0,
        Some(section) => match lines.iter().position(|line| line.trim() == format!("[{section}]")) {
            Some(header) => header + 1,
            None => {
                lines.extend([String::new(), format!("[{section}]"), entry]);
                return lines.join("\n") + "\n";
            }
        },
    };
    let end = lines[start..].iter().position(|line| is_header(line)).map_or(lines.len(), |offset| start + offset);
    let holds_key = |line: &String| line.trim_start().strip_prefix(key).is_some_and(|rest| rest.trim_start().starts_with('='));
    match lines[start..end].iter().position(holds_key) {
        Some(offset) => lines[start + offset] = entry,
        None => lines.insert(start, entry),
    }
    lines.join("\n") + "\n"
}

/// Wczytuje linie `NAZWA=wartość`. Puste linie i komentarze są pomijane.
fn parse_env(text: &str) -> std::collections::BTreeMap<String, String> {
    text.lines()
        .filter_map(|line| line.trim().strip_prefix("export ").unwrap_or(line.trim()).split_once('='))
        .filter(|(name, _)| !name.trim().is_empty() && !name.trim_start().starts_with('#'))
        .map(|(name, value)| (name.trim().to_string(), value.trim().trim_matches(['"', '\'']).to_string()))
        .filter(|(_, value)| !value.is_empty())
        .collect()
}

/// Warstwa między regułami a modelem decyzyjnym: jeśli wejście trafia
/// w nazwę węzła w grafie, pamięć jest potrzebna.
struct GraphHit(bool);

#[async_trait::async_trait]
impl Decider for GraphHit {
    fn name(&self) -> &str {
        "graf"
    }
    async fn decide(
        &self,
        _: &str,
        questions: &[&Question],
    ) -> std::result::Result<std::collections::BTreeMap<String, Verdict>, DeciderError> {
        let mut answers = std::collections::BTreeMap::new();
        if self.0 && questions.iter().any(|q| q.key == Q_MEMORY) {
            answers.insert(Q_MEMORY.to_string(), Verdict { choice: "graph".into(), confidence: 0.9 });
        }
        Ok(answers)
    }
}

impl Engine {
    /// Otwiera katalog danych: konfigurację i graf. Tworzy je, jeśli ich nie ma.
    pub fn open(home: &Path) -> Result<Self> {
        std::fs::create_dir_all(home)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // Pamięć jest prywatna: katalog dostępny tylko dla właściciela.
            std::fs::set_permissions(home, std::fs::Permissions::from_mode(0o700))?;
        }
        let config = Config::load_or_create(&home.join("config.toml"))?;
        let graph = SqliteGraph::open(home.join("graph.db"))?;
        let mut engine = Self::with_parts(config, Box::new(graph))?;
        engine.home = Some(home.to_path_buf());
        engine.sessions = SessionLog::open(home.join("graph.db"))?;
        engine.import_legacy_session(home);
        match std::fs::read_to_string(home.join(".env")) {
            Ok(text) => engine.secrets = parse_env(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        system::sync(engine.graph.as_mut(), &engine.config, home)?;
        Ok(engine)
    }

    /// Silnik na podanym magazynie grafu, bez plików na dysku.
    pub fn with_parts(config: Config, graph: Box<dyn GraphStore>) -> Result<Self> {
        let s1 = &config.system1;
        let system1 = match &s1.base_url {
            Some(url) => {
                let key = s1.api_key_env.as_deref().and_then(|n| std::env::var(n).ok()).filter(|k| !k.trim().is_empty());
                let timeout = std::time::Duration::from_millis(s1.timeout_ms);
                Some(HttpDecider::new(url, &s1.model, key, timeout).map_err(|e| CoreError::Config(format!("[system1]: {e}")))?)
            }
            None => None,
        };
        let mut engine = Self {
            config,
            graph,
            home: None,
            rules: router::default_rules(),
            system1,
            providers: None,
            secrets: Default::default(),
            sessions: SessionLog::in_memory()?,
        };
        let name = engine.config.user.name.trim().to_string();
        if !name.is_empty() {
            engine.graph.upsert_node(Space::User, "User", &name)?;
        }
        Ok(engine)
    }

    /// Rozmowa zapisana przez wcześniejszą wersję w jednym pliku `session.json` trafia do dziennika
    /// jako zwykła rozmowa. Plik zostaje pod inną nazwą, żeby nie importować go drugi raz.
    fn import_legacy_session(&self, home: &Path) {
        let path = home.join("session.json");
        let Ok(body) = std::fs::read(&path) else { return };
        let Ok(saved) = serde_json::from_slice::<serde_json::Value>(&body) else { return };
        let Some(transcript) = saved["transcript"].as_array().filter(|t| !t.is_empty()) else { return };
        let messages = transcript.iter().filter(|u| u["tool_log"] != true).count();
        let at = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or_else(crate::clock::now, |d| d.as_secs() as i64);
        let layout = saved["layout"].to_string();
        let imported = self
            .sessions
            .create(at, &layout)
            .and_then(|id| self.sessions.save(id, at, &layout, &saved["transcript"].to_string(), messages));
        if imported.is_ok() {
            let _ = std::fs::rename(&path, home.join("session.json.imported"));
        }
    }

    /// Historia rozmów.
    pub fn sessions(&self) -> &SessionLog {
        &self.sessions
    }

    /// Zmienia jeden wpis w `config.toml` i zaczyna używać nowej konfiguracji. Plik jest zapisywany
    /// dopiero wtedy, gdy nowa treść jest poprawną konfiguracją.
    fn set_config_value(&mut self, section: Option<&str>, key: &str, value: &str) -> Result<()> {
        let Some(home) = self.home.clone() else {
            // Silnik bez plików: ta sama zmiana na konfiguracji w pamięci.
            let text = toml::to_string(&self.config).map_err(|e| CoreError::Config(e.to_string()))?;
            self.config = Config::parse(&edit_config_text(&text, section, key, value))?;
            return Ok(());
        };
        let path = home.join("config.toml");
        let text = edit_config_text(&std::fs::read_to_string(&path)?, section, key, value);
        let config = Config::parse(&text).map_err(|e| CoreError::Config(format!("{}: {e}", path.display())))?;
        std::fs::write(&path, text)?;
        self.config = config;
        system::sync(self.graph.as_mut(), &self.config, &home)?;
        Ok(())
    }

    /// Ustawia model pamięci (`memory.model`) i zapisuje go w `config.toml`.
    pub fn set_memory_model(&mut self, alias: &str) -> Result<()> {
        let alias = self.config.model(Some(alias))?.0.to_string();
        self.set_config_value(Some("memory"), "model", &format!("\"{alias}\""))
    }

    /// Włącza albo wyłącza jedną z funkcji pamięci: `scout` albo `auto_extract`.
    pub fn set_memory_flag(&mut self, key: &str, on: bool) -> Result<()> {
        if !matches!(key, "scout" | "auto_extract") {
            return Err(CoreError::Config(format!("nieznane ustawienie pamięci: {key}")));
        }
        self.set_config_value(Some("memory"), key, if on { "true" } else { "false" })
    }

    /// To samo co [`ask_memory_model`](Self::ask_memory_model), ale jako zadanie w tle: zwraca od razu,
    /// a odpowiedź modelu przychodzi przez uchwyt. Silnik nie jest w tym czasie zajęty.
    pub fn spawn_memory_request(
        &self,
        system: String,
        user: String,
        max_tokens: u32,
        timeout: std::time::Duration,
    ) -> Result<tokio::task::JoinHandle<std::result::Result<String, String>>> {
        let alias = self.config.memory_model().to_string();
        let (alias, model, provider) = self.provider(Some(&alias))?;
        let (logged, veil) = self.veil_for_log(self.veils(model), &[&user, &system]);
        self.log_outbound(serde_json::json!({
            "alias": alias, "model": model.model, "cloud": model.provider.is_cloud(), "purpose": "memory", "query": logged[0],
            "veil": veil,
        }))?;
        let alias = alias.to_string();
        let request = ChatRequest { system: Some(system), user, max_tokens, quick: true, ..Default::default() };
        Ok(tokio::spawn(async move {
            match tokio::time::timeout(timeout, provider.complete(&request)).await {
                Ok(response) => response.map(|r| r.text).map_err(|e| e.to_string()),
                Err(_) => Err(format!("model pamięci \"{alias}\" nie odpowiedział w ciągu {} s", timeout.as_secs())),
            }
        }))
    }

    /// Jedno krótkie zapytanie do modelu pamięci, bez narzędzi i bez strumieniowania, z limitem czasu.
    pub async fn ask_memory_model(&self, system: String, user: String, max_tokens: u32, timeout: std::time::Duration) -> Result<String> {
        let alias = self.config.memory_model().to_string();
        let (alias, model, provider) = self.provider(Some(&alias))?;
        let (logged, veil) = self.veil_for_log(self.veils(model), &[&user, &system]);
        self.log_outbound(serde_json::json!({
            "alias": alias, "model": model.model, "cloud": model.provider.is_cloud(), "purpose": "memory", "query": logged[0],
            "veil": veil,
        }))?;
        // `quick`: bez rozumowania, bo to krótkie zadanie i liczy się czas.
        let request = ChatRequest { system: Some(system), user, max_tokens, quick: true, ..Default::default() };
        match tokio::time::timeout(timeout, provider.complete(&request)).await {
            Ok(response) => Ok(response?.text),
            Err(_) => Err(CoreError::Memory(format!("model pamięci \"{alias}\" nie odpowiedział w ciągu {} s", timeout.as_secs()))),
        }
    }

    /// Podmienia sposób tworzenia adapterów modeli (testy, własne adaptery).
    pub fn set_provider_factory(&mut self, factory: ProviderFactory) {
        self.providers = Some(factory);
    }

    pub(crate) fn provider(&self, alias: Option<&str>) -> Result<(&str, &ModelConfig, Box<dyn LlmProvider>)> {
        let (alias, model) = self.config.model(alias)?;
        let provider = match &self.providers {
            Some(factory) => factory(alias, model)?,
            None => comes_llm::build_with(model, &|name| self.key(name))?,
        };
        // Privacy Veil: wszystko, co idzie do chmury, przechodzi przez pseudonimizację.
        let provider: Box<dyn LlmProvider> = if self.veils(model) {
            Box::new(comes_llm::Veiled::new(provider, self.known_secrets()))
        } else {
            provider
        };
        Ok((alias, model, provider))
    }

    /// Czy zapytania do tego modelu przechodzą przez Privacy Veil.
    fn veils(&self, model: &ModelConfig) -> bool {
        self.config.privacy.veil && model.provider.is_cloud()
    }

    /// Wartości maskowane zawsze: klucze z `.env` i klucze API skonfigurowanych modeli.
    fn known_secrets(&self) -> Vec<String> {
        let mut known: Vec<String> = self.secrets.values().cloned().collect();
        known.extend(self.config.models.values().filter_map(comes_llm::key_env).filter_map(|name| comes_llm::env_key(&name)));
        known
    }

    /// Teksty do wpisu w `outbound.log` i licznik Privacy Veil.
    /// Gdy `veil` jest włączone, w logu ląduje wersja zamaskowana (ta sama, która poszła do chmury),
    /// bo `outbound.log` jest wystawiany przez `comes serve --web`. Licznik to `null`, gdy nic nie zamaskowano.
    fn veil_for_log(&self, veil: bool, texts: &[&str]) -> (Vec<String>, serde_json::Value) {
        if !veil {
            return (texts.iter().map(|t| t.to_string()).collect(), serde_json::Value::Null);
        }
        let mut v = comes_llm::Veil::new(self.known_secrets());
        let masked = texts.iter().map(|t| v.mask(t)).collect();
        let audit = if v.total() == 0 {
            serde_json::Value::Null
        } else {
            let mut map = serde_json::Map::new();
            map.insert("total".into(), v.total().into());
            for (kind, n) in v.counts() {
                map.insert(kind.into(), n.into());
            }
            serde_json::Value::Object(map)
        };
        (masked, audit)
    }

    /// Klucz API: najpierw zmienna środowiskowa, potem plik `.env` z katalogu danych.
    fn key(&self, name: &str) -> Option<String> {
        comes_llm::env_key(name).or_else(|| self.secrets.get(name).cloned())
    }

    /// Sekret dla wtyczki (np. token serwera MCP): zmienna środowiskowa albo wpis z `.env`.
    pub(crate) fn secret(&self, name: &str) -> Option<String> {
        self.key(name)
    }

    /// Zapisuje klucz API w `.env` w katalogu danych (uprawnienia 0600) i od razu zaczyna go używać.
    /// Wartość nie trafia do `config.toml`, do grafu ani do `outbound.log`.
    pub fn set_secret(&mut self, name: &str, value: &str) -> Result<()> {
        let (name, value) = (name.trim(), value.trim());
        let valid_name = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !valid_name || value.is_empty() || value.contains(['\n', '\r']) {
            return Err(CoreError::Config("klucz API jest pusty albo zawiera znak nowej linii".into()));
        }
        self.secrets.insert(name.to_string(), value.to_string());
        let Some(home) = &self.home else {
            return Ok(());
        };
        let body: String = self.secrets.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
        let path = home.join(".env");
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            options.mode(0o600);
            // Plik mógł już istnieć z szerszymi uprawnieniami.
            if path.exists() {
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
            }
        }
        options.open(&path)?.write_all(body.as_bytes())?;
        Ok(())
    }

    /// Nazwa zmiennej z kluczem dla modelu o podanym aliasie i to, czy klucz już jest.
    pub fn key_status(&self, alias: &str) -> Result<Option<(String, bool)>> {
        let (_, model) = self.config.model(Some(alias))?;
        Ok(comes_llm::key_env(model).map(|name| {
            let present = self.key(&name).is_some();
            (name, present)
        }))
    }

    /// Dodaje wpis `[models.<alias>]` do `config.toml`.
    pub fn add_model(&mut self, alias: &str, model: ModelConfig) -> Result<()> {
        self.append_model(alias, model, "Model dodany w rozmowie.")
    }

    /// Nadaje modelowi dodatkową nazwę i zapisuje ją w `config.toml` jako `[models.<ksywka>]`.
    /// To jawna akcja użytkownika; nie jest wystawiona przez gniazdo (ADR-010).
    pub fn add_model_alias(&mut self, source: &str, nickname: &str) -> Result<()> {
        let nickname = nickname.trim().to_lowercase();
        let valid = !nickname.is_empty()
            && nickname.len() <= 32
            && nickname.starts_with(|c: char| c.is_ascii_alphabetic())
            && nickname.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        if !valid {
            return Err(CoreError::Config(format!(
                "ksywka \"{nickname}\" jest niepoprawna: dozwolone są litery bez polskich znaków, cyfry, \"-\" i \"_\", zaczynając od litery"
            )));
        }
        let (source, model) = self.config.model(Some(source))?;
        let (source, model) = (source.to_string(), model.clone());
        self.append_model(&nickname, model, &format!("Ksywka modelu \"{source}\", nadana w rozmowie."))
    }

    fn append_model(&mut self, alias: &str, model: ModelConfig, comment: &str) -> Result<()> {
        let alias = alias.to_string();
        match self.config.models.get(&alias) {
            Some(existing) if *existing == model => return Ok(()),
            Some(existing) => {
                return Err(CoreError::Config(format!(
                    "nazwa \"{alias}\" jest już zajęta przez model {}",
                    existing.model
                )))
            }
            None => {}
        }
        let Some(home) = self.home.clone() else {
            self.config.models.insert(alias, model);
            return Ok(());
        };
        let path = home.join("config.toml");
        let mut text = std::fs::read_to_string(&path)?;
        let entry = toml::to_string(&model).map_err(|e| CoreError::Config(e.to_string()))?;
        if !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&format!("\n# {comment}\n[models.{alias}]\n{entry}"));
        // Plik jest zapisywany dopiero wtedy, gdy nowa treść jest poprawną konfiguracją.
        let config = Config::parse(&text).map_err(|e| CoreError::Config(format!("{}: {e}", path.display())))?;
        std::fs::write(&path, text)?;
        self.config = config;
        system::sync(self.graph.as_mut(), &self.config, &home)?;
        Ok(())
    }

    /// Ustawia model domyślny i zapisuje go w `config.toml`. Jawna akcja użytkownika (ADR-010).
    pub fn set_default_model(&mut self, alias: &str) -> Result<()> {
        let alias = self.config.model(Some(alias))?.0.to_string();
        self.set_config_value(None, "default_model", &format!("\"{alias}\""))
    }

    /// Czy model o podanym aliasie da się teraz wywołać. Niczego do modelu nie wysyła.
    pub async fn model_readiness(&self, alias: &str) -> Result<comes_llm::Readiness> {
        let (_, model) = self.config.model(Some(alias))?;
        Ok(comes_llm::check_with(model, &|name| self.key(name)).await)
    }

    /// Nazwa celu handoffu wymieniona w zdaniu, jeśli jest.
    pub fn handoff_target_in(&self, text: &str) -> Option<String> {
        let lower = text.to_lowercase();
        let words: Vec<&str> = lower.split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-').collect();
        self.handoff_names().into_iter().find(|n| words.contains(&n.to_lowercase().as_str()))
    }

    /// Nazwy celów handoffu; `stdout` jest dostępny zawsze.
    pub fn handoff_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.config.handoff.keys().cloned().collect();
        if !names.iter().any(|n| n == "stdout") {
            names.push("stdout".into());
        }
        names
    }

    /// Katalog danych, jeśli silnik działa na plikach.
    pub fn home(&self) -> Option<&Path> {
        self.home.as_deref()
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn graph(&self) -> &dyn GraphStore {
        self.graph.as_ref()
    }

    /// Graf do zmian, których nie da się wyrazić jako zapis faktu (status, zmiana nazwy, wycofanie faktu).
    pub fn graph_mut(&mut self) -> &mut dyn GraphStore {
        self.graph.as_mut()
    }

    fn user_node(&self) -> Result<Option<NodeId>> {
        let name = self.config.user.name.trim();
        if name.is_empty() {
            return Ok(None);
        }
        Ok(self.graph.find_node(Space::User, name)?.map(|n| n.id))
    }

    /// Węzeł o nazwie użytkownika zawsze trafia do przestrzeni `user`.
    fn space_for(&self, name: &str, default: Space) -> Space {
        let user = self.config.user.name.trim();
        if !user.is_empty() && name.trim().to_lowercase() == user.to_lowercase() {
            Space::User
        } else {
            default
        }
    }

    /// Zapisuje fakt w grafie. `space` dotyczy węzłów innych niż użytkownik.
    pub fn remember(&mut self, fact: &Fact, space: Space) -> Result<()> {
        let subject_space = self.space_for(&fact.subject, space);
        let object_space = self.space_for(&fact.object, space);
        let subject = self.graph.upsert_node(subject_space, &fact.subject_kind, &fact.subject)?;
        let object = self.graph.upsert_node(object_space, &fact.object_kind, &fact.object)?;
        self.graph.upsert_edge(subject, &fact.relation, object, fact.weight)?;
        Ok(())
    }

    /// Usuwa węzeł o podanej nazwie razem z jego krawędziami.
    pub fn forget(&mut self, space: Space, name: &str) -> Result<bool> {
        match self.graph.find_node(space, name)? {
            Some(node) => Ok(self.graph.remove_node(node.id)?),
            None => Ok(false),
        }
    }

    /// Wycina z grafu kontekst dla zapytania, w granicach budżetu z konfiguracji.
    pub fn context(&self, query: &str) -> Result<Context> {
        self.context_with(query, &[])
    }

    /// Jak [`context`](Self::context), ale z dodatkowymi węzłami startowymi, np. wskazanymi przez model pamięci.
    pub fn context_with(&self, query: &str, extra: &[(NodeId, f32)]) -> Result<Context> {
        let mut seeds = extra.to_vec();
        for (id, score) in self.query_seeds(query)? {
            if !seeds.iter().any(|(known, _)| *known == id) {
                seeds.push((id, score));
            }
        }
        seeds.extend(self.user_node()?.map(|id| (id, USER_SEED)));
        let limits = &self.config.context;
        let params = ActivationParams {
            max_nodes: limits.max_nodes,
            max_hops: limits.max_hops,
            ..Default::default()
        };
        let subgraph = activate_from(self.graph.as_ref(), &seeds, params)?;
        let text = render(&subgraph, limits.max_tokens * CHARS_PER_TOKEN);
        Ok(Context { text, subgraph })
    }

    /// Węzły, których nazwy pasują do słów zapytania.
    fn query_seeds(&self, query: &str) -> Result<Vec<(NodeId, f32)>> {
        let mut seeds: Vec<(NodeId, f32)> = Vec::new();
        for (id, score) in self.graph.search(query)? {
            // Opis samego COMES trafia do kontekstu tylko przy wyraźnym trafieniu.
            // Inaczej pytanie o projekt „COMES” wciągałoby cały podgraf systemowy.
            let system = self.graph.node(id)?.is_some_and(|n| n.space == Space::System);
            if !system || score >= SYSTEM_MIN_MATCH {
                seeds.push((id, score));
            }
        }
        Ok(seeds)
    }

    /// System 1: decyduje, co zrobić z luźnym tekstem, bez wołania dużego modelu.
    /// Kolejność warstw: reguły, trafienie w grafie, model decyzyjny (jeśli jest).
    pub async fn route(&self, text: &str) -> Result<Route> {
        let start = std::time::Instant::now();
        let text = sanitize(text);
        if text.is_empty() {
            return Err(CoreError::Router("wejście jest puste".into()));
        }
        let graph_hit = GraphHit(!self.query_seeds(&text)?.is_empty());
        let mut layers: Vec<&dyn Decider> = vec![&self.rules, &graph_hit];
        if let Some(model) = &self.system1 {
            layers.push(model);
        }
        let outcome = cascade(&layers, &text, &router::questions(), self.config.system1.confidence).await;

        if let Some(model) = self.system1.as_ref().filter(|m| !m.is_local()) {
            if outcome.layers.iter().any(|l| l.name == model.name()) {
                let (logged, veil) = self.veil_for_log(self.config.privacy.veil, &[&text]);
                self.log_outbound(serde_json::json!({ "system1": model.base_url(), "cloud": true, "query": logged[0], "veil": veil }))?;
            }
        }
        let depth = if outcome.choice(Q_DEPTH) == Some("deep") { Depth::Deep } else { Depth::Fast };
        let alias = match depth {
            Depth::Fast => &self.config.router.fast,
            Depth::Deep => &self.config.router.deep,
        };
        Ok(Route {
            intent: router::intent_from(outcome.choice(Q_INTENT).unwrap_or_default()),
            needs_memory: outcome.choice(Q_MEMORY) != Some("none"),
            depth,
            model: alias.clone().unwrap_or_else(|| self.config.default_model.clone()),
            text,
            outcome,
            elapsed: start.elapsed(),
        })
    }

    /// Pyta model wybrany przez router. Graf jest dołączany tylko wtedy, gdy router uznał go za potrzebny.
    pub async fn ask_routed(&self, route: &Route) -> Result<Answer> {
        self.ask_inner(Some(&route.model), &route.text, route.needs_memory).await
    }

    fn request(&self, query: &str, context: &Context) -> ChatRequest {
        let system = if context.text.is_empty() {
            format!("{SYSTEM_PROMPT}\n\nGraf nie zawiera faktów związanych z tym pytaniem.")
        } else {
            format!("{SYSTEM_PROMPT}\n\nFakty z grafu:\n{}", context.text)
        };
        ChatRequest { system: Some(system), history: Vec::new(), user: query.to_string(), max_tokens: ANSWER_MAX_TOKENS, ..Default::default() }
    }

    /// Pyta podany model. Jedynym kontekstem jest wycinek grafu.
    pub async fn ask_with(&self, provider: &dyn LlmProvider, query: &str) -> Result<(ChatResponse, Context)> {
        let context = self.context(query)?;
        let response = provider.complete(&self.request(query, &context)).await?;
        Ok((response, context))
    }

    /// Pyta model wskazany aliasem z konfiguracji (albo domyślny).
    pub async fn ask(&self, alias: Option<&str>, query: &str) -> Result<Answer> {
        self.ask_inner(alias, query, true).await
    }

    /// Zapytanie, które dostałby model dla tej decyzji routera.
    pub fn routed_request(&self, route: &Route) -> Result<(ChatRequest, Context)> {
        self.build_request(&route.text, route.needs_memory)
    }

    fn build_request(&self, query: &str, use_memory: bool) -> Result<(ChatRequest, Context)> {
        if use_memory {
            let context = self.context(query)?;
            return Ok((self.request(query, &context), context));
        }
        let mut request = self.request(query, &Context { text: String::new(), subgraph: Subgraph::default() });
        request.system = Some(format!("{SYSTEM_PROMPT}\n\nDo tego pytania nie dołączono faktów z grafu."));
        Ok((request, Context { text: String::new(), subgraph: Subgraph::default() }))
    }

    /// Wysyła gotowe zapytanie do modelu o podanym aliasie i zapisuje je w `outbound.log`.
    /// Fragmenty odpowiedzi trafiają do `text` na bieżąco, jeśli adapter to umie.
    /// Zwraca odpowiedź oraz to, czy zapytanie wyszło poza maszynę.
    pub async fn complete(&self, alias: &str, request: &ChatRequest, text: comes_llm::TextSink) -> Result<(ChatResponse, bool)> {
        let (alias, model, provider) = self.provider(Some(alias))?;
        let mut sent: Vec<&str> = request.history.iter().map(|m| m.content.as_str()).collect();
        sent.push(&request.user);
        sent.extend(request.followup.iter().flat_map(|m| m.tool_results.iter().map(|r| r.content.as_str())));
        self.log_model_call(alias, model, &sent.join("\n"), request.system.as_deref().unwrap_or_default())?;
        let response = provider.complete_stream(request, text).await?;
        Ok((response, model.provider.is_cloud()))
    }

    /// Odpala zapytanie do modelu w tle (`tokio::spawn`), zapisując je od razu w `outbound.log`.
    /// Służy do równoległego odpytania kilku modeli naraz (np. w `/council`).
    pub fn spawn_complete(
        &self,
        alias: &str,
        request: ChatRequest,
    ) -> Result<(bool, SpawnedCompletion)> {
        let (alias, model, provider) = self.provider(Some(alias))?;
        let mut sent: Vec<&str> = request.history.iter().map(|m| m.content.as_str()).collect();
        sent.push(&request.user);
        sent.extend(request.followup.iter().flat_map(|m| m.tool_results.iter().map(|r| r.content.as_str())));
        self.log_model_call(alias, model, &sent.join("\n"), request.system.as_deref().unwrap_or_default())?;
        let cloud = model.provider.is_cloud();
        let handle = tokio::spawn(async move {
            let started = std::time::Instant::now();
            let res = provider.complete(&request).await;
            (res, started.elapsed())
        });
        Ok((cloud, handle))
    }

    async fn ask_inner(&self, alias: Option<&str>, query: &str, use_memory: bool) -> Result<Answer> {
        let (alias, model, provider) = self.provider(alias)?;
        let (request, context) = self.build_request(query, use_memory)?;
        self.log_model_call(alias, model, query, &context.text)?;
        let response = provider.complete(&request).await?;
        Ok(Answer { response, context, alias: alias.to_string(), cloud: model.provider.is_cloud() })
    }

    /// Wyciąga fakty z luźnego tekstu za pomocą modelu i zapisuje je w grafie.
    pub async fn remember_text(&mut self, alias: Option<&str>, text: &str, space: Space) -> Result<Vec<Fact>> {
        let user = self.config.user.name.clone();
        self.remember_said(alias, &[Said { author: &user, text, by_user: true }], space).await
    }

    /// Wyciąga fakty z okna rozmowy. Źródłem faktów są tylko wypowiedzi użytkownika;
    /// wypowiedzi modeli są kontekstem (np. propozycją, którą użytkownik potwierdził).
    pub async fn remember_said(&mut self, alias: Option<&str>, window: &[Said<'_>], space: Space) -> Result<Vec<Fact>> {
        let facts = {
            let (alias, model, provider) = self.provider(alias)?;
            let transcript = transcript_for_extraction(window);
            self.log_model_call(alias, model, &transcript, "")?;
            self.extract_from(provider.as_ref(), transcript).await?
        };
        for fact in &facts {
            self.remember(fact, space)?;
        }
        Ok(facts)
    }

    pub async fn extract_with(&self, provider: &dyn LlmProvider, text: &str) -> Result<Vec<Fact>> {
        let user = &self.config.user.name;
        self.extract_from(provider, transcript_for_extraction(&[Said { author: user, text, by_user: true }])).await
    }

    async fn extract_from(&self, provider: &dyn LlmProvider, transcript: String) -> Result<Vec<Fact>> {
        let request = ChatRequest {
            system: Some(format!("{EXTRACTION_PROMPT}\nNazwa użytkownika: {}", self.config.user.name)),
            history: Vec::new(),
            user: transcript,
            max_tokens: ANSWER_MAX_TOKENS,
            ..Default::default()
        };
        let response = provider.complete(&request).await?;
        parse_facts(&response.text)
    }

    /// Destyluje kontekst dla zadania: samo zadanie plus fakty z grafu, bez historii rozmowy.
    pub fn distill(&self, task: &str) -> Result<(String, Context)> {
        let task = task.trim();
        if task.is_empty() {
            return Err(CoreError::Handoff("zadanie nie może być puste".into()));
        }
        let context = self.context(task)?;
        let facts = if context.text.is_empty() {
            "Graf nie zawiera faktów związanych z tym zadaniem.".to_string()
        } else {
            context.text.lines().map(|l| format!("- {l}")).collect::<Vec<_>>().join("\n")
        };
        Ok((format!("## Zadanie\n{task}\n\n## Ustalenia z pamięci\n{facts}"), context))
    }

    /// Cel o podanej nazwie z konfiguracji. `stdout` jest dostępny zawsze.
    pub fn handoff_target(&self, name: &str) -> Result<ConfiguredTarget> {
        match self.config.handoff.get(name) {
            Some(config) => ConfiguredTarget::new(name, config.clone()),
            None if name == "stdout" => Ok(ConfiguredTarget::stdout()),
            None => {
                let mut known: Vec<&str> = self.config.handoff.keys().map(String::as_str).collect();
                known.push("stdout");
                Err(CoreError::Handoff(format!(
                    "nieznany cel \"{name}\" (dostępne: {})",
                    known.join(", ")
                )))
            }
        }
    }

    /// Przygotowuje treść dla celu, ale jej nie wysyła.
    pub fn prepare_handoff(&self, target: &dyn HandoffTarget, task: &str) -> Result<Handoff> {
        let (distilled, context) = self.distill(task)?;
        Ok(Handoff { payload: target.format_payload(&distilled), context })
    }

    /// Destyluje kontekst i przekazuje go do celu.
    pub async fn handoff(&self, target: &dyn HandoffTarget, task: &str) -> Result<Handoff> {
        let handoff = self.prepare_handoff(target, task)?;
        // Payload idzie do celu bez zmian (odbiorca potrzebuje prawdziwych wartości); maskujemy tylko wpis w logu.
        let (logged, veil) = self.veil_for_log(self.config.privacy.veil, &[task.trim(), &handoff.context.text]);
        self.log_outbound(serde_json::json!({
            "handoff": target.name(),
            "query": logged[0],
            "context": logged[1],
            "veil": veil,
        }))?;
        target.dispatch(handoff.payload.clone()).await?;
        Ok(handoff)
    }

    fn log_model_call(&self, alias: &str, model: &ModelConfig, query: &str, context: &str) -> Result<()> {
        let (logged, veil) = self.veil_for_log(self.veils(model), &[query, context]);
        self.log_outbound(serde_json::json!({
            "alias": alias,
            "model": model.model,
            "cloud": model.provider.is_cloud(),
            "query": logged[0],
            "context": logged[1],
            "veil": veil,
        }))
    }

    /// Zapisuje, co i dokąd zostało wysłane (ADR-001).
    pub(crate) fn log_outbound(&self, mut entry: serde_json::Value) -> Result<()> {
        let Some(home) = &self.home else {
            return Ok(());
        };
        entry["ts"] = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0).into();
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(home.join("outbound.log"))?;
        writeln!(file, "{entry}")?;
        Ok(())
    }
}

fn transcript_for_extraction(window: &[Said<'_>]) -> String {
    window.iter().map(|s| tag_message(s.author, s.text, s.by_user)).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use async_trait::async_trait;

    use super::*;
    use crate::{Intent, DEFAULT_CONFIG};

    /// Model-atrapa: zapamiętuje zapytania i odpowiada stałym tekstem.
    struct Fake {
        reply: String,
        seen: Mutex<Vec<ChatRequest>>,
    }

    impl Fake {
        fn new(reply: &str) -> Self {
            Self { reply: reply.into(), seen: Mutex::new(Vec::new()) }
        }
        fn last(&self) -> ChatRequest {
            self.seen.lock().unwrap().last().cloned().unwrap()
        }
    }

    #[async_trait]
    impl LlmProvider for Fake {
        async fn complete(&self, request: &ChatRequest) -> comes_llm::Result<ChatResponse> {
            self.seen.lock().unwrap().push(request.clone());
            Ok(ChatResponse { text: self.reply.clone(), model: "fake".into(), input_tokens: None, output_tokens: None, ..Default::default() })
        }
    }

    /// Test bojowy Etapu 1: fakt zapisany w jednym „procesie” trafia do innego
    /// modelu w następnym, bez żadnej historii rozmowy.
    #[tokio::test]
    async fn fact_reaches_a_different_model_after_restart() {
        let dir = tempfile::tempdir().unwrap();
        {
            let mut engine = Engine::open(dir.path()).unwrap();
            let mut fact = Fact::new("Adrian", "prefers", "Rust");
            fact.object_kind = "Tech".into();
            engine.remember(&fact, Space::Project).unwrap();
            engine.remember(&Fact::new("COMES", "written_in", "Rust"), Space::Project).unwrap();
        }

        let engine = Engine::open(dir.path()).unwrap();
        let model = Fake::new("W Ruście.");
        let (response, context) = engine.ask_with(&model, "W jakim języku lubię pisać?").await.unwrap();
        assert_eq!(response.text, "W Ruście.");

        let sent = model.last();
        assert_eq!(sent.user, "W jakim języku lubię pisać?");
        let system = sent.system.unwrap();
        assert!(system.contains("Adrian (User) -[prefers]-> Rust (Tech)"), "{system}");
        // Drugi skok od użytkownika: COMES przez Rust.
        assert!(system.contains("COMES (Entity) -[written_in]-> Rust (Tech)"), "{system}");
        assert_eq!(context.subgraph.nodes[0].node.name, "Adrian");
    }

    #[tokio::test]
    async fn context_respects_token_budget_and_empty_graph_is_stated() {
        let mut config = Config::parse(DEFAULT_CONFIG).unwrap();
        config.context.max_tokens = 20; // około 60 znaków
        let mut engine = Engine::with_parts(config, Box::new(SqliteGraph::in_memory().unwrap())).unwrap();
        let model = Fake::new("ok");

        engine.ask_with(&model, "Cokolwiek?").await.unwrap();
        // Sam węzeł użytkownika, bez żadnych faktów.
        assert!(model.last().system.unwrap().ends_with("Fakty z grafu:\nAdrian (User)"));

        for tech in ["Rust", "SQLite", "petgraph", "Ollama", "Ratatui", "Axum"] {
            engine.remember(&Fact::new("Adrian", "uses", tech), Space::Project).unwrap();
        }
        let context = engine.context("Czego używam?").unwrap();
        assert!(context.text.chars().count() <= 60, "{}", context.text);
        assert_eq!(context.text.lines().count(), 1);
        assert_eq!(context.subgraph.nodes.len(), 7);
    }

    #[tokio::test]
    async fn user_named_nodes_go_to_user_space_and_forget_removes_them() {
        let config = Config::parse(DEFAULT_CONFIG).unwrap();
        let mut engine = Engine::with_parts(config, Box::new(SqliteGraph::in_memory().unwrap())).unwrap();
        engine.remember(&Fact::new("COMES", "built_by", "adrian"), Space::Project).unwrap();
        // Nie powstał drugi „adrian” w przestrzeni project.
        assert_eq!(engine.graph().nodes(Some(Space::User)).unwrap().len(), 1);
        assert_eq!(engine.graph().nodes(Some(Space::Project)).unwrap().len(), 1);

        assert!(engine.forget(Space::Project, "comes").unwrap());
        assert!(!engine.forget(Space::Project, "comes").unwrap());
        assert!(engine.graph().edges().unwrap().is_empty());
    }

    #[tokio::test]
    async fn extraction_writes_model_facts_into_graph() {
        let config = Config::parse(DEFAULT_CONFIG).unwrap();
        let mut engine = Engine::with_parts(config, Box::new(SqliteGraph::in_memory().unwrap())).unwrap();
        let model = Fake::new(
            r#"[{"subject":"Adrian","subject_kind":"User","relation":"studies_at","object":"WAT","object_kind":"University"}]"#,
        );
        let facts = engine.extract_with(&model, "Studiuję na WAT.").await.unwrap();
        assert_eq!(facts.len(), 1);
        assert!(model.last().system.unwrap().ends_with("Nazwa użytkownika: Adrian"));
        for fact in &facts {
            engine.remember(fact, Space::Project).unwrap();
        }
        let context = engine.context("Gdzie studiuję?").unwrap();
        assert_eq!(context.text, "Adrian (User) -[studies_at]-> WAT (University)");
    }

    /// Cel-atrapa: własne formatowanie, zapamiętuje to, co dostał.
    struct Inbox {
        received: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl HandoffTarget for Inbox {
        fn name(&self) -> &str {
            "inbox"
        }
        fn format_payload(&self, distilled_context: &str) -> String {
            format!("<<{distilled_context}>>")
        }
        async fn dispatch(&self, formatted_content: String) -> Result<()> {
            self.received.lock().unwrap().push(formatted_content);
            Ok(())
        }
    }

    #[tokio::test]
    async fn handoff_sends_task_and_graph_facts_through_any_target() {
        let dir = tempfile::tempdir().unwrap();
        let mut engine = Engine::open(dir.path()).unwrap();
        engine.remember(&Fact::new("COMES", "stores_graph_in", "SQLite"), Space::Project).unwrap();
        engine.remember(&Fact::new("Kawa", "is", "napój"), Space::Project).unwrap();

        let inbox = Inbox { received: Mutex::new(Vec::new()) };
        let handoff = engine.handoff(&inbox, "  Dodaj eksport grafu COMES do Obsidiana ").await.unwrap();
        let expected = "<<## Zadanie\nDodaj eksport grafu COMES do Obsidiana\n\n## Ustalenia z pamięci\n\
            - COMES (Entity) -[stores_graph_in]-> SQLite (Entity)\n- Adrian (User)>>";
        assert_eq!(handoff.payload, expected);
        assert_eq!(*inbox.received.lock().unwrap(), vec![expected.to_string()]);

        // Przekazanie jest odnotowane w outbound.log.
        let log = std::fs::read_to_string(dir.path().join("outbound.log")).unwrap();
        let entry: serde_json::Value = serde_json::from_str(log.lines().last().unwrap()).unwrap();
        assert_eq!(entry["handoff"], "inbox");
        assert_eq!(entry["query"], "Dodaj eksport grafu COMES do Obsidiana");

        // Podgląd niczego nie wysyła ani nie loguje.
        engine.prepare_handoff(&inbox, "COMES").unwrap();
        assert_eq!(inbox.received.lock().unwrap().len(), 1);
        assert_eq!(std::fs::read_to_string(dir.path().join("outbound.log")).unwrap().lines().count(), 1);
        assert!(engine.prepare_handoff(&inbox, "   ").is_err());
    }

    /// Privacy Veil: w `outbound.log` (wystawianym przez `serve --web`) nie ląduje jawny sekret,
    /// także z wyników narzędzi w kolejnych krokach tury i z przekazań.
    #[tokio::test]
    async fn outbound_log_holds_masked_text_for_veiled_models() {
        let dir = tempfile::tempdir().unwrap();
        let mut engine = Engine::open(dir.path()).unwrap();
        engine.set_provider_factory(Box::new(|_, _| Ok(Box::new(Fake::new("ok")))));
        let read_log = || -> Vec<serde_json::Value> {
            std::fs::read_to_string(dir.path().join("outbound.log"))
                .unwrap()
                .lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect()
        };

        let mut request = ChatRequest { user: "napisz do jan.kowalski@example.com".into(), ..Default::default() };
        request.followup.push(comes_llm::ChatMessage::tool_results(vec![comes_llm::ToolResult {
            id: "1".into(),
            name: "fs_read".into(),
            content: "kontakt: anna.nowak@example.org".into(),
            is_error: false,
        }]));
        let (cloud, handle) = engine.spawn_complete("claude", request.clone()).unwrap();
        assert!(cloud);
        handle.await.unwrap().0.unwrap();
        let entry = read_log().pop().unwrap();
        let query = entry["query"].as_str().unwrap();
        assert!(!query.contains("jan.kowalski@example.com") && !query.contains("anna.nowak@example.org"), "{query}");
        assert_eq!(entry["veil"]["total"], 2, "{entry}");

        // Model lokalny widzi oryginał, więc log też go pokazuje.
        engine.spawn_complete("local", request).unwrap().1.abort();
        let entry = read_log().pop().unwrap();
        assert!(entry["query"].as_str().unwrap().contains("jan.kowalski@example.com"));
        assert!(entry["veil"].is_null());

        // Przekazanie: payload bez zmian, wpis w logu zamaskowany.
        let inbox = Inbox { received: Mutex::new(Vec::new()) };
        let handoff = engine.handoff(&inbox, "odpisz jan.kowalski@example.com").await.unwrap();
        assert!(handoff.payload.contains("jan.kowalski@example.com"));
        let entry = read_log().pop().unwrap();
        assert!(!entry["query"].as_str().unwrap().contains("jan.kowalski@example.com"), "{entry}");
        assert_eq!(entry["veil"]["total"], 1);
    }

    fn engine_with(config: Config) -> Engine {
        Engine::with_parts(config, Box::new(SqliteGraph::in_memory().unwrap())).unwrap()
    }

    #[tokio::test]
    async fn route_uses_rules_and_graph_without_any_model() {
        let mut engine = engine_with(Config::parse(DEFAULT_CONFIG).unwrap());
        engine.remember(&Fact::new("COMES", "written_in", "Rust"), Space::Project).unwrap();

        let route = engine.route("  Zapamiętaj,\tże używam Ollamy ").await.unwrap();
        assert_eq!(route.text, "Zapamiętaj, że używam Ollamy");
        assert_eq!(route.intent, Intent::Remember);

        // Brak słów w pierwszej osobie, ale nazwa węzła z grafu: decyduje warstwa „graf”.
        let route = engine.route("Zaprojektuj eksport dla COMES").await.unwrap();
        assert!(route.needs_memory);
        assert_eq!(route.outcome.decisions.iter().find(|d| d.question == "memory").unwrap().layer, "graf");
        assert_eq!((route.depth, route.model.as_str()), (Depth::Deep, "local"));
        // Intencji nie rozstrzygnął nikt, więc zostaje domyślna.
        assert_eq!(route.intent, Intent::Ask);

        let route = engine.route("dzięki").await.unwrap();
        assert!(!route.needs_memory);
        assert!(engine.route(" \n ").await.is_err());
    }

    #[tokio::test]
    async fn route_picks_model_alias_per_depth() {
        let config = DEFAULT_CONFIG.replace("deep = \"local\"", "deep = \"claude\"");
        let engine = engine_with(Config::parse(&config).unwrap());
        assert_eq!(engine.route("Która godzina?").await.unwrap().model, "local");
        assert_eq!(engine.route("Zrefaktoruj moduł aktywacji").await.unwrap().model, "claude");
    }

    /// Jednorazowy serwer udający model decyzyjny.
    fn decision_server(body: &'static str) -> (String, std::thread::JoinHandle<String>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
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
                assert!(n > 0);
            }
            let reply = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(reply.as_bytes()).unwrap();
            String::from_utf8_lossy(&raw).to_string()
        });
        (url, handle)
    }

    #[tokio::test]
    async fn decision_model_gets_only_what_rules_left_open() {
        let (url, server) = decision_server(
            r#"{"model":"m","answers":{
                "intent":{"type":"choice","choice":"remember","confidence":0.91,"probabilities":{}},
                "memory":{"type":"choice","choice":"none","confidence":0.88,"probabilities":{}}},
              "usage":{"input_tokens":1,"output_tokens":1}}"#,
        );
        let config = DEFAULT_CONFIG.replace("timeout_ms = 200", &format!("timeout_ms = 5000\nbase_url = \"{url}\""));
        let engine = engine_with(Config::parse(&config).unwrap());

        let route = engine.route("Rust ma szybki kompilator przyrostowy").await.unwrap();
        assert_eq!(route.intent, Intent::Remember);
        assert!(!route.needs_memory);
        let layers: Vec<&str> = route.outcome.layers.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(layers, ["reguły", "graf", "model decyzyjny"]);

        let raw = server.join().unwrap();
        let body: serde_json::Value = serde_json::from_str(raw.split_once("\r\n\r\n").unwrap().1).unwrap();
        let asked: Vec<&String> = body["questions"].as_object().unwrap().keys().collect();
        // Głębokość rozstrzygnęły reguły, więc model o nią nie jest pytany.
        assert_eq!(asked, ["intent", "memory"]);
    }

    #[tokio::test]
    async fn dead_decision_model_degrades_to_rules() {
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        let config = DEFAULT_CONFIG.replace("timeout_ms = 200", &format!("timeout_ms = 200\nbase_url = \"http://{free}/v1\""));
        let engine = engine_with(Config::parse(&config).unwrap());

        let route = engine.route("Rust ma szybki kompilator przyrostowy").await.unwrap();
        assert_eq!(route.intent, Intent::Ask);
        assert!(route.needs_memory);
        assert!(route.outcome.layers.last().unwrap().error.is_some());
        // Gdy reguły wystarczają, model w ogóle nie jest wołany.
        let route = engine.route("Jak mam na imię?").await.unwrap();
        assert!(route.outcome.layers.iter().all(|l| l.error.is_none()));
    }

    #[tokio::test]
    async fn routed_ask_skips_graph_when_memory_is_not_needed() {
        let engine = engine_with(Config::parse(DEFAULT_CONFIG).unwrap());
        let route = engine.route("hej").await.unwrap();
        assert!(!route.needs_memory);
        let model = Fake::new("Cześć.");
        let request = engine.routed_request(&route).unwrap().0;
        model.complete(&request).await.unwrap();
        assert!(model.last().system.unwrap().ends_with("nie dołączono faktów z grafu."));
        let route = engine.route("Co lubię?").await.unwrap();
        assert!(engine.routed_request(&route).unwrap().0.system.unwrap().contains("Adrian (User)"));
    }


    #[test]
    fn handoff_targets_come_from_config_and_stdout_always_exists() {
        let config = Config::parse(DEFAULT_CONFIG).unwrap();
        let engine = Engine::with_parts(config, Box::new(SqliteGraph::in_memory().unwrap())).unwrap();
        assert_eq!(engine.handoff_target("lovable").unwrap().destination(), "schowek");
        assert_eq!(engine.handoff_target("stdout").unwrap().name(), "stdout");
        let err = engine.handoff_target("cursor").unwrap_err().to_string();
        assert!(err.contains("claude, lovable, plik, stdout"), "{err}");
    }

    #[test]
    fn open_builds_system_subgraph_and_private_home() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("comes");
        let engine = Engine::open(&home).unwrap();
        assert!(home.join("config.toml").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&home).unwrap().permissions().mode() & 0o777, 0o700);
        }
        let autonomy = engine.graph().find_node(Space::System, "toolforge.autonomy").unwrap().unwrap();
        assert_eq!(autonomy.props["wartość"], "confirm_diff");
        let before = engine.graph().nodes(Some(Space::System)).unwrap().len();
        drop(engine);
        // Ponowne otwarcie odtwarza podgraf, a nie go dubluje.
        let engine = Engine::open(&home).unwrap();
        assert_eq!(engine.graph().nodes(Some(Space::System)).unwrap().len(), before);

        let context = engine.context("Jaki tryb ma ToolForge?").unwrap();
        assert!(context.text.contains("toolforge.autonomy (Setting): wartość=confirm_diff"), "{}", context.text);

        // Pytanie o projekt o podobnej nazwie nie wciąga opisu systemu.
        let context = engine.context("Co wiesz o COMES?").unwrap();
        assert!(context.subgraph.nodes.iter().all(|n| n.node.space != Space::System), "{}", context.text);
    }
}
