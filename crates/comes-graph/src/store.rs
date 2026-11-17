use crate::model::{Edge, Node, NodeId, Space};

#[derive(Debug, thiserror::Error)]
pub enum GraphError {
    #[error("błąd SQLite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("węzeł {0} nie istnieje")]
    NodeNotFound(NodeId),
    #[error("{0}")]
    Invalid(String),
}

pub type Result<T> = std::result::Result<T, GraphError>;

/// Kontrakt magazynu grafu. Wszystko powyżej (aktywacja, core, CLI)
/// korzysta tylko z tych metod.
pub trait GraphStore {
    /// Zwraca istniejący węzeł o tej nazwie w przestrzeni albo tworzy nowy.
    fn upsert_node(&mut self, space: Space, kind: &str, name: &str) -> Result<NodeId>;

    fn set_prop(&mut self, id: NodeId, key: &str, value: &str) -> Result<()>;

    /// Tworzy krawędź albo aktualizuje wagę istniejącej.
    fn upsert_edge(&mut self, from: NodeId, relation: &str, to: NodeId, weight: f32) -> Result<()>;

    fn node(&self, id: NodeId) -> Result<Option<Node>>;

    fn find_node(&self, space: Space, name: &str) -> Result<Option<Node>>;

    fn nodes(&self, space: Option<Space>) -> Result<Vec<Node>>;

    fn edges(&self) -> Result<Vec<Edge>>;

    /// Krawędzie wchodzące i wychodzące z węzła.
    fn incident_edges(&self, id: NodeId) -> Result<Vec<Edge>>;

    /// Usuwa węzeł razem z jego krawędziami. Zwraca `false`, gdy go nie było.
    fn remove_node(&mut self, id: NodeId) -> Result<bool>;

    /// Usuwa jedną krawędź. Zwraca `false`, gdy jej nie było.
    fn remove_edge(&mut self, from: NodeId, relation: &str, to: NodeId) -> Result<bool>;

    /// Zmienia nazwę węzła. Błąd, gdy w tej samej przestrzeni jest już inny węzeł o tej nazwie.
    fn rename_node(&mut self, id: NodeId, name: &str) -> Result<()>;

    /// Usuwa całą przestrzeń. Służy do odtwarzania podgrafu `system` przy starcie.
    fn clear_space(&mut self, space: Space) -> Result<()>;

    /// Węzły pasujące do zapytania z oceną dopasowania 0.0..=1.0.
    /// Domyślnie przegląda wszystkie węzły; silnik z indeksem może to nadpisać.
    fn search(&self, query: &str) -> Result<Vec<(NodeId, f32)>> {
        let terms = tokenize(query);
        if terms.is_empty() {
            return Ok(Vec::new());
        }
        Ok(score_names(self.nodes(None)?.iter(), &terms))
    }
}

/// Ocenia węzły po nazwie: najlepsze dopasowanie słowa zapytania do słowa nazwy.
pub fn score_names<'a>(nodes: impl Iterator<Item = &'a Node>, terms: &[String]) -> Vec<(NodeId, f32)> {
    let mut hits = Vec::new();
    for node in nodes {
        let words = tokenize(&node.name);
        let score = terms.iter().flat_map(|t| words.iter().map(move |w| match_score(t, w))).fold(0.0_f32, f32::max);
        if score > 0.0 {
            hits.push((node.id, score));
        }
    }
    hits
}

/// Dzieli tekst na słowa pisane małymi literami, pomija słowa krótsze niż 3 znaki.
pub fn tokenize(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 3)
        .map(|w| w.to_lowercase())
        .collect()
}

/// Ocena dopasowania dwóch słów. Toleruje odmianę („Rusta” pasuje do „Rust”).
pub fn match_score(a: &str, b: &str) -> f32 {
    if a == b {
        return 1.0;
    }
    let (la, lb) = (a.chars().count(), b.chars().count());
    let common = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count();
    let (shorter, longer) = (la.min(lb), la.max(lb));
    if common == shorter && shorter >= 3 {
        // Jedno słowo jest początkiem drugiego. Im większa różnica długości, tym słabiej.
        return if longer - shorter <= 3 { 0.8 } else { 0.5 };
    }
    if common >= 4 && common * 10 >= longer * 6 {
        return 0.6;
    }
    0.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenize_skips_short_words_and_lowercases() {
        assert_eq!(tokenize("W czym pisze Adrian?"), vec!["czym", "pisze", "adrian"]);
    }

    #[test]
    fn match_score_handles_inflection() {
        assert_eq!(match_score("rust", "rust"), 1.0);
        assert_eq!(match_score("rusta", "rust"), 0.8);
        assert_eq!(match_score("projektu", "projekcie"), 0.6);
        assert_eq!(match_score("rust", "ruby"), 0.0);
        assert_eq!(match_score("graf", "sqlite"), 0.0);
    }
}
