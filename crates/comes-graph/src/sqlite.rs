use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use petgraph::stable_graph::{NodeIndex, StableDiGraph};
use petgraph::visit::{EdgeRef, IntoEdgeReferences};
use petgraph::Direction;
use rusqlite::{params, Connection};

use crate::model::{Edge, Node, NodeId, Space};
use crate::store::{GraphError, GraphStore, Result};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS nodes (
    id       INTEGER PRIMARY KEY,
    space    TEXT NOT NULL,
    kind     TEXT NOT NULL,
    name     TEXT NOT NULL,
    name_key TEXT NOT NULL,
    created_at INTEGER NOT NULL DEFAULT 0,
    updated_at INTEGER NOT NULL DEFAULT 0,
    UNIQUE (space, name_key)
);
CREATE TABLE IF NOT EXISTS node_props (
    node_id INTEGER NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    key     TEXT NOT NULL,
    value   TEXT NOT NULL,
    PRIMARY KEY (node_id, key)
);
CREATE TABLE IF NOT EXISTS edges (
    src           INTEGER NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    dst           INTEGER NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    relation      TEXT NOT NULL,
    weight        REAL NOT NULL,
    created_at    INTEGER NOT NULL DEFAULT 0,
    updated_at    INTEGER NOT NULL DEFAULT 0,
    superseded_at INTEGER NOT NULL DEFAULT 0,
    superseded_by INTEGER REFERENCES nodes(id) ON DELETE SET NULL,
    PRIMARY KEY (src, relation, dst)
);
CREATE INDEX IF NOT EXISTS edges_dst ON edges(dst);
CREATE VIRTUAL TABLE IF NOT EXISTS node_fts USING fts5(
    name, kind, props, relations,
    tokenize = 'unicode61 remove_diacritics 2'
);
";

/// Ocena węzła znalezionego przez indeks pełnotekstowy poza nazwą (właściwość, rodzaj, relacja).
const FTS_SCORE: f32 = 0.5;
const FTS_LIMIT: usize = 50;

/// Krawędź w grafie w pamięci.
#[derive(Clone, Debug)]
struct Link {
    relation: String,
    weight: f32,
    created_at: i64,
    updated_at: i64,
    superseded_at: i64,
    superseded_by: Option<NodeId>,
}

/// Bieżący czas w sekundach od epoki Unix.
pub fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Rodzaj nadawany węzłom, o których nic jeszcze nie wiadomo.
const GENERIC_KIND: &str = "Entity";

/// Graf w pamięci (`petgraph`) z zapisem każdej zmiany do SQLite.
/// Odczyty nie dotykają dysku.
pub struct SqliteGraph {
    conn: Connection,
    graph: StableDiGraph<Node, Link>,
    index: HashMap<NodeId, NodeIndex>,
    /// Indeks pełnotekstowy jest odbudowywany przy pierwszym szukaniu po zmianie grafu.
    fts_stale: std::cell::Cell<bool>,
    /// Zegar podstawiony w testach.
    fixed_now: Option<i64>,
}

impl SqliteGraph {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        Self::init(conn)
    }

    /// Graf bez pliku na dysku, do testów.
    pub fn in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.busy_timeout(std::time::Duration::from_secs(2))?;
        conn.execute_batch(SCHEMA)?;
        // Bazy sprzed znaczników czasu: dokładamy kolumny. Stare wiersze dostają zero, czyli „czas nieznany”.
        for table in ["nodes", "edges"] {
            let has_time = conn.prepare(&format!("SELECT 1 FROM pragma_table_info('{table}') WHERE name = 'created_at'"))?.exists([])?;
            if !has_time {
                conn.execute_batch(&format!(
                    "ALTER TABLE {table} ADD COLUMN created_at INTEGER NOT NULL DEFAULT 0;
                     ALTER TABLE {table} ADD COLUMN updated_at INTEGER NOT NULL DEFAULT 0;"
                ))?;
            }
        }
        // Historia faktów (supersedes). Każda kolumna sprawdzana osobno: przerwana migracja dokończy się przy następnym otwarciu.
        for (column, ddl) in [
            ("superseded_at", "superseded_at INTEGER NOT NULL DEFAULT 0"),
            ("superseded_by", "superseded_by INTEGER REFERENCES nodes(id) ON DELETE SET NULL"),
        ] {
            let present = conn.prepare(&format!("SELECT 1 FROM pragma_table_info('edges') WHERE name = '{column}'"))?.exists([])?;
            if !present {
                conn.execute_batch(&format!("ALTER TABLE edges ADD COLUMN {ddl};"))?;
            }
        }
        let mut this = Self {
            conn,
            graph: StableDiGraph::new(),
            index: HashMap::new(),
            fts_stale: std::cell::Cell::new(true),
            fixed_now: None,
        };
        this.load()?;
        Ok(this)
    }

    fn load(&mut self) -> Result<()> {
        let mut props: HashMap<NodeId, BTreeMap<String, String>> = HashMap::new();
        {
            let mut stmt = self.conn.prepare("SELECT node_id, key, value FROM node_props")?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, NodeId>(0)?, r.get(1)?, r.get(2)?)))?;
            for row in rows {
                let (id, key, value): (NodeId, String, String) = row?;
                props.entry(id).or_default().insert(key, value);
            }
        }
        {
            let mut stmt = self.conn.prepare("SELECT id, space, kind, name, created_at, updated_at FROM nodes")?;
            let rows = stmt.query_map([], |r| {
                Ok((r.get::<_, NodeId>(0)?, r.get::<_, String>(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
            })?;
            for row in rows {
                let (id, space, kind, name, created_at, updated_at): (NodeId, String, String, String, i64, i64) = row?;
                let space = space.parse::<Space>().map_err(GraphError::Invalid)?;
                let node = Node { id, space, kind, name, props: props.remove(&id).unwrap_or_default(), created_at, updated_at };
                let ix = self.graph.add_node(node);
                self.index.insert(id, ix);
            }
        }
        let mut stmt = self.conn.prepare(
            "SELECT src, dst, relation, weight, created_at, updated_at, superseded_at, superseded_by FROM edges",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, NodeId>(0)?,
                r.get::<_, NodeId>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, f64>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, i64>(6)?,
                r.get::<_, Option<NodeId>>(7)?,
            ))
        })?;
        for row in rows {
            let (src, dst, relation, weight, created_at, updated_at, superseded_at, superseded_by) = row?;
            if let (Some(&a), Some(&b)) = (self.index.get(&src), self.index.get(&dst)) {
                self.graph.add_edge(
                    a,
                    b,
                    Link { relation, weight: weight as f32, created_at, updated_at, superseded_at, superseded_by },
                );
            }
        }
        Ok(())
    }

    /// Przepisuje indeks pełnotekstowy z grafu w pamięci. Graf jest mały, więc to milisekundy.
    fn rebuild_fts(&self) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("DELETE FROM node_fts", [])?;
        {
            let mut insert = tx.prepare("INSERT INTO node_fts (rowid, name, kind, props, relations) VALUES (?1, ?2, ?3, ?4, ?5)")?;
            for ix in self.graph.node_indices() {
                let node = &self.graph[ix];
                let props: Vec<String> = node.props.iter().map(|(k, v)| format!("{k} {v}")).collect();
                let mut relations: Vec<String> = self
                    .graph
                    .edges_directed(ix, Direction::Outgoing)
                    .chain(self.graph.edges_directed(ix, Direction::Incoming))
                    .map(|e| e.weight().relation.replace('_', " "))
                    .collect();
                relations.sort();
                relations.dedup();
                insert.execute(params![node.id, node.name, node.kind, props.join(" "), relations.join(" ")])?;
            }
        }
        tx.commit()?;
        self.fts_stale.set(false);
        Ok(())
    }

    /// Węzły, w których którekolwiek słowo zapytania występuje w nazwie, rodzaju, właściwościach lub relacjach.
    fn fts_hits(&self, terms: &[String]) -> Result<Vec<NodeId>> {
        if self.fts_stale.get() {
            self.rebuild_fts()?;
        }
        let mut parts: Vec<String> = Vec::new();
        for term in terms {
            parts.push(format!("\"{term}\"*"));
            // Odmiana: dłuższe słowa szukamy też bez końcówki („projektu” → „projek…”).
            let chars = term.chars().count();
            if chars >= 5 {
                parts.push(format!("\"{}\"*", term.chars().take(chars - 2).collect::<String>()));
            }
        }
        let mut stmt = self.conn.prepare("SELECT rowid FROM node_fts WHERE node_fts MATCH ?1 ORDER BY rank LIMIT ?2")?;
        let rows = stmt.query_map(params![parts.join(" OR "), FTS_LIMIT as i64], |r| r.get::<_, NodeId>(0))?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    fn ix(&self, id: NodeId) -> Result<NodeIndex> {
        self.index.get(&id).copied().ok_or(GraphError::NodeNotFound(id))
    }

    fn edge_at(&self, e: petgraph::stable_graph::EdgeReference<'_, Link>) -> Edge {
        let link = e.weight();
        Edge {
            from: self.graph[e.source()].id,
            to: self.graph[e.target()].id,
            relation: link.relation.clone(),
            weight: link.weight,
            created_at: link.created_at,
            updated_at: link.updated_at,
            superseded_at: link.superseded_at,
            superseded_by: link.superseded_by,
        }
    }

    /// Podstawia zegar (testy). `None` przywraca prawdziwy czas.
    pub fn set_now(&mut self, now: Option<i64>) {
        self.fixed_now = now;
    }

    fn now(&self) -> i64 {
        self.fixed_now.unwrap_or_else(unix_now)
    }

    /// Zapisuje, że węzeł właśnie się zmienił.
    fn touch(&mut self, id: NodeId, now: i64) -> Result<()> {
        self.conn.execute("UPDATE nodes SET updated_at = ?1 WHERE id = ?2", params![now, id])?;
        let ix = self.ix(id)?;
        self.graph[ix].updated_at = now;
        Ok(())
    }
}

fn non_empty<'a>(what: &str, value: &'a str) -> Result<&'a str> {
    let value = value.trim();
    if value.is_empty() {
        return Err(GraphError::Invalid(format!("{what} nie może być puste")));
    }
    Ok(value)
}

impl GraphStore for SqliteGraph {
    fn upsert_node(&mut self, space: Space, kind: &str, name: &str) -> Result<NodeId> {
        self.fts_stale.set(true);
        let name = non_empty("nazwa węzła", name)?;
        let kind = if kind.trim().is_empty() { GENERIC_KIND } else { kind.trim() };

        if let Some(existing) = self.find_node(space, name)? {
            // Dokładniejszy rodzaj zastępuje ogólny, ale nigdy odwrotnie.
            if existing.kind == GENERIC_KIND && kind != GENERIC_KIND {
                self.conn.execute("UPDATE nodes SET kind = ?1 WHERE id = ?2", params![kind, existing.id])?;
                let ix = self.ix(existing.id)?;
                self.graph[ix].kind = kind.to_string();
                self.touch(existing.id, self.now())?;
            }
            return Ok(existing.id);
        }

        let now = self.now();
        self.conn.execute(
            "INSERT INTO nodes (space, kind, name, name_key, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
            params![space.as_str(), kind, name, name.to_lowercase(), now],
        )?;
        let id = self.conn.last_insert_rowid();
        let ix = self.graph.add_node(Node {
            id,
            space,
            kind: kind.to_string(),
            name: name.to_string(),
            props: BTreeMap::new(),
            created_at: now,
            updated_at: now,
        });
        self.index.insert(id, ix);
        Ok(id)
    }

    fn set_prop(&mut self, id: NodeId, key: &str, value: &str) -> Result<()> {
        self.fts_stale.set(true);
        let ix = self.ix(id)?;
        let key = non_empty("klucz właściwości", key)?;
        self.conn.execute(
            "INSERT INTO node_props (node_id, key, value) VALUES (?1, ?2, ?3)
             ON CONFLICT (node_id, key) DO UPDATE SET value = excluded.value",
            params![id, key, value],
        )?;
        let changed = self.graph[ix].props.insert(key.to_string(), value.to_string()).as_deref() != Some(value);
        if changed {
            self.touch(id, self.now())?;
        }
        Ok(())
    }

    fn upsert_edge(&mut self, from: NodeId, relation: &str, to: NodeId, weight: f32) -> Result<()> {
        self.fts_stale.set(true);
        let (a, b) = (self.ix(from)?, self.ix(to)?);
        let relation = non_empty("relacja", relation)?;
        if !weight.is_finite() {
            return Err(GraphError::Invalid("waga krawędzi musi być liczbą".into()));
        }
        let weight = weight.clamp(0.0, 1.0);
        let now = self.now();
        self.conn.execute(
            "INSERT INTO edges (src, dst, relation, weight, created_at, updated_at, superseded_at, superseded_by)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5, 0, NULL)
             ON CONFLICT (src, relation, dst) DO UPDATE SET
                 weight = excluded.weight,
                 updated_at = excluded.updated_at,
                 superseded_at = 0,
                 superseded_by = NULL",
            params![from, to, relation, weight as f64, now],
        )?;
        let existing = self
            .graph
            .edges_connecting(a, b)
            .find(|e| e.weight().relation == relation)
            .map(|e| e.id());
        match existing {
            Some(e) => {
                self.graph[e].weight = weight;
                self.graph[e].updated_at = now;
                self.graph[e].superseded_at = 0;
                self.graph[e].superseded_by = None;
            }
            None => {
                self.graph.add_edge(
                    a,
                    b,
                    Link {
                        relation: relation.to_string(),
                        weight,
                        created_at: now,
                        updated_at: now,
                        superseded_at: 0,
                        superseded_by: None,
                    },
                );
            }
        }
        // Nowy albo potwierdzony fakt odświeża oba końce: to po nich pamięć poznaje, co było niedawno.
        self.touch(from, now)?;
        if to != from {
            self.touch(to, now)?;
        }
        Ok(())
    }

    fn supersede_edge(&mut self, from: NodeId, relation: &str, old_to: NodeId, new_to: NodeId, weight: f32) -> Result<bool> {
        let (a, old_ix, _) = (self.ix(from)?, self.ix(old_to)?, self.ix(new_to)?);
        let relation_clean = non_empty("relacja", relation)?.to_string();
        self.upsert_edge(from, &relation_clean, new_to, weight)?;
        if old_to == new_to {
            return Ok(false);
        }
        let Some(old_edge) = self
            .graph
            .edges_connecting(a, old_ix)
            .find(|e| e.weight().relation == relation_clean)
            .map(|e| e.id())
        else {
            return Ok(false);
        };
        let was_active = self.graph[old_edge].superseded_at == 0;
        let now = self.now();
        self.conn.execute(
            "UPDATE edges SET superseded_at = ?1, superseded_by = ?2, updated_at = ?1
             WHERE src = ?3 AND relation = ?4 AND dst = ?5",
            params![now, new_to, from, relation_clean, old_to],
        )?;
        self.graph[old_edge].superseded_at = now;
        self.graph[old_edge].superseded_by = Some(new_to);
        self.graph[old_edge].updated_at = now;
        self.touch(old_to, now)?;
        Ok(was_active)
    }

    fn mark_superseded(&mut self, from: NodeId, relation: &str, to: NodeId, at: i64, by: Option<NodeId>) -> Result<()> {
        let (a, b) = (self.ix(from)?, self.ix(to)?);
        let Some(edge) = self.graph.edges_connecting(a, b).find(|e| e.weight().relation == relation).map(|e| e.id()) else {
            return Ok(());
        };
        self.conn.execute(
            "UPDATE edges SET superseded_at = ?1, superseded_by = ?2 WHERE src = ?3 AND relation = ?4 AND dst = ?5",
            params![at, by, from, relation, to],
        )?;
        self.graph[edge].superseded_at = at;
        self.graph[edge].superseded_by = by;
        Ok(())
    }

    fn node(&self, id: NodeId) -> Result<Option<Node>> {
        Ok(self.index.get(&id).map(|&ix| self.graph[ix].clone()))
    }

    fn find_node(&self, space: Space, name: &str) -> Result<Option<Node>> {
        let key = name.trim().to_lowercase();
        Ok(self
            .graph
            .node_weights()
            .find(|n| n.space == space && n.name.to_lowercase() == key)
            .cloned())
    }

    fn nodes(&self, space: Option<Space>) -> Result<Vec<Node>> {
        let mut out: Vec<Node> = self
            .graph
            .node_weights()
            .filter(|n| space.is_none_or(|s| n.space == s))
            .cloned()
            .collect();
        out.sort_by_key(|n| n.id);
        Ok(out)
    }

    fn edges(&self) -> Result<Vec<Edge>> {
        Ok(self.graph.edge_references().map(|e| self.edge_at(e)).collect())
    }

    fn incident_edges(&self, id: NodeId) -> Result<Vec<Edge>> {
        let ix = self.ix(id)?;
        let outgoing = self.graph.edges_directed(ix, Direction::Outgoing);
        // Pętla własna pojawia się w obu kierunkach, więc pomijamy ją w drugim przebiegu.
        let incoming = self
            .graph
            .edges_directed(ix, Direction::Incoming)
            .filter(|e| e.source() != e.target());
        Ok(outgoing.chain(incoming).map(|e| self.edge_at(e)).collect())
    }

    fn remove_node(&mut self, id: NodeId) -> Result<bool> {
        self.fts_stale.set(true);
        let Some(ix) = self.index.remove(&id) else {
            return Ok(false);
        };
        self.conn.execute("DELETE FROM nodes WHERE id = ?1", params![id])?;
        self.graph.remove_node(ix);
        for link in self.graph.edge_weights_mut() {
            if link.superseded_by == Some(id) {
                link.superseded_by = None;
            }
        }
        Ok(true)
    }

    fn remove_edge(&mut self, from: NodeId, relation: &str, to: NodeId) -> Result<bool> {
        self.fts_stale.set(true);
        let (a, b) = (self.ix(from)?, self.ix(to)?);
        let Some(edge) = self.graph.edges_connecting(a, b).find(|e| e.weight().relation == relation).map(|e| e.id()) else {
            return Ok(false);
        };
        self.conn.execute("DELETE FROM edges WHERE src = ?1 AND relation = ?2 AND dst = ?3", params![from, relation, to])?;
        self.graph.remove_edge(edge);
        // Wycofany fakt to też zmiana tego, co wiemy o obu końcach.
        let now = self.now();
        self.touch(from, now)?;
        if to != from {
            self.touch(to, now)?;
        }
        Ok(true)
    }

    fn rename_node(&mut self, id: NodeId, name: &str) -> Result<()> {
        self.fts_stale.set(true);
        let ix = self.ix(id)?;
        let name = non_empty("nazwa węzła", name)?;
        let space = self.graph[ix].space;
        if let Some(other) = self.find_node(space, name)?.filter(|other| other.id != id) {
            return Err(GraphError::Invalid(format!("węzeł \"{}\" już istnieje", other.name)));
        }
        self.conn.execute("UPDATE nodes SET name = ?1, name_key = ?2 WHERE id = ?3", params![name, name.to_lowercase(), id])?;
        self.graph[ix].name = name.to_string();
        self.touch(id, self.now())
    }

    /// Nazwy są oceniane dokładnie (z tolerancją odmiany); indeks pełnotekstowy dokłada węzły,
    /// w których słowo występuje we właściwościach, rodzaju albo relacjach.
    fn search(&self, query: &str) -> Result<Vec<(NodeId, f32)>> {
        let terms = crate::store::tokenize(query);
        if terms.is_empty() {
            return Ok(Vec::new());
        }
        let mut hits = crate::store::score_names(self.graph.node_weights(), &terms);
        for id in self.fts_hits(&terms)? {
            if !hits.iter().any(|(known, _)| *known == id) {
                hits.push((id, FTS_SCORE));
            }
        }
        Ok(hits)
    }

    fn clear_space(&mut self, space: Space) -> Result<()> {
        self.fts_stale.set(true);
        self.conn.execute("DELETE FROM nodes WHERE space = ?1", params![space.as_str()])?;
        let doomed: Vec<(NodeId, NodeIndex)> = self
            .graph
            .node_indices()
            .filter(|&ix| self.graph[ix].space == space)
            .map(|ix| (self.graph[ix].id, ix))
            .collect();
        for (id, ix) in doomed {
            self.graph.remove_node(ix);
            self.index.remove(&id);
            for link in self.graph.edge_weights_mut() {
                if link.superseded_by == Some(id) {
                    link.superseded_by = None;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upsert_node_is_idempotent_and_case_insensitive() {
        let mut g = SqliteGraph::in_memory().unwrap();
        let a = g.upsert_node(Space::Project, "Tech", "Rust").unwrap();
        let b = g.upsert_node(Space::Project, "Tech", "rust").unwrap();
        assert_eq!(a, b);
        assert_eq!(g.nodes(None).unwrap().len(), 1);
        // Ta sama nazwa w innej przestrzeni to inny węzeł.
        let c = g.upsert_node(Space::User, "Tech", "Rust").unwrap();
        assert_ne!(a, c);
    }

    #[test]
    fn specific_kind_replaces_generic_but_not_the_reverse() {
        let mut g = SqliteGraph::in_memory().unwrap();
        let id = g.upsert_node(Space::Project, "", "COMES").unwrap();
        assert_eq!(g.node(id).unwrap().unwrap().kind, "Entity");
        g.upsert_node(Space::Project, "Project", "COMES").unwrap();
        assert_eq!(g.node(id).unwrap().unwrap().kind, "Project");
        g.upsert_node(Space::Project, "", "COMES").unwrap();
        assert_eq!(g.node(id).unwrap().unwrap().kind, "Project");
    }

    #[test]
    fn upsert_edge_updates_weight_instead_of_duplicating() {
        let mut g = SqliteGraph::in_memory().unwrap();
        let a = g.upsert_node(Space::User, "User", "Adrian").unwrap();
        let b = g.upsert_node(Space::Project, "Tech", "Rust").unwrap();
        g.upsert_edge(a, "prefers", b, 0.5).unwrap();
        g.upsert_edge(a, "prefers", b, 0.9).unwrap();
        g.upsert_edge(a, "learns", b, 0.4).unwrap();
        let edges = g.edges().unwrap();
        assert_eq!(edges.len(), 2);
        let prefers = edges.iter().find(|e| e.relation == "prefers").unwrap();
        assert_eq!(prefers.weight, 0.9);
        assert_eq!(g.incident_edges(b).unwrap().len(), 2);
    }

    #[test]
    fn rejects_bad_input() {
        let mut g = SqliteGraph::in_memory().unwrap();
        assert!(g.upsert_node(Space::User, "User", "  ").is_err());
        let a = g.upsert_node(Space::User, "User", "Adrian").unwrap();
        assert!(matches!(g.upsert_edge(a, "knows", 999, 1.0), Err(GraphError::NodeNotFound(999))));
        assert!(g.upsert_edge(a, "", a, 1.0).is_err());
        assert!(g.upsert_edge(a, "x", a, f32::NAN).is_err());
    }

    #[test]
    fn data_survives_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("graph.db");
        {
            let mut g = SqliteGraph::open(&path).unwrap();
            let a = g.upsert_node(Space::User, "User", "Adrian").unwrap();
            let b = g.upsert_node(Space::Project, "Project", "COMES").unwrap();
            g.set_prop(b, "język", "Rust").unwrap();
            g.upsert_edge(a, "builds", b, 0.8).unwrap();
        }
        let g = SqliteGraph::open(&path).unwrap();
        assert_eq!(g.nodes(None).unwrap().len(), 2);
        let comes = g.find_node(Space::Project, "comes").unwrap().unwrap();
        assert_eq!(comes.props.get("język").map(String::as_str), Some("Rust"));
        let edges = g.edges().unwrap();
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].relation, "builds");
        assert_eq!(edges[0].weight, 0.8);
    }

    #[test]
    fn remove_node_and_clear_space_drop_edges_too() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("graph.db");
        let mut g = SqliteGraph::open(&path).unwrap();
        let a = g.upsert_node(Space::User, "User", "Adrian").unwrap();
        let b = g.upsert_node(Space::Project, "Tech", "Rust").unwrap();
        let s = g.upsert_node(Space::System, "Module", "ComesCore").unwrap();
        g.upsert_edge(a, "prefers", b, 1.0).unwrap();
        g.upsert_edge(s, "serves", a, 1.0).unwrap();

        g.clear_space(Space::System).unwrap();
        assert_eq!(g.edges().unwrap().len(), 1);
        assert!(g.remove_node(b).unwrap());
        assert!(!g.remove_node(b).unwrap());
        assert!(g.edges().unwrap().is_empty());

        drop(g);
        let g = SqliteGraph::open(&path).unwrap();
        assert_eq!(g.nodes(None).unwrap().len(), 1);
        assert!(g.edges().unwrap().is_empty());
    }

    #[test]
    fn full_text_search_reaches_props_kinds_relations_and_follows_changes() {
        let mut g = SqliteGraph::in_memory().unwrap();
        let adrian = g.upsert_node(Space::User, "User", "Adrian").unwrap();
        let wat = g.upsert_node(Space::Project, "University", "WAT").unwrap();
        let krakow = g.upsert_node(Space::Project, "City", "Kraków").unwrap();
        g.set_prop(wat, "miasto", "Warszawa").unwrap();
        g.upsert_edge(adrian, "studies_at", wat, 1.0).unwrap();
        let ids = |g: &SqliteGraph, query: &str| {
            let mut hits = g.search(query).unwrap();
            hits.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
            hits
        };

        // Nazwa: ocena dokładna, jak wcześniej.
        assert_eq!(ids(&g, "wat"), [(wat, 1.0)]);
        // Właściwość, rodzaj i relacja: znajdowane przez indeks, z niższą oceną.
        assert_eq!(ids(&g, "warszawa"), [(wat, FTS_SCORE)]);
        assert_eq!(ids(&g, "university"), [(wat, FTS_SCORE)]);
        assert_eq!(ids(&g, "studies"), [(adrian, FTS_SCORE), (wat, FTS_SCORE)]);
        // Brak polskich znaków i odmiana.
        assert_eq!(ids(&g, "krakow"), [(krakow, 0.6)]);
        assert_eq!(ids(&g, "w Warszawie"), [(wat, FTS_SCORE)]);
        assert!(ids(&g, "kubernetes").is_empty());
        assert!(ids(&g, "a \" OR * ( )").is_empty(), "znaki specjalne nie psują zapytania");

        // Indeks nadąża za zmianami grafu.
        g.remove_node(wat).unwrap();
        assert!(ids(&g, "warszawa").is_empty() && ids(&g, "studies").is_empty());
        let rust = g.upsert_node(Space::Project, "Tech", "Rust").unwrap();
        assert_eq!(ids(&g, "tech"), [(rust, FTS_SCORE)]);
    }

    #[test]
    fn nodes_and_edges_carry_creation_and_change_times() {
        let mut g = SqliteGraph::in_memory().unwrap();
        g.set_now(Some(1_000));
        let adrian = g.upsert_node(Space::User, "User", "Adrian").unwrap();
        let rust = g.upsert_node(Space::Project, "", "Rust").unwrap();
        g.set_now(Some(2_000));
        g.upsert_edge(adrian, "prefers", rust, 1.0).unwrap();
        let times = |g: &SqliteGraph, id| {
            let n = g.node(id).unwrap().unwrap();
            (n.created_at, n.updated_at)
        };
        assert_eq!((times(&g, adrian), times(&g, rust)), ((1_000, 2_000), (1_000, 2_000)), "nowy fakt odświeża oba końce");
        let edge = g.edges().unwrap().remove(0);
        assert_eq!((edge.created_at, edge.updated_at), (2_000, 2_000));

        g.set_now(Some(3_000));
        g.upsert_node(Space::User, "User", "Adrian").unwrap();
        assert_eq!(times(&g, adrian), (1_000, 2_000), "samo odczytanie istniejącego węzła go nie odświeża");
        g.set_prop(rust, "wersja", "1.99").unwrap();
        g.upsert_node(Space::Project, "Tech", "Rust").unwrap();
        g.upsert_edge(adrian, "prefers", rust, 0.5).unwrap();
        assert_eq!(times(&g, rust), (1_000, 3_000));
        let edge = g.edges().unwrap().remove(0);
        assert_eq!((edge.created_at, edge.updated_at, edge.weight), (2_000, 3_000, 0.5));
    }

    #[test]
    fn database_from_before_timestamps_is_migrated_without_losing_data() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("graph.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE nodes (id INTEGER PRIMARY KEY, space TEXT NOT NULL, kind TEXT NOT NULL, name TEXT NOT NULL,
                                     name_key TEXT NOT NULL, UNIQUE (space, name_key));
                 CREATE TABLE node_props (node_id INTEGER NOT NULL REFERENCES nodes(id) ON DELETE CASCADE, key TEXT NOT NULL,
                                          value TEXT NOT NULL, PRIMARY KEY (node_id, key));
                 CREATE TABLE edges (src INTEGER NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
                                     dst INTEGER NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
                                     relation TEXT NOT NULL, weight REAL NOT NULL, PRIMARY KEY (src, relation, dst));
                 INSERT INTO nodes VALUES (1, 'user', 'User', 'Adrian', 'adrian'), (2, 'project', 'Tech', 'Rust', 'rust');
                 INSERT INTO node_props VALUES (2, 'wersja', '1.99');
                 INSERT INTO edges VALUES (1, 2, 'prefers', 0.9);",
            )
            .unwrap();
        }
        for _ in 0..2 {
            // Drugie otwarcie sprawdza, że migracja nie próbuje dodać kolumn ponownie.
            let mut g = SqliteGraph::open(&path).unwrap();
            let rust = g.find_node(Space::Project, "rust").unwrap().unwrap();
            assert_eq!((rust.props["wersja"].as_str(), rust.created_at), ("1.99", 0), "stare wiersze mają czas nieznany");
            let edge = g.edges().unwrap().remove(0);
            assert_eq!((edge.relation.as_str(), edge.weight, edge.updated_at), ("prefers", 0.9, 0));
            g.set_now(Some(5_000));
            g.set_prop(rust.id, "wersja", "2.0").unwrap();
            assert_eq!(g.node(rust.id).unwrap().unwrap().updated_at, 5_000);
            g.set_prop(rust.id, "wersja", "1.99").unwrap();
        }
    }

    #[test]
    fn single_facts_can_be_retracted_and_nodes_renamed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("graph.db");
        let mut g = SqliteGraph::open(&path).unwrap();
        g.set_now(Some(1_000));
        let adrian = g.upsert_node(Space::User, "User", "Adrian").unwrap();
        let rust = g.upsert_node(Space::Project, "Tech", "Rust").unwrap();
        let zig = g.upsert_node(Space::Project, "Tech", "Zig").unwrap();
        g.upsert_edge(adrian, "prefers", rust, 1.0).unwrap();
        g.upsert_edge(adrian, "uses", rust, 1.0).unwrap();

        g.set_now(Some(2_000));
        assert!(g.remove_edge(adrian, "prefers", rust).unwrap());
        assert!(!g.remove_edge(adrian, "prefers", rust).unwrap(), "drugi raz nie ma czego usuwać");
        assert!(!g.remove_edge(adrian, "prefers", zig).unwrap());
        let relations: Vec<String> = g.edges().unwrap().into_iter().map(|e| e.relation).collect();
        assert_eq!(relations, ["uses"], "drugi fakt między tymi samymi węzłami zostaje");
        assert_eq!(g.node(rust).unwrap().unwrap().updated_at, 2_000);

        g.rename_node(rust, "Rust 2024").unwrap();
        assert!(g.find_node(Space::Project, "rust").unwrap().is_none());
        assert_eq!(g.search("2024").unwrap(), [(rust, 1.0)], "indeks szukania zna nową nazwę");
        assert!(g.rename_node(zig, "RUST 2024").is_err(), "nazwa zajęta przez inny węzeł");
        g.rename_node(zig, "ZIG").unwrap();

        // Zmiany są w bazie, nie tylko w pamięci.
        drop(g);
        let g = SqliteGraph::open(&path).unwrap();
        let rust = g.find_node(Space::Project, "Rust 2024").unwrap().unwrap();
        assert_eq!((rust.created_at, rust.updated_at), (1_000, 2_000));
        assert_eq!(g.edges().unwrap().len(), 1);
        assert_eq!(g.find_node(Space::Project, "zig").unwrap().unwrap().name, "ZIG");
    }

    #[test]
    fn supersede_edge_preserves_history_and_survives_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("graph.db");
        {
            let mut g = SqliteGraph::open(&path).unwrap();
            g.set_now(Some(1_000));
            let comes = g.upsert_node(Space::Project, "Project", "COMES").unwrap();
            let pg = g.upsert_node(Space::Project, "Tech", "Postgres").unwrap();
            let sqlite = g.upsert_node(Space::Project, "Tech", "SQLite").unwrap();
            g.upsert_edge(comes, "uses_database", pg, 1.0).unwrap();

            g.set_now(Some(2_500));
            assert!(g.supersede_edge(comes, "uses_database", pg, sqlite, 1.0).unwrap());
            assert!(!g.supersede_edge(comes, "uses_database", pg, sqlite, 1.0).unwrap(), "powtórzenie nie zastępuje już nieaktywnej krawędzi");

            let edges = g.edges().unwrap();
            assert_eq!(edges.len(), 2);
            let old = edges.iter().find(|e| e.to == pg).unwrap();
            let current = edges.iter().find(|e| e.to == sqlite).unwrap();
            assert!(!old.is_active());
            assert_eq!((old.created_at, old.superseded_at, old.superseded_by), (1_000, 2_500, Some(sqlite)));
            assert!(current.is_active());
            assert_eq!((current.created_at, current.superseded_at, current.superseded_by), (2_500, 0, None));
        }

        let mut g = SqliteGraph::open(&path).unwrap();
        let comes = g.find_node(Space::Project, "COMES").unwrap().unwrap().id;
        let pg = g.find_node(Space::Project, "Postgres").unwrap().unwrap().id;
        let sqlite = g.find_node(Space::Project, "SQLite").unwrap().unwrap().id;
        let old = g.edges().unwrap().into_iter().find(|e| e.to == pg).unwrap();
        assert_eq!((old.superseded_at, old.superseded_by), (2_500, Some(sqlite)));

        // Ponowne potwierdzenie starego faktu przywraca mu aktywność.
        g.set_now(Some(4_000));
        g.upsert_edge(comes, "uses_database", pg, 0.9).unwrap();
        let revived = g.edges().unwrap().into_iter().find(|e| e.to == pg).unwrap();
        assert!(revived.is_active() && revived.superseded_by.is_none());
    }

    #[test]
    fn interrupted_supersedes_migration_completes_on_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("graph.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE edges (src INTEGER NOT NULL, dst INTEGER NOT NULL, relation TEXT NOT NULL, weight REAL NOT NULL,
                     created_at INTEGER NOT NULL DEFAULT 0, updated_at INTEGER NOT NULL DEFAULT 0,
                     superseded_at INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (src, relation, dst));",
            )
            .unwrap();
        }
        let mut g = SqliteGraph::open(&path).unwrap();
        let a = g.upsert_node(Space::Project, "Project", "A").unwrap();
        let b = g.upsert_node(Space::Project, "Tech", "B").unwrap();
        let c = g.upsert_node(Space::Project, "Tech", "C").unwrap();
        g.upsert_edge(a, "uses", b, 1.0).unwrap();
        assert!(g.supersede_edge(a, "uses", b, c, 1.0).unwrap());
    }

    #[test]
    fn snapshot_at_and_diff_between_reconstruct_historical_knowledge() {
        let mut g = SqliteGraph::in_memory().unwrap();
        g.set_now(Some(1_000));
        let comes = g.upsert_node(Space::Project, "Project", "COMES").unwrap();
        let pg = g.upsert_node(Space::Project, "Tech", "Postgres").unwrap();
        g.upsert_edge(comes, "uses_database", pg, 1.0).unwrap();

        g.set_now(Some(2_000));
        let sqlite = g.upsert_node(Space::Project, "Tech", "SQLite").unwrap();
        assert!(g.supersede_edge(comes, "uses_database", pg, sqlite, 1.0).unwrap());

        g.set_now(Some(3_000));
        let seatbelt = g.upsert_node(Space::Project, "Tech", "Seatbelt").unwrap();
        g.upsert_edge(comes, "uses_sandbox", seatbelt, 1.0).unwrap();

        // Chwila 500: graf pusty.
        let s500 = g.snapshot_at(500).unwrap();
        assert!(s500.nodes.is_empty() && s500.edges.is_empty());

        // Chwila 1500: obowiązuje Postgres, SQLite i Seatbelt jeszcze nie istnieją.
        let s1500 = g.snapshot_at(1_500).unwrap();
        assert_eq!(s1500.nodes.len(), 2);
        assert_eq!(s1500.edges.len(), 1);
        assert_eq!(s1500.edges[0].to, pg);

        // Chwila 2500: Postgres zastąpiony przez SQLite, Seatbelt jeszcze w przyszłości.
        let s2500 = g.snapshot_at(2_500).unwrap();
        assert_eq!(s2500.nodes.len(), 3);
        assert_eq!(s2500.edges.len(), 1);
        assert_eq!(s2500.edges[0].to, sqlite);

        // Diff między 1500 a 3000: doszły węzły SQLite i Seatbelt, zastąpiono Postgres, doszły 2 aktywne krawędzie.
        let diff = g.diff_between(1_500, 3_000).unwrap();
        assert_eq!(diff.added_nodes.len(), 2);
        assert_eq!(diff.added_edges.len(), 2);
        assert_eq!(diff.superseded_edges.len(), 1);
        assert_eq!(diff.superseded_edges[0].to, pg);
    }
}
