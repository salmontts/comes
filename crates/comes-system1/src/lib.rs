//! System 1: szybkie decyzje przed uruchomieniem dużego modelu (ADR-002).
//!
//! Crate nie wie nic o grafie ani o silniku. Zna tylko pytania zamknięte
//! ([`Question`]) i warstwy, które potrafią na nie odpowiadać ([`Decider`]).
//! Kaskada ([`cascade`]) pyta warstwy po kolei, od najtańszej, i nigdy nie
//! blokuje: awaria warstwy oznacza przejście do następnej albo wybór domyślny.

mod cascade;
mod http;
mod rules;
mod stats;

use std::collections::BTreeMap;

use async_trait::async_trait;

pub use cascade::{cascade, Decision, LayerReport, Outcome, DEFAULT_LAYER};
pub use http::HttpDecider;
pub use rules::{sanitize, Input, Rule, RuleDecider};
pub use stats::Latency;

#[derive(Debug, thiserror::Error)]
pub enum DeciderError {
    #[error("błąd połączenia z modelem decyzyjnym: {0}")]
    Http(#[from] reqwest::Error),
    #[error("model decyzyjny zwrócił błąd {status}: {message}")]
    Api { status: u16, message: String },
    #[error("nieoczekiwana odpowiedź modelu decyzyjnego: {0}")]
    Malformed(String),
}

pub type Result<T> = std::result::Result<T, DeciderError>;

/// Jedna z możliwych odpowiedzi na pytanie.
#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    pub key: String,
    /// Opis dla modelu decyzyjnego: kiedy wybrać tę odpowiedź.
    pub description: String,
}

/// Pytanie zamknięte: wybór jednej odpowiedzi z listy.
#[derive(Clone, Debug, PartialEq)]
pub struct Question {
    pub key: String,
    pub instructions: String,
    pub choices: Vec<Choice>,
    /// Odpowiedź przyjmowana, gdy żadna warstwa nie umie odpowiedzieć.
    pub default: String,
}

impl Question {
    /// `choices` to pary (klucz, opis). Pierwsza odpowiedź jest domyślna.
    pub fn new(key: &str, instructions: &str, choices: &[(&str, &str)]) -> Self {
        assert!(!choices.is_empty(), "pytanie musi mieć co najmniej jedną odpowiedź");
        Self {
            key: key.into(),
            instructions: instructions.into(),
            choices: choices
                .iter()
                .map(|(key, description)| Choice { key: (*key).into(), description: (*description).into() })
                .collect(),
            default: choices[0].0.into(),
        }
    }

    pub fn has_choice(&self, key: &str) -> bool {
        self.choices.iter().any(|c| c.key == key)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Answer {
    pub choice: String,
    /// Pewność od 0 do 1.
    pub confidence: f32,
}

/// Warstwa decyzyjna. Odpowiada na te pytania, na które umie; resztę pomija.
#[async_trait]
pub trait Decider: Send + Sync {
    fn name(&self) -> &str;

    /// `state` to oceniana treść. Wynik: klucz pytania → odpowiedź.
    async fn decide(&self, state: &str, questions: &[&Question]) -> Result<BTreeMap<String, Answer>>;
}
