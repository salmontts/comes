//! Router: co zrobić z luźnym tekstem użytkownika, zanim ruszy duży model.
//!
//! Tu są tylko pytania i reguły właściwe dla COMES. Mechanizm kaskady
//! pochodzi z `comes-system1`.

use std::time::Duration;

use comes_system1::{Outcome, Question, Rule, RuleDecider};

pub const Q_INTENT: &str = "intent";
pub const Q_MEMORY: &str = "memory";
pub const Q_DEPTH: &str = "depth";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Intent {
    Ask,
    Remember,
    Forget,
    Handoff,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Depth {
    Fast,
    Deep,
}

/// Decyzja routera dla jednego wejścia.
#[derive(Clone, Debug)]
pub struct Route {
    /// Wejście po sanitizacji.
    pub text: String,
    pub intent: Intent,
    /// Czy do modelu ma trafić wycinek grafu.
    pub needs_memory: bool,
    pub depth: Depth,
    /// Alias modelu z konfiguracji wybrany dla tej głębokości.
    pub model: String,
    /// Skąd wzięła się każda decyzja i ile trwały warstwy.
    pub outcome: Outcome,
    /// Cały czas routingu, razem z przeszukaniem grafu.
    pub elapsed: Duration,
}

pub fn questions() -> Vec<Question> {
    vec![
        Question::new(
            Q_INTENT,
            "Czego użytkownik oczekuje od asystenta?",
            &[
                ("ask", "Zadaje pytanie albo prosi o wykonanie pracy: odpowiedź, tekst, kod, analizę."),
                ("remember", "Podaje fakt o sobie lub projekcie i chce, żeby został zapamiętany."),
                ("forget", "Chce usunąć coś z pamięci asystenta."),
                ("handoff", "Chce przekazać zadanie do innego narzędzia lub modelu."),
            ],
        ),
        Question::new(
            Q_MEMORY,
            "Czy odpowiedź wymaga wiedzy o użytkowniku albo jego projektach?",
            &[
                ("graph", "Tak: dotyczy użytkownika, jego projektów, preferencji lub wcześniejszych ustaleń."),
                ("none", "Nie: powitanie, podziękowanie, rachunek albo wiedza ogólna."),
            ],
        ),
        Question::new(
            Q_DEPTH,
            "Ile rozumowania wymaga odpowiedź?",
            &[
                ("fast", "Krótka odpowiedź na proste pytanie."),
                ("deep", "Projektowanie, pisanie lub analiza kodu, porównania, wieloetapowe rozumowanie."),
            ],
        ),
    ]
}

const REMEMBER: &[&str] = &["zapamiętaj", "zapamietaj", "zanotuj", "zapisz że", "zapisz ze", "pamiętaj że", "pamietaj ze", "remember", "note that"];
const FORGET: &[&str] = &["zapomnij", "usuń z pamięci", "usun z pamieci", "forget"];
const HANDOFF: &[&str] = &["przekaż", "przekaz", "wyślij do", "wyslij do", "handoff", "hand off", "send to"];
const QUESTION_WORDS: &[&str] = &[
    "co", "jak", "kto", "gdzie", "kiedy", "dlaczego", "czemu", "czy", "ile", "jaki", "jaka", "jakie", "jakiego",
    "który", "która", "które", "what", "how", "why", "who", "where", "when", "which",
];
const SMALL_TALK: &[&str] = &[
    "cześć", "czesc", "hej", "hejka", "siema", "witaj", "dzięki", "dzieki", "dziękuję", "dziekuje", "ok", "okej",
    "super", "hello", "hi", "hey", "thanks", "thank", "you",
];
const FIRST_PERSON: &[&str] = &[
    "ja", "mnie", "mi", "mój", "moj", "moja", "moje", "mojego", "mojej", "moim", "moich", "mam", "używam", "uzywam",
    "lubię", "lubie", "wolę", "wole", "nasz", "nasze", "naszym", "my", "me", "mine", "our",
];
const DEEP_STEMS: &[&str] = &[
    "zaprojekt", "zaimplement", "zrefaktor", "przeanaliz", "porówn", "porown", "architekt", "udowodn", "zoptymaliz",
    "zdebug", "design", "implement", "refactor", "analy", "compar", "prove", "optimi", "debug",
];
/// Powyżej tej długości wejście traktujemy jako wymagające mocniejszego modelu.
const LONG_INPUT_WORDS: usize = 60;
const SHORT_INPUT_WORDS: usize = 12;

/// Warstwa 0 dla COMES. Reguły łapią oczywiste przypadki; resztę zostawiają dalszym warstwom.
pub fn default_rules() -> RuleDecider {
    let starts = |phrases: &'static [&'static str]| move |i: &comes_system1::Input| phrases.iter().any(|p| i.starts_with(p));
    RuleDecider::new(vec![
        Rule::new(Q_INTENT, "remember", 0.95, starts(REMEMBER)),
        Rule::new(Q_INTENT, "forget", 0.95, starts(FORGET)),
        Rule::new(Q_INTENT, "handoff", 0.9, starts(HANDOFF)),
        Rule::new(Q_INTENT, "ask", 0.9, |i| {
            i.text.ends_with('?') || i.words.first().is_some_and(|w| QUESTION_WORDS.contains(&w.as_str()))
        }),
        Rule::new(Q_MEMORY, "none", 0.95, |i| {
            !i.words.is_empty() && i.words.len() <= 3 && i.words.iter().all(|w| SMALL_TALK.contains(&w.as_str()))
        }),
        Rule::new(Q_MEMORY, "none", 0.95, |i| {
            i.text.chars().any(|c| c.is_ascii_digit())
                && i.text.chars().all(|c| c.is_ascii_digit() || " +-*/().,=?^%".contains(c))
        }),
        Rule::new(Q_MEMORY, "graph", 0.85, |i| FIRST_PERSON.iter().any(|w| i.has_word(w))),
        Rule::new(Q_DEPTH, "deep", 0.85, |i| {
            i.words.len() > LONG_INPUT_WORDS || i.text.contains("```") || DEEP_STEMS.iter().any(|s| i.has_stem(s))
        }),
        Rule::new(Q_DEPTH, "fast", 0.8, |i| i.words.len() <= SHORT_INPUT_WORDS),
    ])
}

pub(crate) fn intent_from(choice: &str) -> Intent {
    match choice {
        "remember" => Intent::Remember,
        "forget" => Intent::Forget,
        "handoff" => Intent::Handoff,
        _ => Intent::Ask,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decide(text: &str) -> (Option<String>, Option<String>, Option<String>) {
        let questions = questions();
        let refs: Vec<&Question> = questions.iter().collect();
        let mut answers = default_rules().decide_sync(text, &refs);
        let mut take = |k: &str| answers.remove(k).map(|a| a.choice);
        (take(Q_INTENT), take(Q_MEMORY), take(Q_DEPTH))
    }

    #[test]
    fn rules_catch_obvious_cases_in_polish_and_english() {
        let s = |v: &str| Some(v.to_string());
        assert_eq!(decide("Zapamiętaj, że lokalnie używam Ollamy"), (s("remember"), s("graph"), s("fast")));
        assert_eq!(decide("zapomnij o Kawie").0, s("forget"));
        assert_eq!(decide("Przekaż do claude: dodaj eksport do Obsidiana").0, s("handoff"));
        assert_eq!(decide("Jakiego narzędzia używam lokalnie?"), (s("ask"), s("graph"), s("fast")));
        assert_eq!(decide("What is a monad?"), (s("ask"), None, s("fast")));
        assert_eq!(decide("dzięki!"), (None, s("none"), s("fast")));
        assert_eq!(decide("2 + 2 * 7 = ?"), (s("ask"), s("none"), s("fast")));
        assert_eq!(decide("Zaprojektuj architekturę gniazda IPC").2, s("deep"));
        assert_eq!(decide("Porównaj petgraph z SurrealDB?").2, s("deep"));
    }

    #[test]
    fn rules_stay_silent_when_unsure() {
        // Zdanie oznajmujące bez słów kluczowych: reguły nie zgadują intencji ani pamięci.
        let (intent, memory, _) = decide("Rust ma dobry system typów i szybki kompilator przyrostowy");
        assert_eq!((intent, memory), (None, None));
        // Słowo kluczowe w środku zdania nie jest poleceniem.
        assert_eq!(decide("Czy warto zapamiętaj robić ręcznie?").0, Some("ask".to_string()));
    }
}
