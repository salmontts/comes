use std::time::{Duration, Instant};

use crate::{Answer, Decider, Question};

/// Nazwa „warstwy” w decyzji, gdy żadna warstwa nie odpowiedziała.
pub const DEFAULT_LAYER: &str = "domyślna";

#[derive(Clone, Debug, PartialEq)]
pub struct Decision {
    pub question: String,
    pub choice: String,
    pub confidence: f32,
    /// Warstwa, która dała tę odpowiedź.
    pub layer: String,
}

#[derive(Clone, Debug)]
pub struct LayerReport {
    pub name: String,
    /// Ile pytań dostała ta warstwa.
    pub asked: usize,
    pub elapsed: Duration,
    /// Błąd warstwy. Kaskada idzie wtedy dalej bez niej.
    pub error: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Outcome {
    /// Po jednej decyzji na pytanie, w kolejności pytań.
    pub decisions: Vec<Decision>,
    pub layers: Vec<LayerReport>,
}

impl Outcome {
    pub fn choice(&self, question: &str) -> Option<&str> {
        self.decisions.iter().find(|d| d.question == question).map(|d| d.choice.as_str())
    }

    pub fn elapsed(&self) -> Duration {
        self.layers.iter().map(|l| l.elapsed).sum()
    }
}

/// Pyta warstwy po kolei. Kolejna warstwa dostaje tylko pytania, na które
/// dotąd nie ma odpowiedzi o pewności co najmniej `threshold`. Gdy nikt nie
/// jest pewny, zostaje najlepsza z niepewnych odpowiedzi albo domyślna.
pub async fn cascade(
    layers: &[&dyn Decider],
    state: &str,
    questions: &[Question],
    threshold: f32,
) -> Outcome {
    let mut best: Vec<Option<(Answer, String)>> = vec![None; questions.len()];
    let mut reports = Vec::new();

    for layer in layers {
        let pending: Vec<usize> = (0..questions.len())
            .filter(|&i| best[i].as_ref().is_none_or(|(a, _)| a.confidence < threshold))
            .collect();
        if pending.is_empty() {
            break;
        }
        let asked: Vec<&Question> = pending.iter().map(|&i| &questions[i]).collect();
        let start = Instant::now();
        let result = layer.decide(state, &asked).await;
        let elapsed = start.elapsed();

        let error = match result {
            Ok(mut answers) => {
                for &i in &pending {
                    let Some(answer) = answers.remove(&questions[i].key) else { continue };
                    let valid = questions[i].has_choice(&answer.choice) && answer.confidence.is_finite();
                    let better = best[i].as_ref().is_none_or(|(a, _)| answer.confidence > a.confidence);
                    if valid && better {
                        best[i] = Some((answer, layer.name().to_string()));
                    }
                }
                None
            }
            Err(e) => Some(e.to_string()),
        };
        reports.push(LayerReport { name: layer.name().to_string(), asked: asked.len(), elapsed, error });
    }

    let decisions = questions
        .iter()
        .zip(best)
        .map(|(question, best)| match best {
            Some((answer, layer)) => Decision {
                question: question.key.clone(),
                choice: answer.choice,
                confidence: answer.confidence.clamp(0.0, 1.0),
                layer,
            },
            None => Decision {
                question: question.key.clone(),
                choice: question.default.clone(),
                confidence: 0.0,
                layer: DEFAULT_LAYER.to_string(),
            },
        })
        .collect();
    Outcome { decisions, layers: reports }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    use async_trait::async_trait;

    use super::*;
    use crate::{DeciderError, Result};

    /// Warstwa-atrapa: stałe odpowiedzi albo błąd; pamięta, o co ją pytano.
    struct Fake {
        name: &'static str,
        answers: Vec<(&'static str, &'static str, f32)>,
        fail: bool,
        seen: Mutex<Vec<Vec<String>>>,
    }

    impl Fake {
        fn new(name: &'static str, answers: &[(&'static str, &'static str, f32)]) -> Self {
            Self { name, answers: answers.to_vec(), fail: false, seen: Mutex::new(Vec::new()) }
        }
        fn failing(name: &'static str) -> Self {
            Self { fail: true, ..Self::new(name, &[]) }
        }
        fn seen(&self) -> Vec<Vec<String>> {
            self.seen.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl Decider for Fake {
        fn name(&self) -> &str {
            self.name
        }
        async fn decide(&self, _: &str, questions: &[&Question]) -> Result<BTreeMap<String, Answer>> {
            self.seen.lock().unwrap().push(questions.iter().map(|q| q.key.clone()).collect());
            if self.fail {
                return Err(DeciderError::Malformed("padło".into()));
            }
            Ok(self
                .answers
                .iter()
                .map(|(q, c, p)| ((*q).to_string(), Answer { choice: (*c).to_string(), confidence: *p }))
                .collect())
        }
    }

    fn questions() -> Vec<Question> {
        vec![
            Question::new("intent", "?", &[("ask", ""), ("remember", "")]),
            Question::new("depth", "?", &[("fast", ""), ("deep", "")]),
        ]
    }

    #[tokio::test]
    async fn later_layers_get_only_unsettled_questions() {
        let rules = Fake::new("reguły", &[("intent", "remember", 0.95), ("depth", "fast", 0.4)]);
        let model = Fake::new("model", &[("depth", "deep", 0.9)]);
        let unused = Fake::new("trzecia", &[]);

        let outcome = cascade(&[&rules, &model, &unused], "x", &questions(), 0.7).await;
        assert_eq!(outcome.choice("intent"), Some("remember"));
        assert_eq!(outcome.choice("depth"), Some("deep"));
        assert_eq!(outcome.decisions[1].layer, "model");
        assert_eq!(model.seen(), [["depth"]]);
        // Wszystko rozstrzygnięte, więc trzecia warstwa nie jest wołana.
        assert!(unused.seen().is_empty());
        assert_eq!(outcome.layers.len(), 2);
    }

    #[tokio::test]
    async fn failing_layer_degrades_instead_of_blocking() {
        let rules = Fake::new("reguły", &[("depth", "deep", 0.4)]);
        let model = Fake::failing("model");

        let outcome = cascade(&[&rules, &model], "x", &questions(), 0.7).await;
        // Niepewna odpowiedź reguł zostaje; pytanie bez odpowiedzi dostaje domyślną.
        assert_eq!(outcome.decisions[1], Decision {
            question: "depth".into(), choice: "deep".into(), confidence: 0.4, layer: "reguły".into(),
        });
        assert_eq!(outcome.decisions[0].choice, "ask");
        assert_eq!(outcome.decisions[0].layer, DEFAULT_LAYER);
        assert!(outcome.layers[1].error.as_deref().unwrap().contains("padło"));
    }

    #[tokio::test]
    async fn answers_outside_the_choice_list_are_ignored() {
        let model = Fake::new("model", &[("intent", "hack", 0.99), ("depth", "deep", f32::NAN)]);
        let outcome = cascade(&[&model], "x", &questions(), 0.7).await;
        assert!(outcome.decisions.iter().all(|d| d.layer == DEFAULT_LAYER));
    }
}
