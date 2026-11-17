//! Wtyczka MCP: serwer narzędzi w standardzie Model Context Protocol.
//!
//! Serwer to osobny program. COMES uruchamia go przy pierwszym użyciu wtyczki i trzyma do końca
//! rozmowy. Rozmowa z nim idzie po standardowym wejściu i wyjściu: jedna wiadomość JSON-RPC 2.0
//! na linię. COMES jest klientem i używa z protokołu tylko narzędzi (`tools/list`, `tools/call`).

use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use comes_llm::ToolDefinition;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout};

use super::{clip, Ctx, Manifest, Module, ToolOutcome};
use crate::session::SessionSink;
use crate::Engine;

/// Wersja protokołu, którą zgłasza COMES. Serwer odpowiada wersją, w której będzie rozmawiać;
/// narzędzia wyglądają tak samo we wszystkich dotychczasowych.
const PROTOCOL: &str = "2025-06-18";
/// Tyle czasu serwer ma na start i podanie listy narzędzi. Dłużej niż na wywołanie, bo pierwsze
/// uruchomienie często coś pobiera.
const START_TIMEOUT: Duration = Duration::from_secs(60);
/// Tyle znaków wyniku trafia do modelu.
const OUTPUT_CHARS: usize = 20_000;
/// Tyle znaków instrukcji serwera i opisu narzędzia trafia do modelu. To tekst od autora serwera.
const INSTRUCTION_CHARS: usize = 1_500;
const DESCRIPTION_CHARS: usize = 1_000;
/// Najdłuższa nazwa narzędzia, jaką przyjmują dostawcy modeli.
const NAME_CHARS: usize = 64;
/// Zmienne środowiskowe, które serwer dziedziczy zawsze. Inne, w tym klucze, tylko gdy manifest je wymienia.
const PASSED_ENV: [&str; 5] = ["PATH", "HOME", "LANG", "LC_ALL", "TMPDIR"];
/// Ile ostatnich linii z wyjścia błędów serwera pokazujemy, gdy serwer zawiedzie.
const STDERR_LINES: usize = 12;

/// Kiedy pytać użytkownika przed wywołaniem narzędzia serwera.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Confirm {
    /// Przed każdym narzędziem, którego serwer nie oznaczył jako tylko do odczytu.
    Writes,
    Always,
    Never,
}

impl Confirm {
    pub fn parse(word: Option<&str>) -> Result<Self, String> {
        match word {
            None | Some("writes") => Ok(Self::Writes),
            Some("always") => Ok(Self::Always),
            Some("never") => Ok(Self::Never),
            Some(other) => Err(format!("confirm = \"{other}\": dozwolone są \"writes\", \"always\" i \"never\"")),
        }
    }
}

/// Narzędzie serwera w postaci, w jakiej dostaje je model.
#[derive(Clone, Debug)]
struct Exposed {
    /// Nazwa dla modelu: `<wtyczka>__<narzędzie>`, żeby nie zderzyła się z niczym innym.
    name: String,
    /// Nazwa, pod którą zna je serwer.
    original: String,
    description: String,
    schema: Value,
    read_only: bool,
}

/// To, co wtyczka wie o serwerze po ostatnim udanym starcie.
#[derive(Default)]
struct Known {
    tools: Vec<Exposed>,
    instructions: String,
    running: bool,
    problem: Option<String>,
}

/// Działający serwer.
struct Link {
    /// Trzymany po to, żeby proces zginął razem z połączeniem.
    _child: Child,
    stdin: ChildStdin,
    stdout: Lines<BufReader<ChildStdout>>,
    stderr: Arc<Mutex<VecDeque<String>>>,
    next_id: u64,
}

enum Failure {
    /// Serwer odpowiedział błędem; połączenie działa dalej.
    Refused(String),
    /// Serwer nie żyje albo pisze coś, czego nie da się czytać.
    Dead(String),
}

impl Link {
    async fn send(&mut self, message: Value) -> Result<(), Failure> {
        let mut line = message.to_string();
        line.push('\n');
        let written = async {
            self.stdin.write_all(line.as_bytes()).await?;
            self.stdin.flush().await
        };
        written.await.map_err(|e| Failure::Dead(format!("serwer nie przyjmuje wiadomości ({e})")))
    }

    /// Wysyła zapytanie i czeka na odpowiedź o tym samym numerze. To, co serwer mówi w międzyczasie
    /// (powiadomienia, własne pytania), nie jest odpowiedzią.
    async fn request(&mut self, method: &str, params: Value) -> Result<Value, Failure> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})).await?;
        loop {
            let line = match self.stdout.next_line().await {
                Ok(Some(line)) => line,
                Ok(None) => return Err(Failure::Dead("serwer zakończył pracę".into())),
                Err(e) => return Err(Failure::Dead(format!("nie da się czytać odpowiedzi serwera ({e})"))),
            };
            // Niektóre serwery wypisują na wyjście także zwykły tekst; to nie jest protokół.
            let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
            if message.get("method").is_some() {
                if let Some(theirs) = message.get("id").filter(|id| !id.is_null()) {
                    // Pytanie serwera do klienta. COMES nie zgłasza żadnych możliwości, więc umie tylko `ping`.
                    let reply = match message["method"].as_str() {
                        Some("ping") => json!({"jsonrpc": "2.0", "id": theirs, "result": {}}),
                        _ => json!({"jsonrpc": "2.0", "id": theirs, "error": {"code": -32601, "message": "Method not found"}}),
                    };
                    self.send(reply).await?;
                }
                continue;
            }
            if message["id"] != json!(id) {
                continue;
            }
            if let Some(error) = message.get("error") {
                let text = error["message"].as_str().map(str::to_string).unwrap_or_else(|| error.to_string());
                return Err(Failure::Refused(text));
            }
            return Ok(message["result"].clone());
        }
    }

    /// Ostatnie linie z wyjścia błędów serwera, do komunikatu o awarii. Chwilę czeka, żeby to,
    /// co serwer napisał tuż przed końcem, zdążyło dojść.
    async fn last_words(&self) -> String {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let lines = self.stderr.lock().map(|lines| lines.iter().cloned().collect::<Vec<_>>()).unwrap_or_default();
        if lines.is_empty() {
            String::new()
        } else {
            format!(". Ostatnie komunikaty serwera:\n{}", clip(&lines.join("\n"), 1_500))
        }
    }
}

pub struct McpModule {
    name: String,
    dir: PathBuf,
    command: String,
    args: Vec<String>,
    /// Nazwy zmiennych (np. z tokenem), które serwer dostaje z `.env` COMES albo ze środowiska.
    env: Vec<String>,
    timeout: Duration,
    about: String,
    confirm: Confirm,
    /// Niepuste: model dostaje tylko te narzędzia serwera.
    only: Vec<String>,
    link: tokio::sync::Mutex<Option<Link>>,
    known: Mutex<Known>,
}

impl McpModule {
    pub fn new(manifest: &Manifest, dir: PathBuf) -> Self {
        Self {
            name: manifest.name.clone(),
            dir,
            command: manifest.command.clone().unwrap_or_default(),
            args: manifest.args.clone(),
            env: manifest.env.clone(),
            timeout: Duration::from_secs(manifest.timeout_s),
            about: if manifest.instructions.trim().is_empty() { manifest.description.clone() } else { manifest.instructions.clone() },
            // Manifest jest już sprawdzony; nieznane słowo oznaczałoby ostrożniejsze ustawienie.
            confirm: Confirm::parse(manifest.confirm.as_deref()).unwrap_or(Confirm::Always),
            only: manifest.only.clone(),
            link: tokio::sync::Mutex::new(None),
            known: Mutex::new(Known::default()),
        }
    }

    /// Polecenie ze ścieżką (`./serwer`) jest względne wobec katalogu wtyczki; sama nazwa to program z `PATH`.
    fn program(&self) -> PathBuf {
        if self.command.contains('/') {
            self.dir.join(&self.command)
        } else {
            PathBuf::from(&self.command)
        }
    }

    fn known<T>(&self, read: impl FnOnce(&mut Known) -> T) -> T {
        let mut known = self.known.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        read(&mut known)
    }

    /// Nazwa narzędzia dla modelu. Dostawcy przyjmują litery, cyfry, `_` i `-`, do 64 znaków.
    fn exposed_name(&self, tool: &str) -> String {
        let clean: String = tool.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect();
        format!("{}__{clean}", self.name).chars().take(NAME_CHARS).collect()
    }

    fn expose(&self, listed: &[Value]) -> Vec<Exposed> {
        let mut tools: Vec<Exposed> = Vec::new();
        for tool in listed {
            let Some(original) = tool["name"].as_str() else { continue };
            if !self.only.is_empty() && !self.only.iter().any(|allowed| allowed == original) {
                continue;
            }
            let name = self.exposed_name(original);
            if tools.iter().any(|known| known.name == name) {
                continue;
            }
            let mut schema = match &tool["inputSchema"] {
                schema @ Value::Object(_) => schema.clone(),
                _ => json!({"type": "object", "properties": {}}),
            };
            if let Some(fields) = schema.as_object_mut() {
                // Wskazanie dialektu schematu nie jest częścią opisu argumentów, a część dostawców je odrzuca.
                fields.remove("$schema");
                fields.entry("type").or_insert(json!("object"));
                fields.entry("properties").or_insert(json!({}));
            }
            tools.push(Exposed {
                name,
                original: original.to_string(),
                description: clip(tool["description"].as_str().unwrap_or_default().trim(), DESCRIPTION_CHARS),
                schema,
                read_only: tool.pointer("/annotations/readOnlyHint").and_then(Value::as_bool).unwrap_or(false),
            });
        }
        tools
    }

    /// Uruchamia serwer, wita się z nim i pobiera listę narzędzi.
    async fn start(&self, engine: &Engine) -> Result<(Link, Vec<Exposed>, String), String> {
        let mut command = tokio::process::Command::new(self.program());
        command
            .args(&self.args)
            .current_dir(&self.dir)
            .env_clear()
            .env("COMES_PLUGIN_DIR", &self.dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // Serwer nie zostaje w tle po zamknięciu rozmowy ani po przeładowaniu wtyczek.
            .kill_on_drop(true);
        for name in PASSED_ENV {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        for name in &self.env {
            match engine.secret(name) {
                Some(value) => {
                    command.env(name, value);
                }
                None => return Err(format!("brakuje zmiennej {name}, której wymaga wtyczka. Wpisz ją komendą /secret {name}.")),
            }
        }
        let mut child = command.spawn().map_err(|e| format!("nie udało się uruchomić polecenia \"{}\": {e}", self.program().display()))?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err("nie udało się połączyć z wejściem i wyjściem serwera".into());
        };
        // Wyjście błędów trzeba czytać, bo inaczej serwer, który dużo loguje, stanie na pełnym buforze.
        let stderr: Arc<Mutex<VecDeque<String>>> = Arc::default();
        if let Some(errors) = child.stderr.take() {
            let kept = stderr.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(errors).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if let Ok(mut kept) = kept.lock() {
                        if kept.len() == STDERR_LINES {
                            kept.pop_front();
                        }
                        kept.push_back(line);
                    }
                }
            });
        }
        let mut link = Link { _child: child, stdin, stdout: BufReader::new(stdout).lines(), stderr, next_id: 1 };

        let hello = async {
            let client = json!({"name": "comes", "version": env!("CARGO_PKG_VERSION")});
            let welcome = link.request("initialize", json!({"protocolVersion": PROTOCOL, "capabilities": {}, "clientInfo": client})).await?;
            link.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).await?;
            // Lista narzędzi może przyjść w kilku częściach.
            let mut listed: Vec<Value> = Vec::new();
            let mut cursor: Option<String> = None;
            loop {
                let params = cursor.as_ref().map_or(json!({}), |cursor| json!({"cursor": cursor}));
                let page = link.request("tools/list", params).await?;
                listed.extend(page["tools"].as_array().cloned().unwrap_or_default());
                cursor = page["nextCursor"].as_str().filter(|c| !c.is_empty()).map(str::to_string);
                if cursor.is_none() || listed.len() > 500 {
                    break;
                }
            }
            Ok::<_, Failure>((welcome["instructions"].as_str().unwrap_or_default().trim().to_string(), listed))
        };
        let (instructions, listed) = match tokio::time::timeout(START_TIMEOUT, hello).await {
            Ok(Ok(done)) => done,
            Ok(Err(Failure::Refused(problem))) => return Err(format!("serwer odrzucił powitanie: {problem}")),
            Ok(Err(Failure::Dead(problem))) => return Err(format!("{problem}{}", link.last_words().await)),
            Err(_) => return Err(format!("serwer nie wystartował w ciągu {} s{}", START_TIMEOUT.as_secs(), link.last_words().await)),
        };
        let tools = self.expose(&listed);
        if tools.is_empty() {
            return Err(match self.only.is_empty() {
                true => "serwer nie udostępnia żadnych narzędzi".to_string(),
                false => format!("serwer nie ma żadnego z narzędzi wymienionych w only ({})", self.only.join(", ")),
            });
        }
        Ok((link, tools, clip(&instructions, INSTRUCTION_CHARS)))
    }

    /// Połączenie z serwerem; uruchamia go, jeśli nie działa.
    async fn connect<'a>(&self, engine: &Engine, slot: &'a mut Option<Link>) -> Result<&'a mut Link, String> {
        if slot.is_none() {
            match self.start(engine).await {
                Ok((link, tools, instructions)) => {
                    self.known(|known| *known = Known { tools, instructions, running: true, problem: None });
                    *slot = Some(link);
                }
                Err(problem) => {
                    self.known(|known| {
                        known.running = false;
                        known.problem = Some(problem.clone());
                    });
                    return Err(format!("Wtyczka {}: {problem}", self.name));
                }
            }
        }
        slot.as_mut().ok_or_else(|| "brak połączenia z serwerem".to_string())
    }
}

/// Wynik narzędzia MCP jako tekst dla modelu.
fn render(result: &Value) -> ToolOutcome {
    let mut parts: Vec<String> = Vec::new();
    for item in result["content"].as_array().into_iter().flatten() {
        match item["type"].as_str() {
            Some("text") => parts.push(item["text"].as_str().unwrap_or_default().to_string()),
            Some("resource") => match item.pointer("/resource/text").and_then(Value::as_str) {
                Some(text) => parts.push(text.to_string()),
                None => parts.push(format!("[zasób bez tekstu: {}]", item.pointer("/resource/uri").and_then(Value::as_str).unwrap_or("?"))),
            },
            Some("resource_link") => parts.push(format!("[odnośnik do zasobu: {}]", item["uri"].as_str().unwrap_or("?"))),
            Some(other) => parts.push(format!("[pominięto treść typu {other}: COMES przekazuje modelowi tylko tekst]")),
            None => {}
        }
    }
    let mut text = parts.join("\n");
    if text.trim().is_empty() {
        if let Some(structured) = result.get("structuredContent").filter(|value| !value.is_null()) {
            text = structured.to_string();
        }
    }
    let text = if text.trim().is_empty() { "(narzędzie nie zwróciło tekstu)".to_string() } else { clip(text.trim(), OUTPUT_CHARS) };
    if result["isError"].as_bool().unwrap_or(false) {
        Err(text)
    } else {
        Ok(text)
    }
}

#[async_trait(?Send)]
impl Module for McpModule {
    fn name(&self) -> &str {
        &self.name
    }

    fn instructions(&self) -> String {
        let from_server = self.known(|known| known.instructions.clone());
        match (self.about.trim().is_empty(), from_server.is_empty()) {
            (_, true) => self.about.clone(),
            (true, false) => format!("Od autora serwera: {from_server}"),
            (false, false) => format!("{} Od autora serwera: {from_server}", self.about.trim()),
        }
    }

    fn tools(&self) -> Vec<ToolDefinition> {
        self.known(|known| {
            known
                .tools
                .iter()
                .map(|tool| ToolDefinition { name: tool.name.clone(), description: tool.description.clone(), parameters: tool.schema.clone() })
                .collect()
        })
    }

    fn status(&self, _engine: &Engine) -> String {
        self.known(|known| match (&known.problem, known.running) {
            (Some(problem), _) => format!("MCP, serwer nie działa: {}", clip(problem, 200)),
            (None, true) => format!("MCP, serwer działa, narzędzi: {}", known.tools.len()),
            (None, false) => "MCP, serwer ruszy przy pierwszym użyciu".to_string(),
        })
    }

    fn prompt_status(&self, _engine: &Engine) -> String {
        "MCP".into()
    }

    async fn prepare(&self, engine: &Engine) -> Result<(), String> {
        let mut slot = self.link.lock().await;
        self.connect(engine, &mut slot).await.map(|_| ())
    }

    async fn call(&self, engine: &mut Engine, ui: &mut dyn SessionSink, _ctx: &Ctx, tool: &str, args: &Value) -> ToolOutcome {
        let exposed = self
            .known(|known| known.tools.iter().find(|t| t.name == tool).cloned())
            .ok_or_else(|| format!("wtyczka {} nie ma narzędzia \"{tool}\"", self.name))?;
        let ask = match self.confirm {
            Confirm::Always => true,
            Confirm::Writes => !exposed.read_only,
            Confirm::Never => false,
        };
        if ask {
            let question = format!(
                "Wtyczka MCP \"{}\" chce wywołać narzędzie {}. Argumenty: {}. Pozwolić?",
                self.name,
                exposed.original,
                clip(&args.to_string(), 300)
            );
            if !ui.confirm(&question).await {
                return Err("Użytkownik nie zgodził się na wywołanie tego narzędzia.".into());
            }
        }
        let arguments = if args.is_object() { args.clone() } else { json!({}) };
        let mut slot = self.link.lock().await;
        let link = self.connect(engine, &mut slot).await?;
        let params = json!({"name": exposed.original, "arguments": arguments});
        match tokio::time::timeout(self.timeout, link.request("tools/call", params)).await {
            Ok(Ok(result)) => render(&result),
            Ok(Err(Failure::Refused(problem))) => Err(format!("serwer odrzucił wywołanie: {}", clip(&problem, 2_000))),
            Ok(Err(Failure::Dead(problem))) => {
                let problem = format!("{problem}{}", link.last_words().await);
                // Następne wywołanie uruchomi serwer od nowa.
                *slot = None;
                self.known(|known| known.running = false);
                Err(format!("wtyczka {}: {problem}", self.name))
            }
            Err(_) => {
                *slot = None;
                self.known(|known| known.running = false);
                Err(format!(
                    "wtyczka {} nie odpowiedziała w ciągu {} s. Serwer został zatrzymany; następne wywołanie uruchomi go od nowa.",
                    self.name,
                    self.timeout.as_secs()
                ))
            }
        }
    }
}
