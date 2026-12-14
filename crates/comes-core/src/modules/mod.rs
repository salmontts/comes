//! Wtyczki: to, co można wpiąć do rdzenia. Wtyczka daje modelowi instrukcję obsługi i narzędzia.
//!
//! Każda wtyczka to katalog z plikiem `plugin.toml` w `plugins/` w katalogu danych. Wtyczki
//! wbudowane (`kind = "builtin"`) mają kod w tym programie, a manifest je włącza i konfiguruje.
//! Wtyczki zewnętrzne (`kind = "external"`) to dowolne programy uruchamiane na czas wywołania narzędzia.
//! Wtyczki MCP (`kind = "mcp"`) to serwery narzędzi w standardzie Model Context Protocol.
//! Wtyczka wyłączona nie istnieje w kontekście modelu i nie zużywa tokenów.

mod dream;
mod external;
mod filesystem;
mod mcp;
mod memory;
mod shell;
mod spacelithium;
mod toolforge;
pub mod worktree;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use comes_llm::ToolDefinition;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::engine::Said;
use crate::session::SessionSink;
use crate::Engine;

pub use dream::{DreamAudit, DreamModule, DREAM_MARK};
pub use external::ExternalModule;
pub use filesystem::FilesystemModule;
pub use mcp::McpModule;
pub use memory::{MemoryModule, CONSOLIDATE_MARK, SCOUT_MARK, TIDY_MARK};
pub use shell::ShellModule;
pub use spacelithium::SpacelithiumModule;
pub use toolforge::ToolforgeModule;

/// Wynik narzędzia: tekst dla modelu albo opis błędu (też dla modelu).
pub type ToolOutcome = Result<String, String>;

/// To, co wtyczka wie o bieżącej rozmowie.
#[derive(Clone, Copy, Debug, Default)]
pub struct Ctx {
    /// Numer rozmowy w dzienniku; `None`, dopóki nic w niej nie powiedziano.
    pub session: Option<i64>,
}

/// Zakończona tura: co powiedział użytkownik, co odpowiedziały modele i co zwróciły narzędzia.
pub struct Exchange<'a> {
    pub said: Vec<Said<'a>>,
    pub tools: Vec<&'a str>,
}

/// Praca wtyczki w tle. Wolna część (zapytanie do modelu) biegnie jako osobne zadanie i nie zajmuje
/// silnika; jej wynik jest potem nakładany na silnik w chwili, gdy ten jest wolny.
pub struct Job {
    /// Co widzi użytkownik, gdy zadanie trwa.
    pub label: String,
    task: tokio::task::JoinHandle<Result<String, String>>,
    #[allow(clippy::type_complexity)]
    apply: Box<dyn FnOnce(&mut Engine, Result<String, String>, &mut dyn SessionSink)>,
}

impl Job {
    pub fn new(
        label: &str,
        task: tokio::task::JoinHandle<Result<String, String>>,
        apply: impl FnOnce(&mut Engine, Result<String, String>, &mut dyn SessionSink) + 'static,
    ) -> Self {
        Self { label: label.to_string(), task, apply: Box::new(apply) }
    }

    pub fn is_finished(&self) -> bool {
        self.task.is_finished()
    }

    /// Czeka na wynik (jeśli jeszcze go nie ma) i nakłada go na silnik.
    pub async fn finish(self, engine: &mut Engine, ui: &mut dyn SessionSink) {
        let outcome = self.task.await.unwrap_or_else(|e| Err(format!("zadanie w tle zostało przerwane: {e}")));
        (self.apply)(engine, outcome, ui);
    }
}

#[async_trait(?Send)]
pub trait Module {
    fn name(&self) -> &str;
    /// Instrukcja obsługi dla modelu: czym jest wtyczka i kiedy używać jej narzędzi.
    fn instructions(&self) -> String;
    fn tools(&self) -> Vec<ToolDefinition>;
    /// Jedna linia stanu dla użytkownika.
    fn status(&self, _engine: &Engine) -> String {
        String::new()
    }
    /// Stan, który trafia do instrukcji dla modelu. Nie może zmieniać się w trakcie rozmowy (liczniki,
    /// czas): każda zmiana przesuwa początek zapytania i model przetwarza całą rozmowę od nowa.
    fn prompt_status(&self, engine: &Engine) -> String {
        self.status(engine)
    }
    /// Stan, o którym model ma wiedzieć przez całą rozmowę (np. otwarte sprawy). Model dostaje go
    /// w całości na początku rozmowy i ponownie tylko wtedy, gdy się zmienił.
    fn standing(&self, _engine: &Engine, _ctx: &Ctx) -> Option<String> {
        None
    }
    /// To, co wtyczka dobiera do jednej wypowiedzi użytkownika, bez wywołania narzędzia. Model dostaje
    /// z tego tylko pozycje, których nie ma jeszcze we wcześniejszej części rozmowy.
    async fn briefing(&self, _engine: &Engine, _ctx: &Ctx, _query: &str, _ui: &mut dyn SessionSink) -> Option<String> {
        None
    }
    /// Rozruch, który może potrwać (np. start serwera narzędzi). Wołany, zanim model dostanie narzędzia
    /// wtyczki; gdy wtyczka jest gotowa, nic nie robi.
    async fn prepare(&self, _engine: &Engine) -> Result<(), String> {
        Ok(())
    }
    /// Wołane po turze, w której użytkownik coś powiedział, a model odpowiedział. Praca, która trwa
    /// (np. zapytanie do modelu pamięci), wraca jako zadanie w tle, żeby użytkownik nie czekał.
    fn after_turn(&self, _engine: &Engine, _ctx: &Ctx, _exchange: &Exchange<'_>) -> Option<Job> {
        None
    }
    async fn call(&self, engine: &mut Engine, ui: &mut dyn SessionSink, ctx: &Ctx, tool: &str, args: &Value) -> ToolOutcome;
}

pub fn tool(name: &str, description: &str, properties: Value, required: &[&str]) -> ToolDefinition {
    ToolDefinition {
        name: name.into(),
        description: description.into(),
        parameters: json!({"type": "object", "properties": properties, "required": required}),
    }
}

/// Argument tekstowy. Pusty tekst liczy się jak brak.
pub fn arg<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

pub fn required<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    arg(args, key).ok_or_else(|| format!("brak argumentu \"{key}\""))
}

/// Argument liczbowy. Modele podają liczby także jako tekst.
pub fn number(args: &Value, key: &str) -> Option<i64> {
    match args.get(key)? {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s.trim().trim_start_matches('#').parse().ok(),
        _ => None,
    }
}

/// Skraca tekst do `max` znaków, dodając wielokropek.
pub fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut short: String = text.chars().take(max.saturating_sub(1)).collect();
    short.push('…');
    short
}

// ---------------------------------------------------------------------------------------------
// Manifest

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PluginKind {
    Builtin,
    External,
    /// Serwer narzędzi w standardzie Model Context Protocol.
    Mcp,
}

impl PluginKind {
    /// Czy wtyczka uruchamia kod spoza COMES, więc wymaga zatwierdzenia przez użytkownika.
    fn runs_foreign_code(self) -> bool {
        matches!(self, PluginKind::External | PluginKind::Mcp)
    }
}

/// Kiedy narzędzia wtyczki trafiają do modelu.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Load {
    /// W każdym zapytaniu.
    Always,
    /// Dopiero gdy model włączy wtyczkę w rozmowie (`plugins_use`). Do tego czasu zna tylko jej opis,
    /// więc nieużywana wtyczka nie kosztuje tokenów w każdej turze.
    OnDemand,
}

fn yes() -> bool {
    true
}

fn default_timeout() -> u64 {
    30
}

/// Treść pliku `plugin.toml`.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub name: String,
    pub kind: PluginKind,
    /// Dotyczy wtyczek wbudowanych. Zewnętrzne włącza zatwierdzenie przez użytkownika.
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub description: String,
    /// `"always"` albo `"on_demand"`. Bez wpisu: pamięć zawsze, pozostałe wbudowane na żądanie, zewnętrzne zawsze.
    #[serde(default)]
    pub load: Option<Load>,
    /// Instrukcja dla modelu (wtyczki zewnętrzne).
    #[serde(default)]
    pub instructions: String,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default = "default_timeout")]
    pub timeout_s: u64,
    #[serde(default)]
    pub tools: Vec<ToolManifest>,
    /// Wtyczki MCP: nazwy zmiennych (np. z tokenem), które serwer dostaje z `.env` COMES albo ze środowiska.
    #[serde(default)]
    pub env: Vec<String>,
    /// Wtyczki MCP: kiedy pytać użytkownika przed wywołaniem narzędzia: `"writes"` (domyślnie), `"always"`, `"never"`.
    #[serde(default)]
    pub confirm: Option<String>,
    /// Wtyczki MCP: jeśli niepuste, model dostaje tylko te narzędzia serwera.
    #[serde(default)]
    pub only: Vec<String>,
    /// Ustawienia wtyczki wbudowanej.
    #[serde(default)]
    pub config: toml::Table,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolManifest {
    pub name: String,
    pub description: String,
    /// Właściwości argumentów w kształcie JSON Schema.
    #[serde(default)]
    pub parameters: toml::Table,
    #[serde(default)]
    pub required: Vec<String>,
    /// Czy pytać użytkownika przed każdym wywołaniem.
    #[serde(default)]
    pub confirm: bool,
}

fn valid_name(name: &str, extra: &[char]) -> bool {
    !name.is_empty() && name.len() <= 64 && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || extra.contains(&c))
}

impl Manifest {
    pub fn parse(text: &str) -> Result<Self, String> {
        let manifest: Manifest = toml::from_str(text).map_err(|e| e.to_string())?;
        if !valid_name(&manifest.name, &['_', '-']) {
            return Err(format!("nazwa wtyczki \"{}\" może zawierać tylko małe litery, cyfry, \"-\" i \"_\"", manifest.name));
        }
        if manifest.kind == PluginKind::External {
            if manifest.command.as_deref().is_none_or(|c| c.trim().is_empty()) {
                return Err("wtyczka zewnętrzna wymaga pola command".into());
            }
            if manifest.tools.is_empty() {
                return Err("wtyczka zewnętrzna wymaga co najmniej jednego [[tools]]".into());
            }
            if manifest.timeout_s == 0 {
                return Err("timeout_s musi być większy od zera".into());
            }
        }
        if manifest.kind == PluginKind::Mcp {
            if manifest.command.as_deref().is_none_or(|c| c.trim().is_empty()) {
                return Err("wtyczka MCP wymaga pola command".into());
            }
            if !manifest.tools.is_empty() {
                return Err("wtyczka MCP nie ma [[tools]]: narzędzia podaje serwer; do ich ograniczenia służy pole only".into());
            }
            if manifest.timeout_s == 0 {
                return Err("timeout_s musi być większy od zera".into());
            }
            mcp::Confirm::parse(manifest.confirm.as_deref())?;
            if let Some(bad) = manifest.env.iter().find(|name| name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')) {
                return Err(format!("env: \"{bad}\" nie jest nazwą zmiennej (litery, cyfry i \"_\")"));
            }
        } else if !manifest.env.is_empty() || manifest.confirm.is_some() || !manifest.only.is_empty() {
            return Err("pola env, confirm i only dotyczą tylko wtyczek MCP".into());
        }
        for tool in &manifest.tools {
            if !valid_name(&tool.name, &['_']) {
                return Err(format!("nazwa narzędzia \"{}\" może zawierać tylko małe litery, cyfry i \"_\"", tool.name));
            }
        }
        Ok(manifest)
    }
}

// ---------------------------------------------------------------------------------------------
// Rejestr

/// Manifesty wtyczek dostarczanych z programem. Źródłem jest katalog `plugins/` w repozytorium.
const DEFAULTS: [(&str, &str); 6] = [
    ("dream", include_str!("../../../../plugins/dream/plugin.toml")),
    ("filesystem", include_str!("../../../../plugins/filesystem/plugin.toml")),
    ("memory", include_str!("../../../../plugins/memory/plugin.toml")),
    ("shell", include_str!("../../../../plugins/shell/plugin.toml")),
    ("spacelithium", include_str!("../../../../plugins/spacelithium/plugin.toml")),
    ("toolforge", include_str!("../../../../plugins/toolforge/plugin.toml")),
];
/// Plik z zatwierdzeniami wtyczek zewnętrznych. Model nie może go zapisać narzędziami plików.
pub const APPROVALS_FILE: &str = ".approved.json";
/// Większego katalogu wtyczki nie da się zatwierdzić.
const FINGERPRINT_LIMIT: u64 = 8 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PluginState {
    Enabled,
    Disabled,
    /// Wtyczka zewnętrzna, której bieżącej zawartości użytkownik jeszcze nie zatwierdził.
    NeedsApproval,
    Broken(String),
}

pub struct Plugin {
    pub name: String,
    pub kind: Option<PluginKind>,
    pub description: String,
    pub dir: Option<PathBuf>,
    pub state: PluginState,
    pub load: Load,
    /// Polecenie wtyczki zewnętrznej razem z argumentami, do pokazania użytkownikowi przed zatwierdzeniem.
    pub command: Option<String>,
    /// Zmienne, które wtyczka MCP dostaje z `.env` COMES.
    pub env: Vec<String>,
    module: Option<Box<dyn Module>>,
    /// Odcisk zawartości katalogu wtyczki zewnętrznej.
    fingerprint: Option<String>,
}

/// Skąd wtyczki wbudowane biorą swoje otoczenie.
#[derive(Clone, Debug)]
pub struct Env {
    /// Katalog danych COMES.
    pub home: Option<PathBuf>,
    /// Katalog roboczy, w którym uruchomiono COMES.
    pub cwd: PathBuf,
}

pub struct Plugins {
    env: Env,
    /// Nazwy narzędzi rdzenia, których wtyczka nie może zająć.
    reserved: Vec<String>,
    items: Vec<Plugin>,
}

fn builtin(name: &str, config: &toml::Table, env: &Env) -> Option<Box<dyn Module>> {
    match name {
        "dream" => Some(Box::new(DreamModule)),
        "memory" => Some(Box::new(MemoryModule)),
        "filesystem" => Some(Box::new(FilesystemModule::new(env, config))),
        "shell" => Some(Box::new(ShellModule::new(env, config))),
        "spacelithium" => Some(Box::new(SpacelithiumModule::new(env))),
        "toolforge" => Some(Box::new(ToolforgeModule::new(env))),
        _ => None,
    }
}

/// Odcisk wszystkich plików w katalogu wtyczki (FNV-1a, stabilny między wersjami programu).
/// Zmienia się przy każdej zmianie kodu albo manifestu, więc zatwierdzenie dotyczy konkretnej zawartości.
fn fingerprint(dir: &Path) -> Result<String, String> {
    fn walk(dir: &Path, base: &Path, files: &mut Vec<(String, PathBuf)>) -> std::io::Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let path = entry?.path();
            let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            if name == ".git" {
                continue;
            }
            if path.is_dir() {
                walk(&path, base, files)?;
            } else {
                files.push((path.strip_prefix(base).unwrap_or(&path).to_string_lossy().to_string(), path));
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    walk(dir, dir, &mut files).map_err(|e| e.to_string())?;
    files.sort();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut feed = |bytes: &[u8]| {
        for byte in bytes.iter().chain(&[0u8]) {
            hash = (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    let mut total = 0u64;
    for (relative, path) in &files {
        let content = std::fs::read(path).map_err(|e| e.to_string())?;
        total += content.len() as u64;
        if total > FINGERPRINT_LIMIT {
            return Err("katalog wtyczki jest za duży, żeby go zatwierdzić (ponad 8 MB)".into());
        }
        feed(relative.as_bytes());
        feed(&content);
    }
    Ok(format!("{hash:016x}"))
}

impl Plugins {
    /// Wczytuje wtyczki. Z katalogiem danych: z `plugins/` w nim (domyślne manifesty są tam
    /// dopisywane, jeśli ich brakuje). Bez katalogu danych: same wtyczki wbudowane.
    pub fn load(env: Env, reserved: Vec<String>) -> Self {
        let mut plugins = Self { env, reserved, items: Vec::new() };
        plugins.scan();
        plugins
    }

    fn dir(&self) -> Option<PathBuf> {
        self.env.home.as_ref().map(|home| home.join("plugins"))
    }

    fn approvals(&self) -> BTreeMap<String, String> {
        let Some(path) = self.dir().map(|d| d.join(APPROVALS_FILE)) else { return BTreeMap::new() };
        std::fs::read(path).ok().and_then(|body| serde_json::from_slice(&body).ok()).unwrap_or_default()
    }

    fn write_approvals(&self, approvals: &BTreeMap<String, String>) -> Result<(), String> {
        let path = self.dir().ok_or("wtyczki zewnętrzne wymagają katalogu danych")?.join(APPROVALS_FILE);
        let body = serde_json::to_vec_pretty(approvals).map_err(|e| e.to_string())?;
        std::fs::write(path, body).map_err(|e| e.to_string())
    }

    /// Manifesty do wczytania: (nazwa katalogu, treść albo błąd odczytu, katalog).
    fn sources(&self) -> Vec<(String, Result<String, String>, Option<PathBuf>)> {
        let Some(dir) = self.dir() else {
            return DEFAULTS.iter().map(|(name, text)| (name.to_string(), Ok(text.to_string()), None)).collect();
        };
        // Domyślne wtyczki trafiają do katalogu danych raz. Istniejącego manifestu nie nadpisujemy:
        // użytkownik mógł go zmienić albo wyłączyć wtyczkę.
        for (name, text) in DEFAULTS {
            let manifest = dir.join(name).join("plugin.toml");
            if !manifest.exists() && std::fs::create_dir_all(dir.join(name)).is_ok() {
                let _ = std::fs::write(&manifest, text);
            }
        }
        let mut found: Vec<PathBuf> = std::fs::read_dir(&dir)
            .map(|entries| entries.filter_map(|e| e.ok().map(|e| e.path())).collect())
            .unwrap_or_default();
        found.sort();
        found
            .into_iter()
            .filter(|path| path.is_dir() && path.join("plugin.toml").exists())
            .filter(|path| !path.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')))
            .map(|path| {
                let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                (name, std::fs::read_to_string(path.join("plugin.toml")).map_err(|e| e.to_string()), Some(path))
            })
            .collect()
    }

    /// Wczytuje wszystko od nowa. Nie wymaga restartu programu.
    fn scan(&mut self) {
        let approvals = self.approvals();
        let mut items: Vec<Plugin> = Vec::new();
        let mut taken: Vec<String> = self.reserved.clone();
        for (folder, text, dir) in self.sources() {
            let broken = |name: &str, problem: String, dir: &Option<PathBuf>| Plugin {
                name: name.to_string(),
                kind: None,
                description: String::new(),
                dir: dir.clone(),
                state: PluginState::Broken(problem),
                load: Load::Always,
                command: None,
                env: Vec::new(),
                module: None,
                fingerprint: None,
            };
            let manifest = match text.and_then(|text| Manifest::parse(&text)) {
                Ok(manifest) => manifest,
                Err(problem) => {
                    items.push(broken(&folder, format!("plugin.toml: {problem}"), &dir));
                    continue;
                }
            };
            // Katalog i manifest muszą nazywać wtyczkę tak samo; inaczej dwa katalogi mogłyby udawać jedną wtyczkę.
            if dir.is_some() && manifest.name != folder {
                let problem = format!("nazwa w plugin.toml (\"{}\") różni się od nazwy katalogu", manifest.name);
                items.push(broken(&folder, problem, &dir));
                continue;
            }
            if items.iter().any(|p| p.name == manifest.name) {
                items.push(broken(&folder, format!("druga wtyczka o nazwie \"{}\"", manifest.name), &dir));
                continue;
            }
            let (module, state, fingerprint): (Option<Box<dyn Module>>, PluginState, Option<String>) = match manifest.kind {
                PluginKind::Builtin => match builtin(&manifest.name, &manifest.config, &self.env) {
                    Some(module) => {
                        (Some(module), if manifest.enabled { PluginState::Enabled } else { PluginState::Disabled }, None)
                    }
                    None => (None, PluginState::Broken("w programie nie ma wbudowanej wtyczki o tej nazwie".into()), None),
                },
                PluginKind::External | PluginKind::Mcp => match dir.as_deref().map(fingerprint) {
                    Some(Ok(print)) => {
                        let approved = approvals.get(&manifest.name) == Some(&print);
                        let dir = dir.clone().unwrap_or_default();
                        let module: Box<dyn Module> = match manifest.kind {
                            PluginKind::Mcp => Box::new(McpModule::new(&manifest, dir)),
                            _ => Box::new(ExternalModule::new(&manifest, dir)),
                        };
                        let state = if approved { PluginState::Enabled } else { PluginState::NeedsApproval };
                        (Some(module), state, Some(print))
                    }
                    Some(Err(problem)) => (None, PluginState::Broken(problem), None),
                    None => (None, PluginState::Broken("wtyczka zewnętrzna wymaga katalogu".into()), None),
                },
            };
            // Dwie wtyczki nie mogą dać modelowi narzędzia o tej samej nazwie.
            let names: Vec<String> = module.as_ref().map(|m| m.tools().into_iter().map(|t| t.name).collect()).unwrap_or_default();
            let clash = names.iter().find(|name| taken.contains(name)).cloned();
            let state = match (clash, state) {
                (Some(name), PluginState::Enabled | PluginState::NeedsApproval) => {
                    PluginState::Broken(format!("narzędzie \"{name}\" już istnieje w rdzeniu albo innej wtyczce"))
                }
                (_, state) => state,
            };
            if state == PluginState::Enabled {
                taken.extend(names);
            }
            // Serwer MCP potrafi mieć kilkadziesiąt narzędzi, więc bez wpisu czeka na użycie.
            let load = manifest.load.unwrap_or(match (manifest.kind, manifest.name.as_str()) {
                (PluginKind::Builtin, "memory") | (PluginKind::External, _) => Load::Always,
                (PluginKind::Builtin | PluginKind::Mcp, _) => Load::OnDemand,
            });
            // Użytkownik zatwierdza całe polecenie, razem z argumentami: to w nich jest np. nazwa pobieranego pakietu.
            let command = manifest.command.as_ref().map(|command| {
                std::iter::once(command.as_str()).chain(manifest.args.iter().map(String::as_str)).collect::<Vec<_>>().join(" ")
            });
            items.push(Plugin {
                name: manifest.name,
                kind: Some(manifest.kind),
                description: manifest.description,
                dir,
                state,
                load,
                command,
                env: manifest.env,
                module,
                fingerprint,
            });
        }
        self.items = items;
    }

    /// Ponownie skanuje katalog wtyczek i mówi, co się zmieniło.
    pub fn reload(&mut self) -> String {
        let before: Vec<(String, PluginState)> = self.items.iter().map(|p| (p.name.clone(), p.state.clone())).collect();
        self.scan();
        let mut changes = Vec::new();
        for plugin in &self.items {
            match before.iter().find(|(name, _)| *name == plugin.name) {
                None => changes.push(format!("nowa: {} ({})", plugin.name, self.state_text(plugin))),
                Some((_, state)) if *state != plugin.state => changes.push(format!("{}: {}", plugin.name, self.state_text(plugin))),
                Some(_) => {}
            }
        }
        for (name, _) in before.iter().filter(|(name, _)| !self.items.iter().any(|p| p.name == *name)) {
            changes.push(format!("usunięta: {name}"));
        }
        if changes.is_empty() {
            format!("Wtyczki przeładowane, bez zmian ({}).", self.items.len())
        } else {
            format!("Wtyczki przeładowane. {}.", changes.join("; "))
        }
    }

    pub fn items(&self) -> &[Plugin] {
        &self.items
    }

    /// Włączone wtyczki, w kolejności nazw.
    pub fn active(&self) -> impl Iterator<Item = &dyn Module> {
        self.items.iter().filter(|p| p.state == PluginState::Enabled).filter_map(|p| p.module.as_deref())
    }

    /// Wtyczki, których narzędzia i instrukcje model dostaje teraz: ładowane zawsze oraz te,
    /// które włączył w tej rozmowie.
    pub fn loaded<'a>(&'a self, in_use: &'a [String]) -> impl Iterator<Item = &'a dyn Module> {
        self.items
            .iter()
            .filter(move |p| p.state == PluginState::Enabled && (p.load == Load::Always || in_use.contains(&p.name)))
            .filter_map(|p| p.module.as_deref())
    }

    /// Włączone wtyczki, które czekają na użycie: (nazwa, opis).
    pub fn dormant(&self, in_use: &[String]) -> Vec<(&str, &str)> {
        self.items
            .iter()
            .filter(|p| p.state == PluginState::Enabled && p.load == Load::OnDemand && !in_use.contains(&p.name))
            .map(|p| (p.name.as_str(), p.description.as_str()))
            .collect()
    }

    /// Włączona wtyczka o podanej nazwie.
    pub fn enabled(&self, name: &str) -> Option<&dyn Module> {
        self.items.iter().find(|p| p.name == name && p.state == PluginState::Enabled).and_then(|p| p.module.as_deref())
    }

    /// Włączona wtyczka, do której należy narzędzie.
    pub fn owner_of(&self, tool: &str) -> Option<&dyn Module> {
        self.active().find(|module| module.tools().iter().any(|t| t.name == tool))
    }

    fn state_text(&self, plugin: &Plugin) -> String {
        match &plugin.state {
            PluginState::Enabled => "włączona".into(),
            PluginState::Disabled => "wyłączona".into(),
            PluginState::NeedsApproval => "wymaga zatwierdzenia: /plugins enable ".to_string() + &plugin.name,
            PluginState::Broken(problem) => format!("błąd: {problem}"),
        }
    }

    /// Lista wtyczek dla użytkownika i dla modelu.
    pub fn list(&self) -> String {
        let mut lines = Vec::new();
        for plugin in &self.items {
            let kind = match plugin.kind {
                Some(PluginKind::Builtin) => "wbudowana",
                Some(PluginKind::External) => "zewnętrzna",
                Some(PluginKind::Mcp) => "MCP",
                None => "nieznana",
            };
            let on_demand = if plugin.load == Load::OnDemand && plugin.state == PluginState::Enabled { ", na żądanie" } else { "" };
            let mut line = format!("- {} [{kind}, {}{on_demand}]", plugin.name, self.state_text(plugin));
            if !plugin.description.is_empty() {
                line.push_str(&format!(": {}", plugin.description));
            }
            if let Some(command) = &plugin.command {
                line.push_str(&format!(" Polecenie: {command}."));
            }
            let tools: Vec<String> = plugin.module.as_ref().map(|m| m.tools().into_iter().map(|t| t.name).collect()).unwrap_or_default();
            if !tools.is_empty() {
                line.push_str(&format!(" Narzędzia: {}.", tools.join(", ")));
            }
            lines.push(line);
        }
        match self.dir() {
            Some(dir) => format!("Wtyczki z {}:\n{}", dir.display(), lines.join("\n")),
            None => format!("Wtyczki:\n{}", lines.join("\n")),
        }
    }

    /// Pytanie do użytkownika, jeśli włączenie tej wtyczki oznacza zgodę na uruchamianie obcego kodu.
    pub fn approval_question(&self, name: &str) -> Option<String> {
        let plugin = self.items.iter().find(|p| p.name == name && p.kind.is_some_and(PluginKind::runs_foreign_code))?;
        let command = plugin.command.as_deref().unwrap_or("?");
        let dir = plugin.dir.as_deref().map(|d| d.display().to_string()).unwrap_or_default();
        if plugin.kind == Some(PluginKind::Mcp) {
            let env = match plugin.env.is_empty() {
                true => String::new(),
                false => format!(" Serwer dostanie zmienne: {}.", plugin.env.join(", ")),
            };
            return Some(format!(
                "Włączyć wtyczkę MCP \"{}\"? Uruchomi serwer narzędzi poleceniem \"{command}\" z katalogu {dir} z Twoimi uprawnieniami \
                 i będzie go trzymać do końca rozmowy. Opisy narzędzi, które poda serwer, trafią do modelu.{env}",
                plugin.name
            ));
        }
        Some(format!(
            "Włączyć wtyczkę zewnętrzną \"{}\"? Będzie uruchamiać polecenie \"{command}\" z katalogu {dir} z Twoimi uprawnieniami.",
            plugin.name
        ))
    }

    /// Włącza albo wyłącza wtyczkę. Dla zewnętrznej włączenie oznacza zatwierdzenie jej bieżącej
    /// zawartości, więc wywołujący musi mieć na to zgodę użytkownika.
    pub fn set_enabled(&mut self, name: &str, on: bool) -> Result<String, String> {
        let known: Vec<&str> = self.items.iter().map(|p| p.name.as_str()).collect();
        let plugin = self.items.iter().find(|p| p.name == name).ok_or_else(|| format!("Nie ma wtyczki \"{name}\". Są: {}.", known.join(", ")))?;
        if let PluginState::Broken(problem) = &plugin.state {
            return Err(format!("Wtyczka \"{name}\" nie działa: {problem}"));
        }
        match plugin.kind {
            Some(PluginKind::External | PluginKind::Mcp) => {
                let mut approvals = self.approvals();
                match (on, &plugin.fingerprint) {
                    (true, Some(print)) => approvals.insert(name.to_string(), print.clone()),
                    _ => approvals.remove(name),
                };
                self.write_approvals(&approvals)?;
            }
            _ => match plugin.dir.clone() {
                Some(dir) => {
                    let path = dir.join("plugin.toml");
                    let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
                    let entry = format!("enabled = {on}");
                    let mut lines: Vec<String> = text.lines().map(String::from).collect();
                    // Klucz najwyższego poziomu, czyli przed pierwszą sekcją.
                    let top = lines.iter().position(|l| l.trim_start().starts_with('[')).unwrap_or(lines.len());
                    match lines[..top].iter().position(|l| l.trim_start().starts_with("enabled") && l.contains('=')) {
                        Some(i) => lines[i] = entry,
                        None => lines.insert(top, entry),
                    }
                    std::fs::write(&path, lines.join("\n") + "\n").map_err(|e| e.to_string())?;
                }
                None => {
                    // Bez katalogu danych stan żyje tylko w pamięci.
                    let state = if on { PluginState::Enabled } else { PluginState::Disabled };
                    if let Some(plugin) = self.items.iter_mut().find(|p| p.name == name) {
                        plugin.state = state;
                    }
                    return Ok(format!("Wtyczka \"{name}\" jest {}.", if on { "włączona" } else { "wyłączona" }));
                }
            },
        }
        self.scan();
        let state = self.items.iter().find(|p| p.name == name).map(|p| self.state_text(p)).unwrap_or_default();
        Ok(format!("Wtyczka \"{name}\": {state}."))
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use crate::session::Event;

    /// Interfejs testowy: zbiera zdarzenia i odpowiada na pytania tak, jak mu ustawiono.
    #[derive(Default)]
    pub struct Ui {
        pub events: Vec<Event>,
        pub confirm: bool,
        pub secret: Option<String>,
        pub typing: bool,
        pub asked: Vec<String>,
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

    /// Atrapa serwera MCP w powłoce: wita się, podaje listę narzędzi w dwóch częściach i odpowiada na wywołania.
    /// Po drodze robi to, co robią prawdziwe serwery: pisze na wyjście zwykły tekst, wysyła powiadomienia
    /// i sama pyta klienta (`ping`).
    #[cfg(unix)]
    pub const MCP_SERVER: &str = r#"#!/bin/sh
echo "atrapa startuje" >&2
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      echo 'to nie jest JSON'
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"atrapa","version":"1"},"instructions":"Notatki trzymaj krótkie."}}\n' "$id" ;;
    *'"method":"tools/list"'*)
      case "$line" in
        *'"cursor":"dalej"'*)
          printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"usun.wszystko","description":"Usuwa notatki","inputSchema":{"type":"object","properties":{}}}]}}\n' "$id" ;;
        *)
          printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"czytaj","description":"Czyta notatkę","inputSchema":{"$schema":"http://json-schema.org/draft-07/schema#","type":"object","properties":{"tytul":{"type":"string"}},"required":["tytul"]},"annotations":{"readOnlyHint":true}},{"name":"zapisz","description":"Zapisuje notatkę","inputSchema":{"type":"object","properties":{"tresc":{"type":"string"}}}}],"nextCursor":"dalej"}}\n' "$id" ;;
      esac ;;
    *'"method":"tools/call"'*)
      case "$line" in
        *'"name":"czytaj"'*)
          printf '{"jsonrpc":"2.0","method":"notifications/message","params":{"level":"info","data":"czytam"}}\n'
          printf '{"jsonrpc":"2.0","id":"srv-1","method":"ping"}\n'
          IFS= read -r pong
          printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"notatka (token: %s, obcy: %s)"},{"type":"image","data":"xx","mimeType":"image/png"}]}}\n' "$id" "${NOTES_TOKEN:-brak}" "${COMES_MCP_TEST_FOREIGN:-brak}" ;;
        *'"tresc":"zawies"'*) sleep 30 ;;
        *'"tresc":"zle"'*)
          printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"dysk pełny"}],"isError":true}}\n' "$id" ;;
        *'"name":"zapisz"'*)
          printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[],"structuredContent":{"zapisano":true}}}\n' "$id" ;;
        *)
          printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32602,"message":"Unknown tool"}}\n' "$id" ;;
      esac ;;
  esac
done
"#;

    /// Katalog wtyczki MCP z atrapą serwera.
    #[cfg(unix)]
    pub fn mcp_plugin(home: &Path, name: &str, manifest_extra: &str) -> PathBuf {
        let dir = home.join("plugins").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let manifest = format!(
            "name = \"{name}\"\nkind = \"mcp\"\ndescription = \"Notatki użytkownika.\"\ncommand = \"sh\"\nargs = [\"serwer.sh\"]\n{manifest_extra}\n"
        );
        std::fs::write(dir.join("plugin.toml"), manifest).unwrap();
        std::fs::write(dir.join("serwer.sh"), MCP_SERVER).unwrap();
        dir
    }
}

#[cfg(test)]
mod tests {
    use super::testing::Ui;
    use super::*;

    fn env(home: &Path) -> Env {
        Env { home: Some(home.to_path_buf()), cwd: home.to_path_buf() }
    }

    fn states(plugins: &Plugins) -> Vec<(String, PluginState)> {
        plugins.items().iter().map(|p| (p.name.clone(), p.state.clone())).collect()
    }

    #[cfg(unix)]
    fn external(home: &Path, name: &str, manifest_extra: &str, script: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let dir = home.join("plugins").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("plugin.toml"),
            format!(
                "name = \"{name}\"\nkind = \"external\"\ndescription = \"Echo\"\ninstructions = \"Do testów.\"\ncommand = \"./run\"\n{manifest_extra}\n\
                 [[tools]]\nname = \"{name}_say\"\ndescription = \"Powtarza tekst\"\nrequired = [\"text\"]\n[tools.parameters.text]\ntype = \"string\"\n"
            ),
        )
        .unwrap();
        std::fs::write(dir.join("run"), script).unwrap();
        std::fs::set_permissions(dir.join("run"), std::fs::Permissions::from_mode(0o755)).unwrap();
        dir
    }

    #[test]
    fn default_plugins_are_seeded_once_and_follow_their_manifests() {
        let home = tempfile::tempdir().unwrap();
        let mut plugins = Plugins::load(env(home.path()), vec!["models_list".into()]);
        assert_eq!(
            states(&plugins),
            [
                ("dream", PluginState::Enabled),
                ("filesystem", PluginState::Enabled),
                ("memory", PluginState::Enabled),
                ("shell", PluginState::Enabled),
                ("spacelithium", PluginState::Enabled),
                ("toolforge", PluginState::Enabled)
            ]
            .map(|(n, s)| (n.to_string(), s))
        );
        let manifest = home.path().join("plugins/memory/plugin.toml");
        assert!(std::fs::read_to_string(&manifest).unwrap().contains("kind = \"builtin\""));
        let tools: Vec<String> = plugins.active().flat_map(|m| m.tools()).map(|t| t.name).collect();
        for expected in ["memory_search", "memory_timeline", "memory_asof", "memory_dream", "fs_read", "fs_edit", "graph_export_obsidian"] {
            assert!(tools.contains(&expected.to_string()), "{tools:?}");
        }
        assert!(plugins.owner_of("fs_tree").is_some_and(|m| m.name() == "filesystem"));

        // Wyłączenie zapisuje się w manifeście, przetrwa ponowne wczytanie i zabiera narzędzia.
        assert!(plugins.set_enabled("memory", false).unwrap().contains("wyłączona"));
        assert!(std::fs::read_to_string(&manifest).unwrap().contains("enabled = false"));
        let reloaded = Plugins::load(env(home.path()), Vec::new());
        assert_eq!(reloaded.items().iter().find(|p| p.name == "memory").unwrap().state, PluginState::Disabled);
        assert!(reloaded.owner_of("memory_search").is_none());
        assert!(reloaded.list().contains("- memory [wbudowana, wyłączona]"));
        assert!(plugins.set_enabled("nie-ma", true).is_err());

        // Zmieniony ręcznie manifest nie jest nadpisywany domyślnym.
        std::fs::write(&manifest, "name = \"memory\"\nkind = \"builtin\"\nenabled = false\n# moje\n").unwrap();
        Plugins::load(env(home.path()), Vec::new());
        assert!(std::fs::read_to_string(&manifest).unwrap().contains("# moje"));
    }

    #[test]
    fn broken_manifests_are_reported_and_do_not_stop_the_others() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("plugins");
        for (name, text) in [
            ("zepsuta", "name = \"zepsuta\"\nkind = \"kosmiczna\"\n"),
            ("bez-polecenia", "name = \"bez-polecenia\"\nkind = \"external\"\n"),
            ("udawana", "name = \"udawana\"\nkind = \"builtin\"\n"),
            ("kopia", "name = \"memory\"\nkind = \"builtin\"\n"),
        ] {
            std::fs::create_dir_all(dir.join(name)).unwrap();
            std::fs::write(dir.join(name).join("plugin.toml"), text).unwrap();
        }
        let plugins = Plugins::load(env(home.path()), Vec::new());
        let broken: Vec<&str> =
            plugins.items().iter().filter(|p| matches!(p.state, PluginState::Broken(_))).map(|p| p.name.as_str()).collect();
        assert_eq!(broken, ["bez-polecenia", "kopia", "udawana", "zepsuta"], "{}", plugins.list());
        assert!(plugins.list().contains("różni się od nazwy katalogu"));
        assert!(plugins.list().contains("wtyczka zewnętrzna wymaga pola command"));
        assert_eq!(plugins.active().count(), DEFAULTS.len(), "wbudowane działają dalej");
        assert!(plugins.owner_of("memory_search").is_some(), "katalog podszywający się pod pamięć jej nie zastępuje");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn external_plugin_needs_approval_runs_as_a_process_and_reloads_on_the_fly() {
        let home = tempfile::tempdir().unwrap();
        let mut engine = Engine::open(home.path()).unwrap();
        let mut plugins = Plugins::load(env(home.path()), Vec::new());
        assert_eq!(plugins.items().len(), DEFAULTS.len());

        // Wrzucenie katalogu do plugins/ i przeładowanie: wtyczka jest widoczna, ale nie działa bez zgody.
        let dir = external(
            home.path(),
            "echo",
            "",
            "#!/bin/sh\nread request\ncase \"$request\" in *boom*) echo 'nie umiem' >&2; exit 3;; esac\necho \"dostałem: $request (klucz: ${COMES_TEST_SECRET:-brak})\"\n",
        );
        assert!(plugins.reload().contains("nowa: echo (wymaga zatwierdzenia"));
        assert!(plugins.owner_of("echo_say").is_none());
        assert!(plugins.approval_question("echo").unwrap().contains("./run"));
        assert!(plugins.approval_question("memory").is_none());

        assert!(plugins.set_enabled("echo", true).unwrap().contains("włączona"));
        let module = plugins.owner_of("echo_say").expect("zatwierdzona wtyczka daje narzędzia");
        assert_eq!(module.instructions(), "Do testów.");
        assert_eq!(module.tools()[0].parameters["properties"]["text"]["type"], "string");
        assert_eq!(module.tools()[0].parameters["required"], json!(["text"]));

        // Wywołanie: JSON na wejściu, wynik z wyjścia; środowisko procesu nie zawiera kluczy.
        std::env::set_var("COMES_TEST_SECRET", "nie-dla-wtyczek");
        let mut ui = Ui::default();
        let out = module.call(&mut engine, &mut ui, &Ctx::default(), "echo_say", &json!({"text": "hej"})).await.unwrap();
        std::env::remove_var("COMES_TEST_SECRET");
        assert_eq!(out, "dostałem: {\"arguments\":{\"text\":\"hej\"},\"tool\":\"echo_say\"} (klucz: brak)");
        let failed = module.call(&mut engine, &mut ui, &Ctx::default(), "echo_say", &json!({"text": "boom"})).await.unwrap_err();
        assert!(failed.contains("kodem 3") && failed.contains("nie umiem"), "{failed}");

        // Zmiana kodu wtyczki unieważnia zatwierdzenie.
        std::fs::write(dir.join("run"), "#!/bin/sh\necho podmienione\n").unwrap();
        assert!(plugins.reload().contains("echo: wymaga zatwierdzenia"));
        assert!(plugins.owner_of("echo_say").is_none());
        plugins.set_enabled("echo", true).unwrap();
        assert!(plugins.set_enabled("echo", false).unwrap().contains("wymaga zatwierdzenia"));

        // Usunięcie katalogu i przeładowanie: wtyczka znika.
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(plugins.reload().contains("usunięta: echo"));
    }

    #[test]
    fn mcp_manifest_is_checked() {
        for (text, problem) in [
            ("name = \"a\"\nkind = \"mcp\"\n", "wtyczka MCP wymaga pola command"),
            ("name = \"a\"\nkind = \"mcp\"\ncommand = \"x\"\nconfirm = \"czasem\"\n", "dozwolone są"),
            ("name = \"a\"\nkind = \"mcp\"\ncommand = \"x\"\nenv = [\"MOJ TOKEN\"]\n", "nie jest nazwą zmiennej"),
            ("name = \"a\"\nkind = \"mcp\"\ncommand = \"x\"\n[[tools]]\nname = \"t\"\ndescription = \"d\"\n", "narzędzia podaje serwer"),
            ("name = \"a\"\nkind = \"builtin\"\nonly = [\"t\"]\n", "dotyczą tylko wtyczek MCP"),
        ] {
            let found = Manifest::parse(text).unwrap_err();
            assert!(found.contains(problem), "{found}");
        }
        let manifest = Manifest::parse("name = \"a\"\nkind = \"mcp\"\ncommand = \"npx\"\nargs = [\"-y\", \"pakiet\"]\nconfirm = \"never\"\n").unwrap();
        assert_eq!((manifest.kind, manifest.args.len(), manifest.timeout_s), (PluginKind::Mcp, 2, 30));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn mcp_plugin_starts_a_tool_server_and_calls_its_tools() {
        let home = tempfile::tempdir().unwrap();
        let mut engine = Engine::open(home.path()).unwrap();
        testing::mcp_plugin(home.path(), "notatki", "env = [\"NOTES_TOKEN\"]\ntimeout_s = 2");
        let mut plugins = Plugins::load(env(home.path()), Vec::new());

        // Serwer to obcy kod, więc bez zgody użytkownika nie ruszy. Zgoda dotyczy całego polecenia i zmiennych.
        let question = plugins.approval_question("notatki").unwrap();
        assert!(question.contains("wtyczkę MCP") && question.contains("\"sh serwer.sh\"") && question.contains("NOTES_TOKEN"), "{question}");
        assert!(plugins.enabled("notatki").is_none());
        plugins.set_enabled("notatki", true).unwrap();
        assert!(plugins.list().contains("- notatki [MCP, włączona, na żądanie]: Notatki użytkownika. Polecenie: sh serwer.sh."), "{}", plugins.list());
        let module = plugins.enabled("notatki").unwrap();
        assert!(module.tools().is_empty(), "przed startem serwera wtyczka nie zna narzędzi");
        assert_eq!(module.status(&engine), "MCP, serwer ruszy przy pierwszym użyciu");

        // Serwer dostaje tylko zmienne wymienione w manifeście; brakującą trzeba najpierw wpisać.
        let missing = module.prepare(&engine).await.unwrap_err();
        assert!(missing.contains("/secret NOTES_TOKEN"), "{missing}");
        engine.set_secret("NOTES_TOKEN", "t-123").unwrap();
        std::env::set_var("COMES_MCP_TEST_FOREIGN", "nie-dla-serwera");
        module.prepare(&engine).await.unwrap();
        std::env::remove_var("COMES_MCP_TEST_FOREIGN");

        // Narzędzia z obu części listy, pod nazwami z przedrostkiem wtyczki.
        let tools = module.tools();
        let names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["notatki__czytaj", "notatki__zapisz", "notatki__usun_wszystko"]);
        assert_eq!(tools[0].parameters, json!({"type": "object", "properties": {"tytul": {"type": "string"}}, "required": ["tytul"]}));
        assert_eq!(module.instructions(), "Notatki użytkownika. Od autora serwera: Notatki trzymaj krótkie.");
        assert_eq!(module.status(&engine), "MCP, serwer działa, narzędzi: 3");
        assert!(plugins.owner_of("notatki__zapisz").is_some_and(|m| m.name() == "notatki"));

        // Odczyt idzie bez pytania. Po drodze serwer wysyła powiadomienie i własne pytanie; to nie są odpowiedzi.
        let mut ui = Ui::default();
        let ctx = Ctx::default();
        let read = module.call(&mut engine, &mut ui, &ctx, "notatki__czytaj", &json!({"tytul": "plan"})).await.unwrap();
        assert_eq!(read, "notatka (token: t-123, obcy: brak)\n[pominięto treść typu image: COMES przekazuje modelowi tylko tekst]");
        assert!(ui.asked.is_empty());

        // Narzędzie, którego serwer nie oznaczył jako tylko do odczytu, wymaga zgody przy każdym wywołaniu.
        let refused = module.call(&mut engine, &mut ui, &ctx, "notatki__zapisz", &json!({"tresc": "x"})).await.unwrap_err();
        assert!(refused.contains("nie zgodził się") && ui.asked[0].contains("\"notatki\" chce wywołać narzędzie zapisz"), "{:?}", ui.asked);
        ui.confirm = true;
        assert_eq!(module.call(&mut engine, &mut ui, &ctx, "notatki__zapisz", &json!({"tresc": "ok"})).await.unwrap(), "{\"zapisano\":true}");
        assert_eq!(module.call(&mut engine, &mut ui, &ctx, "notatki__zapisz", &json!({"tresc": "zle"})).await.unwrap_err(), "dysk pełny");
        assert!(module.call(&mut engine, &mut ui, &ctx, "notatki__nie_ma", &json!({})).await.unwrap_err().contains("nie ma narzędzia"));

        // Serwer, który się zawiesił, jest zatrzymywany, a następne wywołanie uruchamia go od nowa.
        let started = std::time::Instant::now();
        let hung = module.call(&mut engine, &mut ui, &ctx, "notatki__zapisz", &json!({"tresc": "zawies"})).await.unwrap_err();
        assert!(hung.contains("2 s") && started.elapsed().as_secs() < 10, "{hung}");
        assert_eq!(module.status(&engine), "MCP, serwer ruszy przy pierwszym użyciu");
        assert!(module.call(&mut engine, &mut ui, &ctx, "notatki__czytaj", &json!({"tytul": "plan"})).await.unwrap().starts_with("notatka"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn mcp_plugin_can_limit_tools_skip_questions_and_reports_a_server_that_does_not_start() {
        let home = tempfile::tempdir().unwrap();
        let mut engine = Engine::open(home.path()).unwrap();
        testing::mcp_plugin(home.path(), "notatki", "only = [\"zapisz\"]\nconfirm = \"never\"\nload = \"always\"");
        let broken = testing::mcp_plugin(home.path(), "zepsuty", "");
        std::fs::write(broken.join("serwer.sh"), "#!/bin/sh\necho 'brak biblioteki' >&2\nexit 1\n").unwrap();
        let mut plugins = Plugins::load(env(home.path()), Vec::new());
        plugins.set_enabled("notatki", true).unwrap();
        plugins.set_enabled("zepsuty", true).unwrap();

        let module = plugins.enabled("notatki").unwrap();
        assert!(plugins.loaded(&[]).any(|m| m.name() == "notatki"), "load = \"always\" działa także dla MCP");
        module.prepare(&engine).await.unwrap();
        assert_eq!(module.tools().iter().map(|t| t.name.clone()).collect::<Vec<_>>(), ["notatki__zapisz"]);
        let mut ui = Ui::default();
        assert!(module.call(&mut engine, &mut ui, &Ctx::default(), "notatki__zapisz", &json!({"tresc": "ok"})).await.is_ok());
        assert!(ui.asked.is_empty(), "confirm = \"never\" wyłącza pytania");

        let dead = plugins.enabled("zepsuty").unwrap();
        let problem = dead.prepare(&engine).await.unwrap_err();
        assert!(problem.starts_with("Wtyczka zepsuty: serwer ") && problem.contains("brak biblioteki"), "{problem}");
        assert!(dead.status(&engine).starts_with("MCP, serwer nie działa"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn external_plugin_is_stopped_after_its_timeout_and_can_ask_before_running() {
        let home = tempfile::tempdir().unwrap();
        let mut engine = Engine::open(home.path()).unwrap();
        external(home.path(), "wolna", "timeout_s = 1", "#!/bin/sh\nsleep 30\n");
        let dir = external(home.path(), "ostrozna", "", "#!/bin/sh\necho zrobione\n");
        let manifest = std::fs::read_to_string(dir.join("plugin.toml")).unwrap().replace("required =", "confirm = true\nrequired =");
        std::fs::write(dir.join("plugin.toml"), manifest).unwrap();
        // Narzędzie o nazwie zajętej przez rdzeń nie może się załadować.
        external(home.path(), "models", "", "#!/bin/sh\n");
        let mut plugins = Plugins::load(env(home.path()), vec!["models_say".into()]);
        assert!(matches!(&plugins.items().iter().find(|p| p.name == "models").unwrap().state, PluginState::Broken(p) if p.contains("models_say")));
        plugins.set_enabled("wolna", true).unwrap();
        plugins.set_enabled("ostrozna", true).unwrap();

        let mut ui = Ui::default();
        let started = std::time::Instant::now();
        let slow = plugins.owner_of("wolna_say").unwrap();
        let timed_out = slow.call(&mut engine, &mut ui, &Ctx::default(), "wolna_say", &json!({"text": "x"})).await.unwrap_err();
        assert!(timed_out.contains("1 s") && started.elapsed().as_secs() < 10, "{timed_out}");

        let careful = plugins.owner_of("ostrozna_say").unwrap();
        assert!(careful.call(&mut engine, &mut ui, &Ctx::default(), "ostrozna_say", &json!({"text": "x"})).await.is_err());
        assert!(ui.asked[0].contains("ostrozna_say"));
        ui.confirm = true;
        assert_eq!(careful.call(&mut engine, &mut ui, &Ctx::default(), "ostrozna_say", &json!({"text": "x"})).await.unwrap(), "zrobione");
    }
}
