//! Eksport pamięci grafowej do wizualizacji: notatki Markdown dla Obsidiana oraz JSON
//! z samodzielnym podglądem HTML (bez zewnętrznych serwerów i bibliotek).

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use comes_graph::{Edge, Node, NodeId, Space};
use comes_llm::ToolDefinition;
use serde_json::{json, Value};

use super::filesystem::resolve_path;
use super::{required, tool, Ctx, Env, Module, ToolOutcome};
use crate::clock;
use crate::session::SessionSink;
use crate::Engine;

const VIEWER: &str = include_str!("spacelithium.html");
/// Znaki, których nie może być w nazwie pliku albo w linku Obsidiana.
const FORBIDDEN: [char; 13] = ['/', '\\', ':', '*', '?', '"', '<', '>', '|', '#', '^', '[', ']'];

pub struct SpacelithiumModule {
    root: PathBuf,
}

/// Pamięć gotowa do eksportu: bez opisu samego COMES.
struct Snapshot {
    nodes: Vec<Node>,
    edges: Vec<Edge>,
}

impl SpacelithiumModule {
    pub fn new(env: &Env) -> Self {
        Self { root: env.cwd.clone() }
    }

    fn snapshot(engine: &Engine) -> Result<Snapshot, String> {
        let nodes: Vec<Node> =
            engine.graph().nodes(None).map_err(|e| e.to_string())?.into_iter().filter(|n| n.space != Space::System).collect();
        let known: std::collections::HashSet<NodeId> = nodes.iter().map(|n| n.id).collect();
        let mut edges: Vec<Edge> = engine
            .graph()
            .edges()
            .map_err(|e| e.to_string())?
            .into_iter()
            .filter(|e| known.contains(&e.from) && known.contains(&e.to))
            .collect();
        edges.sort_by(|a, b| (a.from, &a.relation, a.to).cmp(&(b.from, &b.relation, b.to)));
        Ok(Snapshot { nodes, edges })
    }

    /// Nazwy plików dla węzłów: bez znaków zakazanych i bez powtórzeń (system plików macOS nie rozróżnia wielkości liter).
    fn file_names(nodes: &[Node]) -> HashMap<NodeId, String> {
        let mut taken: Vec<String> = Vec::new();
        let mut names = HashMap::new();
        for node in nodes {
            let clean: String = node.name.chars().map(|c| if FORBIDDEN.contains(&c) || c.is_control() { '-' } else { c }).take(120).collect();
            let clean = clean.trim().trim_matches('.').to_string();
            let base = if clean.is_empty() { format!("węzeł {}", node.id) } else { clean };
            let mut name = base.clone();
            if taken.contains(&name.to_lowercase()) {
                name = format!("{base} ({})", node.space.as_str());
            }
            let mut counter = 2;
            while taken.contains(&name.to_lowercase()) {
                name = format!("{base} {counter}");
                counter += 1;
            }
            taken.push(name.to_lowercase());
            names.insert(node.id, name);
        }
        names
    }

    fn yaml(text: &str) -> String {
        format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', " "))
    }

    fn tag(text: &str) -> String {
        let tag: String = text.to_lowercase().chars().map(|c| if c.is_alphanumeric() { c } else { '-' }).collect();
        tag.trim_matches('-').to_string()
    }

    /// Jedna notatka Markdown na węzeł, z linkami `[[...]]` do sąsiadów.
    fn obsidian(snapshot: &Snapshot) -> Vec<(String, String)> {
        let names = Self::file_names(&snapshot.nodes);
        let by_id: HashMap<NodeId, &Node> = snapshot.nodes.iter().map(|n| (n.id, n)).collect();
        let link = |id: NodeId| {
            let (file, node) = (&names[&id], by_id[&id]);
            if *file == node.name {
                format!("[[{file}]]")
            } else {
                format!("[[{file}|{}]]", node.name.replace(['|', '[', ']'], "-"))
            }
        };
        let mut files = Vec::new();
        for node in &snapshot.nodes {
            let mut text = format!(
                "---\nname: {}\nkind: {}\nspace: {}\ncreated: {}\nupdated: {}\ntags:\n  - comes/{}\n  - kind/{}\n",
                Self::yaml(&node.name),
                Self::yaml(&node.kind),
                node.space.as_str(),
                Self::yaml(&clock::date_time(node.created_at)),
                Self::yaml(&clock::date_time(node.updated_at)),
                node.space.as_str(),
                Self::tag(&node.kind)
            );
            if !node.props.is_empty() {
                text.push_str("props:\n");
                for (key, value) in &node.props {
                    text.push_str(&format!("  {}: {}\n", Self::yaml(key), Self::yaml(value)));
                }
            }
            text.push_str(&format!("---\n# {}\n", node.name));
            let outgoing: Vec<&Edge> = snapshot.edges.iter().filter(|e| e.from == node.id).collect();
            let incoming: Vec<&Edge> = snapshot.edges.iter().filter(|e| e.to == node.id && e.from != node.id).collect();
            if !outgoing.is_empty() || !incoming.is_empty() {
                text.push_str("\n## Relacje\n");
            }
            for edge in outgoing {
                text.push_str(&format!("- {} → {} (waga {:.2})\n", edge.relation, link(edge.to), edge.weight));
            }
            for edge in incoming {
                text.push_str(&format!("- ← {} {} (waga {:.2})\n", edge.relation, link(edge.from), edge.weight));
            }
            files.push((format!("{}.md", names[&node.id]), text));
        }
        files
    }

    /// Klastry to spójne składowe grafu. Etykietą jest węzeł z największą liczbą powiązań.
    fn clusters(snapshot: &Snapshot) -> (HashMap<NodeId, usize>, Vec<Value>) {
        let mut parent: HashMap<NodeId, NodeId> = snapshot.nodes.iter().map(|n| (n.id, n.id)).collect();
        fn root(parent: &mut HashMap<NodeId, NodeId>, id: NodeId) -> NodeId {
            let mut current = id;
            while parent[&current] != current {
                let next = parent[&parent[&current]];
                parent.insert(current, next);
                current = next;
            }
            current
        }
        for edge in &snapshot.edges {
            let (a, b) = (root(&mut parent, edge.from), root(&mut parent, edge.to));
            if a != b {
                parent.insert(a.max(b), a.min(b));
            }
        }
        let degree = |id: NodeId| snapshot.edges.iter().filter(|e| e.from == id || e.to == id).count();
        let mut members: BTreeMap<NodeId, Vec<&Node>> = BTreeMap::new();
        for node in &snapshot.nodes {
            members.entry(root(&mut parent, node.id)).or_default().push(node);
        }
        let mut groups: Vec<Vec<&Node>> = members.into_values().collect();
        groups.sort_by(|a, b| b.len().cmp(&a.len()).then(a[0].id.cmp(&b[0].id)));
        let mut of_node = HashMap::new();
        let mut described = Vec::new();
        for (index, group) in groups.iter().enumerate() {
            let label = group.iter().max_by_key(|n| (degree(n.id), std::cmp::Reverse(n.id))).map(|n| n.name.clone()).unwrap_or_default();
            described.push(json!({"id": index, "label": label, "size": group.len()}));
            for node in group {
                of_node.insert(node.id, index);
            }
        }
        (of_node, described)
    }

    fn spacelithium(snapshot: &Snapshot, now: i64) -> Value {
        let (cluster, clusters) = Self::clusters(snapshot);
        let nodes: Vec<Value> = snapshot
            .nodes
            .iter()
            .map(|n| {
                json!({
                    "id": n.id, "name": n.name, "kind": n.kind, "space": n.space.as_str(), "props": n.props,
                    "created_at": n.created_at, "updated_at": n.updated_at,
                    "degree": snapshot.edges.iter().filter(|e| e.from == n.id || e.to == n.id).count(),
                    "cluster": cluster[&n.id],
                })
            })
            .collect();
        let edges: Vec<Value> = snapshot
            .edges
            .iter()
            .map(|e| {
                json!({
                    "source": e.from, "target": e.to, "relation": e.relation, "weight": e.weight,
                    "created_at": e.created_at, "updated_at": e.updated_at,
                })
            })
            .collect();
        json!({
            "format": "spacelithium", "version": 1, "generated_at": now, "generated": clock::date_time(now),
            "nodes": nodes, "edges": edges, "clusters": clusters,
        })
    }

    /// Podgląd HTML z danymi w środku. `</` w danych nie może zamknąć znacznika skryptu.
    fn viewer(data: &Value) -> String {
        VIEWER.replace("/*DATA*/", &data.to_string().replace("</", "<\\/"))
    }

    fn write(path: &Path, content: &str) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        std::fs::write(path, content).map_err(|e| format!("{}: {e}", path.display()))
    }
}

#[async_trait(?Send)]
impl Module for SpacelithiumModule {
    fn name(&self) -> &str {
        "spacelithium"
    }

    fn instructions(&self) -> String {
        "Eksport pamięci do obejrzenia poza COMES. graph_export_obsidian zapisuje każdy węzeł jako notatkę Markdown z linkami \
         do sąsiadów; katalog można otworzyć w Obsidianie i zobaczyć graf. graph_export_spacelithium zapisuje cały graf do pliku \
         JSON oraz podgląd HTML, który otwiera się w przeglądarce bez internetu. Oba eksporty zapisują pliki, więc wymagają zgody użytkownika."
            .into()
    }

    fn tools(&self) -> Vec<ToolDefinition> {
        vec![
            tool(
                "graph_export_obsidian",
                "Eksportuje pamięć do katalogu notatek Markdown z linkami [[...]], właściwościami i tagami, gotowego dla Obsidiana.",
                json!({"output_dir": {"type": "string", "description": "Katalog docelowy, np. ~/Documents/comes-vault"}}),
                &["output_dir"],
            ),
            tool(
                "graph_export_spacelithium",
                "Eksportuje pamięć do JSON (węzły, krawędzie, wagi, daty, klastry) i do samodzielnego podglądu HTML.",
                json!({"output_path": {"type": "string", "description": "Plik .json albo katalog; w katalogu powstanie spacelithium.json"},
                       "html": {"type": "boolean", "description": "Czy zapisać też podgląd HTML obok (domyślnie tak)"}}),
                &["output_path"],
            ),
        ]
    }

    async fn call(&self, engine: &mut Engine, ui: &mut dyn SessionSink, _ctx: &Ctx, tool: &str, args: &Value) -> ToolOutcome {
        let snapshot = Self::snapshot(engine)?;
        if snapshot.nodes.is_empty() {
            return Err("Pamięć jest pusta, nie ma czego eksportować.".into());
        }
        match tool {
            "graph_export_obsidian" => {
                let dir = resolve_path(&self.root, required(args, "output_dir")?);
                let files = Self::obsidian(&snapshot);
                let question =
                    format!("Wyeksportować pamięć do {}? Powstanie albo zostanie nadpisanych {} plików .md.", dir.display(), files.len());
                if !ui.confirm(&question).await {
                    return Err("Użytkownik nie zgodził się na eksport. Nic nie zostało zapisane.".into());
                }
                for (name, content) in &files {
                    Self::write(&dir.join(name), content)?;
                }
                Ok(format!(
                    "Zapisano {} notatek ({} relacji) w {}. Ten katalog można otworzyć w Obsidianie jako sejf.",
                    files.len(),
                    snapshot.edges.len(),
                    dir.display()
                ))
            }
            "graph_export_spacelithium" => {
                let target = resolve_path(&self.root, required(args, "output_path")?);
                let json_path = if target.extension().is_some_and(|e| e.eq_ignore_ascii_case("json")) { target } else { target.join("spacelithium.json") };
                let html_path = args["html"].as_bool().unwrap_or(true).then(|| json_path.with_extension("html"));
                let also = html_path.as_ref().map(|p| format!(" i {}", p.display())).unwrap_or_default();
                let question = format!(
                    "Zapisać eksport grafu ({} węzłów, {} krawędzi) do {}{also}?",
                    snapshot.nodes.len(),
                    snapshot.edges.len(),
                    json_path.display()
                );
                if !ui.confirm(&question).await {
                    return Err("Użytkownik nie zgodził się na eksport. Nic nie zostało zapisane.".into());
                }
                let data = Self::spacelithium(&snapshot, clock::now());
                Self::write(&json_path, &serde_json::to_string_pretty(&data).map_err(|e| e.to_string())?)?;
                if let Some(html) = &html_path {
                    Self::write(html, &Self::viewer(&data))?;
                }
                Ok(format!(
                    "Zapisano {}{also}: {} węzłów, {} krawędzi, {} klastrów.{}",
                    json_path.display(),
                    snapshot.nodes.len(),
                    snapshot.edges.len(),
                    data["clusters"].as_array().map_or(0, Vec::len),
                    if html_path.is_some() { " Plik HTML otwiera się w przeglądarce bez internetu." } else { "" }
                ))
            }
            other => Err(format!("wtyczka spacelithium nie ma narzędzia \"{other}\"")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::Ui;
    use super::*;
    use crate::Fact;

    struct Fixture {
        out: tempfile::TempDir,
        _home: tempfile::TempDir,
        engine: Engine,
        module: SpacelithiumModule,
        ui: Ui,
    }

    fn fixture() -> Fixture {
        let (out, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let mut engine = Engine::open(home.path()).unwrap();
        let mut fact = Fact::new("Adrian", "builds", "COMES");
        fact.object_kind = "Project".into();
        engine.remember(&fact, Space::Project).unwrap();
        let mut fact = Fact::new("COMES", "written_in", "Rust");
        fact.object_kind = "Tech".into();
        engine.remember(&fact, Space::Project).unwrap();
        engine.remember(&Fact::new("Fido", "likes", "Co: \"kość\"/[patyk]"), Space::Project).unwrap();
        let module = SpacelithiumModule::new(&Env { home: Some(home.path().to_path_buf()), cwd: out.path().to_path_buf() });
        Fixture { out, _home: home, engine, module, ui: Ui::default() }
    }

    impl Fixture {
        async fn call(&mut self, tool: &str, args: Value) -> ToolOutcome {
            self.module.call(&mut self.engine, &mut self.ui, &Ctx::default(), tool, &args).await
        }
        fn read(&self, path: &str) -> String {
            std::fs::read_to_string(self.out.path().join(path)).unwrap()
        }
    }

    #[tokio::test]
    async fn obsidian_export_writes_linked_notes_with_frontmatter() {
        let mut f = fixture();
        assert!(f.call("graph_export_obsidian", json!({"output_dir": "vault"})).await.unwrap_err().contains("nie zgodził się"));
        assert!(!f.out.path().join("vault").exists(), "bez zgody nic nie powstaje");
        assert!(f.ui.asked[0].contains("5 plików .md"), "{:?}", f.ui.asked);

        f.ui.confirm = true;
        let done = f.call("graph_export_obsidian", json!({"output_dir": "vault"})).await.unwrap();
        assert!(done.contains("5 notatek (3 relacji)"), "{done}");
        let comes = f.read("vault/COMES.md");
        assert!(comes.starts_with("---\nname: \"COMES\"\nkind: \"Project\"\nspace: project\n"), "{comes}");
        assert!(comes.contains("tags:\n  - comes/project\n  - kind/project\n") && comes.contains("# COMES\n"));
        assert!(comes.contains("- written_in → [[Rust]] (waga 1.00)") && comes.contains("- ← builds [[Adrian]] (waga 1.00)"), "{comes}");
        assert!(f.read("vault/Adrian.md").contains("space: user"));
        // Nazwa ze znakami zakazanymi w plikach: bezpieczna nazwa pliku, w linku zostaje czytelna nazwa.
        let odd = f.read("vault/Co- -kość---patyk-.md");
        assert!(odd.contains("name: \"Co: \\\"kość\\\"/[patyk]\""), "{odd}");
        assert!(f.read("vault/Fido.md").contains("- likes → [[Co- -kość---patyk-|Co: \"kość\"/-patyk-]]"));
        assert!(!f.out.path().join("vault/ComesCore.md").exists(), "opis samego COMES nie jest eksportowany");
    }

    #[tokio::test]
    async fn spacelithium_export_writes_json_with_clusters_and_a_self_contained_viewer() {
        let mut f = fixture();
        f.ui.confirm = true;
        let done = f.call("graph_export_spacelithium", json!({"output_path": "eksport"})).await.unwrap();
        assert!(done.contains("5 węzłów, 3 krawędzi, 2 klastrów"), "{done}");
        let data: Value = serde_json::from_str(&f.read("eksport/spacelithium.json")).unwrap();
        assert_eq!((data["format"].as_str(), data["nodes"].as_array().unwrap().len()), (Some("spacelithium"), 5));
        let comes = data["nodes"].as_array().unwrap().iter().find(|n| n["name"] == "COMES").unwrap();
        assert_eq!((comes["degree"].as_u64(), comes["kind"].as_str(), comes["cluster"].as_u64()), (Some(2), Some("Project"), Some(0)));
        assert!(comes["updated_at"].as_i64().unwrap() > 1_700_000_000, "węzły niosą znaczniki czasu");
        let edge = &data["edges"][0];
        assert!(edge["relation"].is_string() && edge["weight"].as_f64() == Some(1.0) && edge["updated_at"].as_i64().unwrap() > 0);
        assert_eq!(data["clusters"], json!([{"id": 0, "label": "COMES", "size": 3}, {"id": 1, "label": "Fido", "size": 2}]));

        // Podgląd ma dane w środku i nie sięga po nic z sieci.
        let html = f.read("eksport/spacelithium.html");
        assert!(html.contains("const DATA = {") && html.contains("\"name\":\"COMES\"") && !html.contains("/*DATA*/"));
        assert!(!html.contains("http://") && !html.contains("https://") && !html.contains("<script src"), "bez zewnętrznych zasobów");

        // Sam JSON, pod wskazaną nazwą.
        f.call("graph_export_spacelithium", json!({"output_path": "graf.json", "html": false})).await.unwrap();
        assert!(f.out.path().join("graf.json").exists() && !f.out.path().join("graf.html").exists());
    }

    #[test]
    fn viewer_data_cannot_break_out_of_the_script_tag() {
        let html = SpacelithiumModule::viewer(&json!({"nodes": [{"name": "</script><script>alert(1)</script>"}], "edges": []}));
        assert_eq!(html.matches("</script>").count(), 1, "jedyny znacznik zamykający to ten z szablonu");
    }
}
