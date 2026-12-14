//! Interfejs wiersza poleceń COMES.
//!
//! CLI jest nakładką (ADR-004): każde polecenie to wywołanie metody rdzenia.
//! Gdy działa demon (`comes serve`), wywołania idą przez gniazdo. Gdy nie
//! działa, CLI otwiera silnik samo i woła te same metody w swoim procesie.

mod chat;
mod mcp_serve;
mod text;
mod tui;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{bail, Context as _, Result};
use clap::{Parser, Subcommand};
use comes_core::{default_home, Engine, Latency, Space};
use comes_ipc::{api, socket_path, Client};
use serde_json::{json, Value};

#[derive(Parser)]
#[command(name = "comes", version, about = "COMES: asystent z pamięcią grafową")]
struct Cli {
    /// Katalog danych (domyślnie $COMES_HOME albo katalog aplikacji).
    #[arg(long, global = true)]
    home: Option<PathBuf>,
    /// Bez polecenia otwiera rozmowę.
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Zapisuje fakt: podmiot, relacja, obiekt.
    Fact {
        subject: String,
        relation: String,
        object: String,
        /// Przestrzeń dla węzłów innych niż użytkownik.
        #[arg(long, default_value = "project")]
        space: Space,
        #[arg(long, default_value = "")]
        subject_kind: String,
        #[arg(long, default_value = "")]
        object_kind: String,
        /// Siła powiązania od 0 do 1.
        #[arg(long, default_value_t = 1.0)]
        weight: f32,
    },
    /// Wyciąga fakty z luźnego tekstu za pomocą modelu i zapisuje je.
    Remember {
        text: String,
        #[arg(long)]
        model: Option<String>,
        #[arg(long, default_value = "project")]
        space: Space,
    },
    /// Pyta model. Jedynym kontekstem jest wycinek grafu.
    Ask {
        query: String,
        #[arg(long)]
        model: Option<String>,
        /// Pokazuje kontekst wysłany do modelu.
        #[arg(long)]
        show_context: bool,
    },
    /// Pokazuje, co trafiłoby do modelu dla danego pytania. Niczego nie wysyła.
    Context { query: String },
    /// Wypisuje zawartość grafu.
    Graph {
        #[arg(long)]
        space: Option<Space>,
    },
    /// Usuwa węzeł razem z jego krawędziami.
    Forget {
        name: String,
        #[arg(long, default_value = "project")]
        space: Space,
    },
    /// Oś czasu i wehikuł pamięci (bitemporal as-of oraz diff między dwiema chwilami).
    Timeline {
        /// Ile dni wstecz pokazać (gdy brak --as-of i --diff; 0 = dzisiaj).
        #[arg(long, default_value_t = 7)]
        days: i64,
        /// Numer rozmowy, której pełny zapis pokazać.
        #[arg(long)]
        session: Option<i64>,
        /// Odtwarza stan wiedzy obowiązujący w podanej chwili (np. 2026-11-15, -7d, wczoraj).
        #[arg(long, allow_hyphen_values = true)]
        as_of: Option<String>,
        /// Początek przedziału do porównania zmian w grafie (diff), np. 2026-11-01 albo -14d.
        #[arg(long, allow_hyphen_values = true)]
        diff: Option<String>,
        /// Koniec przedziału diff (domyślnie teraz).
        #[arg(long, allow_hyphen_values = true)]
        to: Option<String>,
        /// Opcjonalny filtr po nazwie węzła lub projektu (dla --as-of i --diff).
        #[arg(long)]
        target: Option<String>,
    },
    /// Uruchamia cykl snu (konsolidację pamięci grafowej: audyt sprzeczności, wglądy Insight i poranny Digest).
    Dream {
        /// Tylko raport z audytu i syntezy, bez zapisywania węzłów Insight i Digest do grafu.
        #[arg(long)]
        dry_run: bool,
    },
    /// Przekazuje zadanie ze zdestylowanym kontekstem z grafu do innego narzędzia.
    Handoff {
        /// Nazwa celu z sekcji [handoff.<nazwa>] albo "stdout".
        #[arg(long)]
        to: String,
        /// Co odbiorca ma zrobić.
        #[arg(long)]
        task: String,
        /// Pokazuje treść, ale niczego nie wysyła.
        #[arg(long)]
        dry_run: bool,
    },
    /// Otwiera rozmowę (to samo, co `comes` bez argumentów).
    Chat {
        /// Tryb liniowy zamiast okna. Włącza się też sam, gdy wejście lub wyjście nie jest terminalem.
        #[arg(long)]
        plain: bool,
    },
    /// Otwiera rozmowę z przeglądem pierwszego uruchomienia: które modele są gotowe i co wpisać.
    Init {
        #[arg(long)]
        plain: bool,
    },
    /// Wykonuje polecenie zapisane zwykłym zdaniem. Router (System 1) decyduje, co z nim zrobić.
    Do {
        text: String,
        /// Pokazuje kontekst wysłany do modelu.
        #[arg(long)]
        show_context: bool,
    },
    /// Pokazuje decyzję routera dla podanego tekstu. Niczego nie wykonuje.
    Route { text: String },
    /// Sprawdza na prawdziwych modelach to, na czym opiera się rozmowa: odpowiedź, narzędzia, strumień
    /// i tryb bez rozumowania. Wysyła tylko zapytania próbne.
    Doctor {
        /// Alias modelu. Bez niego sprawdzane są wszystkie skonfigurowane.
        model: Option<String>,
    },
    /// Mierzy czas decyzji routera na zestawie przykładowych zdań.
    Bench {
        /// Ile razy powtórzyć cały zestaw.
        #[arg(long, default_value_t = 200)]
        runs: usize,
    },
    /// Uruchamia rdzeń jako demona: nakładki łączą się przez gniazdo Unix, a --web wystawia lokalny panel WWW.
    Serve {
        /// Wystawia lokalny panel WWW (żywy graf 2D/3D + audyt outbound.log) na 127.0.0.1.
        #[arg(long)]
        web: bool,
        /// Port lokalnego panelu WWW (używane z --web).
        #[arg(long, default_value_t = comes_ipc::DEFAULT_WEB_PORT)]
        port: u16,
    },
    /// Serwer MCP (stdio): Claude Code, Gemini CLI czy Cursor dostają narzędzia pamięci COMES.
    /// Przykład: `claude mcp add comes -- comes mcp-serve`.
    McpServe,
    /// Pokazuje stan rdzenia i to, czy działa demon.
    Status,
    /// Wypisuje nakładki podłączone do demona.
    Surfaces,
    /// Woła dowolną metodę rdzenia i wypisuje surowy wynik JSON.
    Call {
        /// Nazwa metody, np. memory.context.
        method: String,
        /// Parametry jako obiekt JSON.
        #[arg(default_value = "{}")]
        params: String,
    },
    /// Wypisuje cele polecenia handoff.
    Targets,
    /// Wypisuje skonfigurowane modele.
    Models,
    /// Wypisuje ścieżkę katalogu danych.
    Path,
}

/// Rdzeń widziany przez CLI: demon za gniazdem albo silnik we własnym procesie.
enum Core {
    Daemon(Client),
    InProcess(Box<Engine>, tokio::runtime::Runtime),
}

impl Core {
    fn open(home: &Path) -> Result<Self> {
        let socket = socket_path(home);
        // Gdy demon działa, nie wolno otwierać grafu obok niego: miałby nieaktualną kopię w pamięci.
        if socket.exists() {
            if let Ok((client, _)) = Client::connect(&socket, json!({ "name": "cli" })) {
                return Ok(Core::Daemon(client));
            }
        }
        let engine = Engine::open(home)
            .with_context(|| format!("nie udało się otworzyć katalogu danych {}", home.display()))?;
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        Ok(Core::InProcess(Box::new(engine), runtime))
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        match self {
            Core::Daemon(client) => match client.call(method, params) {
                Ok(value) => Ok(value),
                Err(comes_ipc::ClientError::Rpc(e)) => bail!("{}", e.message),
                Err(e) => Err(e.into()),
            },
            Core::InProcess(engine, runtime) => {
                runtime.block_on(api::dispatch(engine, method, &params)).map_err(|e| anyhow::anyhow!("{}", e.message))
            }
        }
    }
}

fn s<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value[key].as_array().map_or(&[], Vec::as_slice)
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let home = match cli.home {
        Some(home) => home,
        None => default_home()?,
    };
    let command = cli.command.unwrap_or(Command::Chat { plain: false });
    // Brak pliku konfiguracji oznacza pierwsze uruchomienie w tym katalogu danych.
    let fresh = !home.join("config.toml").exists();
    match command {
        Command::Path => {
            println!("{}", home.display());
            return Ok(());
        }
        Command::Serve { web, port } => return serve(&home, web, port),
        _ => {}
    }
    let mut core = Core::open(&home)?;
    if matches!(command, Command::McpServe) {
        if matches!(core, Core::InProcess(..)) {
            eprintln!("comes mcp-serve: graf otwarty w tym procesie (uruchom `comes serve`, żeby dzielić go z innymi nakładkami)");
        }
        return mcp_serve::run(&mut |method: &str, params: Value| core.call(method, params));
    }
    let init = matches!(command, Command::Init { .. });

    match command {
        Command::Chat { plain } | Command::Init { plain } => {
            use std::io::IsTerminal;
            let first_run = fresh || init;
            let window = !plain && std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
            return match core {
                Core::InProcess(engine, runtime) if window => tui::run(*engine, &runtime, first_run),
                Core::InProcess(engine, runtime) => chat::run(*engine, &runtime, first_run),
                // Sesja zapisuje ksywki modeli do konfiguracji, a tego gniazdo nie udostępnia (ADR-010).
                Core::Daemon(_) => bail!(
                    "rozmowa nie działa jeszcze przez demona; zatrzymaj `comes serve` albo użyj `comes do \"...\"`"
                ),
            };
        }
        Command::Fact { subject, relation, object, space, subject_kind, object_kind, weight } => {
            if !(0.0..=1.0).contains(&weight) {
                bail!("waga musi być w zakresie od 0 do 1");
            }
            let fact = core.call("memory.fact", json!({
                "subject": subject, "relation": relation, "object": object, "space": space.as_str(),
                "subject_kind": subject_kind, "object_kind": object_kind, "weight": weight,
            }))?;
            print_facts(std::slice::from_ref(&fact));
        }
        Command::Remember { text, model, space } => {
            let result = core.call("memory.remember", json!({ "text": text, "model": model, "space": space.as_str() }))?;
            print_remembered(&result);
        }
        Command::Ask { query, model, show_context } => {
            print_answer(&core.call("session.ask", json!({ "query": query, "model": model }))?, show_context);
        }
        Command::Context { query } => {
            let context = core.call("memory.context", json!({ "query": query }))?;
            for n in list(&context, "nodes") {
                println!(
                    "{:.2}  skok {}  {} ({}, {})",
                    n["activation"].as_f64().unwrap_or(0.0), n["hops"], s(n, "name"), s(n, "kind"), s(n, "space")
                );
            }
            println!("--- tekst dla modelu: {} znaków, limit około {} tokenów ---", context["chars"], context["max_tokens"]);
            println!("{}", s(&context, "text"));
        }
        Command::Graph { space } => {
            let graph = core.call("memory.graph", json!({ "space": space.map(Space::as_str) }))?;
            for node in list(&graph, "nodes") {
                let props: Vec<String> = node["props"]
                    .as_object()
                    .map(|p| p.iter().map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or_default())).collect())
                    .unwrap_or_default();
                let props = if props.is_empty() { String::new() } else { format!("  {{{}}}", props.join(", ")) };
                println!("[{}] {} ({}){props}", s(node, "space"), s(node, "name"), s(node, "kind"));
            }
            for edge in list(&graph, "edges") {
                let sup = if edge["active"] == false {
                    match edge["superseded_by"].as_str().filter(|s| !s.is_empty()) {
                        Some(by) => format!("  [zastąpione przez {by}]"),
                        None => "  [zastąpione]".to_string(),
                    }
                } else {
                    String::new()
                };
                println!(
                    "{} -[{} {:.2}]-> {}{sup}",
                    s(edge, "from"),
                    s(edge, "relation"),
                    edge["weight"].as_f64().unwrap_or(0.0),
                    s(edge, "to")
                );
            }
            println!("Węzły: {}, krawędzie: {}", list(&graph, "nodes").len(), list(&graph, "edges").len());
        }
        Command::Forget { name, space } => {
            let result = core.call("memory.forget", json!({ "name": name, "space": space.as_str() }))?;
            if result["removed"] == true {
                println!("Usunięto węzeł {name} z przestrzeni {space}.");
            } else {
                bail!("w przestrzeni {space} nie ma węzła {name}");
            }
        }
        Command::Timeline { days, session, as_of, diff, to, target } => {
            let result = if as_of.is_some() || diff.is_some() {
                core.call("memory.tool", json!({
                    "tool": "memory_asof",
                    "arguments": { "at": as_of, "from": diff, "to": to, "target": target },
                }))?
            } else {
                core.call("memory.tool", json!({
                    "tool": "memory_timeline",
                    "arguments": { "days": days, "session": session },
                }))?
            };
            if result["ok"].as_bool().unwrap_or(false) {
                println!("{}", s(&result, "text"));
            } else {
                bail!("{}", s(&result, "text"));
            }
        }
        Command::Dream { dry_run } => {
            return match core {
                Core::InProcess(mut engine, runtime) => {
                    let report = runtime
                        .block_on(comes_core::DreamModule::run_dream(&mut engine, !dry_run, None))
                        .map_err(|e| anyhow::anyhow!("{e}"))?;
                    println!("{report}");
                    Ok(())
                }
                Core::Daemon(_) => bail!("comes dream konsoliduje graf we własnym procesie; zatrzymaj `comes serve` albo użyj `/dream` w rozmowie"),
            };
        }
        Command::Handoff { to, task, dry_run } => {
            print_handoff(&core.call("handoff.send", json!({ "to": to, "task": task, "dry_run": dry_run }))?);
        }
        Command::Route { text } => print_route(&core.call("router.route", json!({ "text": text }))?),
        Command::Do { text, show_context } => {
            let done = core.call("session.do", json!({ "text": text }))?;
            let route = &done["route"];
            eprintln!("[router: {}, {:.2} ms]", describe(route), route["elapsed_ms"].as_f64().unwrap_or(0.0));
            match s(&done, "action") {
                "ask" => print_answer(&done["result"], show_context),
                "remember" => print_remembered(&done["result"]),
                _ => print_handoff(&done["result"]),
            }
        }
        Command::Doctor { model } => {
            return match core {
                Core::InProcess(engine, runtime) => {
                    if runtime.block_on(doctor(&engine, model.as_deref()))? {
                        // Kod wyjścia mówi skryptom, że któryś gotowy model nie przeszedł.
                        std::process::exit(1);
                    }
                    Ok(())
                }
                Core::Daemon(_) => bail!("comes doctor sprawdza modele we własnym procesie; zatrzymaj `comes serve`"),
            };
        }
        Command::Bench { runs } => bench(&mut core, runs)?,
        Command::Status => {
            let status = core.call("core.status", json!({}))?;
            let mode = match &core {
                Core::Daemon(_) => format!("demon działa na gnieździe {}", socket_path(&home).display()),
                Core::InProcess(..) => "demon nie działa; polecenia otwierają silnik bezpośrednio".to_string(),
            };
            println!("COMES {}: {mode}", s(&status, "version"));
            println!("Katalog danych: {}", s(&status, "home"));
            println!("Graf: {} węzłów, {} krawędzi", status["nodes"], status["edges"]);
            println!("Model domyślny: {}", s(&status, "default_model"));
            println!("Model decyzyjny: {}", status["decision_model"].as_str().unwrap_or("brak (same reguły)"));
        }
        Command::Surfaces => {
            if matches!(core, Core::InProcess(..)) {
                bail!("demon nie działa; uruchom go poleceniem: comes serve");
            }
            for surface in list(&core.call("surface.list", json!({}))?, "surfaces") {
                let tools: Vec<&str> = list(surface, "tools").iter().map(|t| s(t, "name")).collect();
                let tools = if tools.is_empty() { "brak".to_string() } else { tools.join(", ") };
                println!("#{} {}  narzędzia: {tools}", surface["id"], s(surface, "name"));
            }
        }
        Command::Call { method, params } => {
            let params: Value = serde_json::from_str(&params).context("parametry muszą być poprawnym JSON-em")?;
            println!("{}", serde_json::to_string_pretty(&core.call(&method, params)?)?);
        }
        Command::Targets => {
            for target in list(&core.call("handoff.targets", json!({}))?, "targets") {
                println!("{}: {} [profil {}]", s(target, "name"), s(target, "destination"), s(target, "profile"));
            }
        }
        Command::Models => {
            for model in list(&core.call("models.list", json!({}))?, "models") {
                let default = if model["default"] == true { "  (domyślny)" } else { "" };
                let place = if model["cloud"] == true { "chmura" } else { "lokalnie" };
                println!("{}: {} [{place}]{default}", s(model, "alias"), s(model, "model"));
            }
        }
        Command::Path | Command::Serve { .. } | Command::McpServe => unreachable!("obsłużone wcześniej"),
    }
    Ok(())
}

/// Wypisuje wynik sprawdzenia modeli. Zwraca `true`, gdy któryś gotowy model nie przeszedł.
async fn doctor(engine: &Engine, only: Option<&str>) -> Result<bool> {
    let config = engine.config();
    let aliases: Vec<String> = match only {
        Some(spoken) => vec![config.resolve_model(spoken).map(String::from).with_context(|| format!("nie znam modelu \"{spoken}\""))?],
        None => config.models.keys().cloned().collect(),
    };
    let mut failed = false;
    for alias in aliases {
        let model = &config.models[&alias];
        let place = if model.provider.is_cloud() { "chmura" } else { "lokalnie" };
        let memory = if alias == config.memory_model() { ", model pamięci" } else { "" };
        println!("{alias} ({}, {place}{memory})", model.model);
        let checks = engine.diagnose(&alias).await?;
        let ready = checks.first().is_some_and(|check| check.ok);
        for check in &checks {
            let mark = if check.ok { "✓" } else { "✗" };
            println!("  {mark} {:<22} {:>5.1} s  {}", check.name, check.elapsed.as_secs_f64(), check.detail);
        }
        if !ready {
            println!("  (pominięty: model nie jest gotowy)");
        }
        // Model bez klucza to stan konfiguracji, a nie usterka; wskazany wprost musi jednak działać.
        failed |= checks.iter().any(|check| !check.ok) && (ready || only.is_some());
        println!();
    }
    Ok(failed)
}

fn serve(home: &Path, web: bool, port: u16) -> Result<()> {
    let engine = Engine::open(home)
        .with_context(|| format!("nie udało się otworzyć katalogu danych {}", home.display()))?;
    let socket = socket_path(home);
    let web_addr = web.then(|| std::net::SocketAddr::from(([127, 0, 0, 1], port)));
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let local = tokio::task::LocalSet::new();
    local.block_on(&runtime, async {
        let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        let shutdown = async {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = terminate.recv() => {}
            }
        };
        let ready = |bound_web: Option<std::net::SocketAddr>| {
            if let Some(addr) = bound_web {
                eprintln!("COMES słucha na {} · panel WWW: http://{addr} (Ctrl+C kończy)", socket.display());
            } else {
                eprintln!("COMES słucha na {} (Ctrl+C kończy)", socket.display());
            }
        };
        comes_ipc::serve_with_web(engine, &socket, web_addr, ready, shutdown).await?;
        anyhow::Ok(())
    })?;
    eprintln!("COMES zatrzymany, gniazdo usunięte");
    Ok(())
}

fn print_facts(facts: &[Value]) {
    for fact in facts {
        println!("Zapisano: {} -[{}]-> {}", s(fact, "subject"), s(fact, "relation"), s(fact, "object"));
    }
}

fn print_remembered(result: &Value) {
    if list(result, "facts").is_empty() {
        println!("Model nie znalazł w tekście trwałych faktów.");
    }
    print_facts(list(result, "facts"));
}

fn print_answer(answer: &Value, show_context: bool) {
    if show_context {
        eprintln!("--- kontekst z grafu ---\n{}\n---", s(answer, "context"));
    }
    println!("{}", s(answer, "text"));
    let tokens = match (answer["input_tokens"].as_u64(), answer["output_tokens"].as_u64()) {
        (Some(i), Some(o)) => format!(", tokeny: {i} wej. / {o} wyj."),
        _ => String::new(),
    };
    let place = if answer["cloud"] == true { "chmura" } else { "lokalnie" };
    eprintln!("[{} → {} ({place}){tokens}]", s(answer, "alias"), s(answer, "model"));
}

fn print_handoff(handoff: &Value) {
    if handoff["print"] == true {
        println!("{}", s(handoff, "payload"));
    }
    if handoff["sent"] == true {
        eprintln!(
            "[przekazano do celu {}: {}, {} znaków, {} faktów z grafu]",
            s(handoff, "target"), s(handoff, "destination"), handoff["chars"], handoff["facts"]
        );
    } else {
        eprintln!("[podgląd: nic nie zostało wysłane do celu {}]", s(handoff, "target"));
    }
}

fn describe(route: &Value) -> String {
    let intent = match s(route, "intent") {
        "remember" => "zapamiętanie",
        "forget" => "usunięcie z pamięci",
        "handoff" => "przekazanie",
        _ => "pytanie",
    };
    let memory = if route["needs_memory"] == true { "z grafem" } else { "bez grafu" };
    format!("{intent}, {memory}, model {}", s(route, "model"))
}

fn print_route(route: &Value) {
    println!("{}", describe(route));
    for d in list(route, "decisions") {
        println!(
            "  {:<7} = {:<9} pewność {:.2}  (warstwa: {})",
            s(d, "question"), s(d, "choice"), d["confidence"].as_f64().unwrap_or(0.0), s(d, "layer")
        );
    }
    for layer in list(route, "layers") {
        let error = layer["error"].as_str().map(|e| format!("  BŁĄD: {e}")).unwrap_or_default();
        println!("  warstwa {}: {} pyt., {:.3} ms{error}", s(layer, "name"), layer["asked"], layer["elapsed_ms"].as_f64().unwrap_or(0.0));
    }
    println!("  razem: {:.3} ms", route["elapsed_ms"].as_f64().unwrap_or(0.0));
}

const BENCH_SAMPLES: &[&str] = &[
    "Zapamiętaj, że lokalnie używam Ollamy",
    "Jakiego narzędzia używam lokalnie?",
    "dzięki",
    "2 + 2 * 7",
    "Przekaż do claude: dodaj eksport grafu do Obsidiana",
    "Zaprojektuj protokół gniazda IPC dla nakładek",
    "Rust ma dobry system typów i szybki kompilator przyrostowy",
    "Napisz krótką notkę o tym, czym różni się petgraph od bazy grafowej",
    "What is spreading activation?",
    "Mój projekt potrzebuje panelu webowego",
];

/// Budżet z ADR-002.
const BUDGET_MS: f64 = 50.0;

fn bench(core: &mut Core, runs: usize) -> Result<()> {
    if runs == 0 {
        bail!("--runs musi być większe od zera");
    }
    let from_ms = |v: &Value| Duration::from_secs_f64(v.as_f64().unwrap_or(0.0) / 1000.0);
    let mut decision = Latency::default();
    let mut round_trip = Latency::default();
    let mut layers: Vec<(String, Latency, usize)> = Vec::new();
    for _ in 0..runs {
        for sample in BENCH_SAMPLES {
            let start = Instant::now();
            let route = core.call("router.route", json!({ "text": sample }))?;
            round_trip.record(start.elapsed());
            decision.record(from_ms(&route["elapsed_ms"]));
            for report in list(&route, "layers") {
                let name = s(report, "name");
                let index = match layers.iter().position(|(n, _, _)| n == name) {
                    Some(index) => index,
                    None => {
                        layers.push((name.to_string(), Latency::default(), 0));
                        layers.len() - 1
                    }
                };
                layers[index].1.record(from_ms(&report["elapsed_ms"]));
                layers[index].2 += usize::from(!report["error"].is_null());
            }
        }
    }
    let ms = |d: Option<Duration>| d.map_or(0.0, |d| d.as_secs_f64() * 1000.0);
    let line = |name: &str, l: &Latency| {
        println!(
            "{name:<24} n={:<6} p50 {:>8.3} ms   p95 {:>8.3} ms   max {:>8.3} ms",
            l.count(), ms(l.percentile(50.0)), ms(l.percentile(95.0)), ms(l.max())
        );
    };
    let nodes = core.call("core.status", json!({}))?["nodes"].clone();
    println!("Zdań: {}, powtórzeń: {runs}, węzłów w grafie: {nodes}", BENCH_SAMPLES.len());
    for (name, latency, errors) in &layers {
        line(&format!("warstwa {name}"), latency);
        if *errors > 0 {
            println!("  błędów: {errors} z {} (decyzja zapadła bez tej warstwy)", latency.count());
        }
    }
    line("cała decyzja", &decision);
    let mut worst = &decision;
    if matches!(core, Core::Daemon(_)) {
        line("decyzja przez gniazdo", &round_trip);
        worst = &round_trip;
    }
    let p95 = ms(worst.percentile(95.0));
    let verdict = if p95 < BUDGET_MS { "w budżecie" } else { "PONAD budżet" };
    println!("p95: {p95:.3} ms, {verdict} ({BUDGET_MS} ms, ADR-002)");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_parses_timeline_and_dream_subcommands() {
        let as_of = Cli::try_parse_from(["comes", "timeline", "--as-of", "-7d", "--target", "COMES"]).unwrap();
        assert!(matches!(
            as_of.command,
            Some(Command::Timeline { as_of: Some(ref at), target: Some(ref t), .. }) if at == "-7d" && t == "COMES"
        ));

        let diff = Cli::try_parse_from(["comes", "timeline", "--diff", "2026-11-01", "--to", "teraz"]).unwrap();
        assert!(matches!(
            diff.command,
            Some(Command::Timeline { diff: Some(ref d), to: Some(ref t), .. }) if d == "2026-11-01" && t == "teraz"
        ));

        let dream = Cli::try_parse_from(["comes", "dream", "--dry-run"]).unwrap();
        assert!(matches!(dream.command, Some(Command::Dream { dry_run: true })));
    }
}
