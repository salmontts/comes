//! Wtyczka zewnętrzna: dowolny program w katalogu wtyczki, uruchamiany na czas jednego wywołania.
//!
//! Protokół: na standardowe wejście trafia `{"tool": "<nazwa>", "arguments": {...}}`,
//! wynikiem jest standardowe wyjście. Kod wyjścia inny niż zero oznacza błąd.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use comes_llm::ToolDefinition;
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;

use super::{clip, Ctx, Manifest, Module, ToolManifest, ToolOutcome};
use crate::session::SessionSink;
use crate::Engine;

/// Tyle znaków wyniku trafia do modelu.
const OUTPUT_CHARS: usize = 20_000;
/// Zmienne środowiskowe, które proces wtyczki dziedziczy. Reszta, w tym klucze API, do niego nie trafia.
const PASSED_ENV: [&str; 5] = ["PATH", "HOME", "LANG", "LC_ALL", "TMPDIR"];

pub struct ExternalModule {
    name: String,
    dir: PathBuf,
    command: String,
    args: Vec<String>,
    timeout: Duration,
    instructions: String,
    tools: Vec<ToolManifest>,
}

impl ExternalModule {
    pub fn new(manifest: &Manifest, dir: PathBuf) -> Self {
        Self {
            name: manifest.name.clone(),
            dir,
            command: manifest.command.clone().unwrap_or_default(),
            args: manifest.args.clone(),
            timeout: Duration::from_secs(manifest.timeout_s),
            instructions: if manifest.instructions.trim().is_empty() { manifest.description.clone() } else { manifest.instructions.clone() },
            tools: manifest.tools.clone(),
        }
    }

    /// Polecenie ze ścieżką (`./run`, `bin/tool`) jest względne wobec katalogu wtyczki; sama nazwa to program z `PATH`.
    fn program(&self) -> PathBuf {
        if self.command.contains('/') {
            self.dir.join(&self.command)
        } else {
            PathBuf::from(&self.command)
        }
    }
}

#[async_trait(?Send)]
impl Module for ExternalModule {
    fn name(&self) -> &str {
        &self.name
    }

    fn instructions(&self) -> String {
        self.instructions.clone()
    }

    fn tools(&self) -> Vec<ToolDefinition> {
        self.tools
            .iter()
            .map(|tool| ToolDefinition {
                name: tool.name.clone(),
                description: tool.description.clone(),
                parameters: json!({
                    "type": "object",
                    "properties": serde_json::to_value(&tool.parameters).unwrap_or_else(|_| json!({})),
                    "required": tool.required,
                }),
            })
            .collect()
    }

    fn status(&self, _engine: &Engine) -> String {
        "zewnętrzna".into()
    }

    async fn call(&self, _engine: &mut Engine, ui: &mut dyn SessionSink, _ctx: &Ctx, tool: &str, args: &Value) -> ToolOutcome {
        let manifest = self.tools.iter().find(|t| t.name == tool).ok_or_else(|| format!("wtyczka {} nie ma narzędzia \"{tool}\"", self.name))?;
        if manifest.confirm {
            let question = format!("Uruchomić {tool} z wtyczki \"{}\"? Argumenty: {}", self.name, clip(&args.to_string(), 300));
            if !ui.confirm(&question).await {
                return Err("Użytkownik nie zgodził się na uruchomienie.".into());
            }
        }
        let mut command = tokio::process::Command::new(self.program());
        command
            .args(&self.args)
            .current_dir(&self.dir)
            .env_clear()
            .env("COMES_PLUGIN_DIR", &self.dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // Po przekroczeniu limitu czasu proces nie zostaje w tle.
            .kill_on_drop(true);
        for name in PASSED_ENV {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        let mut child = command.spawn().map_err(|e| format!("nie udało się uruchomić wtyczki {} ({}): {e}", self.name, self.program().display()))?;
        let request = json!({"tool": tool, "arguments": args}).to_string();
        if let Some(mut stdin) = child.stdin.take() {
            // Wtyczka może nie czytać wejścia; to nie jest błąd.
            let _ = stdin.write_all(request.as_bytes()).await;
            let _ = stdin.write_all(b"\n").await;
            let _ = stdin.shutdown().await;
        }
        let output = match tokio::time::timeout(self.timeout, child.wait_with_output()).await {
            Ok(output) => output.map_err(|e| e.to_string())?,
            Err(_) => return Err(format!("wtyczka {} nie odpowiedziała w ciągu {} s", self.name, self.timeout.as_secs())),
        };
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if output.status.success() {
            return Ok(if stdout.is_empty() { "(wtyczka nie zwróciła tekstu)".into() } else { clip(&stdout, OUTPUT_CHARS) });
        }
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let detail = if stderr.is_empty() { stdout } else { stderr };
        let code = output.status.code().map_or("sygnałem".to_string(), |c| format!("kodem {c}"));
        Err(format!("wtyczka {} zakończyła się {code}: {}", self.name, clip(&detail, 2_000)))
    }
}
