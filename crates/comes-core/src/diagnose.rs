//! `comes doctor`: sprawdza na prawdziwym modelu to, na czym opiera się rozmowa: zwykłą odpowiedź,
//! wywołanie narzędzia i powrót jego wyniku, strumień oraz tryb bez rozumowania (dla modelu pamięci).
//!
//! Do modelu trafiają wyłącznie zapytania próbne; nic z pamięci ani z rozmów.

use std::future::Future;
use std::time::{Duration, Instant};

use comes_llm::{ChatMessage, ChatRequest, ChatResponse, LlmError, Readiness, ToolDefinition, ToolResult};
use serde_json::json;

use crate::extract::json_object;
use crate::modules::clip;
use crate::session::readiness_text;
use crate::{Engine, Result};

/// Najdłużej tyle czekamy na jeden krok.
const STEP_TIMEOUT: Duration = Duration::from_secs(90);
const MAX_TOKENS: u32 = 2_000;

/// Wynik jednego sprawdzenia.
#[derive(Clone, Debug, PartialEq)]
pub struct Check {
    pub name: &'static str,
    pub ok: bool,
    pub detail: String,
    pub elapsed: Duration,
}

/// Wykonuje krok z limitem czasu. Błąd modelu i brak odpowiedzi stają się nieudanym sprawdzeniem.
async fn step<F>(name: &'static str, call: F, judge: impl FnOnce(&ChatResponse) -> std::result::Result<String, String>) -> (Check, Option<ChatResponse>)
where
    F: Future<Output = std::result::Result<ChatResponse, LlmError>>,
{
    let start = Instant::now();
    let (ok, detail, response) = match tokio::time::timeout(STEP_TIMEOUT, call).await {
        Err(_) => (false, format!("brak odpowiedzi w ciągu {} s", STEP_TIMEOUT.as_secs()), None),
        Ok(Err(e)) => (false, e.to_string(), None),
        Ok(Ok(response)) => match judge(&response) {
            Ok(detail) => (true, detail, Some(response)),
            Err(detail) => (false, detail, Some(response)),
        },
    };
    (Check { name, ok, detail, elapsed: start.elapsed() }, response)
}

impl Engine {
    /// Sprawdza model o podanym aliasie. Gdy model nie jest gotowy (brak klucza, Ollama nie działa),
    /// wynikiem jest samo to jedno sprawdzenie.
    pub async fn diagnose(&self, alias: &str) -> Result<Vec<Check>> {
        let start = Instant::now();
        let readiness = self.model_readiness(alias).await?;
        let ready = readiness == Readiness::Ready;
        let mut checks = vec![Check { name: "gotowość", ok: ready, detail: readiness_text(&readiness), elapsed: start.elapsed() }];
        if !ready {
            return Ok(checks);
        }
        let (alias, model, provider) = self.provider(Some(alias))?;
        self.log_outbound(json!({
            "alias": alias, "model": model.model, "cloud": model.provider.is_cloud(), "purpose": "doctor", "query": "zapytania próbne",
        }))?;
        let ask = |user: &str| ChatRequest { user: user.to_string(), max_tokens: MAX_TOKENS, ..Default::default() };

        let request = ask("Odpowiedz jednym słowem: OK");
        let (check, _) = step("odpowiedź", provider.complete(&request), |r| match r.text.trim() {
            "" => Err("model zwrócił pustą odpowiedź".into()),
            text => Ok(format!("„{}”", clip(text, 40))),
        })
        .await;
        checks.push(check);

        let ping = ToolDefinition {
            name: "ping".into(),
            description: "Narzędzie próbne. Zwraca potwierdzenie.".into(),
            parameters: json!({"type": "object", "properties": {"value": {"type": "string"}}, "required": ["value"]}),
        };
        let mut request = ChatRequest { tools: vec![ping], ..ask("Wywołaj narzędzie ping z argumentem value równym \"pong\".") };
        let (check, called) = step("wywołanie narzędzia", provider.complete(&request), |r| {
            match r.tool_calls.iter().find(|call| call.name == "ping") {
                Some(call) if call.arguments["value"] == "pong" => Ok("ping(value=\"pong\")".into()),
                Some(call) => Err(format!("narzędzie wywołane ze złymi argumentami: {}", clip(&call.arguments.to_string(), 80))),
                None => Err("model odpowiedział tekstem, zamiast wywołać narzędzie".into()),
            }
        })
        .await;
        let tool_ok = check.ok;
        checks.push(check);

        // Wynik narzędzia musi dać się odesłać w formacie tego dostawcy; tu wychodzą błędy w odtwarzaniu tury.
        if let Some(response) = called.filter(|_| tool_ok) {
            let results = response
                .tool_calls
                .iter()
                .map(|call| ToolResult { id: call.id.clone(), name: call.name.clone(), content: "pong odebrany".into(), is_error: false })
                .collect();
            request.followup = vec![ChatMessage::tool_use(&response), ChatMessage::tool_results(results)];
            let (check, _) = step("wynik narzędzia", provider.complete(&request), |r| match (r.text.trim(), r.tool_calls.is_empty()) {
                ("", true) => Err("po wyniku narzędzia model nic nie odpowiedział".into()),
                (_, false) => Ok("model wywołał narzędzie ponownie, ale przyjął wynik".into()),
                (text, true) => Ok(format!("„{}”", clip(text, 40))),
            })
            .await;
            checks.push(check);
        }

        let (pieces, mut incoming) = tokio::sync::mpsc::unbounded_channel::<String>();
        let request = ask("Policz od 1 do 5, każda liczba w nowej linii.");
        let (mut check, _) = step("strumień", provider.complete_stream(&request, pieces), |r| match r.text.trim() {
            "" => Err("strumień skończył się bez tekstu".into()),
            _ => Ok(String::new()),
        })
        .await;
        let mut count = 0;
        while incoming.try_recv().is_ok() {
            count += 1;
        }
        if check.ok {
            check.detail = match count {
                0 => "odpowiedź przyszła w całości (ten adapter nie strumieniuje)".into(),
                count => format!("fragmentów: {count}"),
            };
        }
        checks.push(check);

        let request = ChatRequest { system: Some("Zwracasz wyłącznie JSON, bez komentarza.".into()), quick: true, ..ask("Zwróć dokładnie: {\"ok\": true}") };
        let (check, _) = step("tryb bez rozumowania", provider.complete(&request), |r| match json_object(&r.text) {
            Some(value) if value["ok"] == true => Ok("poprawny JSON; tak pyta się model pamięci".into()),
            _ if r.text.trim().is_empty() => Err("pusta odpowiedź: model zużył limit na rozumowanie; nie nadaje się na model pamięci".into()),
            _ => Err(format!("zamiast JSON-u: „{}”", clip(r.text.trim(), 60))),
        })
        .await;
        checks.push(check);
        Ok(checks)
    }
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use comes_llm::{LlmProvider, TextSink, ToolCall};

    use super::*;
    use crate::DEFAULT_CONFIG;

    /// Model-atrapa z wybranymi usterkami.
    #[derive(Clone, Copy, Default)]
    struct Fake {
        ignores_tools: bool,
        thinks_forever: bool,
        fails: bool,
    }

    #[async_trait]
    impl LlmProvider for Fake {
        async fn complete(&self, request: &ChatRequest) -> comes_llm::Result<ChatResponse> {
            if self.fails {
                return Err(LlmError::Api { provider: "Atrapa", status: 401, message: "zły klucz".into() });
            }
            if request.quick {
                let text = if self.thinks_forever { "" } else { "{\"ok\": true}" };
                return Ok(ChatResponse { text: text.into(), ..Default::default() });
            }
            if !request.tools.is_empty() && request.followup.is_empty() && !self.ignores_tools {
                let call = ToolCall { id: "c1".into(), name: "ping".into(), arguments: json!({"value": "pong"}) };
                return Ok(ChatResponse { tool_calls: vec![call], ..Default::default() });
            }
            let text = if request.followup.is_empty() { "OK" } else { "Narzędzie odpowiedziało." };
            Ok(ChatResponse { text: text.into(), ..Default::default() })
        }

        async fn complete_stream(&self, request: &ChatRequest, text: TextSink) -> comes_llm::Result<ChatResponse> {
            for piece in ["1\n", "2\n", "3\n"] {
                let _ = text.send(piece.into());
            }
            self.complete(request).await
        }
    }

    /// Silnik z modelem, którego gotowość nie zależy od maszyny: chmurowy, z kluczem w `.env`.
    fn engine(fake: Fake) -> (tempfile::TempDir, Engine) {
        let dir = tempfile::tempdir().unwrap();
        let config = format!("{DEFAULT_CONFIG}\n[models.probny]\nprovider = \"anthropic\"\nmodel = \"m\"\napi_key_env = \"COMES_TEST_DOCTOR_KEY\"\n");
        std::fs::write(dir.path().join("config.toml"), config).unwrap();
        let mut engine = Engine::open(dir.path()).unwrap();
        engine.set_secret("COMES_TEST_DOCTOR_KEY", "x").unwrap();
        engine.set_provider_factory(Box::new(move |_, _| Ok(Box::new(fake))));
        (dir, engine)
    }

    fn summary(checks: &[Check]) -> Vec<(&'static str, bool)> {
        checks.iter().map(|c| (c.name, c.ok)).collect()
    }

    #[tokio::test]
    async fn healthy_model_passes_every_check() {
        let (dir, engine) = engine(Fake::default());
        let checks = engine.diagnose("probny").await.unwrap();
        assert_eq!(
            summary(&checks),
            [("gotowość", true), ("odpowiedź", true), ("wywołanie narzędzia", true), ("wynik narzędzia", true), ("strumień", true), ("tryb bez rozumowania", true)]
        );
        assert_eq!(checks[4].detail, "fragmentów: 3");
        // W dzienniku wysyłek zostaje ślad, bez treści z pamięci.
        let log = std::fs::read_to_string(dir.path().join("outbound.log")).unwrap();
        assert!(log.contains("\"purpose\":\"doctor\""), "{log}");
    }

    #[tokio::test]
    async fn each_kind_of_failure_is_named() {
        let (_dir, engine) = engine(Fake { ignores_tools: true, thinks_forever: true, ..Default::default() });
        let checks = engine.diagnose("probny").await.unwrap();
        assert_eq!(
            summary(&checks),
            [("gotowość", true), ("odpowiedź", true), ("wywołanie narzędzia", false), ("strumień", true), ("tryb bez rozumowania", false)],
            "bez wywołania narzędzia nie ma czego odsyłać, więc ten krok jest pomijany"
        );
        assert!(checks[2].detail.contains("zamiast wywołać narzędzie") && checks[4].detail.contains("nie nadaje się na model pamięci"));

        let (_dir, engine) = engine_failing();
        let checks = engine.diagnose("probny").await.unwrap();
        assert!(checks[1..].iter().all(|c| !c.ok && c.detail.contains("zły klucz")), "{checks:?}");

        // Model bez klucza: jedno sprawdzenie z powodem, bez żadnego zapytania.
        let checks = engine.diagnose("claude").await.unwrap();
        assert_eq!(summary(&checks), [("gotowość", false)]);
        assert!(checks[0].detail.contains("ANTHROPIC_API_KEY"));
        assert!(engine.diagnose("nie-ma").await.is_err());
    }

    fn engine_failing() -> (tempfile::TempDir, Engine) {
        engine(Fake { fails: true, ..Default::default() })
    }
}
