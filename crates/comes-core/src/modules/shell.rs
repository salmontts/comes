//! Powłoka: uruchamianie poleceń za zgodą użytkownika, w piaskownicy macOS (Seatbelt).
//!
//! Zasady:
//! - każde polecenie wymaga zgody użytkownika, który widzi je w całości przed uruchomieniem,
//! - na macOS polecenie biegnie pod `sandbox-exec`: zapis tylko w katalogu roboczym i w katalogach
//!   tymczasowych, bez dostępu do kluczy (`~/.ssh`, `~/.aws`, pęk kluczy, pliki `.env`) i do katalogu
//!   danych COMES, a sieć jest domyślnie wyłączona,
//! - zmienne środowiskowe wyglądające na sekrety (`*KEY*`, `*TOKEN*`, `*SECRET*`...) nie trafiają do polecenia,
//! - polecenie, które przekroczy limit czasu, jest zabijane razem z procesami, które uruchomiło.
//!
//! Piaskownica ogranicza szkody po pomyłce modelu, ale nie zastępuje zgody: odczyt zwykłych plików
//! poza katalogiem roboczym jest dozwolony, bo bez niego nie działają kompilatory ani `git`.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use comes_llm::ToolDefinition;
use serde_json::{json, Value};

use super::filesystem::resolve_path;
use super::{arg, number, required, tool, Ctx, Env, Module, ToolOutcome};
use crate::session::SessionSink;
use crate::Engine;

const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";
const DEFAULT_TIMEOUT_S: u64 = 120;
const MAX_TIMEOUT_S: u64 = 1800;
/// Ile znaków wyjścia polecenia trafia do modelu. Z długiego wyjścia zostaje początek i koniec.
const OUTPUT_CHARS: usize = 16_000;
const OUTPUT_HEAD: usize = 3_000;
/// Fragmenty nazw zmiennych, których polecenie nie dostaje.
const SECRET_VARS: [&str; 7] = ["KEY", "TOKEN", "SECRET", "PASSWORD", "PASSWD", "CREDENTIAL", "AUTH"];
/// Katalogi w katalogu domowym, których polecenie nie czyta ani nie zapisuje.
const SECRET_DIRS: [&str; 8] = [".ssh", ".gnupg", ".aws", ".kube", ".docker", ".config/gh", "Library/Keychains", ".password-store"];

pub struct ShellModule {
    root: PathBuf,
    /// Katalog danych COMES: klucze API, zatwierdzenia wtyczek, pamięć.
    home: Option<PathBuf>,
    sandbox: bool,
    network: bool,
    timeout_s: u64,
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Tekst w cudzysłowie w języku profili Seatbelt.
fn sbpl_string(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{text}\"")
}

/// Zostawia początek i koniec długiego tekstu. Koniec jest ważniejszy: tam są błędy kompilacji.
fn clip_middle(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_string();
    }
    let head: String = text.chars().take(OUTPUT_HEAD).collect();
    let tail: String = text.chars().skip(count - (max - OUTPUT_HEAD)).collect();
    format!("{head}\n[… pominięto {} znaków …]\n{tail}", count - max)
}

impl ShellModule {
    pub fn new(env: &Env, config: &toml::Table) -> Self {
        let flag = |key: &str, default: bool| config.get(key).and_then(|v| v.as_bool()).unwrap_or(default);
        let timeout_s = config
            .get("timeout_s")
            .and_then(|v| v.as_integer())
            .map(|t| (t.max(1) as u64).min(MAX_TIMEOUT_S))
            .unwrap_or(DEFAULT_TIMEOUT_S);
        Self {
            root: canonical(&env.cwd),
            home: env.home.as_deref().map(canonical),
            sandbox: flag("sandbox", true),
            network: flag("network", false),
            timeout_s,
        }
    }

    /// Profil Seatbelt dla polecenia uruchamianego w `cwd`. W profilach Seatbelt wygrywa ostatnia pasująca reguła.
    fn profile(&self) -> String {
        let user_home = std::env::var_os("HOME").map(PathBuf::from).map(|h| canonical(&h));
        let mut rules = vec![
            "(version 1)".to_string(),
            "(allow default)".to_string(),
            "(deny file-write*)".to_string(),
            format!(
                "(allow file-write* (subpath {}) (subpath \"/private/tmp\") (subpath \"/private/var/folders\") (subpath \"/dev\"))",
                sbpl_string(&self.root)
            ),
        ];
        let mut secret = Vec::new();
        if let Some(home) = &user_home {
            secret.extend(SECRET_DIRS.iter().map(|dir| format!("(subpath {})", sbpl_string(&home.join(dir)))));
        }
        // Pliki .env w dowolnym miejscu, także .env.local i podobne.
        secret.push(r#"(regex #"/\.env(\.[^/]*)?$")"#.to_string());
        if let Some(home) = &self.home {
            rules.push(format!("(deny file-write* (subpath {}))", sbpl_string(home)));
            secret.push(format!("(literal {})", sbpl_string(&home.join(".env"))));
        }
        rules.push(format!("(deny file-read* file-write* {})", secret.join(" ")));
        if !self.network {
            // Gniazda Unix (lokalne) zostają, zablokowany jest ruch IP, także do localhost.
            rules.push("(deny network-outbound (remote ip))".to_string());
            rules.push("(deny network-bind (local ip))".to_string());
        }
        rules.join("\n")
    }

    fn describe(&self) -> String {
        if !self.sandbox {
            return "BEZ piaskownicy: polecenie może zmienić każdy Twój plik".into();
        }
        let net = if self.network { "z siecią" } else { "bez sieci" };
        format!("piaskownica: zapis tylko w katalogu roboczym i w /tmp, {net}, bez dostępu do kluczy")
    }

    async fn run(&self, command: &str, cwd: &Path, timeout: Duration) -> ToolOutcome {
        let mut process = if self.sandbox {
            if !Path::new(SANDBOX_EXEC).exists() {
                return Err(
                    "Piaskownica sandbox-exec jest dostępna tylko na macOS. Na tym systemie użytkownik może ustawić \
                     sandbox = false w plugins/shell/plugin.toml (polecenia będą działać bez izolacji, nadal za zgodą)."
                        .into(),
                );
            }
            let mut p = tokio::process::Command::new(SANDBOX_EXEC);
            p.arg("-p").arg(self.profile()).arg("/bin/sh").arg("-c").arg(command);
            p
        } else {
            let mut p = tokio::process::Command::new("/bin/sh");
            p.arg("-c").arg(command);
            p
        };
        for (name, _) in std::env::vars_os() {
            let upper = name.to_string_lossy().to_uppercase();
            if SECRET_VARS.iter().any(|part| upper.contains(part)) {
                process.env_remove(&name);
            }
        }
        process.current_dir(cwd).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        #[cfg(unix)]
        process.process_group(0);
        let child = process.spawn().map_err(|e| format!("Nie udało się uruchomić polecenia: {e}"))?;
        let pid = child.id();
        let started = std::time::Instant::now();
        let output = match tokio::time::timeout(timeout, child.wait_with_output()).await {
            Ok(output) => output.map_err(|e| format!("Polecenie przerwane: {e}"))?,
            Err(_) => {
                // Zabijamy całą grupę procesów, żeby nie zostały po nim procesy w tle.
                if let Some(pid) = pid {
                    let _ = std::process::Command::new("/bin/kill").args(["-KILL", &format!("-{pid}")]).status();
                }
                return Err(format!(
                    "Polecenie przekroczyło limit {} s i zostało zabite. Podaj większy timeout_s albo podziel pracę.",
                    timeout.as_secs()
                ));
            }
        };
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.contains("sandbox_apply: Operation not permitted") {
            return Err("COMES działa już w innej piaskownicy, więc nie może założyć własnej. Uruchom COMES zwykłym terminalem.".into());
        }
        let code = output.status.code().map_or_else(|| "zabity sygnałem".to_string(), |c| c.to_string());
        let mut out = format!("[kod wyjścia: {code}, {:.1} s]\n", started.elapsed().as_secs_f32());
        if !stdout.trim().is_empty() {
            out.push_str(&format!("--- stdout ---\n{}\n", clip_middle(stdout.trim_end(), OUTPUT_CHARS)));
        }
        if !stderr.trim().is_empty() {
            out.push_str(&format!("--- stderr ---\n{}\n", clip_middle(stderr.trim_end(), OUTPUT_CHARS / 2)));
        }
        if stdout.trim().is_empty() && stderr.trim().is_empty() {
            out.push_str("(brak wyjścia)\n");
        }
        if self.sandbox && output.status.code() != Some(0) && ["Operation not permitted", "Could not resolve host", "Couldn't connect"].iter().any(|s| stderr.contains(s)) {
            out.push_str("(Uwaga: to może być blokada piaskownicy: zapis poza katalogiem roboczym, sekret albo sieć.)\n");
        }
        Ok(out)
    }
}

#[async_trait(?Send)]
impl Module for ShellModule {
    fn name(&self) -> &str {
        "shell"
    }

    fn instructions(&self) -> String {
        format!(
            "Możesz uruchamiać polecenia powłoki (/bin/sh) narzędziem shell, np. testy, kompilację, git status, ls. \
             Katalog roboczy: {}. Każde polecenie użytkownik musi zatwierdzić, więc uruchamiaj jedno konkretne polecenie \
             naraz i najpierw powiedz krótko, po co. Polecenia nie są interaktywne (brak wejścia). {}. \
             Do czytania i edycji plików wolisz narzędzia fs_*, jeśli są dostępne.",
            self.root.display(),
            self.describe()
        )
    }

    fn tools(&self) -> Vec<ToolDefinition> {
        vec![tool(
            "shell",
            "Uruchamia polecenie powłoki i zwraca kod wyjścia, stdout i stderr. Użytkownik musi zatwierdzić każde polecenie.",
            json!({
                "command": {"type": "string", "description": "Polecenie dla /bin/sh -c, np. \"cargo test 2>&1 | tail -20\""},
                "cwd": {"type": "string", "description": "Katalog, w którym uruchomić (wewnątrz katalogu roboczego; domyślnie katalog roboczy)"},
                "timeout_s": {"type": "integer", "description": format!("Limit czasu w sekundach (domyślnie {}, najwyżej {MAX_TIMEOUT_S})", self.timeout_s)}
            }),
            &["command"],
        )]
    }

    fn status(&self, _engine: &Engine) -> String {
        format!("katalog roboczy: {}; {}", self.root.display(), self.describe())
    }

    async fn call(&self, _engine: &mut Engine, ui: &mut dyn SessionSink, _ctx: &Ctx, tool: &str, args: &Value) -> ToolOutcome {
        if tool != "shell" {
            return Err(format!("wtyczka shell nie ma narzędzia \"{tool}\""));
        }
        let command = required(args, "command")?;
        let cwd = canonical(&resolve_path(&self.root, arg(args, "cwd").unwrap_or(".")));
        if !cwd.starts_with(&self.root) {
            return Err(format!("cwd musi leżeć w katalogu roboczym {}.", self.root.display()));
        }
        if !cwd.is_dir() {
            return Err(format!("{} nie jest katalogiem.", cwd.display()));
        }
        let timeout_s = number(args, "timeout_s").map_or(self.timeout_s, |t| (t.max(1) as u64).min(MAX_TIMEOUT_S));
        let question = format!("Uruchomić polecenie w {}?\n$ {command}\n({}; limit {timeout_s} s)", cwd.display(), self.describe());
        if !ui.confirm(&question).await {
            return Err("Użytkownik nie zgodził się na uruchomienie tego polecenia.".into());
        }
        self.run(command, &cwd, Duration::from_secs(timeout_s)).await
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::Ui;
    use super::*;

    struct Fixture {
        work: tempfile::TempDir,
        _home: tempfile::TempDir,
        engine: Engine,
        module: ShellModule,
        ui: Ui,
    }

    fn fixture(config: &str) -> Fixture {
        let (work, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let engine = Engine::open(home.path()).unwrap();
        let env = Env { home: Some(home.path().to_path_buf()), cwd: work.path().to_path_buf() };
        let module = ShellModule::new(&env, &toml::from_str(config).unwrap());
        Fixture { work, _home: home, engine, module, ui: Ui::default() }
    }

    impl Fixture {
        async fn call(&mut self, args: Value) -> ToolOutcome {
            self.module.call(&mut self.engine, &mut self.ui, &Ctx::default(), "shell", &args).await
        }
    }

    #[test]
    fn profile_confines_writes_and_hides_secrets() {
        let f = fixture("");
        let profile = f.module.profile();
        let root = canonical(f.work.path());
        assert!(profile.contains(&format!("(allow file-write* (subpath \"{}\")", root.display())), "{profile}");
        assert!(profile.contains("(deny network-outbound (remote ip))"));
        assert!(profile.contains(r#"(regex #"/\.env(\.[^/]*)?$")"#));
        // Blokada katalogu danych COMES stoi po zezwoleniu, więc wygrywa.
        let allow = profile.find("(allow file-write*").unwrap();
        let deny_home = profile.rfind("(deny file-write* (subpath").unwrap();
        assert!(deny_home > allow);
        assert!(!fixture("network = true").module.profile().contains("network-outbound"));
    }

    #[test]
    fn long_output_keeps_head_and_tail() {
        let text: String = (0..20_000).map(|i| if i % 100 == 99 { '\n' } else { 'x' }).collect::<String>() + "BŁĄD na końcu";
        let clipped = clip_middle(&text, OUTPUT_CHARS);
        assert!(clipped.ends_with("BŁĄD na końcu") && clipped.contains("pominięto"));
        assert!(clipped.chars().count() < OUTPUT_CHARS + 100);
    }

    #[tokio::test]
    async fn nothing_runs_without_the_users_yes_and_cwd_stays_inside() {
        let mut f = fixture("sandbox = false");
        let marker = f.work.path().join("ran");
        let refused = f.call(json!({"command": format!("touch {}", marker.display())})).await.unwrap_err();
        assert!(refused.contains("nie zgodził"));
        assert!(!marker.exists());
        assert!(f.ui.asked[0].contains("BEZ piaskownicy"), "{:?}", f.ui.asked);

        f.ui.confirm = true;
        let outside = f.call(json!({"command": "pwd", "cwd": "/"})).await.unwrap_err();
        assert!(outside.contains("katalogu roboczym"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn runs_commands_reports_exit_codes_and_hides_secret_variables() {
        let mut f = fixture("sandbox = false");
        f.ui.confirm = true;
        std::env::set_var("COMES_TEST_API_KEY", "tajne");
        let out = f.call(json!({"command": "echo out; echo err >&2; echo \"klucz=$COMES_TEST_API_KEY\"; exit 3"})).await.unwrap();
        assert!(out.starts_with("[kod wyjścia: 3"), "{out}");
        assert!(out.contains("--- stdout ---\nout\nklucz=\n") && out.contains("--- stderr ---\nerr"), "{out}");

        let slow = f.call(json!({"command": "sleep 5", "timeout_s": 1})).await.unwrap_err();
        assert!(slow.contains("limit 1 s"), "{slow}");
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn the_sandbox_allows_work_in_the_project_and_blocks_writes_elsewhere_and_secrets() {
        let mut f = fixture("");
        f.ui.confirm = true;
        let probe = f.call(json!({"command": "true"})).await;
        if let Err(e) = &probe {
            if e.contains("innej piaskownicy") {
                eprintln!("pomijam: testy działają już w piaskownicy");
                return;
            }
        }
        let inside = f.call(json!({"command": "echo ok > plik.txt && cat plik.txt"})).await.unwrap();
        assert!(inside.starts_with("[kod wyjścia: 0") && inside.contains("ok"), "{inside}");

        let home = std::env::var("HOME").unwrap();
        let escape = format!("{home}/comes-shell-test-{}", std::process::id());
        let blocked = f.call(json!({"command": format!("touch {escape}")})).await.unwrap();
        assert!(!blocked.starts_with("[kod wyjścia: 0"), "{blocked}");
        assert!(!Path::new(&escape).exists());

        std::fs::write(f.work.path().join(".env"), "TAJNE=1\n").unwrap();
        let secret = f.call(json!({"command": "cat .env"})).await.unwrap();
        assert!(!secret.contains("TAJNE"), "{secret}");

        let comes_home = f._home.path().join("zapis");
        let data = f.call(json!({"command": format!("touch {}", comes_home.display())})).await.unwrap();
        assert!(!comes_home.exists(), "katalog danych COMES jest zablokowany: {data}");

        let net = f.call(json!({"command": "curl -sS -m 3 http://1.1.1.1 >/dev/null"})).await.unwrap();
        assert!(!net.starts_with("[kod wyjścia: 0"), "sieć domyślnie wyłączona: {net}");
    }
}
