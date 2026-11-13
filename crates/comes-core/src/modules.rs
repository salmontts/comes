//! Moduły: to, co można wpiąć do rdzenia. Moduł daje modelowi instrukcję obsługi i narzędzia.
//! Moduł, który nie jest wpięty, nie istnieje w kontekście modelu i nie zużywa tokenów.

use async_trait::async_trait;
use comes_graph::{activate_from, render, ActivationParams, Node, Space};
use comes_llm::ToolDefinition;
use serde_json::{json, Value};

use crate::session::SessionSink;
use crate::{Engine, Fact};

/// Wynik narzędzia: tekst dla modelu albo opis błędu (też dla modelu).
pub type ToolOutcome = Result<String, String>;

#[async_trait(?Send)]
pub trait Module {
    fn name(&self) -> &str;
    /// Instrukcja obsługi dla modelu: czym jest moduł i kiedy używać jego narzędzi.
    fn instructions(&self) -> String;
    fn tools(&self) -> Vec<ToolDefinition>;
    /// Jedna linia stanu dla użytkownika i dla modelu.
    fn status(&self, engine: &Engine) -> String;
    /// To, co moduł dokłada do kontekstu przed wypowiedzią modelu, bez wywołania narzędzia.
    fn briefing(&self, _engine: &Engine, _query: &str) -> Option<String> {
        None
    }
    async fn call(&self, engine: &mut Engine, ui: &mut dyn SessionSink, tool: &str, args: &Value) -> ToolOutcome;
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

/// Pamięć grafowa jako moduł. Te same cztery narzędzia wystarczą, żeby podpiąć graf do innego agenta.
pub struct MemoryModule;

/// Ile obszarów trafia do mapy pamięci.
const MAP_SIZE: usize = 8;
const SEARCH_LIMIT: usize = 8;
const MEMORY_SPACES: [Space; 2] = [Space::User, Space::Project];

impl MemoryModule {
    fn nodes(engine: &Engine) -> Vec<Node> {
        let all = engine.graph().nodes(None).unwrap_or_default();
        all.into_iter().filter(|n| n.space != Space::System).collect()
    }

    fn find(engine: &Engine, name: &str) -> Option<Node> {
        let exact = MEMORY_SPACES.iter().find_map(|space| engine.graph().find_node(*space, name).ok().flatten());
        exact.or_else(|| {
            let hits = engine.graph().search(name).ok()?;
            let (id, _) = hits.into_iter().filter(|(_, score)| *score >= 0.8).max_by(|a, b| a.1.total_cmp(&b.1))?;
            engine.graph().node(id).ok().flatten().filter(|n| n.space != Space::System)
        })
    }

    fn edge_lines(engine: &Engine, node: &Node, limit: usize) -> Vec<String> {
        let name = |id| engine.graph().node(id).ok().flatten().map(|n| n.name).unwrap_or_default();
        let edges = engine.graph().incident_edges(node.id).unwrap_or_default();
        edges.iter().take(limit).map(|e| format!("{} -[{}]-> {}", name(e.from), e.relation, name(e.to))).collect()
    }

    /// Spis treści pamięci: węzły z największą liczbą powiązań.
    pub fn area_map(engine: &Engine) -> String {
        let mut areas: Vec<(usize, Node)> = Self::nodes(engine)
            .into_iter()
            .map(|n| (engine.graph().incident_edges(n.id).map(|e| e.len()).unwrap_or(0), n))
            .filter(|(degree, _)| *degree > 0)
            .collect();
        areas.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.name.cmp(&b.1.name)));
        areas.iter().take(MAP_SIZE).map(|(degree, n)| format!("{} ({}, powiązań: {degree})", n.name, n.kind)).collect::<Vec<_>>().join("; ")
    }

    fn search(engine: &Engine, query: &str, limit: usize) -> String {
        let mut hits = engine.graph().search(query).unwrap_or_default();
        hits.sort_by(|a, b| b.1.total_cmp(&a.1));
        let nodes: Vec<Node> = hits
            .into_iter()
            .filter_map(|(id, _)| engine.graph().node(id).ok().flatten())
            .filter(|n| n.space != Space::System)
            .take(limit)
            .collect();
        if nodes.is_empty() {
            let map = Self::area_map(engine);
            return if map.is_empty() {
                format!("Brak wyników dla \"{query}\". Pamięć jest pusta.")
            } else {
                format!("Brak wyników dla \"{query}\". Obszary pamięci: {map}")
            };
        }
        let mut lines = Vec::new();
        for node in nodes {
            lines.push(format!("{} ({}, {})", node.name, node.kind, node.space.as_str()));
            lines.extend(Self::edge_lines(engine, &node, 4).into_iter().map(|l| format!("  {l}")));
        }
        lines.join("\n")
    }

    fn expand(engine: &Engine, name: &str, hops: u8) -> ToolOutcome {
        let node = Self::find(engine, name).ok_or_else(|| format!("W pamięci nie ma węzła \"{name}\". Użyj memory_search."))?;
        let params = ActivationParams { max_hops: hops.clamp(1, 3), max_nodes: 30, threshold: 0.0, ..Default::default() };
        let subgraph = activate_from(engine.graph(), &[(node.id, 1.0)], params).map_err(|e| e.to_string())?;
        let mut text = format!("{} ({}, {})", node.name, node.kind, node.space.as_str());
        for (key, value) in &node.props {
            text.push_str(&format!("\n  {key}: {value}"));
        }
        let facts = render(&subgraph, 4000);
        text.push_str(if facts.is_empty() { "\nBez powiązań." } else { "\n" });
        text.push_str(&facts);
        Ok(text)
    }
}

#[async_trait(?Send)]
impl Module for MemoryModule {
    fn name(&self) -> &str {
        "memory"
    }

    fn instructions(&self) -> String {
        "Pamięć to graf faktów (podmiot -[relacja]-> obiekt) o użytkowniku i jego projektach. Jest trwała: \
         przetrwa zamknięcie rozmowy i jest wspólna dla wszystkich modeli. Przed każdą wypowiedzią dostajesz \
         kilka faktów dobranych automatycznie oraz mapę obszarów pamięci. \
         Gdy to nie wystarcza, szukaj sam: memory_search znajduje węzły po słowach, memory_expand pokazuje \
         węzeł z jego powiązaniami. Gdy użytkownik podaje trwały fakt o sobie lub projekcie albo prosi o \
         zapamiętanie, zapisz go przez memory_save: jeden fakt to jedno wywołanie, nazwy krótkie i w formie \
         podstawowej, relacja po angielsku w snake_case. Nie zapisuj własnych domysłów ani propozycji, \
         których użytkownik nie potwierdził. memory_forget usuwa węzeł; używaj go tylko na wyraźną prośbę."
            .into()
    }

    fn tools(&self) -> Vec<ToolDefinition> {
        vec![
            tool(
                "memory_search",
                "Szuka w pamięci węzłów pasujących do słów zapytania. Zwraca węzły z kilkoma powiązaniami.",
                json!({"query": {"type": "string", "description": "Słowa kluczowe, np. nazwa projektu albo technologii"},
                       "limit": {"type": "integer", "description": "Ile węzłów zwrócić (domyślnie 8)"}}),
                &["query"],
            ),
            tool(
                "memory_expand",
                "Pokazuje jeden węzeł pamięci ze wszystkimi właściwościami i sąsiadami.",
                json!({"name": {"type": "string", "description": "Nazwa węzła"},
                       "hops": {"type": "integer", "description": "Jak daleko sięgać: od 1 do 3 (domyślnie 1)"}}),
                &["name"],
            ),
            tool(
                "memory_save",
                "Zapisuje jeden trwały fakt jako trójkę podmiot, relacja, obiekt.",
                json!({"subject": {"type": "string"},
                       "relation": {"type": "string", "description": "Czasownik po angielsku w snake_case, np. prefers, uses, works_on"},
                       "object": {"type": "string"},
                       "subject_kind": {"type": "string", "description": "Rodzaj podmiotu, jedno słowo po angielsku, np. User, Project, Tech"},
                       "object_kind": {"type": "string", "description": "Rodzaj obiektu, jedno słowo po angielsku"}}),
                &["subject", "relation", "object"],
            ),
            tool(
                "memory_forget",
                "Usuwa węzeł z pamięci razem z jego powiązaniami. Użytkownik musi to potwierdzić.",
                json!({"name": {"type": "string", "description": "Nazwa węzła do usunięcia"}}),
                &["name"],
            ),
        ]
    }

    fn status(&self, engine: &Engine) -> String {
        let nodes = Self::nodes(engine).len();
        format!("węzłów: {nodes}")
    }

    fn briefing(&self, engine: &Engine, query: &str) -> Option<String> {
        let facts = engine.context(query).map(|c| c.text).unwrap_or_default();
        let map = Self::area_map(engine);
        if facts.is_empty() && map.is_empty() {
            return Some("Pamięć jest pusta.".into());
        }
        let mut text = String::new();
        if !map.is_empty() {
            text.push_str(&format!("Obszary pamięci: {map}\n"));
        }
        text.push_str(&if facts.is_empty() {
            "Do ostatniej wypowiedzi nie dopasowano automatycznie żadnych faktów.".to_string()
        } else {
            format!("Fakty z pamięci dobrane do ostatniej wypowiedzi:\n{facts}")
        });
        Some(text)
    }

    async fn call(&self, engine: &mut Engine, ui: &mut dyn SessionSink, tool: &str, args: &Value) -> ToolOutcome {
        match tool {
            "memory_search" => {
                let limit = args.get("limit").and_then(Value::as_u64).map_or(SEARCH_LIMIT, |l| (l as usize).clamp(1, 30));
                Ok(Self::search(engine, required(args, "query")?, limit))
            }
            "memory_expand" => {
                let hops = args.get("hops").and_then(Value::as_u64).unwrap_or(1) as u8;
                Self::expand(engine, required(args, "name")?, hops)
            }
            "memory_save" => {
                let mut fact = Fact::new(required(args, "subject")?, required(args, "relation")?, required(args, "object")?);
                fact.subject_kind = arg(args, "subject_kind").unwrap_or_default().to_string();
                fact.object_kind = arg(args, "object_kind").unwrap_or_default().to_string();
                engine.remember(&fact, Space::Project).map_err(|e| e.to_string())?;
                Ok(format!("Zapisano: {} -[{}]-> {}", fact.subject, fact.relation, fact.object))
            }
            "memory_forget" => {
                let name = required(args, "name")?;
                let node = Self::find(engine, name).ok_or_else(|| format!("W pamięci nie ma węzła \"{name}\"."))?;
                let links = engine.graph().incident_edges(node.id).map(|e| e.len()).unwrap_or(0);
                let question = format!("Usunąć z pamięci \"{}\" razem z {links} powiązaniami? Tego nie da się cofnąć.", node.name);
                if !ui.confirm(&question).await {
                    return Err("Użytkownik nie potwierdził usunięcia. Nic nie zostało usunięte.".into());
                }
                match engine.forget(node.space, &node.name) {
                    Ok(true) => Ok(format!("Usunięto \"{}\".", node.name)),
                    Ok(false) => Err(format!("Nie udało się usunąć \"{}\".", node.name)),
                    Err(e) => Err(e.to_string()),
                }
            }
            other => Err(format!("moduł memory nie ma narzędzia \"{other}\"")),
        }
    }
}
