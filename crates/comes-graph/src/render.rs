use std::collections::{HashMap, HashSet};

use crate::activation::Subgraph;
use crate::model::NodeId;

/// Zamienia podgraf na zwięzły tekst dla modelu.
///
/// Każdy fakt to jedna linia. Linie są dodawane od najistotniejszych, dopóki
/// mieszczą się w `max_chars`, więc model nigdy nie dostaje więcej, niż
/// pozwala budżet (lekcja z `HERMES_POSTMORTEM.md`).
pub fn render(sub: &Subgraph, max_chars: usize) -> String {
    let by_id: HashMap<NodeId, _> = sub.nodes.iter().map(|n| (n.node.id, &n.node)).collect();
    let label = |id: NodeId| {
        let n = by_id[&id];
        format!("{} ({})", n.name, n.kind)
    };

    let mut lines: Vec<String> = Vec::new();
    let mut mentioned: HashSet<NodeId> = HashSet::new();
    for e in &sub.edges {
        let suffix = if e.is_active() { "" } else { " [zastąpione]" };
        lines.push(format!("{} -[{}]-> {}{suffix}", label(e.from), e.relation, label(e.to)));
        mentioned.insert(e.from);
        mentioned.insert(e.to);
    }
    for n in &sub.nodes {
        let node = &n.node;
        if !node.props.is_empty() {
            let props: Vec<String> = node.props.iter().map(|(k, v)| format!("{k}={v}")).collect();
            lines.push(format!("{}: {}", label(node.id), props.join(", ")));
        } else if !mentioned.contains(&node.id) {
            lines.push(label(node.id));
        }
    }

    let mut out = String::new();
    for line in lines {
        let extra = line.chars().count() + usize::from(!out.is_empty());
        if out.chars().count() + extra > max_chars {
            break;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&line);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{activate, ActivationParams, GraphStore, Space, SqliteGraph};

    #[test]
    fn renders_facts_then_props_and_respects_budget() {
        let mut g = SqliteGraph::in_memory().unwrap();
        let adrian = g.upsert_node(Space::User, "User", "Adrian").unwrap();
        let comes = g.upsert_node(Space::Project, "Project", "COMES").unwrap();
        g.upsert_edge(adrian, "builds", comes, 1.0).unwrap();
        g.set_prop(comes, "język", "Rust").unwrap();
        let sub = activate(&g, "Adrian", &[], ActivationParams::default()).unwrap();

        let full = render(&sub, 1000);
        assert_eq!(full, "Adrian (User) -[builds]-> COMES (Project)\nCOMES (Project): język=Rust");

        let tight = render(&sub, 45);
        assert_eq!(tight, "Adrian (User) -[builds]-> COMES (Project)");
        assert_eq!(render(&sub, 10), "");
    }
}
