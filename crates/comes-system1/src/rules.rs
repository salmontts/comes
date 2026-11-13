//! Warstwa 0: heurystyki w czystym Rust. Działa zawsze, bez żadnego modelu.

use std::collections::BTreeMap;

use async_trait::async_trait;

use crate::{Answer, Decider, Question, Result};

/// Usuwa znaki sterujące i scala białe znaki. Wejście od użytkownika może
/// zawierać wklejone sekwencje terminala albo znaki niewidoczne.
pub fn sanitize(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Treść przygotowana raz dla wszystkich reguł.
#[derive(Clone, Debug)]
pub struct Input {
    /// Po sanitizacji, małymi literami.
    pub text: String,
    /// Słowa bez interpunkcji na brzegach.
    pub words: Vec<String>,
}

impl Input {
    pub fn new(raw: &str) -> Self {
        let text = sanitize(raw).to_lowercase();
        let words = text
            .split_whitespace()
            .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()).to_string())
            .filter(|w| !w.is_empty())
            .collect();
        Self { text, words }
    }

    /// Czy tekst zaczyna się od podanej frazy (całych słów).
    pub fn starts_with(&self, phrase: &str) -> bool {
        let phrase: Vec<&str> = phrase.split_whitespace().collect();
        self.words.len() >= phrase.len() && self.words.iter().zip(&phrase).all(|(w, p)| w == p)
    }

    pub fn has_word(&self, word: &str) -> bool {
        self.words.iter().any(|w| w == word)
    }

    /// Czy któreś słowo zaczyna się od podanego rdzenia (tolerancja odmiany).
    pub fn has_stem(&self, stem: &str) -> bool {
        self.words.iter().any(|w| w.starts_with(stem))
    }
}

type Test = Box<dyn Fn(&Input) -> bool + Send + Sync>;

/// Reguła: jeśli test przechodzi, odpowiedzią na pytanie jest `choice`.
pub struct Rule {
    pub question: String,
    pub choice: String,
    pub confidence: f32,
    test: Test,
}

impl Rule {
    pub fn new(
        question: &str,
        choice: &str,
        confidence: f32,
        test: impl Fn(&Input) -> bool + Send + Sync + 'static,
    ) -> Self {
        Self { question: question.into(), choice: choice.into(), confidence, test: Box::new(test) }
    }
}

/// Reguły są sprawdzane w kolejności dodania; dla każdego pytania wygrywa pierwsza pasująca.
#[derive(Default)]
pub struct RuleDecider {
    rules: Vec<Rule>,
}

impl RuleDecider {
    pub fn new(rules: Vec<Rule>) -> Self {
        Self { rules }
    }

    pub fn len(&self) -> usize {
        self.rules.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// Wersja synchroniczna, bez narzutu na runtime.
    pub fn decide_sync(&self, state: &str, questions: &[&Question]) -> BTreeMap<String, Answer> {
        let input = Input::new(state);
        let mut answers = BTreeMap::new();
        for question in questions {
            let hit = self
                .rules
                .iter()
                .find(|r| r.question == question.key && question.has_choice(&r.choice) && (r.test)(&input));
            if let Some(rule) = hit {
                answers.insert(
                    question.key.clone(),
                    Answer { choice: rule.choice.clone(), confidence: rule.confidence },
                );
            }
        }
        answers
    }
}

#[async_trait]
impl Decider for RuleDecider {
    fn name(&self) -> &str {
        "reguły"
    }

    async fn decide(&self, state: &str, questions: &[&Question]) -> Result<BTreeMap<String, Answer>> {
        Ok(self.decide_sync(state, questions))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_strips_control_chars_and_collapses_whitespace() {
        assert_eq!(sanitize("  a\tb\n\u{1b}[31mc \u{0}  d "), "a b [31mc d");
    }

    #[test]
    fn input_matches_whole_words_and_stems() {
        let input = Input::new("Zapamiętaj, że  używam Ollamy!");
        assert_eq!(input.words, ["zapamiętaj", "że", "używam", "ollamy"]);
        assert!(input.starts_with("zapamiętaj że"));
        assert!(!input.starts_with("zapam"));
        assert!(input.has_word("ollamy") && !input.has_word("ollama"));
        assert!(input.has_stem("ollam"));
    }

    #[test]
    fn first_matching_rule_wins_and_unknown_questions_are_skipped() {
        let rules = RuleDecider::new(vec![
            Rule::new("intent", "remember", 0.9, |i| i.starts_with("zapamiętaj")),
            Rule::new("intent", "ask", 0.8, |i| i.text.ends_with('?')),
            Rule::new("intent", "nieistniejąca", 1.0, |_| true),
        ]);
        let intent = Question::new("intent", "?", &[("ask", ""), ("remember", "")]);
        let other = Question::new("other", "?", &[("a", "")]);

        let answers = rules.decide_sync("Zapamiętaj: czy to działa?", &[&intent, &other]);
        assert_eq!(answers["intent"], Answer { choice: "remember".into(), confidence: 0.9 });
        assert!(!answers.contains_key("other"));
        // Reguła wskazująca odpowiedź spoza listy jest ignorowana.
        assert!(rules.decide_sync("zwykłe zdanie", &[&intent]).is_empty());
    }
}
