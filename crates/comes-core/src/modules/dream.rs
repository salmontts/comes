//! Cykl snu („dream”): nocna konsolidacja pamięci grafowej COMES.
//!
//! Łączy deterministyczny audyt struktury grafu (`petgraph`: sprzeczne aktywne krawędzie na relacjach
//! funkcyjnych, rozłączne wyspy wiedzy, przeterminowane otwarte zadania/błędy) z syntezą lokalnego
//! modelu pamięci, który tworzy węzły-wglądy (`Insight`) spinające odległe obszary oraz zapisuje
//! w grafie poranny węzeł `Digest` ze streszczeniem stanu systemu.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

use async_trait::async_trait;
use comes_graph::{Edge, Node, NodeId, Space};
use comes_llm::ToolDefinition;
use serde_json::{json, Value};

use super::{arg, clip, tool, Ctx, Module, ToolOutcome};
use crate::clock;
use crate::extract::json_object;
use crate::session::{Event, SessionSink};
use crate::{Engine, Fact};

/// Początek promptu cyklu snu.
pub const DREAM_MARK: &str = "Prowadzisz cykl snu (nocną konsolidację) pamięci COMES";

const DREAM_MAX_TOKENS: u32 = 6_000;
const STALE_DAYS: i64 = 7;

const DREAM_PROMPT: &str = "\
: dostajesz audyt grafu wiedzy użytkownika i jego projektów (aktywne fakty, wykryte napięcia/sprzeczności, \
rozłączne klastry i zaległe zadania).\n\
Twoim zadaniem jest głęboka synteza (jak ludzki hipokamp podczas snu):\n\
1. Znajdź nieoczywiste mosty między różnymi projektami, technologiami lub decyzjami i zaproponuj od 1 do 3 węzłów-wglądów (`insights`). \
Każdy wgląd ma krótką nazwę (`title`, do 6 słów, w języku faktów), zwięzłą treść (`summary`, 1-2 zdania) oraz listę istniejących węzłów (`links`), z którymi należy go połączyć.\n\
2. Wskaż ewentualne sprzeczności lub ryzyka architektoniczne (`tensions`), które warto rozstrzygnąć.\n\
3. Napisz zwięzły poranny briefing (`digest`, 2-4 zdania po polsku): co jest najważniejszym kierunkiem, co wymaga domknięcia i jaki wgląd wyłonił się z pamięci.\n\
Zwróć wyłącznie JSON:\n\
{\"insights\": [{\"title\": \"\", \"summary\": \"\", \"links\": [\"nazwa istniejącego węzła\"]}], \"tensions\": [\"\"], \"digest\": \"\"}.\n\
Nazwy w `links` przepisuj dokładnie z dostarczonego audytu. Nie zmyślaj faktów spoza listy.";

/// Deterministyczny raport z audytu grafu przed syntezą modelu.
#[derive(Clone, Debug, Default)]
pub struct DreamAudit {
    pub active_nodes: usize,
    pub active_edges: usize,
    pub superseded_edges: usize,
    pub clusters: Vec<Vec<String>>,
    pub functional_conflicts: Vec<String>,
    pub stale_open_items: Vec<String>,
    pub fact_lines: Vec<String>,
}

pub struct DreamModule;

fn is_single_valued_relation(relation: &str) -> bool {
    matches!(
        relation,
        "uses_database"
            | "default_model"
            | "written_in"
            | "primary_language"
            | "hosted_on"
            | "lives_in"
            | "works_at"
            | "status"
            | "license"
            | "uses_sandbox"
    ) || relation.starts_with("current_")
        || relation.starts_with("primary_")
        || relation.starts_with("default_")
}

impl DreamModule {
    /// Przeprowadza deterministyczny audyt topologii i spójności grafu pamięci.
    pub fn audit_graph(engine: &Engine, now: i64) -> Result<DreamAudit, String> {
        let nodes: Vec<Node> = engine
            .graph()
            .nodes(None)
            .map_err(|e| e.to_string())?
            .into_iter()
            .filter(|n| n.space != Space::System)
            .collect();
        let by_id: HashMap<NodeId, &Node> = nodes.iter().map(|n| (n.id, n)).collect();
        let all_edges: Vec<Edge> = engine
            .graph()
            .edges()
            .map_err(|e| e.to_string())?
            .into_iter()
            .filter(|e| by_id.contains_key(&e.from) && by_id.contains_key(&e.to))
            .collect();

        let mut active_edges = Vec::new();
        let mut superseded_edges = 0usize;
        for e in all_edges {
            if e.is_active() {
                active_edges.push(e);
            } else {
                superseded_edges += 1;
            }
        }

        // 1. Konflikty na relacjach funkcyjnych (dwa aktywne obiekty dla tego samego podmiotu i relacji).
        let mut grouped: BTreeMap<(NodeId, String), Vec<NodeId>> = BTreeMap::new();
        for e in &active_edges {
            if is_single_valued_relation(&e.relation) {
                grouped.entry((e.from, e.relation.clone())).or_default().push(e.to);
            }
        }
        let mut functional_conflicts = Vec::new();
        for ((from_id, rel), targets) in grouped {
            if targets.len() > 1 {
                let names: Vec<&str> = targets.iter().filter_map(|id| by_id.get(id).map(|n| n.name.as_str())).collect();
                functional_conflicts.push(format!(
                    "{} -[{}]-> {} (równolegle aktywne!)",
                    by_id[&from_id].name,
                    rel,
                    names.join(" ORAZ ")
                ));
            }
        }

        // 2. Spójne składowe (wyspy wiedzy) metodą BFS po aktywnych krawędziach.
        let mut adj: HashMap<NodeId, Vec<NodeId>> = HashMap::new();
        for n in &nodes {
            adj.entry(n.id).or_default();
        }
        for e in &active_edges {
            adj.entry(e.from).or_default().push(e.to);
            adj.entry(e.to).or_default().push(e.from);
        }
        let mut visited = HashSet::new();
        let mut clusters = Vec::new();
        for n in &nodes {
            if !visited.insert(n.id) {
                continue;
            }
            let mut queue = vec![n.id];
            let mut comp = Vec::new();
            while let Some(curr) = queue.pop() {
                if let Some(node) = by_id.get(&curr) {
                    comp.push(node.name.clone());
                }
                if let Some(neighbors) = adj.get(&curr) {
                    for &next in neighbors {
                        if visited.insert(next) {
                            queue.push(next);
                        }
                    }
                }
            }
            // Pojedynczy węzeł bez żadnej krawędzi (np. świeży węzeł użytkownika z Engine) to sierota,
            // a nie wyspa wiedzy: nie ma czego spinać wglądem, a w dużym grafie zalałby prompt.
            if comp.len() < 2 {
                continue;
            }
            comp.sort();
            clusters.push(comp);
        }
        clusters.sort_by_key(|c| std::cmp::Reverse(c.len()));

        // 3. Zaległe otwarte zadania i błędy (starsze niż STALE_DAYS).
        let stale_cutoff = now - STALE_DAYS * 86_400;
        let mut stale_open_items = Vec::new();
        for n in &nodes {
            let trackable = matches!(n.kind.as_str(), "Task" | "Bug");
            let done = n.props.get("status").is_some_and(|s| s == "done");
            if trackable && !done && n.updated_at > 0 && n.updated_at < stale_cutoff {
                stale_open_items.push(format!("[{}] {} (ostatnia zmiana: {})", n.kind, n.name, clock::relative_day(n.updated_at, now)));
            }
        }

        // 4. Lista aktywnych faktów (najnowsze pierwsze) dla modelu snu.
        let mut sorted_edges = active_edges.clone();
        sorted_edges.sort_by_key(|e| std::cmp::Reverse(e.updated_at));
        let fact_lines: Vec<String> = sorted_edges
            .iter()
            .take(80)
            .map(|e| {
                format!(
                    "- {} ({}) -[{}]-> {} ({})",
                    by_id[&e.from].name,
                    by_id[&e.from].kind,
                    e.relation,
                    by_id[&e.to].name,
                    by_id[&e.to].kind
                )
            })
            .collect();

        Ok(DreamAudit {
            active_nodes: nodes.len(),
            active_edges: active_edges.len(),
            superseded_edges,
            clusters,
            functional_conflicts,
            stale_open_items,
            fact_lines,
        })
    }

    /// Uruchamia pełny cykl snu: audyt grafu + synteza modelu pamięci + opcjonalny zapis węzłów `Insight` i `Digest`.
    pub async fn run_dream(engine: &mut Engine, save_to_graph: bool, ui: Option<&mut dyn SessionSink>) -> Result<String, String> {
        let now = clock::now();
        let audit = Self::audit_graph(engine, now)?;
        if audit.active_nodes == 0 {
            return Ok("Pamięć jest pusta — cykl snu nie ma jeszcze czego konsolidować.".into());
        }

        if let Some(sink) = ui {
            sink.event(Event::Status("cykl snu: konsolidacja pamięci i szukanie wglądów".into()));
        }

        let mut prompt_input = format!(
            "Statystyki grafu: {} węzłów, {} aktywnych faktów, {} zastąpionych w historii.\n",
            audit.active_nodes, audit.active_edges, audit.superseded_edges
        );
        if audit.clusters.len() > 1 {
            let preview: Vec<String> = audit
                .clusters
                .iter()
                .take(6)
                .enumerate()
                .map(|(i, c)| format!("  Wyspa #{}: {}", i + 1, c.iter().take(8).cloned().collect::<Vec<_>>().join(", ")))
                .collect();
            prompt_input.push_str(&format!("\nRozłączne wyspy wiedzy ({}):\n{}\n", audit.clusters.len(), preview.join("\n")));
        }
        if !audit.functional_conflicts.is_empty() {
            prompt_input.push_str(&format!("\nWykryte sprzeczności aktywnych faktów:\n{}\n", audit.functional_conflicts.join("\n")));
        }
        if !audit.stale_open_items.is_empty() {
            prompt_input.push_str(&format!("\nZaległe otwarte sprawy:\n{}\n", audit.stale_open_items.join("\n")));
        }
        prompt_input.push_str(&format!("\nAktywne fakty:\n{}", audit.fact_lines.join("\n")));

        let timeout = Duration::from_secs(engine.config().memory.extract_timeout_s.max(30));
        let model_reply = engine
            .ask_memory_model(format!("{DREAM_MARK}{DREAM_PROMPT}"), prompt_input, DREAM_MAX_TOKENS, timeout)
            .await;

        let mut report = Vec::new();
        report.push(format!(
            "Cykl snu COMES ({}) — węzłów: {}, aktywnych faktów: {}, historycznych: {}, wysp wiedzy: {}",
            clock::date_time(now),
            audit.active_nodes,
            audit.active_edges,
            audit.superseded_edges,
            audit.clusters.len()
        ));

        if !audit.functional_conflicts.is_empty() {
            report.push(format!("Wykryte sprzeczności w grafie:\n- {}", audit.functional_conflicts.join("\n- ")));
        }
        if !audit.stale_open_items.is_empty() {
            report.push(format!("Zaległe otwarte sprawy (> {STALE_DAYS} dni):\n- {}", audit.stale_open_items.join("\n- ")));
        }

        let mut saved_nodes = Vec::new();
        if let Ok(raw) = model_reply {
            if let Some(parsed) = json_object(&raw) {
                let digest = parsed["digest"].as_str().map(str::trim).filter(|s| !s.is_empty()).unwrap_or_default();
                let insights = parsed["insights"].as_array().cloned().unwrap_or_default();
                let tensions: Vec<String> = parsed["tensions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect();

                let existing_nodes: Vec<Node> = engine
                    .graph()
                    .nodes(None)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|n| n.space != Space::System)
                    .collect();

                let mut insight_lines = Vec::new();
                for item in insights.into_iter().take(3) {
                    let Some(title) = item["title"].as_str().map(str::trim).filter(|s| !s.is_empty()) else { continue };
                    let summary = item["summary"].as_str().map(str::trim).unwrap_or_default();
                    let links: Vec<Node> = item["links"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .filter_map(|name| existing_nodes.iter().find(|n| n.name.eq_ignore_ascii_case(name.trim())).cloned())
                        .collect();
                    let linked_names: Vec<&str> = links.iter().map(|n| n.name.as_str()).collect();
                    if linked_names.is_empty() {
                        insight_lines.push(format!("- {title}: {summary}"));
                    } else {
                        insight_lines.push(format!("- {title} [łączy: {}]: {summary}", linked_names.join(" ↔ ")));
                    }

                    if save_to_graph {
                        if let Ok(insight_id) = engine.graph_mut().upsert_node(Space::Project, "Insight", &clip(title, 80)) {
                            if !summary.is_empty() {
                                let _ = engine.graph_mut().set_prop(insight_id, "summary", &clip(summary, 320));
                            }
                            for target in &links {
                                let _ = engine.graph_mut().upsert_edge(insight_id, "connects", target.id, 0.85);
                            }
                            saved_nodes.push(title.to_string());
                        }
                    }
                }

                if !insight_lines.is_empty() {
                    report.push(format!("Wglądy z konsolidacji (Insights):\n{}", insight_lines.join("\n")));
                }
                if !tensions.is_empty() {
                    report.push(format!("Napięcia i pytania do rozstrzygnięcia:\n- {}", tensions.join("\n- ")));
                }
                if !digest.is_empty() {
                    report.push(format!("Poranny digest:\n{digest}"));
                    if save_to_graph {
                        let digest_name = format!("Digest {}", clock::short_date(now));
                        if let Ok(digest_id) = engine.graph_mut().upsert_node(Space::Project, "Digest", &digest_name) {
                            let _ = engine.graph_mut().set_prop(digest_id, "summary", &clip(digest, 500));
                            for insight_title in &saved_nodes {
                                let mut f = Fact::new(&digest_name, "highlights", insight_title);
                                f.subject_kind = "Digest".into();
                                f.object_kind = "Insight".into();
                                let _ = engine.remember(&f, Space::Project);
                            }
                            saved_nodes.push(digest_name);
                        }
                    }
                }
            }
        } else if save_to_graph {
            // Fallback offline: deterministyczny Digest z samego audytu topologii.
            let digest_name = format!("Digest {}", clock::short_date(now));
            let summary = format!(
                "Audyt offline: {} węzłów, {} faktów, {} wysp wiedzy, {} sprzeczności.",
                audit.active_nodes,
                audit.active_edges,
                audit.clusters.len(),
                audit.functional_conflicts.len()
            );
            if let Ok(id) = engine.graph_mut().upsert_node(Space::Project, "Digest", &digest_name) {
                let _ = engine.graph_mut().set_prop(id, "summary", &summary);
                saved_nodes.push(digest_name);
            }
        }

        if !saved_nodes.is_empty() {
            report.push(format!("Zapisano w grafie pamięci: {}.", saved_nodes.join(", ")));
        }

        Ok(report.join("\n\n"))
    }
}

#[async_trait(?Send)]
impl Module for DreamModule {
    fn name(&self) -> &str {
        "dream"
    }

    fn instructions(&self) -> String {
        "Wtyczka dream uruchamia cykl snu (nocną konsolidację pamięci grafowej): wykrywa sprzeczności między aktywnymi faktami, \
         znajduje rozłączne wyspy wiedzy, syntetyzuje węzły-wglądy (Insight) łączące odległe projekty i zapisuje poranny węzeł Digest."
            .into()
    }

    fn tools(&self) -> Vec<ToolDefinition> {
        vec![tool(
            "memory_dream",
            "Przeprowadza głęboką konsolidację grafu pamięci (cykl snu): audytuje sprzeczności i rozłączne klastry, \
             tworzy węzły-wglądy (Insight) łączące odległe fakty oraz zapisuje poranny Digest.",
            json!({
                "dry_run": {"type": "boolean", "description": "true: tylko raport z audytu i syntezy bez zapisywania węzłów Insight/Digest do grafu"}
            }),
            &[],
        )]
    }

    fn status(&self, _engine: &Engine) -> String {
        "cykl snu pamięci (Insight + Digest)".into()
    }

    async fn call(&self, engine: &mut Engine, ui: &mut dyn SessionSink, _ctx: &Ctx, tool: &str, args: &Value) -> ToolOutcome {
        if tool != "memory_dream" {
            return Err(format!("wtyczka dream nie ma narzędzia \"{tool}\""));
        }
        let dry_run = args.get("dry_run").and_then(Value::as_bool).unwrap_or_else(|| arg(args, "dry_run") == Some("true"));
        Self::run_dream(engine, !dry_run, Some(ui)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Config, DEFAULT_CONFIG};
    use comes_graph::{GraphStore, SqliteGraph};
    use comes_llm::{ChatRequest, ChatResponse, LlmProvider};

    struct DreamFake;

    #[async_trait::async_trait]
    impl LlmProvider for DreamFake {
        async fn complete(&self, req: &ChatRequest) -> comes_llm::Result<ChatResponse> {
            assert!(req.system.as_deref().unwrap_or_default().starts_with(DREAM_MARK));
            Ok(ChatResponse {
                text: json!({
                    "insights": [{
                        "title": "Wspólna izolacja Seatbelt",
                        "summary": "Zarówno powłoka COMES, jak i synteza narzędzi korzystają z profili Seatbelt na macOS.",
                        "links": ["COMES", "Seatbelt"]
                    }],
                    "tensions": ["Rozstrzygnąć dwie równoległe bazy danych przypisane do projektu."],
                    "digest": "Graf rozwija się wokół lokalnej izolacji Seatbelt. Wymaga uporządkowania starszej relacji bazy danych."
                })
                .to_string(),
                ..Default::default()
            })
        }
    }

    #[tokio::test]
    async fn dream_detects_conflicts_clusters_and_persists_insights_and_digest() {
        let cfg = Config::parse(DEFAULT_CONFIG).unwrap();
        let mut graph = SqliteGraph::in_memory().unwrap();
        graph.set_now(Some(1_000));
        let comes = graph.upsert_node(Space::Project, "Project", "COMES").unwrap();
        let pg = graph.upsert_node(Space::Project, "Tech", "Postgres").unwrap();
        let sqlite = graph.upsert_node(Space::Project, "Tech", "SQLite").unwrap();
        let seatbelt = graph.upsert_node(Space::Project, "Tech", "Seatbelt").unwrap();
        // Celowo dwie aktywne relacje funkcyjne uses_database (bez supersede) -> sprzeczność!
        graph.upsert_edge(comes, "uses_database", pg, 1.0).unwrap();
        graph.upsert_edge(comes, "uses_database", sqlite, 1.0).unwrap();
        // Druga wyspa wiedzy + zaległe zadanie.
        let island = graph.upsert_node(Space::Project, "Task", "Stary audyt").unwrap();
        graph.upsert_edge(island, "relates_to", seatbelt, 1.0).unwrap();

        let mut engine = Engine::with_parts(cfg, Box::new(graph)).unwrap();
        engine.set_provider_factory(Box::new(|_, _| Ok(Box::new(DreamFake))));

        let audit = DreamModule::audit_graph(&engine, 1_000 + 10 * 86_400).unwrap();
        assert_eq!(audit.clusters.len(), 2);
        assert_eq!(audit.functional_conflicts.len(), 1);
        assert_eq!(audit.stale_open_items.len(), 1);

        let report = DreamModule::run_dream(&mut engine, true, None).await.unwrap();
        assert!(report.contains("Wspólna izolacja Seatbelt"), "{report}");
        assert!(report.contains("Poranny digest:"), "{report}");

        let insight = engine.graph().find_node(Space::Project, "Wspólna izolacja Seatbelt").unwrap().expect("węzeł Insight");
        assert_eq!(insight.kind, "Insight");
        let edges = engine.graph().incident_edges(insight.id).unwrap();
        assert!(edges.len() >= 2, "wgląd powinien spinać COMES i Seatbelt");
    }
}
