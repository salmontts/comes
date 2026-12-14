use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

pub type NodeId = i64;

/// Przestrzeń grafu: projekty, użytkownik albo opis samego COMES (ADR-010).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Space {
    Project,
    User,
    System,
}

impl Space {
    pub fn as_str(self) -> &'static str {
        match self {
            Space::Project => "project",
            Space::User => "user",
            Space::System => "system",
        }
    }
}

impl fmt::Display for Space {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Space {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "project" => Ok(Space::Project),
            "user" => Ok(Space::User),
            "system" => Ok(Space::System),
            other => Err(format!(
                "nieznana przestrzeń grafu: {other} (dozwolone: project, user, system)"
            )),
        }
    }
}

/// Węzeł jest unikalny w obrębie przestrzeni po nazwie (bez rozróżniania wielkości liter).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Node {
    pub id: NodeId,
    pub space: Space,
    pub kind: String,
    pub name: String,
    pub props: BTreeMap<String, String>,
    /// Czas utworzenia (sekundy od epoki Unix). Zero oznacza nieznany: węzeł sprzed wprowadzenia znaczników.
    #[serde(default)]
    pub created_at: i64,
    /// Czas ostatniej zmiany węzła, jego właściwości albo krawędzi.
    #[serde(default)]
    pub updated_at: i64,
}

/// Krawędź skierowana. Jest unikalna po trójce (from, relation, to).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Edge {
    pub from: NodeId,
    pub to: NodeId,
    pub relation: String,
    /// Siła powiązania w zakresie 0.0..=1.0.
    pub weight: f32,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
    /// Czas zastąpienia faktu przez nowszy (`0` oznacza fakt nadal aktualny).
    #[serde(default)]
    pub superseded_at: i64,
    /// Węzeł docelowy nowszego faktu o tym samym podmiocie i relacji, który zastąpił ten fakt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<NodeId>,
}

impl Edge {
    /// Czy fakt nadal obowiązuje (nie został zastąpiony nowszym ustaleniem).
    pub fn is_active(&self) -> bool {
        self.superseded_at == 0
    }

    /// Czy fakt obowiązywał w chwili `ts` (sekundy Unix): powstał nie później niż `ts`
    /// i nie był jeszcze wtedy zastąpiony.
    pub fn is_active_at(&self, ts: i64) -> bool {
        self.created_at <= ts && (self.superseded_at == 0 || self.superseded_at > ts)
    }
}

/// Bitemporalna migawka stanu wiedzy w chwili `at` (sekundy od epoki Unix).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GraphSnapshot {
    pub at: i64,
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
}

/// Różnica stanu wiedzy między dwiema chwilami `from_ts` i `to_ts` (`from_ts <= to_ts`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GraphDiff {
    pub from_ts: i64,
    pub to_ts: i64,
    /// Węzły utworzone w przedziale `(from_ts, to_ts]`.
    pub added_nodes: Vec<Node>,
    /// Fakty, które pojawiły się w `(from_ts, to_ts]` i nadal obowiązują w chwili `to_ts`.
    pub added_edges: Vec<Edge>,
    /// Fakty, które obowiązywały w `from_ts` (albo powstały po nim), lecz zostały zastąpione do `to_ts`.
    pub superseded_edges: Vec<Edge>,
}
