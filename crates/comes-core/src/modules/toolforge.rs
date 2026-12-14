//! ToolForge: model wykuwa w rozmowie własne narzędzia (ADR-005).
//!
//! Przebieg:
//! 1. model wywołuje `toolforge_forge` z kodem (Python albo sh), opisem argumentów i testami,
//! 2. kod trafia do katalogu roboczego `plugins/.forge/<nazwa>/` i każdy test biegnie w piaskownicy Seatbelt,
//! 3. jeśli któryś test nie przechodzi, model dostaje wyjście i błędy i poprawia kod kolejnym `toolforge_forge`
//!    (pętla naprawy, najwyżej [`MAX_ATTEMPTS`] prób na narzędzie w jednej rozmowie),
//! 4. gdy wszystkie testy są zielone, narzędzie staje się zwykłą wtyczką zewnętrzną `plugins/forge-<nazwa>/`,
//!    którą model przeładowuje (`plugins_reload`) i włącza (`plugins_toggle`). Włączenie wymaga zgody użytkownika
//!    i zatwierdza odcisk FNV-1a zawartości, więc zmiana choćby bajtu kodu albo profilu wymaga nowej zgody.
//!
//! Piaskownica (i w testach, i w działaniu po instalacji): bez sieci IP, bez odczytu katalogu domowego
//! i katalogu danych COMES (poza własnym katalogiem narzędzia), zapis tylko w `work/` narzędzia i w katalogach
//! tymczasowych, bez zmiennych środowiskowych poza PATH, HOME, LANG, LC_ALL i TMPDIR.
//! Zamiast maszyny UTM z pierwotnego ADR-005 używamy Seatbelt, bo jest natychmiastowy i nie wymaga agenta gościa.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use comes_llm::ToolDefinition;
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;

use super::{clip, required, tool, Ctx, Env, Module, ToolOutcome};
use crate::session::SessionSink;
use crate::Engine;

const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";
/// Ile razy w jednej rozmowie można wykuwać to samo narzędzie, zanim forge odmówi.
pub const MAX_ATTEMPTS: u32 = 8;
const MAX_TESTS: usize = 20;
const MAX_CODE: usize = 64 * 1024;
const TEST_TIMEOUT: Duration = Duration::from_secs(10);
const PASSED_ENV: [&str; 5] = ["PATH", "HOME", "LANG", "LC_ALL", "TMPDIR"];
/// Przedrostki narzędzi rdzenia i wtyczek wbudowanych, których wykute narzędzie nie może zająć.
const RESERVED_PREFIXES: [&str; 8] = ["memory_", "plugins_", "models_", "window_", "fs_", "shell_", "toolforge_", "spacelithium"];

pub struct ToolforgeModule {
    home: Option<PathBuf>,
    attempts: RefCell<BTreeMap<String, u32>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Lang {
    Python,
    Sh,
}

impl Lang {
    fn parse(text: &str) -> Result<Self, String> {
        match text.trim().to_lowercase().as_str() {
            "python" | "python3" | "py" => Ok(Lang::Python),
            "sh" | "shell" | "bash" => Ok(Lang::Sh),
            other => Err(format!("język \"{other}\" nie jest obsługiwany (python albo sh)")),
        }
    }
    fn file(self) -> &'static str {
        match self {
            Lang::Python => "tool.py",
            Lang::Sh => "tool.sh",
        }
    }
    fn interpreter(self) -> Result<PathBuf, String> {
        let candidates: &[&str] = match self {
            Lang::Python => &["/opt/homebrew/bin/python3", "/usr/local/bin/python3", "/usr/bin/python3"],
            Lang::Sh => &["/bin/sh"],
        };
        candidates.iter().map(PathBuf::from).find(|p| p.exists()).ok_or_else(|| "nie znalazłem interpretera python3".into())
    }
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn sbpl(path: &Path) -> String {
    format!("\"{}\"", path.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\""))
}

/// Profil Seatbelt narzędzia mieszkającego w `dir`. W Seatbelt wygrywa ostatnia pasująca reguła.
fn profile(dir: &Path, comes_home: Option<&Path>) -> String {
    let dir = canonical(dir);
    let mut rules = vec![
        "(version 1)".to_string(),
        "(allow default)".to_string(),
        "(deny file-write*)".to_string(),
        format!(
            "(allow file-write* (subpath {}) (subpath \"/private/tmp\") (subpath \"/private/var/folders\") (subpath \"/dev\"))",
            sbpl(&dir.join("work"))
        ),
    ];
    let mut hidden = Vec::new();
    if let Some(user_home) = std::env::var_os("HOME").map(PathBuf::from) {
        hidden.push(format!("(subpath {})", sbpl(&canonical(&user_home))));
    }
    if let Some(home) = comes_home {
        hidden.push(format!("(subpath {})", sbpl(&canonical(home))));
    }
    if !hidden.is_empty() {
        rules.push(format!("(deny file-read* file-write* {})", hidden.join(" ")));
    }
    rules.push(format!("(allow file-read* (subpath {}))", sbpl(&dir)));
    rules.push(format!("(allow file-write* (subpath {}))", sbpl(&dir.join("work"))));
    // Cała sieć, łącznie z gniazdami Unix (np. ssh-agent w /private/tmp), a nie tylko zdalne IP.
    rules.push("(deny network*)".to_string());
    rules.join("\n") + "\n"
}

fn valid_tool_name(name: &str) -> Result<(), String> {
    let ok = (2..=40).contains(&name.len())
        && name.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if !ok {
        return Err(format!("nazwa \"{name}\": 2–40 znaków, małe litery, cyfry i \"_\", zaczyna się literą"));
    }
    if RESERVED_PREFIXES.iter().any(|p| name.starts_with(p)) {
        return Err(format!("nazwa \"{name}\" zajmuje przestrzeń narzędzi rdzenia ({})", RESERVED_PREFIXES.join(", ")));
    }
    Ok(())
}

struct Test {
    arguments: Value,
    expect: Option<String>,
    expect_error: bool,
}

impl Test {
    /// Czy wynik uruchomienia spełnia test. Błąd samej piaskownicy (np. zły profil) nigdy nie jest
    /// „oczekiwanym błędem” narzędzia, bo wtedy kod narzędzia w ogóle się nie wykonał.
    fn passed(&self, ok: bool, stdout: &str, stderr: &str) -> bool {
        if stderr.starts_with("sandbox-exec:") {
            return false;
        }
        let output_ok = self.expect.as_deref().is_none_or(|e| stdout.contains(e) || (self.expect_error && stderr.contains(e)));
        ok != self.expect_error && output_ok
    }
}

fn parse_tests(value: &Value) -> Result<Vec<Test>, String> {
    let list = value.as_array().ok_or("tests musi być listą obiektów {arguments, expect, expect_error}")?;
    if list.is_empty() {
        return Err("potrzebny jest co najmniej jeden test".into());
    }
    if list.len() > MAX_TESTS {
        return Err(format!("najwyżej {MAX_TESTS} testów"));
    }
    list.iter()
        .map(|t| {
            let arguments = match t.get("arguments") {
                None | Some(Value::Null) => json!({}),
                Some(v @ Value::Object(_)) => v.clone(),
                Some(_) => return Err("tests[].arguments musi być obiektem".to_string()),
            };
            Ok(Test {
                arguments,
                expect: t.get("expect").and_then(Value::as_str).map(str::to_string).filter(|s| !s.is_empty()),
                expect_error: t.get("expect_error").and_then(Value::as_bool).unwrap_or(false),
            })
        })
        .collect()
}

/// Uruchamia narzędzie raz, tak jak zrobi to wtyczka zewnętrzna, ale zawsze w piaskownicy.
async fn run_once(dir: &Path, interpreter: &Path, script: &str, tool: &str, arguments: &Value) -> Result<(bool, String, String), String> {
    let mut command = tokio::process::Command::new(SANDBOX_EXEC);
    command
        .arg("-f")
        .arg(dir.join("sandbox.sb"))
        .arg(interpreter)
        .arg(script)
        .current_dir(dir)
        .env_clear()
        .env("COMES_PLUGIN_DIR", dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for name in PASSED_ENV {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    let mut child = command.spawn().map_err(|e| format!("nie udało się uruchomić piaskownicy: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(json!({"tool": tool, "arguments": arguments}).to_string().as_bytes()).await;
        let _ = stdin.write_all(b"\n").await;
        let _ = stdin.shutdown().await;
    }
    match tokio::time::timeout(TEST_TIMEOUT, child.wait_with_output()).await {
        Ok(Ok(out)) => Ok((
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).trim().to_string(),
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        )),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Ok((false, String::new(), format!("przekroczony limit {} s", TEST_TIMEOUT.as_secs()))),
    }
}

/// Zapisuje komplet plików narzędzia w `dir` (kod, profil piaskownicy, manifest, testy).
fn write_tool(dir: &Path, home: Option<&Path>, spec: &Spec) -> Result<(), String> {
    std::fs::create_dir_all(dir.join("work")).map_err(|e| e.to_string())?;
    let io = |e: std::io::Error| e.to_string();
    std::fs::write(dir.join(spec.lang.file()), &spec.code).map_err(io)?;
    std::fs::write(dir.join("sandbox.sb"), profile(dir, home)).map_err(io)?;
    std::fs::write(dir.join("tests.json"), serde_json::to_string_pretty(&spec.tests_raw).unwrap_or_default()).map_err(io)?;
    std::fs::write(dir.join("plugin.toml"), manifest(dir, spec)?).map_err(io)?;
    Ok(())
}

struct Spec {
    name: String,
    description: String,
    lang: Lang,
    interpreter: PathBuf,
    code: String,
    parameters: toml::Table,
    required: Vec<String>,
    tests_raw: Value,
}

fn plugin_name(tool: &str) -> String {
    format!("forge-{}", tool.replace('_', "-"))
}

fn manifest(dir: &Path, spec: &Spec) -> Result<String, String> {
    let mut tool = toml::Table::new();
    tool.insert("name".into(), spec.name.clone().into());
    tool.insert("description".into(), spec.description.clone().into());
    tool.insert("parameters".into(), toml::Value::Table(spec.parameters.clone()));
    tool.insert("required".into(), toml::Value::Array(spec.required.iter().cloned().map(Into::into).collect()));
    let mut root = toml::Table::new();
    root.insert("name".into(), plugin_name(&spec.name).into());
    root.insert("kind".into(), "external".into());
    root.insert("description".into(), format!("Wykute przez ToolForge: {}", spec.description).into());
    root.insert("command".into(), SANDBOX_EXEC.into());
    root.insert(
        "args".into(),
        toml::Value::Array(vec![
            "-f".into(),
            canonical(dir).join("sandbox.sb").to_string_lossy().to_string().into(),
            spec.interpreter.to_string_lossy().to_string().into(),
            spec.lang.file().into(),
        ]),
    );
    root.insert("timeout_s".into(), 30.into());
    root.insert("tools".into(), toml::Value::Array(vec![toml::Value::Table(tool)]));
    let body = toml::to_string(&root).map_err(|e| e.to_string())?;
    Ok(format!("# Wtyczka wykuta przez ToolForge COMES. Działa w piaskownicy z sandbox.sb (bez sieci, bez katalogu domowego).\n{body}"))
}

impl ToolforgeModule {
    pub fn new(env: &Env) -> Self {
        Self { home: env.home.clone(), attempts: RefCell::new(BTreeMap::new()) }
    }

    fn plugins_dir(&self) -> Result<PathBuf, String> {
        self.home.as_ref().map(|h| h.join("plugins")).ok_or_else(|| "ToolForge wymaga katalogu danych COMES".into())
    }

    fn spec(args: &Value) -> Result<Spec, String> {
        let name = required(args, "name")?.to_string();
        valid_tool_name(&name)?;
        let lang = Lang::parse(super::arg(args, "language").unwrap_or("python"))?;
        let code = args.get("code").and_then(Value::as_str).filter(|c| !c.trim().is_empty()).ok_or("brak argumentu \"code\"")?.to_string();
        if code.len() > MAX_CODE {
            return Err(format!("kod jest dłuższy niż {} KB", MAX_CODE / 1024));
        }
        let parameters = match args.get("parameters") {
            None | Some(Value::Null) => toml::Table::new(),
            Some(v @ Value::Object(_)) => toml::Table::try_from(v.clone()).map_err(|e| format!("parameters: {e}"))?,
            Some(_) => return Err("parameters musi być obiektem właściwości JSON Schema".into()),
        };
        let required: Vec<String> = args["required"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
        let tests_raw = args.get("tests").cloned().unwrap_or(Value::Null);
        parse_tests(&tests_raw)?;
        Ok(Spec {
            description: required_text(args, "description")?,
            interpreter: lang.interpreter()?,
            name,
            lang,
            code,
            parameters,
            required,
            tests_raw,
        })
    }

    async fn forge(&self, args: &Value) -> ToolOutcome {
        if !Path::new(SANDBOX_EXEC).exists() {
            return Err("ToolForge wymaga piaskownicy sandbox-exec (macOS).".into());
        }
        let spec = Self::spec(args)?;
        let attempt = {
            let mut attempts = self.attempts.borrow_mut();
            let n = attempts.entry(spec.name.clone()).or_insert(0);
            *n += 1;
            *n
        };
        if attempt > MAX_ATTEMPTS {
            return Err(format!("narzędzie {} wykuwano już {MAX_ATTEMPTS} razy w tej rozmowie; zatrzymaj się i opisz użytkownikowi problem", spec.name));
        }
        let plugins = self.plugins_dir()?;
        let staging = plugins.join(".forge").join(&spec.name);
        let _ = std::fs::remove_dir_all(&staging);
        write_tool(&staging, self.home.as_deref(), &spec)?;
        let tests = parse_tests(&spec.tests_raw)?;
        let mut report = Vec::new();
        let mut passed = 0;
        for (i, test) in tests.iter().enumerate() {
            let (ok, stdout, stderr) = run_once(&staging, &spec.interpreter, spec.lang.file(), &spec.name, &test.arguments).await?;
            let good = test.passed(ok, &stdout, &stderr);
            passed += usize::from(good);
            let mut line = format!("{} test {}: {}", if good { "✓" } else { "✗" }, i + 1, clip(&test.arguments.to_string(), 200));
            if !good {
                line += &format!(
                    "\n    kod wyjścia: {}{}\n    stdout: {}\n    stderr: {}",
                    if ok { "0" } else { "≠0" },
                    test.expect.as_deref().map(|e| format!(", oczekiwano w wyjściu: {e:?}")).unwrap_or_default(),
                    clip(&stdout, 1_500),
                    clip(&stderr, 1_500)
                );
            }
            report.push(line);
        }
        let summary = format!("ToolForge · {} · próba {attempt}/{MAX_ATTEMPTS} · testy {passed}/{}", spec.name, tests.len());
        if passed < tests.len() {
            return Err(format!("{summary}\n{}\nPopraw kod i wywołaj toolforge_forge ponownie.", report.join("\n")));
        }
        // Zielone: przenosimy do zwykłego katalogu wtyczek, z profilem przepisanym pod docelową ścieżkę.
        let target = plugins.join(plugin_name(&spec.name));
        let _ = std::fs::remove_dir_all(&target);
        write_tool(&target, self.home.as_deref(), &spec)?;
        let _ = std::fs::remove_dir_all(&staging);
        self.attempts.borrow_mut().remove(&spec.name);
        Ok(format!(
            "{summary}\n{}\nZainstalowano jako wtyczkę \"{}\" w {}.\nTeraz wywołaj plugins_reload, a potem plugins_toggle z name=\"{}\" i enabled=true \
             (użytkownik zatwierdzi uruchamianie tego kodu); od tej chwili narzędzie {} jest dostępne w rozmowie.",
            report.join("\n"),
            plugin_name(&spec.name),
            target.display(),
            plugin_name(&spec.name),
            spec.name
        ))
    }

    fn list(&self) -> ToolOutcome {
        let dir = self.plugins_dir()?;
        let mut lines: Vec<String> = std::fs::read_dir(&dir)
            .map_err(|e| e.to_string())?
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with("forge-"))
            .map(|e| {
                let manifest = std::fs::read_to_string(e.path().join("plugin.toml")).unwrap_or_default();
                let description = manifest
                    .lines()
                    .find_map(|l| l.strip_prefix("description = "))
                    .unwrap_or("\"?\"")
                    .trim_matches('"')
                    .to_string();
                format!("- {}: {description}", e.file_name().to_string_lossy())
            })
            .collect();
        lines.sort();
        Ok(if lines.is_empty() { "Nie ma jeszcze wykutych narzędzi.".into() } else { format!("Wykute narzędzia:\n{}", lines.join("\n")) })
    }
}

fn required_text(args: &Value, key: &str) -> Result<String, String> {
    required(args, key).map(str::to_string)
}

#[async_trait(?Send)]
impl Module for ToolforgeModule {
    fn name(&self) -> &str {
        "toolforge"
    }

    fn instructions(&self) -> String {
        "ToolForge: gdy brakuje Ci narzędzia (parser, konwerter, kalkulator, analiza pliku), wykuj je sam przez toolforge_forge. \
         Narzędzie to program w Pythonie (albo sh), który czyta ze standardowego wejścia jedną linię JSON \
         {\"tool\": \"<nazwa>\", \"arguments\": {...}} i wypisuje wynik na standardowe wyjście; kod wyjścia ≠ 0 oznacza błąd. \
         Działa w piaskownicy: bez sieci, bez dostępu do katalogu domowego, zapis tylko do podkatalogu work/. \
         Zawsze podaj testy (arguments + oczekiwany fragment wyjścia, także przypadek błędu z expect_error). Gdy testy nie przechodzą, \
         dostaniesz wyjście i błędy: popraw kod i wywołaj forge ponownie. Po zielonych testach wywołaj plugins_reload i plugins_toggle."
            .into()
    }

    fn tools(&self) -> Vec<ToolDefinition> {
        vec![
            tool(
                "toolforge_forge",
                "Wykuwa nowe narzędzie: zapisuje kod, uruchamia jego testy w piaskownicy bez sieci i po zielonych testach instaluje je jako wtyczkę.",
                json!({
                    "name": {"type": "string", "description": "Nazwa narzędzia, snake_case, np. csv_stats"},
                    "description": {"type": "string", "description": "Co robi narzędzie i kiedy go używać (to zobaczy model)"},
                    "language": {"type": "string", "enum": ["python", "sh"]},
                    "code": {"type": "string", "description": "Pełny kod programu"},
                    "parameters": {"type": "object", "description": "Właściwości argumentów w JSON Schema, np. {\"text\": {\"type\": \"string\"}}"},
                    "required": {"type": "array", "items": {"type": "string"}},
                    "tests": {"type": "array", "description": "Testy: [{\"arguments\": {...}, \"expect\": \"fragment wyjścia\", \"expect_error\": false}]",
                              "items": {"type": "object"}}
                }),
                &["name", "description", "code", "tests"],
            ),
            tool("toolforge_list", "Lista narzędzi wykutych przez ToolForge.", json!({}), &[]),
        ]
    }

    fn status(&self, _engine: &Engine) -> String {
        "piaskownica Seatbelt: bez sieci i katalogu domowego".into()
    }

    async fn call(&self, _engine: &mut Engine, _ui: &mut dyn SessionSink, _ctx: &Ctx, tool: &str, args: &Value) -> ToolOutcome {
        match tool {
            "toolforge_forge" => self.forge(args).await,
            "toolforge_list" => self.list(),
            other => Err(format!("ToolForge nie ma narzędzia \"{other}\"")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOUBLER: &str = "import sys, json\nreq = json.loads(sys.stdin.readline())\nx = req['arguments'].get('x')\n\
        if not isinstance(x, int):\n    print('x musi być liczbą', file=sys.stderr); sys.exit(2)\nprint(x * 2)\n";

    fn module(home: &Path) -> ToolforgeModule {
        ToolforgeModule::new(&Env { home: Some(home.to_path_buf()), cwd: home.to_path_buf() })
    }

    fn forge_args(code: &str) -> Value {
        json!({
            "name": "doubler", "description": "Podwaja liczbę x", "language": "python", "code": code,
            "parameters": {"x": {"type": "integer"}}, "required": ["x"],
            "tests": [{"arguments": {"x": 21}, "expect": "42"}, {"arguments": {"x": "a"}, "expect_error": true}]
        })
    }

    #[test]
    fn names_are_checked() {
        assert!(valid_tool_name("csv_stats").is_ok());
        assert!(valid_tool_name("memory_hack").is_err());
        assert!(valid_tool_name("Bad").is_err());
        assert!(valid_tool_name("x").is_err());
    }

    #[test]
    fn profile_hides_home_and_network() {
        let p = profile(Path::new("/tmp/forge-x"), Some(Path::new("/tmp/comes-home")));
        assert!(p.contains("(deny network*)"));
        assert!(p.contains("comes-home"));
        // Własny katalog jest odblokowany po zakazie, bo w Seatbelt wygrywa ostatnia reguła.
        assert!(p.find("(allow file-read*").unwrap() > p.find("(deny file-read* file-write*").unwrap());
    }

    #[test]
    fn sandbox_failure_is_not_an_expected_error() {
        let t = Test { arguments: json!({}), expect: None, expect_error: true };
        assert!(t.passed(false, "", "Traceback ... ValueError"));
        assert!(!t.passed(false, "", "sandbox-exec: invalid profile"));
        assert!(!t.passed(true, "", ""));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn forge_repairs_and_installs() {
        if !Path::new(SANDBOX_EXEC).exists() || Lang::Python.interpreter().is_err() {
            return;
        }
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join("plugins")).unwrap();
        let forge = module(home.path());
        // Pierwsza próba: błąd w kodzie, testy czerwone, nic nie jest instalowane.
        let broken = forge.forge(&forge_args(&DOUBLER.replace("x * 2", "x * 3"))).await.unwrap_err();
        assert!(broken.contains("testy 1/2") && broken.contains("63"), "{broken}");
        assert!(!home.path().join("plugins/forge-doubler").exists());
        // Druga próba: poprawiony kod, zielone testy i instalacja.
        let ok = forge.forge(&forge_args(DOUBLER)).await.unwrap();
        assert!(ok.contains("testy 2/2") && ok.contains("próba 2/"), "{ok}");
        let manifest = std::fs::read_to_string(home.path().join("plugins/forge-doubler/plugin.toml")).unwrap();
        let parsed = super::super::Manifest::parse(manifest.split_once('\n').unwrap().1).unwrap();
        assert_eq!(parsed.tools[0].name, "doubler");
        assert!(forge.list().unwrap().contains("forge-doubler"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn sandbox_blocks_network_and_home() {
        if !Path::new(SANDBOX_EXEC).exists() || Lang::Python.interpreter().is_err() {
            return;
        }
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join("plugins")).unwrap();
        std::fs::write(home.path().join(".env"), "SECRET=1").unwrap();
        // Nasłuchujące gniazdo Unix poza katalogiem danych (jak ssh-agent): sonda nie może się połączyć.
        let sock_dir = tempfile::tempdir().unwrap();
        let sock = canonical(sock_dir.path()).join("s");
        let _listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        let forge = module(home.path());
        let code = format!(
            "import os, sys, socket\nok = []\ntry:\n    open({:?}).read(); ok.append('env')\nexcept Exception: pass\n\
             try:\n    socket.create_connection(('1.1.1.1', 80), timeout=2); ok.append('net')\nexcept Exception: pass\n\
             try:\n    os.listdir(os.path.expanduser('~')); ok.append('home')\nexcept Exception: pass\n\
             try:\n    u = socket.socket(socket.AF_UNIX); u.connect({:?}); ok.append('unix')\nexcept Exception: pass\n\
             open('work/x', 'w').write('1')\nprint('leaks:' + ','.join(ok))\n",
            home.path().join(".env").to_string_lossy(),
            sock.to_string_lossy()
        );
        let args = json!({"name": "probe", "description": "sonda", "code": code, "tests": [{"arguments": {}, "expect": "leaks:"}]});
        let out = forge.forge(&args).await.unwrap();
        assert!(out.contains("testy 1/1"), "{out}");
        // Sonda zapisała wynik dopiero w katalogu roboczym, więc sprawdzamy go jeszcze raz po instalacji.
        let dir = home.path().join("plugins/forge-probe");
        let (_, stdout, _) = run_once(&dir, &Lang::Python.interpreter().unwrap(), "tool.py", "probe", &json!({})).await.unwrap();
        assert_eq!(stdout, "leaks:");
    }
}
