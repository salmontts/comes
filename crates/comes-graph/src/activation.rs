use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};

use crate::model::{Edge, Node, NodeId};
use crate::store::{GraphStore, Result};

/// Parametry rozchodzenia się aktywacji (ADR-003).
#[derive(Clone, Copy, Debug)]
pub struct ActivationParams {
    /// Mnożnik tłumienia na każdy skok.
    pub decay: f32,
    /// Poniżej tej aktywacji węzeł nie trafia do podgrafu.
    pub threshold: f32,
    pub max_hops: u8,
    pub max_nodes: usize,
}

impl Default for ActivationParams {
    fn default() -> Self {
        Self { decay: 0.5, threshold: 0.1, max_hops: 2, max_nodes: 12 }
    }
}

#[derive(Clone, Debug)]
pub struct Activated {
    pub node: Node,
    pub activation: f32,
    pub hops: u8,
}

/// Wycinek grafu istotny dla zapytania. Węzły są posortowane od najsilniej aktywowanych.
#[derive(Clone, Debug, Default)]
pub struct Subgraph {
    pub nodes: Vec<Activated>,
    pub edges: Vec<Edge>,
}

struct Visit {
    activation: f32,
    hops: u8,
    id: NodeId,
}

impl PartialEq for Visit {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}
impl Eq for Visit {}
impl PartialOrd for Visit {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Visit {
    fn cmp(&self, other: &Self) -> Ordering {
        self.activation
            .total_cmp(&other.activation)
            .then_with(|| other.id.cmp(&self.id))
    }
}

/// Wycina podgraf dla zapytania.
///
/// Węzły dopasowane do słów zapytania startują z aktywacją równą ocenie
/// dopasowania. `extra_seeds` pozwala dodać węzły zawsze istotne, np. węzeł
/// użytkownika. Aktywacja przechodzi po krawędziach w obu kierunkach
/// i na każdym skoku jest mnożona przez `waga × decay`. Węzeł zachowuje
/// najsilniejszą aktywację, jaka do niego dotarła.
pub fn activate(
    store: &dyn GraphStore,
    query: &str,
    extra_seeds: &[(NodeId, f32)],
    params: ActivationParams,
) -> Result<Subgraph> {
    let mut seeds = store.search(query)?;
    seeds.extend_from_slice(extra_seeds);
    activate_from(store, &seeds, params)
}

/// Jak [`activate`], ale z gotową listą węzłów startowych. Pozwala wywołującemu
/// samemu przefiltrować wyniki wyszukiwania.
pub fn activate_from(
    store: &dyn GraphStore,
    seeds: &[(NodeId, f32)],
    params: ActivationParams,
) -> Result<Subgraph> {
    let mut best: HashMap<NodeId, (f32, u8)> = HashMap::new();
    let mut heap = BinaryHeap::new();

    for &(id, activation) in seeds {
        let activation = activation.clamp(0.0, 1.0);
        if activation < params.threshold || store.node(id)?.is_none() {
            continue;
        }
        if best.get(&id).is_none_or(|&(a, _)| activation > a) {
            best.insert(id, (activation, 0));
            heap.push(Visit { activation, hops: 0, id });
        }
    }

    while let Some(Visit { activation, hops, id }) = heap.pop() {
        // Nieaktualny wpis: do węzła dotarła już silniejsza aktywacja.
        if best.get(&id).is_some_and(|&(a, _)| activation < a) {
            continue;
        }
        if hops >= params.max_hops {
            continue;
        }
        for edge in store.incident_edges(id)? {
            if !edge.is_active() {
                continue;
            }
            let neighbor = if edge.from == id { edge.to } else { edge.from };
            let next = activation * edge.weight.clamp(0.0, 1.0) * params.decay;
            if next < params.threshold {
                continue;
            }
            if best.get(&neighbor).is_none_or(|&(a, _)| next > a) {
                best.insert(neighbor, (next, hops + 1));
                heap.push(Visit { activation: next, hops: hops + 1, id: neighbor });
            }
        }
    }

    let mut ranked: Vec<(NodeId, f32, u8)> = best.into_iter().map(|(id, (a, h))| (id, a, h)).collect();
    ranked.sort_by(|x, y| y.1.total_cmp(&x.1).then_with(|| x.0.cmp(&y.0)));
    ranked.truncate(params.max_nodes);

    let mut nodes = Vec::with_capacity(ranked.len());
    for &(id, activation, hops) in &ranked {
        if let Some(node) = store.node(id)? {
            nodes.push(Activated { node, activation, hops });
        }
    }

    let selected: HashMap<NodeId, f32> = nodes.iter().map(|n| (n.node.id, n.activation)).collect();
    let mut edges: Vec<Edge> = Vec::new();
    for n in &nodes {
        for edge in store.incident_edges(n.node.id)? {
            // Każdą aktywną krawędź bierzemy raz, od strony jej początku.
            if edge.is_active() && edge.from == n.node.id && selected.contains_key(&edge.to) {
                edges.push(edge);
            }
        }
    }
    // Najpierw fakty o najsilniej aktywowanych węzłach.
    let strength = |e: &Edge| selected[&e.from].min(selected[&e.to]) * e.weight;
    edges.sort_by(|x, y| strength(y).total_cmp(&strength(x)).then_with(|| x.from.cmp(&y.from)));

    Ok(Subgraph { nodes, edges })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Space, SqliteGraph};

    /// Adrian -builds-> COMES -written_in-> Rust -has_crate-> petgraph -depends_on-> fixedbitset
    /// oraz niepowiązany węzeł Kawa.
    fn sample() -> (SqliteGraph, [NodeId; 6]) {
        let mut g = SqliteGraph::in_memory().unwrap();
        let adrian = g.upsert_node(Space::User, "User", "Adrian").unwrap();
        let comes = g.upsert_node(Space::Project, "Project", "COMES").unwrap();
        let rust = g.upsert_node(Space::Project, "Tech", "Rust").unwrap();
        let petgraph = g.upsert_node(Space::Project, "Crate", "petgraph").unwrap();
        let fixedbitset = g.upsert_node(Space::Project, "Crate", "fixedbitset").unwrap();
        let kawa = g.upsert_node(Space::User, "Thing", "Kawa").unwrap();
        g.upsert_edge(adrian, "builds", comes, 1.0).unwrap();
        g.upsert_edge(comes, "written_in", rust, 1.0).unwrap();
        g.upsert_edge(rust, "has_crate", petgraph, 1.0).unwrap();
        g.upsert_edge(petgraph, "depends_on", fixedbitset, 1.0).unwrap();
        (g, [adrian, comes, rust, petgraph, fixedbitset, kawa])
    }

    fn activation_of(sub: &Subgraph, id: NodeId) -> Option<f32> {
        sub.nodes.iter().find(|n| n.node.id == id).map(|n| n.activation)
    }

    #[test]
    fn activation_decays_per_hop_and_stops_at_max_hops() {
        let (g, [adrian, comes, rust, petgraph, _, kawa]) = sample();
        let sub = activate(&g, "Co buduje Adrian?", &[], ActivationParams::default()).unwrap();
        assert_eq!(activation_of(&sub, adrian), Some(1.0));
        assert_eq!(activation_of(&sub, comes), Some(0.5));
        assert_eq!(activation_of(&sub, rust), Some(0.25));
        // Trzeci skok przekracza max_hops = 2.
        assert_eq!(activation_of(&sub, petgraph), None);
        assert_eq!(activation_of(&sub, kawa), None);
        assert_eq!(sub.nodes[0].node.id, adrian);
        assert_eq!(sub.edges.len(), 2);
        assert_eq!(sub.edges[0].relation, "builds");
    }

    #[test]
    fn traverses_edges_against_their_direction() {
        let (g, [adrian, comes, rust, ..]) = sample();
        let sub = activate(&g, "rust", &[], ActivationParams::default()).unwrap();
        assert_eq!(activation_of(&sub, rust), Some(1.0));
        assert_eq!(activation_of(&sub, comes), Some(0.5));
        assert_eq!(activation_of(&sub, adrian), Some(0.25));
    }

    #[test]
    fn weak_edges_fall_below_threshold() {
        let (mut g, [adrian, _, _, _, _, kawa]) = sample();
        g.upsert_edge(adrian, "drinks", kawa, 0.1).unwrap();
        let sub = activate(&g, "Adrian", &[], ActivationParams::default()).unwrap();
        // 1.0 × 0.1 × 0.5 = 0.05, czyli poniżej progu 0.1.
        assert_eq!(activation_of(&sub, kawa), None);
    }

    #[test]
    fn keeps_strongest_path_and_respects_max_nodes() {
        let (mut g, [adrian, comes, rust, ..]) = sample();
        g.upsert_edge(adrian, "prefers", rust, 1.0).unwrap();
        let sub = activate(&g, "Adrian", &[], ActivationParams::default()).unwrap();
        // Bezpośrednia krawędź (0.5) wygrywa ze ścieżką przez COMES (0.25).
        assert_eq!(activation_of(&sub, rust), Some(0.5));

        let params = ActivationParams { max_nodes: 2, ..Default::default() };
        let sub = activate(&g, "Adrian", &[], params).unwrap();
        assert_eq!(sub.nodes.len(), 2);
        assert_eq!(sub.nodes[0].node.id, adrian);
        // Krawędzie tylko między wybranymi węzłami.
        assert!(sub.edges.iter().all(|e| [adrian, comes, rust].contains(&e.to)));
        assert_eq!(sub.edges.len(), 1);
    }

    #[test]
    fn extra_seeds_work_without_any_query_match() {
        let (g, [adrian, comes, ..]) = sample();
        let sub = activate(&g, "nad czym teraz pracuję?", &[(adrian, 0.6)], ActivationParams::default()).unwrap();
        assert_eq!(activation_of(&sub, adrian), Some(0.6));
        assert_eq!(activation_of(&sub, comes), Some(0.3));
        // Ziarno wskazujące na nieistniejący węzeł jest ignorowane.
        let sub = activate(&g, "xyz", &[(9999, 1.0)], ActivationParams::default()).unwrap();
        assert!(sub.nodes.is_empty());
    }

    #[test]
    fn superseded_edges_do_not_contaminate_active_subgraph() {
        let mut g = SqliteGraph::in_memory().unwrap();
        let comes = g.upsert_node(Space::Project, "Project", "COMES").unwrap();
        let utm = g.upsert_node(Space::Project, "Decision", "UTM VM").unwrap();
        let seatbelt = g.upsert_node(Space::Project, "Decision", "Seatbelt sandbox-exec").unwrap();
        g.upsert_edge(comes, "decided", utm, 1.0).unwrap();
        g.supersede_edge(comes, "decided", utm, seatbelt, 1.0).unwrap();

        let sub = activate(&g, "COMES", &[], ActivationParams::default()).unwrap();
        assert_eq!(activation_of(&sub, seatbelt), Some(0.5));
        assert_eq!(activation_of(&sub, utm), None, "zastąpiona decyzja nie wchodzi do bieżącego kontekstu");
        assert_eq!(sub.edges.len(), 1);
        assert_eq!(sub.edges[0].to, seatbelt);
    }
}
