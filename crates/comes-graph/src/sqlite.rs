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
    UNIQUE (space, name_key)
);
CREATE TABLE IF NOT EXISTS node_props (
    node_id INTEGER NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    key     TEXT NOT NULL,
    value   TEXT NOT NULL,
    PRIMARY KEY (node_id, key)
);
CREATE TABLE IF NOT EXISTS edges (
    src      INTEGER NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    dst      INTEGER NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    relation TEXT NOT NULL,
    weight   REAL NOT NULL,
    PRIMARY KEY (src, relation, dst)
);
CREATE INDEX IF NOT EXISTS edges_dst ON edges(dst);
";

/// Rodzaj nadawany węzłom, o których nic jeszcze nie wiadomo.
const GENERIC_KIND: &str = "Entity";

/// Graf w pamięci (`petgraph`) z zapisem każdej zmiany do SQLite.
/// Odczyty nie dotykają dysku.
pub struct SqliteGraph {
    conn: Connection,
    graph: StableDiGraph<Node, (String, f32)>,
    index: HashMap<NodeId, NodeIndex>,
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
        conn.execute_batch(SCHEMA)?;
        let mut this = Self {
            conn,
            graph: StableDiGraph::new(),
            index: HashMap::new(),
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
            let mut stmt = self.conn.prepare("SELECT id, space, kind, name FROM nodes")?;
            let rows = stmt.query_map([], |r| {
                Ok((r.get::<_, NodeId>(0)?, r.get::<_, String>(1)?, r.get(2)?, r.get(3)?))
            })?;
            for row in rows {
                let (id, space, kind, name): (NodeId, String, String, String) = row?;
                let space = space.parse::<Space>().map_err(GraphError::Invalid)?;
                let node = Node { id, space, kind, name, props: props.remove(&id).unwrap_or_default() };
                let ix = self.graph.add_node(node);
                self.index.insert(id, ix);
            }
        }
        let mut stmt = self.conn.prepare("SELECT src, dst, relation, weight FROM edges")?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get::<_, NodeId>(0)?, r.get::<_, NodeId>(1)?, r.get::<_, String>(2)?, r.get::<_, f64>(3)?))
        })?;
        for row in rows {
            let (src, dst, relation, weight) = row?;
            if let (Some(&a), Some(&b)) = (self.index.get(&src), self.index.get(&dst)) {
                self.graph.add_edge(a, b, (relation, weight as f32));
            }
        }
        Ok(())
    }

    fn ix(&self, id: NodeId) -> Result<NodeIndex> {
        self.index.get(&id).copied().ok_or(GraphError::NodeNotFound(id))
    }

    fn edge_at(&self, e: petgraph::stable_graph::EdgeReference<'_, (String, f32)>) -> Edge {
        Edge {
            from: self.graph[e.source()].id,
            to: self.graph[e.target()].id,
            relation: e.weight().0.clone(),
            weight: e.weight().1,
        }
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
        let name = non_empty("nazwa węzła", name)?;
        let kind = if kind.trim().is_empty() { GENERIC_KIND } else { kind.trim() };

        if let Some(existing) = self.find_node(space, name)? {
            // Dokładniejszy rodzaj zastępuje ogólny, ale nigdy odwrotnie.
            if existing.kind == GENERIC_KIND && kind != GENERIC_KIND {
                self.conn.execute("UPDATE nodes SET kind = ?1 WHERE id = ?2", params![kind, existing.id])?;
                let ix = self.ix(existing.id)?;
                self.graph[ix].kind = kind.to_string();
            }
            return Ok(existing.id);
        }

        self.conn.execute(
            "INSERT INTO nodes (space, kind, name, name_key) VALUES (?1, ?2, ?3, ?4)",
            params![space.as_str(), kind, name, name.to_lowercase()],
        )?;
        let id = self.conn.last_insert_rowid();
        let ix = self.graph.add_node(Node {
            id,
            space,
            kind: kind.to_string(),
            name: name.to_string(),
            props: BTreeMap::new(),
        });
        self.index.insert(id, ix);
        Ok(id)
    }

    fn set_prop(&mut self, id: NodeId, key: &str, value: &str) -> Result<()> {
        let ix = self.ix(id)?;
        let key = non_empty("klucz właściwości", key)?;
        self.conn.execute(
            "INSERT INTO node_props (node_id, key, value) VALUES (?1, ?2, ?3)
             ON CONFLICT (node_id, key) DO UPDATE SET value = excluded.value",
            params![id, key, value],
        )?;
        self.graph[ix].props.insert(key.to_string(), value.to_string());
        Ok(())
    }

    fn upsert_edge(&mut self, from: NodeId, relation: &str, to: NodeId, weight: f32) -> Result<()> {
        let (a, b) = (self.ix(from)?, self.ix(to)?);
        let relation = non_empty("relacja", relation)?;
        if !weight.is_finite() {
            return Err(GraphError::Invalid("waga krawędzi musi być liczbą".into()));
        }
        let weight = weight.clamp(0.0, 1.0);
        self.conn.execute(
            "INSERT INTO edges (src, dst, relation, weight) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (src, relation, dst) DO UPDATE SET weight = excluded.weight",
            params![from, to, relation, weight as f64],
        )?;
        let existing = self
            .graph
            .edges_connecting(a, b)
            .find(|e| e.weight().0 == relation)
            .map(|e| e.id());
        match existing {
            Some(e) => self.graph[e].1 = weight,
            None => {
                self.graph.add_edge(a, b, (relation.to_string(), weight));
            }
        }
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
        let Some(ix) = self.index.remove(&id) else {
            return Ok(false);
        };
        self.conn.execute("DELETE FROM nodes WHERE id = ?1", params![id])?;
        self.graph.remove_node(ix);
        Ok(true)
    }

    fn clear_space(&mut self, space: Space) -> Result<()> {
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
}
