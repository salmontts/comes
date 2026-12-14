use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use comes_graph::Space;
use comes_llm::{ChatResponse, LlmError, LlmProvider};

use super::*;
use crate::modules::testing::Ui;
use crate::modules::{CONSOLIDATE_MARK, SCOUT_MARK, TIDY_MARK};
use crate::{Fact, DEFAULT_CONFIG};

#[derive(Default)]
struct Script {
    /// Zapytania do modelu prowadzącego rozmowę.
    seen: Vec<(String, ChatRequest)>,
    /// Zaplanowane odpowiedzi; gdy ich zabraknie, model odpowiada „<alias>#<numer>”.
    replies: VecDeque<ChatResponse>,
    /// Zapytania do modelu pamięci: („scout” albo „consolidate”, zapytanie).
    memory: Vec<(&'static str, ChatRequest)>,
    scout: VecDeque<String>,
    consolidate: VecDeque<String>,
    tidy: VecDeque<String>,
    /// Następne zapytanie do modelu rozmowy kończy się tym błędem.
    fail: Option<String>,
    /// Model rozmowy nie odpowiada wcale (do testu przerwania).
    hang: bool,
}

struct Fake {
    alias: String,
    script: Arc<Mutex<Script>>,
}

/// Odpowiedź modelu pamięci, która nigdy nie przychodzi.
const HANG: &str = "HANG";

#[async_trait]
impl LlmProvider for Fake {
    async fn complete(&self, request: &ChatRequest) -> comes_llm::Result<ChatResponse> {
        let system = request.system.clone().unwrap_or_default();
        let kind = [("scout", SCOUT_MARK), ("consolidate", CONSOLIDATE_MARK), ("tidy", TIDY_MARK)].into_iter().find(|(_, mark)| system.starts_with(mark));
        if let Some((kind, _)) = kind {
            let text = {
                let mut script = self.script.lock().unwrap();
                script.memory.push((kind, request.clone()));
                let queue = match kind {
                    "scout" => &mut script.scout,
                    "tidy" => &mut script.tidy,
                    _ => &mut script.consolidate,
                };
                queue.pop_front().unwrap_or_else(|| "{}".into())
            };
            if text == HANG {
                std::future::pending::<()>().await;
            }
            return Ok(ChatResponse { text, ..Default::default() });
        }
        let hang = {
            let mut script = self.script.lock().unwrap();
            script.seen.push((self.alias.clone(), request.clone()));
            if let Some(message) = script.fail.take() {
                return Err(LlmError::Api { provider: "Atrapa", status: 503, message });
            }
            script.hang
        };
        if hang {
            std::future::pending::<()>().await;
        }
        let mut script = self.script.lock().unwrap();
        let number = script.seen.iter().filter(|(a, r)| *a == self.alias && r.followup.is_empty()).count();
        Ok(script.replies.pop_front().unwrap_or_else(|| ChatResponse {
            text: format!("{}#{number}", self.alias),
            model: format!("model-{}", self.alias),
            ..Default::default()
        }))
    }
}

struct Fixture {
    dir: tempfile::TempDir,
    work: tempfile::TempDir,
    engine: Engine,
    session: Session,
    script: Arc<Mutex<Script>>,
    ui: Ui,
}

fn open(dir: &std::path::Path, script: &Arc<Mutex<Script>>) -> Engine {
    let mut engine = Engine::open(dir).unwrap();
    let shared = script.clone();
    engine.set_provider_factory(Box::new(move |alias, _| Ok(Box::new(Fake { alias: alias.into(), script: shared.clone() }))));
    engine
}

/// `memory`: czy model pamięci dobiera kontekst i zapisuje ustalenia. Większość testów sprawdza
/// samą rozmowę, więc ma to wyłączone.
fn fixture_with(memory: bool, edit: impl Fn(String) -> String) -> Fixture {
    let (dir, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let config = match memory {
        true => DEFAULT_CONFIG.to_string(),
        false => DEFAULT_CONFIG.replace("scout = true", "scout = false").replace("auto_extract = true", "auto_extract = false"),
    };
    std::fs::write(dir.path().join("config.toml"), edit(config)).unwrap();
    let script: Arc<Mutex<Script>> = Arc::default();
    let engine = open(dir.path(), &script);
    let session = Session::new_in(&engine, work.path().to_path_buf());
    Fixture { dir, work, engine, session, script, ui: Ui::default() }
}

fn fixture() -> Fixture {
    fixture_with(false, |config| config)
}

fn call(name: &str, arguments: Value) -> ChatResponse {
    ChatResponse { tool_calls: vec![ToolCall { id: format!("id-{name}"), name: name.into(), arguments }], ..Default::default() }
}

fn fact(subject: &str, subject_kind: &str, relation: &str, object: &str, object_kind: &str) -> Fact {
    let mut fact = Fact::new(subject, relation, object);
    fact.subject_kind = subject_kind.into();
    fact.object_kind = object_kind.into();
    fact
}

impl Fixture {
    async fn say(&mut self, line: &str) -> Vec<Event> {
        self.ui.events.clear();
        self.session.handle(&mut self.engine, line, &mut self.ui).await;
        // Praca w tle (zapis ustaleń) kończy się przed sprawdzeniem wyniku.
        self.session.settle(&mut self.engine, &mut self.ui, true).await;
        self.ui.events.clone()
    }
    /// Nowy proces: ten sam katalog danych, nowa, pusta rozmowa.
    fn restart(&mut self) {
        self.engine = open(self.dir.path(), &self.script);
        self.session = Session::new_in(&self.engine, self.work.path().to_path_buf());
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
    fn memory_calls(&self) -> Vec<(&'static str, ChatRequest)> {
        self.script.lock().unwrap().memory.clone()
    }
    fn config_file(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("config.toml")).unwrap()
    }
    /// Wcześniejsza rozmowa wpisana wprost do dziennika.
    fn past_session(&self, days_ago: i64, summary: &str, lines: &[(&str, &str, bool)]) -> i64 {
        let at = clock::now() - days_ago * 86_400;
        let transcript: Vec<Utterance> = lines
            .iter()
            .map(|(author, text, by_user)| Utterance { author: author.to_string(), text: text.to_string(), by_user: *by_user, ..Default::default() })
            .collect();
        let layout = serde_json::to_string(&Layout::Single("local".into())).unwrap();
        let log = self.engine.sessions();
        let id = log.create(at, &layout).unwrap();
        log.save(id, at, &layout, &serde_json::to_string(&transcript).unwrap(), transcript.len()).unwrap();
        log.set_summary(id, summary).unwrap();
        id
    }
}

/// Wypowiedź użytkownika bez bloku kontekstu, który dokleja program.
fn said(text: &str) -> &str {
    text.rsplit_once("</kontekst>\n\n").map_or(text, |(_, rest)| rest)
}

/// Blok kontekstu doklejony do bieżącej wypowiedzi użytkownika.
fn context(request: &ChatRequest) -> String {
    let block = request.user.rsplit_once("<kontekst>\n").and_then(|(_, rest)| rest.split_once("\n</kontekst>"));
    block.map(|(block, _)| block.to_string()).unwrap_or_default()
}

fn replies(events: &[Event]) -> Vec<&str> {
    events.iter().filter_map(|e| if let Event::Reply { text, .. } = e { Some(text.as_str()) } else { None }).collect()
}

fn tools_used(events: &[Event]) -> Vec<&str> {
    events.iter().filter_map(|e| if let Event::ToolUse { tool, .. } = e { Some(tool.as_str()) } else { None }).collect()
}

fn replayed(events: &[Event]) -> Vec<&str> {
    events.iter().filter_map(|e| if let Event::Replayed { text, .. } = e { Some(text.as_str()) } else { None }).collect()
}

fn notice(events: &[Event]) -> String {
    events.iter().filter_map(|e| if let Event::Notice(text) = e { Some(text.as_str()) } else { None }).collect::<Vec<_>>().join("\n")
}

fn error(events: &[Event]) -> String {
    events.iter().filter_map(|e| if let Event::Error { message, .. } = e { Some(message.as_str()) } else { None }).collect::<Vec<_>>().join("\n")
}

// ---- Tożsamość, narzędzia, modele ----

#[tokio::test]
async fn model_knows_it_is_comes_and_sees_its_models_plugins_and_tools() {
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
        "[model pamięci]",
        "odpowiadasz jako \"local\"",
        "Wtyczka memory: ",
        "Wtyczki, które czekają na użycie.",
        "- filesystem: Pliki:",
        "- spacelithium: Eksport grafu pamięci",
        "może zaczynać się blokiem <kontekst>",
    ] {
        assert!(system.contains(expected), "brak „{expected}” w:\n{system}");
    }
    // Nic, co zmienia się z tury na turę, nie stoi w wiadomości systemowej: czas idzie w wypowiedzi.
    assert!(!system.contains("Teraz jest") && !system.contains("węzłów:"), "{system}");
    assert!(request.user.starts_with("<kontekst>\nCzas: 20") && request.user.ends_with("</kontekst>\n\njakie mam modele do dyspozycji"), "{}", request.user);
    let names: Vec<&str> = request.tools.iter().map(|t| t.name.as_str()).collect();
    for tool in ["models_list", "models_configure", "window_split", "plugins_use", "plugins_toggle", "comes_manual", "memory_timeline", "memory_update"] {
        assert!(names.contains(&tool), "{names:?}");
    }
    // Wtyczki ładowane na żądanie nie kosztują tokenów, dopóki nie są potrzebne.
    assert!(!names.iter().any(|n| n.starts_with("fs_") || n.starts_with("graph_")), "{names:?}");
    assert!(!system.contains("Wtyczka filesystem") && !system.contains("fs_edit zamienia"), "{system}");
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
async fn runaway_tool_loop_is_cut_off() {
    let mut f = fixture();
    for _ in 0..MAX_TOOL_ROUNDS {
        f.plan(call("plugins_list", json!({})));
    }
    let events = f.say("zapętl się").await;
    assert_eq!(tools_used(&events).len(), MAX_TOOL_ROUNDS);
    assert_eq!(replies(&events).len(), 1);
    assert!(f.last_request().tools.is_empty(), "w ostatniej rundzie model nie dostaje narzędzi");
}

#[tokio::test]
async fn switching_keeps_the_conversation_and_tool_results_while_new_starts_a_fresh_one() {
    let mut f = fixture();
    f.plan(call("models_list", json!({})));
    f.plan(ChatResponse { text: "Masz dwa modele.".into(), ..Default::default() });
    f.say("Pierwsze pytanie").await;
    f.plan(call("models_switch", json!({"model": "claude"})));
    f.say("przełącz mnie na claude").await;
    assert_eq!(f.session.layout(), &Layout::Single("claude".into()));

    f.say("Drugie pytanie").await;
    let request = f.last_request();
    assert_eq!(f.script.lock().unwrap().seen.last().unwrap().0, "claude");
    assert!(request.user.contains("Pierwsze pytanie") && request.user.contains("Masz dwa modele."), "nowy model widzi wcześniejszą rozmowę");
    assert!(request.user.contains("models_list({}) -> - claude: claude-opus-5-5"), "i wyniki narzędzi:\n{}", request.user);
    assert!(request.user.ends_with("<message from=\"Adrian\">Drugie pytanie</message>"));
    assert!(!request.system.unwrap().contains("inne modele: local, local"), "dziennik narzędzi nie jest uczestnikiem");

    let started = notice(&f.say("/new local").await);
    assert!(started.contains("Nowa rozmowa z local") && started.contains("Poprzednia jest zapisana jako #1"), "{started}");
    f.say("Trzecie pytanie").await;
    let request = f.last_request();
    assert!(request.history.is_empty() && said(&request.user) == "Trzecie pytanie");
    assert_eq!(f.engine.sessions().list(10).unwrap().len(), 2, "stara rozmowa została w dzienniku obok nowej");
    assert!(error(&f.say("/model gpt").await).contains("claude, local"));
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

    // Model widzi tylko wynik, nigdy klucz. To samo dotyczy dziennika wysyłek i zapisu rozmowy.
    let seen = format!("{:?}", f.script.lock().unwrap().seen);
    assert!(!seen.contains("sekret-123"));
    let log = std::fs::read_to_string(f.dir.path().join("outbound.log")).unwrap_or_default();
    assert!(!log.contains("sekret-123"));
    let saved = f.engine.sessions().get(1).unwrap().unwrap().transcript;
    assert!(saved.contains("models_configure") && !saved.contains("sekret-123"));

    // Klucz jest używany po ponownym otwarciu katalogu danych.
    f.restart();
    assert_eq!(f.engine.key_status("gemini").unwrap(), Some(("GEMINI_API_KEY".into(), true)));
}

#[tokio::test]
async fn cloud_model_and_forgetting_need_the_users_yes() {
    let mut f = fixture();
    f.plan(call("models_configure", json!({"target": "gemini", "model": "gemini-4-argon"})));
    f.say("dodaj gemini").await;
    assert!(!f.config_file().contains("\n[models.gemini]"), "bez zgody nic się nie zmienia");
    assert!(f.last_request().followup[1].tool_results[0].is_error);

    f.engine.remember(&Fact::new("COMES", "uses", "SQLite"), Space::Project).unwrap();
    f.plan(call("memory_forget", json!({"name": "SQLite"})));
    f.say("zapomnij o SQLite").await;
    assert!(f.engine.graph().find_node(Space::Project, "SQLite").unwrap().is_some());

    f.ui.confirm = true;
    f.plan(call("memory_forget", json!({"name": "SQLite"})));
    f.say("zapomnij o SQLite").await;
    assert!(f.engine.graph().find_node(Space::Project, "SQLite").unwrap().is_none());
}

#[tokio::test]
async fn commands_manage_models_and_report_mistakes() {
    let mut f = fixture();
    assert!(notice(&f.say("/alias claude borys").await).contains("borys"));
    assert!(f.config_file().contains("[models.borys]") && f.config_file().starts_with("# Konfiguracja COMES."));
    assert!(!notice(&f.say("/default borys").await).is_empty());
    assert_eq!(Engine::open(f.dir.path()).unwrap().config().default_model, "borys");
    let listed = notice(&f.say("/models").await);
    assert!(listed.contains("- borys:") && listed.contains("[domyślny]"), "{listed}");
    for bad in ["/alias local 2fast", "/alias borys", "/model", "/split local", "/next", "/nieznana", "/key", "/key gpt", "/retry", "/resume 7", "/plugins co"] {
        assert!(!error(&f.say(bad).await).is_empty(), "{bad}");
    }
    assert_eq!(f.calls(), 0, "komendy nie wołają modelu");
    assert!(f.engine.sessions().list(10).unwrap().is_empty(), "same komendy nie tworzą rozmowy w dzienniku");
    // Bez interfejsu z zamaskowanym polem klucz nie zostaje zapisany.
    assert!(error(&f.say("/key claude").await).contains("ANTHROPIC_API_KEY"));
    assert!(!f.dir.path().join(".env").exists());
}

#[tokio::test]
async fn memory_settings_are_changed_from_the_conversation_and_kept_in_config() {
    let mut f = fixture();
    let status = notice(&f.say("/memory").await);
    assert!(status.contains("model pamięci: local") && status.contains("automatyczny zapis po turze: wyłączone"), "{status}");
    assert!(notice(&f.say("/memory model claude").await).contains("Model pamięci: claude"));
    assert!(notice(&f.say("/memory auto on").await).contains("włączone"));
    assert!(notice(&f.say("/memory scout on").await).contains("włączone"));
    let config = f.config_file();
    assert!(config.contains("[memory]\nscout = true") || config.contains("scout = true"), "{config}");
    assert!(config.contains("model = \"claude\"") && config.contains("auto_extract = true") && config.contains("# Pamięć."), "komentarze zostają:\n{config}");
    f.restart();
    let memory = &f.engine.config().memory;
    assert_eq!((f.engine.config().memory_model(), memory.auto_extract, memory.scout), ("claude", true, true));
    assert!(error(&f.say("/memory model gpt").await).contains("Nie znam modelu"));
    assert!(error(&f.say("/memory auto może").await).contains("on albo off"));
}

// ---- Układy z wieloma modelami ----

#[tokio::test]
async fn group_members_answer_in_turn_and_see_who_said_what() {
    let mut f = fixture();
    f.say("/alias claude borys").await;
    assert!(notice(&f.say("/group borys local").await).contains("borys + local"));
    assert_eq!(replies(&f.say("Jak nazwać projekt?").await), ["borys#1", "local#1"]);
    let second = f.last_request();
    assert_eq!(said(&second.user), "<message from=\"Adrian\">Jak nazwać projekt?</message>\n<message from=\"borys\">borys#1</message>");
    assert!(second.system.unwrap().contains("inne modele: borys"));

    f.say("@borys a krócej?").await;
    assert_eq!(f.script.lock().unwrap().seen.last().unwrap().0, "borys", "odpowiada tylko zaadresowany");
    assert!(!error(&f.say("@gemini hej").await).is_empty());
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

#[tokio::test]
async fn streamed_pieces_arrive_before_the_reply_and_manual_is_available() {
    struct Streaming;
    #[async_trait]
    impl LlmProvider for Streaming {
        async fn complete(&self, _: &ChatRequest) -> comes_llm::Result<ChatResponse> {
            unreachable!("rozmowa zawsze woła wersję strumieniową")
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

// ---- Historia rozmów ----

#[tokio::test]
async fn a_new_conversation_never_overwrites_the_previous_one() {
    let mut f = fixture();
    f.say("Ustalmy plan na jutro").await;
    f.say("/model claude").await;
    f.say("Dopisz testy").await;

    // Nowe uruchomienie i od razu pytanie, bez /resume: wczorajsza rozmowa musi zostać nietknięta.
    f.restart();
    assert!(Session::has_saved(&f.engine));
    f.say("co ustaliliśmy wczoraj?").await;
    let log = f.engine.sessions();
    let first = log.get(1).unwrap().unwrap();
    assert!(first.transcript.contains("Ustalmy plan na jutro") && first.transcript.contains("Dopisz testy"), "{}", first.transcript);
    assert_eq!((first.info.messages, log.get(2).unwrap().unwrap().info.messages), (4, 2));

    // /resume przywraca poprzednią rozmowę także wtedy, gdy w bieżącej coś już padło.
    let events = f.say("/resume").await;
    assert_eq!(replayed(&events), ["Ustalmy plan na jutro", "local#1", "Dopisz testy", "claude#1"]);
    assert!(notice(&events).contains("Przywrócono rozmowę #1"));
    assert_eq!(f.session.layout(), &Layout::Single("claude".into()), "razem z rozmówcą");
    f.say("i co dalej?").await;
    assert!(f.last_request().history.iter().any(|m| m.content.contains("Ustalmy plan na jutro")));
    let log = f.engine.sessions();
    assert_eq!(log.get(1).unwrap().unwrap().info.messages, 6, "dalszy ciąg trafia do przywróconej rozmowy");
    assert!(log.get(2).unwrap().unwrap().transcript.contains("co ustaliliśmy wczoraj?"), "a przerwana zostaje w dzienniku");

    // Lista i wybór po numerze.
    let listed = notice(&f.say("/resume list").await);
    assert!(listed.contains("#2 · ") && listed.contains("(dzisiaj)") && !listed.contains("#1 · "), "bieżącej nie ma na liście:\n{listed}");
    assert_eq!(replayed(&f.say("/resume #2").await), ["co ustaliliśmy wczoraj?", "local#2"]);
    assert!(error(&f.say("/resume 2").await).contains("bieżąca"));
    assert!(error(&f.say("/resume 99").await).contains("Nie ma rozmowy #99"));
    assert!(error(&f.say("/resume abc").await).contains("numer"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(f.dir.path()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700, "dziennik leży w prywatnym katalogu danych");
    }
}

#[tokio::test]
async fn conversation_saved_by_the_previous_version_is_imported_once() {
    let dir = tempfile::tempdir().unwrap();
    let legacy = json!({
        "layout": {"Single": "claude"},
        "transcript": [
            {"author": "Adrian", "text": "Stara rozmowa", "by_user": true, "only_for": null},
            {"author": "claude", "text": "narzędzia", "by_user": false, "only_for": null, "tool_log": true},
            {"author": "claude", "text": "Stara odpowiedź", "by_user": false, "only_for": null}
        ]
    });
    std::fs::write(dir.path().join("session.json"), legacy.to_string()).unwrap();
    let script: Arc<Mutex<Script>> = Arc::default();
    for _ in 0..2 {
        let engine = open(dir.path(), &script);
        let sessions = engine.sessions().list(10).unwrap();
        assert_eq!((sessions.len(), sessions[0].messages), (1, 2), "import jest jednorazowy");
    }
    assert!(!dir.path().join("session.json").exists() && dir.path().join("session.json.imported").exists());

    let mut engine = open(dir.path(), &script);
    let mut session = Session::new_in(&engine, dir.path().to_path_buf());
    let mut ui = Ui::default();
    session.handle(&mut engine, "/resume", &mut ui).await;
    assert_eq!(replayed(&ui.events), ["Stara rozmowa", "Stara odpowiedź"]);
    assert_eq!(session.layout(), &Layout::Single("claude".into()));
}

// ---- Pamięć: hipokamp ----

#[tokio::test]
async fn memory_briefs_the_model_by_keywords_when_the_scout_is_off() {
    let mut f = fixture();
    f.engine.remember(&Fact::new("Adrian", "builds", "COMES"), Space::Project).unwrap();
    f.engine.remember(&Fact::new("COMES", "written_in", "Rust"), Space::Project).unwrap();
    f.plan(call("memory_expand", json!({"name": "COMES"})));
    f.say("W czym jest napisany COMES?").await;
    let request = f.last_request();
    let brief = context(&request);
    assert!(brief.contains("Z pamięci do tej wypowiedzi (wyszukiwanie po słowach)"), "{brief}");
    assert!(brief.contains("Obszary pamięci: COMES (Entity, powiązań: 2)"), "{brief}");
    assert!(brief.contains("COMES (Entity) -[written_in]-> Rust"), "{brief}");
    assert!(!request.system.unwrap().contains("written_in"), "pamięć nie stoi w wiadomości systemowej");
    let expanded = &request.followup[1].tool_results[0].content;
    assert!(expanded.contains("written_in") && expanded.contains("builds") && expanded.contains("zmiana: 20"), "{expanded}");
    assert!(f.memory_calls().is_empty(), "wyłączony model pamięci nie jest wołany");

    let found = notice(&f.say("/memory rust").await);
    assert!(found.contains("Rust (") && found.contains("written_in"), "{found}");
    let nothing = notice(&f.say("/memory kubernetes").await);
    assert!(nothing.contains("Nic w pamięci nie pasuje") && nothing.contains("Obszary pamięci"), "{nothing}");
}

#[tokio::test]
async fn scout_picks_memories_by_meaning_and_time_not_by_shared_words() {
    let mut f = fixture_with(true, |config| config);
    f.engine.remember(&fact("COMES", "Project", "has_bug", "Zawijanie tekstu w konsoli", "Bug"), Space::Project).unwrap();
    f.engine.remember(&fact("Adrian", "User", "likes", "Kawa", "Drink"), Space::Project).unwrap();
    let yesterday = f.past_session(
        1,
        "Ustalono naprawę owijania tekstu i dodanie modułu plików.",
        &[("Adrian", "Naprawmy owijanie i dodajmy moduł plików", true), ("local", "Zgoda, zaczynam od owijania.", false)],
    );
    let old = f.past_session(9, "Rozmowa o kawie.", &[("Adrian", "Lubię kawę", true), ("local", "Zapisałem.", false)]);

    // Pytanie nie ma ani jednego wspólnego słowa z tym, co jest w pamięci.
    let question = "jakie mamy usterki i co ustaliliśmy wczoraj?";
    f.script.lock().unwrap().scout.push_back(format!(
        "Oto wybór:\n```json\n{{\"nodes\": [\"Zawijanie tekstu w konsoli\", \"Nie ma takiego\"], \"sessions\": [{yesterday}, 999]}}\n```"
    ));
    let events = f.say(question).await;
    assert!(events.iter().any(|e| matches!(e, Event::Status(s) if s.contains("pamięć dobiera kontekst"))), "{events:?}");

    // Model pamięci dostał spis treści z datami i streszczeniami, bez bieżącej rozmowy.
    let (kind, scout) = f.memory_calls().remove(0);
    assert_eq!(kind, "scout");
    for expected in [
        "Dzisiaj jest 20",
        question,
        "COMES (Project) -[has_bug]-> Zawijanie tekstu w konsoli (Bug) · ",
        &format!("#{yesterday} · "),
        "(wczoraj) · wypowiedzi: 2 · Ustalono naprawę owijania tekstu",
        &format!("#{old} · "),
        "(9 dni temu)",
    ] {
        assert!(scout.user.contains(expected), "brak „{expected}” w:\n{}", scout.user);
    }
    assert!(!scout.user.contains("(dzisiaj)"), "bieżąca rozmowa nie jest w spisie:\n{}", scout.user);

    // Do modelu rozmowy trafia to, co wskazał model pamięci: fakt i wyciąg z wczorajszej rozmowy.
    let system = context(&f.last_request());
    for expected in [
        "Z pamięci do tej wypowiedzi (wybrał model pamięci)",
        "COMES (Project) -[has_bug]-> Zawijanie tekstu w konsoli (Bug)",
        "Powiązane wcześniejsze rozmowy:",
        &format!("Rozmowa #{yesterday} · "),
        "  Adrian: Naprawmy owijanie i dodajmy moduł plików",
        "  local: Zgoda, zaczynam od owijania.",
        "Ostatnie rozmowy (cały zapis: memory_timeline):",
    ] {
        assert!(system.contains(expected), "brak „{expected}” w:\n{system}");
    }
    assert!(!system.contains("Adrian: Lubię kawę"), "niewskazana rozmowa nie jest cytowana");

    // Gdy model pamięci odpowie bzdurą, pamięć działa dalej na słowach: bez tego faktu, ale z listą rozmów.
    f.script.lock().unwrap().scout.push_back("nie wiem".into());
    f.say(question).await;
    let request = f.last_request();
    let fresh = context(&request);
    assert!(!fresh.contains("has_bug") && !fresh.contains("Powiązane wcześniejsze rozmowy"), "{fresh}");
    // Lista ostatnich rozmów poszła w pierwszej turze i jest w historii; drugi raz nie idzie.
    assert!(!fresh.contains("Ostatnie rozmowy") && request.history[0].content.contains(&format!("#{yesterday} · ")), "{fresh}");
}

#[tokio::test]
async fn scout_is_skipped_for_empty_memory_and_gives_up_after_its_timeout() {
    let mut f = fixture_with(true, |config| config.replace("scout_timeout_s = 8", "scout_timeout_s = 1"));
    f.say("hej").await;
    let kinds: Vec<&str> = f.memory_calls().iter().map(|(kind, _)| *kind).collect();
    assert_eq!(kinds, ["consolidate"], "pusta pamięć: nie ma z czego wybierać, więc model pamięci nie jest pytany przed odpowiedzią");

    f.engine.remember(&Fact::new("COMES", "written_in", "Rust"), Space::Project).unwrap();
    f.script.lock().unwrap().scout.push_back(HANG.into());
    let started = Instant::now();
    assert_eq!(replies(&f.say("W czym jest napisany COMES?").await).len(), 1, "rozmowa nie czeka na pamięć w nieskończoność");
    assert!(started.elapsed() < Duration::from_secs(5));
    let brief = context(&f.last_request());
    assert!(brief.contains("(wyszukiwanie po słowach)") && brief.contains("written_in"), "{brief}");
}

#[tokio::test]
async fn consolidation_saves_facts_tasks_and_a_dated_summary_after_each_turn() {
    let mut f = fixture_with(true, |config| config);
    let before = clock::now();
    f.script.lock().unwrap().consolidate.push_back(
        json!({
            "facts": [
                {"subject": "COMES", "subject_kind": "Project", "relation": "has_task", "object": "Moduł filesystemu", "object_kind": "Task"},
                {"subject": "Adrian", "relation": "prefers", "object": "Rust", "object_kind": "Tech"},
                {"subject": "x", "relation": "", "object": "y"},
                {"subject": "Pętla", "relation": "is", "object": "pętla"}
            ],
            "summary": "Ustalono dodanie modułu filesystemu."
        })
        .to_string(),
    );
    f.plan(call("memory_save", json!({"subject": "Adrian", "relation": "likes", "object": "Kawa"})));
    f.plan(ChatResponse { text: "Dopisuję do planu.".into(), ..Default::default() });
    let events = f.say("Dodajmy moduł filesystemu. Wolę pisać w Ruście.").await;

    let remembered: Vec<&Vec<String>> = events.iter().filter_map(|e| if let Event::Remembered(facts) = e { Some(facts) } else { None }).collect();
    assert_eq!(remembered, [&vec!["COMES -[has_task]-> Moduł filesystemu".to_string(), "Adrian -[prefers]-> Rust".to_string()]]);
    let task = f.engine.graph().find_node(Space::Project, "Moduł filesystemu").unwrap().unwrap();
    assert!(task.kind == "Task" && task.created_at >= before && task.updated_at >= before, "{task:?}");
    assert!(f.engine.graph().find_node(Space::Project, "Pętla").unwrap().is_none(), "fakt o samym sobie jest pomijany");
    let saved = f.engine.sessions().get(1).unwrap().unwrap().info;
    assert_eq!(saved.summary, "Ustalono dodanie modułu filesystemu.");
    assert!(saved.updated_at >= before);

    // Model pamięci dostał wymianę z oznaczeniem, kto mówił, istniejące węzły i to, co narzędzia już zapisały.
    let (_, request) = f.memory_calls().into_iter().find(|(kind, _)| *kind == "consolidate").unwrap();
    for expected in [
        "Nazwa użytkownika: Adrian",
        "Poprzednie streszczenie rozmowy: (brak)",
        "Adrian (User)",
        "memory_save({\"object\":\"Kawa\"",
        "<message from=\"Adrian\" target=\"true\">Dodajmy moduł filesystemu. Wolę pisać w Ruście.</message>",
        "<message from=\"local\">Dopisuję do planu.</message>",
    ] {
        assert!(request.user.contains(expected), "brak „{expected}” w:\n{}", request.user);
    }

    // Następna tura: poprzednie streszczenie wraca do modelu pamięci. Komendy nie uruchamiają konsolidacji.
    let consolidations = |f: &Fixture| f.memory_calls().iter().filter(|(kind, _)| *kind == "consolidate").count();
    f.say("/models").await;
    assert_eq!(consolidations(&f), 1);
    f.script.lock().unwrap().consolidate.push_back("to nie jest JSON".into());
    let events = f.say("A co z testami?").await;
    let (_, request) = f.memory_calls().pop().unwrap();
    assert!(request.user.contains("Poprzednie streszczenie rozmowy: Ustalono dodanie modułu filesystemu."));
    assert!(notice(&events).contains("Pamięć nie zapisała ustaleń"), "{events:?}");
    assert_eq!(f.engine.sessions().get(1).unwrap().unwrap().info.summary, "Ustalono dodanie modułu filesystemu.", "nieudana konsolidacja niczego nie psuje");

    // Wyłączenie automatu.
    f.say("/memory auto off").await;
    f.say("Jeszcze jedno").await;
    assert_eq!(consolidations(&f), 2);
}

#[tokio::test]
async fn timeline_lets_the_model_read_earlier_conversations_by_date() {
    let mut f = fixture();
    let yesterday = f.past_session(1, "Plan naprawy okna.", &[("Adrian", "Naprawmy okno", true), ("local", "Dobrze.", false)]);
    let old = f.past_session(9, "", &[("Adrian", "Dawna sprawa", true)]);
    f.engine.remember(&Fact::new("COMES", "written_in", "Rust"), Space::Project).unwrap();

    f.plan(call("memory_timeline", json!({"days": 1})));
    f.plan(call("memory_timeline", json!({"session": yesterday.to_string()})));
    f.plan(call("memory_timeline", json!({"session": 999})));
    f.plan(call("memory_timeline", json!({})));
    f.say("co było wczoraj?").await;
    let results: Vec<String> = f.last_request().followup.iter().flat_map(|m| m.tool_results.iter().map(|r| r.content.clone())).collect();

    assert!(results[0].contains("Rozmowy od wczoraj:") && results[0].contains(&format!("#{yesterday} · ")), "{}", results[0]);
    assert!(results[0].contains("(wczoraj) · wypowiedzi: 2 · Plan naprawy okna."));
    assert!(!results[0].contains(&format!("#{old} · ")), "starsza rozmowa jest poza zakresem:\n{}", results[0]);
    assert!(results[0].contains("COMES (Entity) -[written_in]-> Rust (Entity)"), "fakty z tego okresu też:\n{}", results[0]);
    assert!(results[1].contains("Adrian: Naprawmy okno\nlocal: Dobrze."), "{}", results[1]);
    assert!(results[2].contains("Nie ma rozmowy #999"));
    assert!(results[3].contains("z ostatnich 7 dni") && !results[3].contains(&format!("#{old} · ")));

    f.plan(call("memory_timeline", json!({"days": 30})));
    f.say("a wcześniej?").await;
    let wide = &f.last_request().followup[1].tool_results[0].content;
    assert!(wide.contains(&format!("#{old} · ")) && wide.contains("bez streszczenia"), "{wide}");
}

// ---- /retry ----

#[tokio::test]
async fn retry_resends_the_last_message_after_an_error_without_duplicating_it() {
    let mut f = fixture();
    assert!(error(&f.say("/retry").await).contains("Nie ma wiadomości do ponowienia."));

    f.script.lock().unwrap().fail = Some("serwer przeciążony".into());
    let failed = f.say("Pytanie A").await;
    assert!(error(&failed).contains("serwer przeciążony") && error(&failed).contains("/retry"), "{failed:?}");
    assert!(replies(&failed).is_empty());

    let events = f.say("/retry").await;
    assert!(matches!(&events[0], Event::Retry { text } if text == "Pytanie A"), "{events:?}");
    assert_eq!(replies(&events), ["local#2"]);
    let request = f.last_request();
    assert!(request.history.is_empty() && said(&request.user) == "Pytanie A", "pytanie jest w rozmowie raz: {request:?}");
    let saved = f.engine.sessions().get(1).unwrap().unwrap();
    assert_eq!((saved.info.messages, saved.transcript.matches("Pytanie A").count()), (2, 1));

    // Ponowienie po udanej odpowiedzi też działa: stara odpowiedź znika, przychodzi nowa.
    for alias in ["/ponow", "/powtorz"] {
        assert_eq!(replies(&f.say(alias).await).len(), 1);
        assert_eq!(said(&f.last_request().user), "Pytanie A");
        assert_eq!(f.engine.sessions().get(1).unwrap().unwrap().info.messages, 2);
    }
}

#[tokio::test]
async fn retry_works_after_the_answer_was_cancelled() {
    let mut f = fixture();
    f.say("Pytanie A").await;

    // Esc w oknie porzuca przyszłość w trakcie odpowiedzi modelu.
    f.script.lock().unwrap().hang = true;
    let cancelled = tokio::time::timeout(Duration::from_millis(50), f.session.handle(&mut f.engine, "Pytanie B", &mut f.ui)).await;
    assert!(cancelled.is_err());
    f.script.lock().unwrap().hang = false;
    assert!(f.engine.sessions().get(1).unwrap().unwrap().transcript.contains("Pytanie B"), "pytanie przetrwało przerwanie");

    let events = f.say("/retry").await;
    assert!(matches!(&events[0], Event::Retry { text } if text == "Pytanie B"));
    assert_eq!(replies(&events).len(), 1);
    let request = f.last_request();
    assert_eq!(said(&request.user), "Pytanie B");
    assert_eq!((said(&request.history[0].content), request.history[1].content.as_str(), request.history.len()), ("Pytanie A", "local#1", 2));
}

#[tokio::test]
async fn retry_keeps_the_addressee_and_drops_partial_answers() {
    let mut f = fixture();
    f.say("/group local claude").await;
    // W grupie pierwszy model odpowiedział, drugi zawiódł: ponowienie usuwa także pierwszą odpowiedź.
    f.say("Pytanie do wszystkich").await;
    assert_eq!(f.engine.sessions().get(1).unwrap().unwrap().info.messages, 3);
    assert_eq!(replies(&f.say("/retry").await), ["local#2", "claude#2"]);
    assert_eq!(f.engine.sessions().get(1).unwrap().unwrap().info.messages, 3);

    f.say("@claude tylko ty").await;
    let before = f.calls();
    assert_eq!(replies(&f.say("/retry").await).len(), 1);
    assert_eq!(f.calls(), before + 1);
    assert_eq!(f.script.lock().unwrap().seen.last().unwrap().0, "claude", "ponowienie trafia do tego samego adresata");
}

// ---- Wtyczki ----

#[tokio::test]
async fn plugins_are_listed_toggled_and_reflected_in_what_the_model_gets() {
    let mut f = fixture();
    let listed = notice(&f.say("/plugins").await);
    for expected in ["- filesystem [wbudowana, włączona, na żądanie]", "- memory [wbudowana, włączona]", "- spacelithium [wbudowana, włączona, na żądanie]", "Narzędzia: fs_tree"] {
        assert!(listed.contains(expected), "{listed}");
    }

    assert!(notice(&f.say("/plugins disable memory").await).contains("wyłączona"));
    f.say("hej").await;
    let request = f.last_request();
    assert!(!request.tools.iter().any(|t| t.name.starts_with("memory_")), "wyłączona wtyczka nie daje narzędzi");
    let system = request.system.unwrap();
    assert!(!system.contains("Wtyczka memory") && !system.contains("Z pamięci"), "ani instrukcji, ani kontekstu:\n{system}");
    assert!(error(&f.say("/memory cokolwiek").await).contains("wyłączona"));
    f.restart();
    assert!(notice(&f.say("/plugins").await).contains("- memory [wbudowana, wyłączona]"), "stan przetrwa restart");

    // Model też umie to zrobić narzędziem.
    f.plan(call("plugins_toggle", json!({"name": "memory", "enabled": true})));
    f.plan(call("plugins_list", json!({})));
    f.say("włącz pamięć").await;
    let followup = f.last_request().followup;
    assert!(followup[1].tool_results[0].content.contains("włączona") && followup[3].tool_results[0].content.contains("- memory [wbudowana, włączona]"));
    assert!(error(&f.say("/plugins enable nie-ma").await).contains("Nie ma wtyczki"));
}

#[cfg(unix)]
#[tokio::test]
async fn external_plugin_dropped_into_the_folder_works_after_reload_and_approval() {
    use std::os::unix::fs::PermissionsExt;
    let mut f = fixture();
    let dir = f.dir.path().join("plugins/kostka");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("plugin.toml"),
        "name = \"kostka\"\nkind = \"external\"\ndescription = \"Rzut kostką.\"\ninstructions = \"Używaj, gdy użytkownik chce rzucić kostką.\"\n\
         command = \"./run\"\n[[tools]]\nname = \"dice_roll\"\ndescription = \"Rzuca kostką\"\n[tools.parameters.sides]\ntype = \"integer\"\n",
    )
    .unwrap();
    std::fs::write(dir.join("run"), "#!/bin/sh\nread request\necho \"wypadło 4 ($request)\"\n").unwrap();
    std::fs::set_permissions(dir.join("run"), std::fs::Permissions::from_mode(0o755)).unwrap();

    // Przeładowanie w locie: wtyczka jest widoczna, ale bez zgody nie działa i model sam jej nie włączy.
    assert!(notice(&f.say("/plugins reload").await).contains("nowa: kostka (wymaga zatwierdzenia"));
    f.plan(call("plugins_toggle", json!({"name": "kostka", "enabled": true})));
    f.say("włącz kostkę").await;
    assert!(f.ui.asked[0].contains("wtyczkę zewnętrzną \"kostka\"") && f.ui.asked[0].contains("./run"), "{:?}", f.ui.asked);
    assert!(f.last_request().followup[1].tool_results[0].is_error);
    assert!(!f.last_request().tools.iter().any(|t| t.name == "dice_roll"));

    // Użytkownik włącza ją komendą; od razu, bez restartu, model ma nowe narzędzie i jego instrukcję.
    assert!(notice(&f.say("/plugins enable kostka").await).contains("włączona"));
    f.plan(call("dice_roll", json!({"sides": 6})));
    f.say("rzuć kostką").await;
    let request = f.last_request();
    assert!(request.tools.iter().any(|t| t.name == "dice_roll"));
    assert!(request.system.unwrap().contains("Wtyczka kostka (zewnętrzna): Używaj, gdy użytkownik chce rzucić kostką."));
    assert_eq!(request.followup[1].tool_results[0].content, "wypadło 4 ({\"arguments\":{\"sides\":6},\"tool\":\"dice_roll\"})");
}

#[tokio::test]
async fn model_works_with_files_through_the_filesystem_plugin() {
    let mut f = fixture();
    std::fs::write(f.work.path().join("notatka.md"), "# Plan\nstary punkt\n").unwrap();
    // Model najpierw włącza wtyczkę: dostaje jej instrukcję, a w następnym kroku narzędzia.
    f.plan(call("plugins_use", json!({"name": "filesystem"})));
    f.plan(ChatResponse { text: "Mam już narzędzia plików.".into(), ..Default::default() });
    f.say("będziemy pracować na plikach").await;
    let request = f.last_request();
    assert!(request.followup[1].tool_results[0].content.contains("Wtyczka filesystem jest gotowa. Narzędzia: fs_tree, fs_read"));
    assert!(request.tools.iter().any(|t| t.name == "fs_edit") && !request.tools.iter().any(|t| t.name.starts_with("graph_")));
    let system = request.system.unwrap();
    assert!(system.contains("Wtyczka filesystem (katalog roboczy:") && !system.contains("- filesystem: Pliki"), "{system}");
    assert!(system.contains("- spacelithium: Eksport"), "druga wtyczka dalej czeka");

    f.plan(call("fs_read", json!({"path": "notatka.md"})));
    f.plan(call("fs_edit", json!({"path": "notatka.md", "old_text": "stary punkt", "new_text": "nowy punkt"})));
    f.plan(ChatResponse { text: "Chcę zmienić punkt.".into(), ..Default::default() });
    f.say("popraw notatkę").await;
    let followup = f.last_request().followup;
    assert!(followup[1].tool_results[0].content.contains("    2  stary punkt"));
    assert!(followup[3].tool_results[0].is_error, "bez zgody użytkownika plik zostaje");
    assert_eq!(std::fs::read_to_string(f.work.path().join("notatka.md")).unwrap(), "# Plan\nstary punkt\n");

    f.ui.confirm = true;
    f.plan(call("fs_edit", json!({"path": "notatka.md", "old_text": "stary punkt", "new_text": "nowy punkt"})));
    f.plan(call("plugins_use", json!({"name": "spacelithium"})));
    f.plan(call("graph_export_spacelithium", json!({"output_path": "graf"})));
    f.say("to zmień").await;
    assert_eq!(std::fs::read_to_string(f.work.path().join("notatka.md")).unwrap(), "# Plan\nnowy punkt\n");
    assert!(f.work.path().join("graf/spacelithium.html").exists());
    assert!(error(&f.say("/plugins disable filesystem").await).is_empty());
    f.plan(call("plugins_use", json!({"name": "filesystem"})));
    f.say("jeszcze raz pliki").await;
    assert!(f.last_request().followup[1].tool_results[0].is_error, "wyłączonej wtyczki nie da się użyć");

    // Nowa rozmowa zaczyna znów bez wtyczek na żądanie.
    f.say("/new").await;
    f.say("hej").await;
    assert!(!f.last_request().tools.iter().any(|t| t.name.starts_with("graph_")));
}

#[cfg(unix)]
#[tokio::test]
async fn model_starts_an_mcp_server_when_it_needs_it_and_calls_its_tools() {
    let mut f = fixture();
    crate::modules::testing::mcp_plugin(f.dir.path(), "notatki", "confirm = \"never\"");
    let broken = crate::modules::testing::mcp_plugin(f.dir.path(), "zepsuty", "load = \"always\"");
    std::fs::write(broken.join("serwer.sh"), "#!/bin/sh\necho 'brak biblioteki' >&2\nexit 1\n").unwrap();
    assert!(notice(&f.say("/plugins reload").await).contains("nowa: notatki (wymaga zatwierdzenia"));

    // Model sam nie włączy serwera: to obcy kod, więc pytanie idzie do użytkownika.
    f.plan(call("plugins_toggle", json!({"name": "notatki", "enabled": true})));
    f.say("włącz notatki").await;
    assert!(f.ui.asked[0].contains("wtyczkę MCP \"notatki\"") && f.last_request().followup[1].tool_results[0].is_error, "{:?}", f.ui.asked);
    assert!(notice(&f.say("/plugins enable notatki").await).contains("włączona"));
    assert!(notice(&f.say("/plugins enable zepsuty").await).contains("włączona"));

    // Dopóki model nie użyje wtyczki, serwer nie działa, a wtyczka kosztuje jedną linię.
    f.plan(call("plugins_use", json!({"name": "notatki"})));
    f.plan(call("notatki__czytaj", json!({"tytul": "plan"})));
    f.plan(ChatResponse { text: "W notatce jest plan.".into(), ..Default::default() });
    let events = f.say("co mam w notatkach?").await;
    assert_eq!(tools_used(&events), ["plugins_use", "notatki__czytaj"]);
    let first = f.script.lock().unwrap().seen.iter().rev().find(|(_, r)| r.followup.is_empty()).unwrap().1.clone();
    assert!(first.system.unwrap().contains("- notatki: Notatki użytkownika."));
    assert!(!first.tools.iter().any(|t| t.name.starts_with("notatki__")));

    let request = f.last_request();
    assert!(request.followup[1].tool_results[0].content.contains("Narzędzia: notatki__czytaj, notatki__zapisz, notatki__usun_wszystko"));
    assert!(request.followup[3].tool_results[0].content.starts_with("notatka (token: brak"));
    assert!(request.tools.iter().any(|t| t.name == "notatki__zapisz"));
    let system = request.system.unwrap();
    assert!(system.contains("Wtyczka notatki (MCP): Notatki użytkownika. Od autora serwera: Notatki trzymaj krótkie."), "{system}");

    // Serwer ładowany zawsze, który nie rusza, jest zgłaszany raz i nie wstrzymuje rozmowy.
    let complaints = |events: &[Event]| notice(events).matches("Wtyczka zepsuty: serwer").count();
    assert_eq!(complaints(&events), 1, "{events:?}");
    assert_eq!(complaints(&f.say("dziękuję").await), 0);
    assert_eq!(complaints(&f.say("/plugins reload").await) + complaints(&f.say("i jeszcze raz").await), 1, "po przeładowaniu próbujemy od nowa");
}

// ---- Praca w tle ----

#[tokio::test]
async fn saving_what_was_agreed_does_not_hold_up_the_conversation() {
    let mut f = fixture_with(true, |config| config);
    f.script.lock().unwrap().consolidate.push_back(HANG.into());

    // Model pamięci nie odpowiada wcale, a mimo to odpowiedź przychodzi i można pisać dalej.
    f.ui.events.clear();
    f.session.handle(&mut f.engine, "Ustalmy plan", &mut f.ui).await;
    assert_eq!(replies(&f.ui.events), ["local#1"]);
    assert_eq!(f.session.background(), Some("pamięć zapisuje ustalenia"));
    tokio::task::yield_now().await;
    f.session.settle(&mut f.engine, &mut f.ui, false).await;
    assert_eq!(f.session.background(), Some("pamięć zapisuje ustalenia"), "nieskończonej pracy nie da się nałożyć, ale też nie blokuje");

    f.session.handle(&mut f.engine, "I jeszcze jedno", &mut f.ui).await;
    assert_eq!(replies(&f.ui.events), ["local#1", "local#2"]);
    tokio::task::yield_now().await;
    let consolidations = f.memory_calls().iter().filter(|(kind, _)| *kind == "consolidate").count();
    assert_eq!(consolidations, 1, "druga tura czeka na swoją kolej, zamiast pisać streszczenie równolegle");
}

#[tokio::test]
async fn background_work_runs_one_turn_at_a_time_so_each_sees_the_previous_summary() {
    let mut f = fixture_with(true, |config| config);
    {
        let mut script = f.script.lock().unwrap();
        script.consolidate.push_back(json!({"facts": [], "summary": "Pierwsze streszczenie."}).to_string());
        script.consolidate.push_back(json!({"facts": [], "summary": "Drugie streszczenie."}).to_string());
    }
    // Dwie tury jedna po drugiej, bez czekania na pamięć pomiędzy nimi.
    f.session.handle(&mut f.engine, "Pierwsza sprawa", &mut f.ui).await;
    f.session.handle(&mut f.engine, "Druga sprawa", &mut f.ui).await;
    f.session.settle(&mut f.engine, &mut f.ui, true).await;
    assert_eq!(f.session.background(), None);

    let requests: Vec<ChatRequest> = f.memory_calls().into_iter().filter(|(kind, _)| *kind == "consolidate").map(|(_, r)| r).collect();
    assert_eq!(requests.len(), 2);
    assert!(requests[0].user.contains("Pierwsza sprawa") && !requests[0].user.contains("Druga sprawa"));
    assert!(requests[1].user.contains("Poprzednie streszczenie rozmowy: Pierwsze streszczenie."), "{}", requests[1].user);
    assert!(requests[1].quick, "zapytania pamięci idą bez rozumowania");
    assert_eq!(f.engine.sessions().get(1).unwrap().unwrap().info.summary, "Drugie streszczenie.");
}

// ---- Higiena pamięci ----

#[tokio::test]
async fn saving_points_out_similar_nodes_instead_of_creating_near_duplicates() {
    let mut f = fixture();
    f.engine.remember(&fact("Aurora", "Project", "has_bug", "Zawijanie tekstu w konsoli", "Bug"), Space::Project).unwrap();
    let nodes = |f: &Fixture| f.engine.graph().nodes(Some(Space::Project)).unwrap().len();
    let before = nodes(&f);

    // Ta sama rzecz innymi słowami: model dostaje listę podobnych węzłów zamiast cichego duplikatu.
    f.plan(call("memory_save", json!({"subject": "Aurora", "relation": "has_task", "object": "naprawa zawijania tekstu w konsolach"})));
    f.plan(call("memory_save", json!({"subject": "Aurora", "relation": "has_task", "object": "Zawijanie tekstu w konsoli"})));
    f.say("zapisz zadanie").await;
    let results: Vec<ToolResult> = f.last_request().followup.iter().flat_map(|m| m.tool_results.clone()).collect();
    assert!(results[0].is_error && results[0].content.contains("\"Zawijanie tekstu w konsoli\" (Bug)") && results[0].content.contains("new=true"), "{}", results[0].content);
    assert!(!results[1].is_error, "dokładna nazwa istniejącego węzła przechodzi");
    assert_eq!(nodes(&f), before);

    // Rzeczywiście nowa rzecz: z new=true zapis się udaje. Niepodobne nazwy nie wymagają niczego.
    f.plan(call("memory_save", json!({"subject": "Aurora", "relation": "has_task", "object": "zawijanie tekstu w edytorze", "new": true})));
    f.plan(call("memory_save", json!({"subject": "Aurora", "relation": "uses", "object": "SQLite"})));
    f.say("i jeszcze to").await;
    assert_eq!(nodes(&f), before + 2);
}

#[tokio::test]
async fn tasks_and_bugs_have_a_status_and_closed_ones_stop_showing_as_open() {
    let mut f = fixture_with(true, |config| config.replace("scout = true", "scout = false"));
    f.engine.remember(&fact("Aurora", "Project", "has_bug", "Zawijanie tekstu w konsoli", "Bug"), Space::Project).unwrap();
    f.engine.remember(&fact("Aurora", "Project", "has_task", "Eksport do Obsidiana", "Task"), Space::Project).unwrap();
    f.engine.remember(&fact("Aurora", "Project", "written_in", "Rust", "Tech"), Space::Project).unwrap();

    f.say("co mamy do zrobienia?").await;
    let system = context(&f.last_request());
    assert!(system.contains("Otwarte zadania i błędy"), "{system}");
    assert!(system.contains("- [Bug] Zawijanie tekstu w konsoli · ") && system.contains("- [Task] Eksport do Obsidiana · "), "{system}");
    assert!(!system.contains("- [Tech] Rust"), "technologia nie jest sprawą do zrobienia");

    // Model zamyka zadanie narzędziem; pamięć po turze zamyka błąd, o którym użytkownik powiedział, że naprawiony.
    f.script.lock().unwrap().consolidate.push_back(
        json!({"facts": [{"subject": "Aurora", "relation": "has_task", "object": "do obsidiana eksport", "object_kind": "Task"}],
               "done": ["Zawijanie tekstu w konsoli", "Nie ma takiego"], "summary": "Zamknięto dwie sprawy."})
        .to_string(),
    );
    f.plan(call("memory_update", json!({"name": "Eksport do Obsidiana", "status": "done"})));
    let events = f.say("eksport zrobiony, a zawijanie naprawione").await;
    let remembered: Vec<String> = events.iter().filter_map(|e| if let Event::Remembered(facts) = e { Some(facts.join(" | ")) } else { None }).collect();
    assert_eq!(remembered, ["Aurora -[has_task]-> Eksport do Obsidiana | zamknięte: Zawijanie tekstu w konsoli"], "te same słowa w innej kolejności trafiają do istniejącego węzła");
    assert!(f.engine.graph().find_node(Space::Project, "do obsidiana eksport").unwrap().is_none());
    // Nazwy różniące się liczbą to różne rzeczy, choć słowa są te same.
    f.engine.remember(&fact("Aurora", "Project", "has_task", "Wydanie 1.0", "Task"), Space::Project).unwrap();
    f.script.lock().unwrap().consolidate.push_back(
        json!({"facts": [{"subject": "Aurora", "relation": "has_task", "object": "Wydanie 1.1", "object_kind": "Task"}], "summary": "s"}).to_string(),
    );
    f.say("zaplanujmy też wydanie 1.1").await;
    assert!(f.engine.graph().find_node(Space::Project, "Wydanie 1.1").unwrap().is_some());
    let (_, request) = f.memory_calls().pop().unwrap();
    assert!(request.user.contains("Otwarte zadania i błędy: ") && request.user.contains("Zawijanie tekstu w konsoli (Bug)"), "{}", request.user);

    f.say("co jeszcze zostało?").await;
    // Lista się zmieniła, więc model dostaje ją od nowa w całości; wcześniejsza została w historii.
    let system = context(&f.last_request());
    assert!(system.contains("Otwarte zadania i błędy") && system.contains("- [Task] Wydanie 1.1 · "), "{system}");
    assert!(!system.contains("- [Bug] Zawijanie tekstu w konsoli") && !system.contains("- [Task] Eksport do Obsidiana"), "zamknięte sprawy znikają z listy:\n{system}");
    let found = notice(&f.say("/memory zawijanie").await);
    assert!(found.contains("Zawijanie tekstu w konsoli (Bug"), "ale zostają w pamięci:\n{found}");

    // Ponowne otwarcie, zmiana nazwy i właściwość.
    f.plan(call("memory_update", json!({"name": "Zawijanie tekstu w konsoli", "status": "open", "rename": "Zawijanie w polu wpisywania", "property": "priorytet", "value": "wysoki"})));
    f.plan(call("memory_update", json!({"name": "Rust"})));
    f.plan(call("memory_update", json!({"name": "Rust", "status": "może"})));
    f.say("jednak nie działa").await;
    let results: Vec<ToolResult> = f.last_request().followup.iter().flat_map(|m| m.tool_results.clone()).collect();
    assert!(results[0].content.contains("otwarte ponownie") && results[1].is_error && results[2].is_error, "{results:?}");
    let bug = f.engine.graph().find_node(Space::Project, "Zawijanie w polu wpisywania").unwrap().unwrap();
    assert_eq!((bug.props["status"].as_str(), bug.props["priorytet"].as_str()), ("open", "wysoki"));
}

#[tokio::test]
async fn a_single_fact_can_be_retracted_with_the_users_yes() {
    let mut f = fixture();
    f.engine.remember(&Fact::new("Adrian", "prefers", "Rust"), Space::Project).unwrap();
    f.engine.remember(&Fact::new("Adrian", "uses", "Rust"), Space::Project).unwrap();
    // Graf zawiera też opis samego COMES; liczą się tylko fakty o Rustcie.
    let relations = |f: &Fixture| {
        let rust = f.engine.graph().find_node(Space::Project, "Rust").unwrap().unwrap();
        let mut found: Vec<String> = f.engine.graph().incident_edges(rust.id).unwrap().into_iter().map(|e| e.relation).collect();
        found.sort();
        found
    };

    f.plan(call("memory_forget", json!({"subject": "Adrian", "relation": "prefers", "object": "Rust"})));
    f.say("już nie wolę Rusta").await;
    assert_eq!(relations(&f).len(), 2, "bez zgody fakt zostaje");
    assert!(f.ui.asked[0].contains("Adrian -[prefers]-> Rust"), "{:?}", f.ui.asked);

    f.ui.confirm = true;
    f.plan(call("memory_forget", json!({"subject": "Adrian", "relation": "prefers", "object": "Rust"})));
    f.plan(call("memory_forget", json!({"subject": "Adrian", "relation": "hates", "object": "Rust"})));
    f.plan(call("memory_forget", json!({})));
    f.say("naprawdę").await;
    assert_eq!(relations(&f), ["uses"], "znika jeden fakt, a nie cały węzeł");
    assert!(f.engine.graph().find_node(Space::Project, "Rust").unwrap().is_some());
    let results: Vec<ToolResult> = f.last_request().followup.iter().flat_map(|m| m.tool_results.clone()).collect();
    assert!(!results[0].is_error && results[1].is_error && results[2].is_error, "{results:?}");
}

#[tokio::test]
async fn tidying_merges_duplicates_only_after_the_user_agrees() {
    let mut f = fixture();
    f.engine.remember(&fact("Aurora", "Project", "has_bug", "Zawijanie tekstu w konsoli", "Bug"), Space::Project).unwrap();
    f.engine.remember(&fact("Aurora", "Project", "has_task", "naprawa błędu zawijania", "Task"), Space::Project).unwrap();
    f.engine.remember(&fact("naprawa błędu zawijania", "Task", "blocks", "Wydanie 1.0", "Milestone"), Space::Project).unwrap();
    let proposal = json!({"merge": [
        {"keep": "Zawijanie tekstu w konsoli", "drop": ["naprawa błędu zawijania", "Nie ma takiego", "Zawijanie tekstu w konsoli"], "why": "to ten sam błąd"},
        {"keep": "Nie ma takiego", "drop": ["Aurora"]}
    ]});
    let names = |f: &Fixture| f.engine.graph().nodes(Some(Space::Project)).unwrap().into_iter().map(|n| n.name).collect::<Vec<_>>();

    f.script.lock().unwrap().tidy.push_back(proposal.to_string());
    let declined = notice(&f.say("/memory tidy").await);
    assert!(declined.contains("Nic nie połączono") && names(&f).contains(&"naprawa błędu zawijania".to_string()), "{declined}");
    assert_eq!(f.ui.asked.len(), 1, "pytanie tylko o sensowną propozycję");
    assert!(f.ui.asked[0].contains("„naprawa błędu zawijania” z „Zawijanie tekstu w konsoli”") && f.ui.asked[0].contains("to ten sam błąd"));
    let (kind, request) = f.memory_calls().pop().unwrap();
    assert!(kind == "tidy" && request.user.contains("naprawa błędu zawijania (Task; powiązań: 2)"), "{}", request.user);

    f.ui.confirm = true;
    f.script.lock().unwrap().tidy.push_back(proposal.to_string());
    let merged = notice(&f.say("/memory tidy").await);
    assert!(merged.contains("Połączono: „naprawa błędu zawijania” → „Zawijanie tekstu w konsoli”"), "{merged}");
    assert!(!names(&f).contains(&"naprawa błędu zawijania".to_string()) && names(&f).contains(&"Aurora".to_string()));
    // Powiązania wchłoniętego węzła przeszły na ten, który został.
    let kept = f.engine.graph().find_node(Space::Project, "Zawijanie tekstu w konsoli").unwrap().unwrap();
    let mut relations: Vec<String> = f.engine.graph().incident_edges(kept.id).unwrap().into_iter().map(|e| e.relation).collect();
    relations.sort();
    assert_eq!(relations, ["blocks", "has_bug", "has_task"]);

    f.script.lock().unwrap().tidy.push_back("{\"merge\": []}".into());
    assert!(notice(&f.say("/memory tidy").await).contains("nie znalazł"));
}

#[tokio::test]
async fn summary_stands_in_for_the_part_of_the_conversation_that_scrolled_out() {
    let mut f = fixture();
    for i in 0..4 {
        f.say(&format!("Pytanie {i}")).await;
    }
    assert!(!f.last_request().history[0].content.contains("Jej streszczenie"), "krótka rozmowa mieści się w oknie");

    // Okno ma co najmniej 12 wypowiedzi i przesuwa się skokami o 6, więc pierwszy skok jest przy 18.
    f.engine.sessions().set_summary(1, "Ustalono plan wydania.").unwrap();
    for i in 4..10 {
        f.say(&format!("Pytanie {i}")).await;
    }
    let request = f.last_request();
    assert!(!request.history.iter().any(|m| m.content.contains("Pytanie 2")), "najstarsze wypowiedzi wypadły z okna");
    let first = request.history[0].content.clone();
    assert!(first.starts_with("[Wcześniejsza część tej rozmowy nie jest już widoczna. Jej streszczenie: Ustalono plan wydania.]"), "{first}");
    assert!(first.ends_with("Pytanie 3") && !request.system.unwrap().contains("streszczenie"), "streszczenie stoi przed rozmową, nie w instrukcji");

    // Do następnego skoku początek rozmowy się nie zmienia, choć pamięć poprawia streszczenie co turę.
    f.engine.sessions().set_summary(1, "Plan wydania i termin.").unwrap();
    for i in 10..12 {
        f.say(&format!("Pytanie {i}")).await;
        assert_eq!(f.last_request().history[0].content, first, "tura {i}");
    }
    f.say("Pytanie 12").await;
    let moved = f.last_request().history[0].content.clone();
    assert!(moved.contains("Jej streszczenie: Plan wydania i termin.]") && moved.ends_with("Pytanie 6"), "{moved}");
}

// ---- Stały początek zapytania ----

#[tokio::test]
async fn each_request_begins_exactly_like_the_previous_one() {
    let mut f = fixture_with(true, |config| config);
    f.engine.remember(&fact("Aurora", "Project", "written_in", "Rust", "Tech"), Space::Project).unwrap();
    f.engine.remember(&fact("Aurora", "Project", "has_bug", "Zawijanie tekstu", "Bug"), Space::Project).unwrap();

    let lines = ["W czym jest napisana Aurora?", "A jakie Aurora ma błędy?", "Aurora używa też SQLite.", "Co jeszcze wiesz o Aurorze?"];
    let mut previous: Option<ChatRequest> = None;
    for (turn, line) in lines.iter().enumerate() {
        // Pamięć po każdej turze dopisuje fakt i poprawia streszczenie, więc jej stan zmienia się co turę.
        f.script.lock().unwrap().consolidate.push_back(
            json!({"facts": [{"subject": "Aurora", "relation": "uses", "object": format!("Rzecz {turn}")}], "summary": format!("Streszczenie {turn}")})
                .to_string(),
        );
        f.say(line).await;
        let request = f.last_request();
        assert!(request.cache, "rozmowa prosi dostawcę o zapamiętanie początku");
        if let Some(before) = previous {
            assert_eq!(request.system, before.system, "tura {turn}: wiadomość systemowa");
            assert_eq!(request.tools, before.tools, "tura {turn}: narzędzia");
            // Historia to poprzednie zapytanie co do znaku, a po nim odpowiedź modelu.
            let mut sent = before.history.clone();
            sent.push(ChatMessage::user(before.user.clone()));
            assert_eq!(request.history[..sent.len()], sent[..], "tura {turn}: historia");
            assert_eq!(request.history.len(), sent.len() + 1);
        }
        previous = Some(request);
    }

    // To, co model już dostał, nie idzie drugi raz: fakty o Aurorze były w pierwszej turze.
    let request = f.last_request();
    let first = &request.history[0].content;
    assert!(first.contains("Aurora (Project) -[written_in]-> Rust (Tech)") && first.contains("- [Bug] Zawijanie tekstu · "), "{first}");
    let fresh = context(&request);
    assert!(!fresh.contains("written_in") && !fresh.contains("Otwarte zadania"), "{fresh}");
    assert!(fresh.contains("Aurora (Project) -[uses]-> Rzecz 2"), "nowy fakt z poprzedniej tury:\n{fresh}");

    // Tura z narzędziami też niczego nie zmienia przed swoją wypowiedzią.
    f.plan(call("models_list", json!({})));
    f.say("Jakie masz modele?").await;
    f.say("Dziękuję.").await;
    let after = f.last_request();
    assert_eq!(after.system, request.system);
    let mut sent = request.history.clone();
    sent.push(ChatMessage::user(request.user.clone()));
    assert_eq!(after.history[..sent.len()], sent[..]);
}

#[test]
fn the_window_moves_in_steps_and_context_is_not_repeated() {
    assert!((0..=17).all(|len| cut_point(len, 12) == 0), "okno rośnie do 17 wypowiedzi");
    assert_eq!([18, 23, 24, 30].map(|len| cut_point(len, 12)), [6, 6, 12, 18]);
    assert_eq!([2, 3, 4].map(|len| cut_point(len, 2)), [0, 1, 2], "bardzo małe okno przesuwa się co wypowiedź");

    let brief = "Z pamięci do tej wypowiedzi (słowa):\nA -[r]-> B\nC -[r]-> D\n\n\
                 Powiązane rozmowy:\nRozmowa #3 · wczoraj\n  Adrian: hej\n\n\
                 Obszary pamięci: A (2), C (1)";
    assert_eq!(fresh_context(brief, &HashSet::new()), brief);
    let shown: HashSet<String> = context_keys(brief).into_iter().collect();
    assert_eq!(fresh_context(brief, &shown), "");

    // Nowy fakt idzie z nagłówkiem swojej części; mapa obszarów nie wraca po zmianie licznika.
    let later = "Z pamięci do tej wypowiedzi (model):\nA -[r]-> B\nE -[r]-> F\n\n\
                 Powiązane rozmowy:\nRozmowa #3 · wczoraj\n  Adrian: hej\n\n\
                 Obszary pamięci: A (3), C (1), E (1)";
    assert_eq!(fresh_context(later, &shown), "Z pamięci do tej wypowiedzi (model):\nE -[r]-> F");
}

#[tokio::test]
async fn council_queries_models_in_parallel_on_shared_memory_and_synthesizes_verdict() {
    let mut f = fixture();
    f.engine.remember(&Fact::new("COMES", "written_in", "Rust"), Space::Project).unwrap();
    f.plan(ChatResponse { text: "Stanowisko A: zostajemy przy SQLite.".into(), model: "m-local".into(), ..Default::default() });
    f.plan(ChatResponse { text: "Stanowisko B: dokładamy FTS5 i Seatbelt.".into(), model: "m-claude".into(), ..Default::default() });
    f.plan(ChatResponse {
        text: "| Model | Werdykt |\n| --- | --- |\n| local | SQLite |\n| claude | Seatbelt |\n\n**Werdykt:** SQLite + Seatbelt.".into(),
        model: "m-synth".into(),
        ..Default::default()
    });

    let events = f.say("/council local+claude Jaki kierunek rozwoju COMES wybieramy?").await;
    let authors: Vec<String> = events
        .iter()
        .filter_map(|e| if let Event::Reply { author, .. } = e { Some(author.clone()) } else { None })
        .collect();
    assert_eq!(authors, ["local", "claude", "local · werdykt"]);

    let seen = f.script.lock().unwrap().seen.clone();
    assert_eq!(seen.len(), 3, "dwa równoległe głosy + jedna synteza moderatora");
    // Oba modele narady dostały ten sam wspólny kontekst pamięci i NIE widziały jeszcze odpowiedzi partnera.
    for (_, req) in &seen[..2] {
        assert!(req.user.contains("COMES (Entity) -[written_in]-> Rust"), "brak pamięci:\n{}", req.user);
        assert!(!req.user.contains("Stanowisko"), "głosy w naradzie muszą być niezależne:\n{}", req.user);
    }
    // Moderator dostał oba stanowiska w znacznikach <message>.
    let (_, synth_req) = &seen[2];
    assert!(synth_req.user.contains("<message from=\"local\">") && synth_req.user.contains("<message from=\"claude\">"));
}

#[tokio::test]
async fn arena_runs_competing_patches_in_isolated_worktrees_and_applies_winner_on_confirm() {
    let mut f = fixture();
    let repo = f.work.path().to_path_buf();
    let run_git = |args: &[&str]| {
        let status = std::process::Command::new("git").args(args).current_dir(&repo).status().unwrap();
        assert!(status.success(), "git {args:?} failed");
    };
    run_git(&["init", "-q"]);
    run_git(&["config", "user.email", "test@comes.local"]);
    run_git(&["config", "user.name", "COMES Test"]);
    std::fs::write(repo.join("math_lib.py"), "def mul(a, b):\n    return a + b\n").unwrap();
    run_git(&["add", "."]);
    run_git(&["commit", "-q", "-m", "init"]);

    // Zawodnik 1 (local): poprawna łatka -> przejdzie test.
    f.plan(ChatResponse {
        text: json!({
            "rationale": "Zamiana + na * w mul",
            "changes": [{"path": "math_lib.py", "search": "return a + b", "replace": "return a * b"}]
        })
        .to_string(),
        model: "m-local".into(),
        ..Default::default()
    });
    // Zawodnik 2 (claude): błędna łatka -> obleje test.
    f.plan(ChatResponse {
        text: json!({
            "rationale": "Zamiana na odejmowanie",
            "changes": [{"path": "math_lib.py", "search": "return a + b", "replace": "return a - b"}]
        })
        .to_string(),
        model: "m-claude".into(),
        ..Default::default()
    });
    // Sędzia areny wskazuje zwycięzcę z zielonymi testami.
    f.plan(ChatResponse {
        text: "| Zawodnik | Wynik |\n| --- | --- |\n| local | PASS |\n| claude | FAIL |\n\nZWYCIĘZCA: local".into(),
        model: "m-judge".into(),
        ..Default::default()
    });

    f.ui.confirm = true;
    let events = f
        .say("/arena local+claude --verify \"python3 -c 'import math_lib; assert math_lib.mul(3, 4) == 12'\" Napraw funkcję mul w math_lib.py")
        .await;

    let replies: Vec<(String, String)> = events
        .iter()
        .filter_map(|e| if let Event::Reply { author, text, .. } = e { Some((author.clone(), text.clone())) } else { None })
        .collect();
    assert_eq!(replies.len(), 3, "dwa raporty worktree + werdykt sędziego");
    assert!(replies[0].0 == "local · worktree" && replies[0].1.contains("PASS"), "{}", replies[0].1);
    assert!(replies[1].0 == "claude · worktree" && replies[1].1.contains("FAIL"), "{}", replies[1].1);

    let updated = std::fs::read_to_string(repo.join("math_lib.py")).unwrap();
    assert!(updated.contains("return a * b"), "zwycięska łatka powinna wejść po potwierdzeniu: {updated}");
}
