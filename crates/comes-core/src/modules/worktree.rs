//! Poligon spekulatywnych przestrzeni roboczych (`git worktree` + macOS Seatbelt) dla `/arena`.
//!
//! Gdy w rozmowie pada `/arena [modelA+modelB] <zadanie>`, każdy zawodnik dostaje własny,
//! odizolowany `git worktree` bieżącego repozytorium (w `/tmp/comes-arena-<id>/<alias>`),
//! aplikuje w nim zaproponowane przez siebie poprawki (`changes`), a następnie uruchamia polecenie
//! weryfikacyjne (`verify`, np. `cargo test` lub `python3 -m unittest`) wewnątrz profilu Seatbelt
//! (`sandbox-exec`: zapis wyłącznie we własnym worktree i `/tmp`, brak sieci, brak dostępu do sekretów
//! i katalogu danych COMES). Po ocenie diffów i wyników testów worktree są automatycznie sprzątane.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::extract::json_object;

const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";
const SECRET_VARS: [&str; 7] = ["KEY", "TOKEN", "SECRET", "PASSWORD", "PASSWD", "CREDENTIAL", "AUTH"];
const SECRET_DIRS: [&str; 8] = [".ssh", ".gnupg", ".aws", ".kube", ".docker", ".config/gh", "Library/Keychains", ".password-store"];
const MAX_VERIFY_CHARS: usize = 8_000;

/// Pojedyncza zmiana pliku zaproponowana przez zawodnika w `/arena`.
#[derive(Clone, Debug, Deserialize)]
pub struct FilePatch {
    pub path: String,
    /// Pełna nowa treść pliku (gdy podano `content`) albo para `search` -> `replace` na istniejącym pliku.
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub search: Option<String>,
    #[serde(default)]
    pub replace: Option<String>,
}

/// Propozycja zawodnika w `/arena` wyekstrahowana z JSON-a odpowiedzi modelu.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct ArenaProposal {
    #[serde(default)]
    pub rationale: String,
    #[serde(default)]
    pub changes: Vec<FilePatch>,
}

/// Wynik wykonania i weryfikacji propozycji jednego modelu w jego własnym `git worktree`.
#[derive(Clone, Debug)]
pub struct WorktreeRun {
    pub alias: String,
    pub rationale: String,
    pub applied_files: Vec<String>,
    pub patch_errors: Vec<String>,
    pub git_diff: String,
    pub verify_ran: bool,
    pub verify_ok: bool,
    pub verify_output: String,
    pub elapsed: Duration,
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn sbpl_string(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{text}\"")
}

/// Profil Seatbelt zamykający zapis wyłącznie do danego `worktree` oraz `/tmp`.
pub fn worktree_seatbelt_profile(worktree: &Path, comes_home: Option<&Path>) -> String {
    let wt = canonical(worktree);
    let user_home = std::env::var_os("HOME").map(PathBuf::from).map(|h| canonical(&h));
    let mut rules = vec![
        "(version 1)".to_string(),
        "(allow default)".to_string(),
        "(deny file-write*)".to_string(),
        format!(
            "(allow file-write* (subpath {}) (subpath \"/private/tmp\") (subpath \"/private/var/folders\") (subpath \"/dev\"))",
            sbpl_string(&wt)
        ),
    ];
    let mut secret = Vec::new();
    if let Some(home) = &user_home {
        secret.extend(SECRET_DIRS.iter().map(|dir| format!("(subpath {})", sbpl_string(&home.join(dir)))));
    }
    secret.push(r#"(regex #"/\.env(\.[^/]*)?$")"#.to_string());
    if let Some(ch) = comes_home.map(canonical) {
        rules.push(format!("(deny file-write* (subpath {}))", sbpl_string(&ch)));
        secret.push(format!("(literal {})", sbpl_string(&ch.join(".env"))));
    }
    rules.push(format!("(deny file-read* file-write* {})", secret.join(" ")));
    rules.push("(deny network-outbound (remote ip))".to_string());
    rules.push("(deny network-bind (local ip))".to_string());
    rules.join("\n")
}

/// Sprawdza, czy katalog leży w repozytorium Gita i zwraca główny katalog tego repozytorium.
pub fn git_toplevel(cwd: &Path) -> Option<PathBuf> {
    let out = std::process::Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!path.is_empty()).then(|| PathBuf::from(path))
}

/// Wyciąga obiekt `ArenaProposal` z odpowiedzi modelu (obsługuje bloki ```json ... ``` i surowy JSON).
pub fn parse_proposal(raw: &str) -> Result<ArenaProposal, String> {
    let val = json_object(raw).ok_or_else(|| "model nie zwrócił poprawnego obiektu JSON z propozycją zmian".to_string())?;
    serde_json::from_value(val).map_err(|e| format!("nieprawidłowy format JSON propozycji: {e}"))
}

/// Bezpiecznie rozwiązuje ścieżkę względną wewnątrz `worktree`, odrzucając ucieczki `..`, ścieżki absolutne i `.git`/`*.env`.
fn safe_worktree_target(worktree: &Path, rel: &str) -> Result<PathBuf, String> {
    let trimmed = rel.trim();
    if trimmed.is_empty() || Path::new(trimmed).is_absolute() {
        return Err(format!("ścieżka \"{trimmed}\" musi być niepustą ścieżką względną wewnątrz repozytorium"));
    }
    let mut clean = PathBuf::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            std::path::Component::Normal(part) => {
                let s = part.to_string_lossy();
                if s == ".git" || s == ".env" || s.starts_with(".env.") {
                    return Err(format!("modyfikacja chronionej ścieżki \"{trimmed}\" jest zabroniona"));
                }
                clean.push(part);
            }
            std::path::Component::CurDir => {}
            _ => return Err(format!("ścieżka \"{trimmed}\" nie może wychodzić poza drzewo robocze")),
        }
    }
    if clean.as_os_str().is_empty() {
        return Err("pusta ścieżka docelowa".into());
    }
    Ok(worktree.join(clean))
}

/// Aplikuje listę łatek do wskazanego katalogu (worktree albo repozytorium po zatwierdzeniu zwycięzcy).
pub fn apply_patches(root: &Path, patches: &[FilePatch]) -> (Vec<String>, Vec<String>) {
    let mut applied = Vec::new();
    let mut errors = Vec::new();
    for patch in patches {
        let target = match safe_worktree_target(root, &patch.path) {
            Ok(p) => p,
            Err(e) => {
                errors.push(e);
                continue;
            }
        };
        if let Some(content) = &patch.content {
            if let Some(parent) = target.parent() {
                if let Err(e) = std::fs::create_dir_all(parent) {
                    errors.push(format!("{}: {e}", patch.path));
                    continue;
                }
            }
            match std::fs::write(&target, content) {
                Ok(()) => applied.push(patch.path.clone()),
                Err(e) => errors.push(format!("{}: {e}", patch.path)),
            }
        } else if let (Some(search), Some(replace)) = (&patch.search, &patch.replace) {
            match std::fs::read_to_string(&target) {
                Ok(existing) => {
                    if !existing.contains(search) {
                        errors.push(format!("{}: nie znaleziono fragmentu `search` w pliku", patch.path));
                        continue;
                    }
                    let updated = existing.replacen(search, replace, 1);
                    match std::fs::write(&target, updated) {
                        Ok(()) => applied.push(patch.path.clone()),
                        Err(e) => errors.push(format!("{}: {e}", patch.path)),
                    }
                }
                Err(e) => errors.push(format!("{}: nie można odczytać pliku ({e})", patch.path)),
            }
        } else {
            errors.push(format!("{}: podaj pełne `content` albo parę `search` + `replace`", patch.path));
        }
    }
    (applied, errors)
}

/// Strażnik RAII usuwający tymczasowy `git worktree` po zakończeniu rundy areny.
struct TempWorktree {
    repo: PathBuf,
    dir: PathBuf,
}

impl TempWorktree {
    fn create(repo: &Path, tag: &str) -> Result<Self, String> {
        let safe_tag: String = tag.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect();
        let dir = std::env::temp_dir().join(format!("comes-arena-{}-{}-{safe_tag}", std::process::id(), comes_graph::unix_now()));
        if dir.exists() {
            let _ = std::fs::remove_dir_all(&dir);
        }
        let out = std::process::Command::new("git")
            .args(["worktree", "add", "--detach"])
            .arg(&dir)
            .arg("HEAD")
            .current_dir(repo)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .map_err(|e| format!("nie udało się wywołać git worktree: {e}"))?;
        if !out.status.success() {
            return Err(format!("git worktree add nie powiodło się: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
        Ok(Self { repo: repo.to_path_buf(), dir })
    }
}

impl Drop for TempWorktree {
    fn drop(&mut self) {
        let _ = std::process::Command::new("git")
            .args(["worktree", "remove", "--force"])
            .arg(&self.dir)
            .current_dir(&self.repo)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn collect_git_diff(worktree: &Path) -> String {
    // Dodajemy nowe nieśledzone pliki z --intent-to-add, żeby `git diff` pokazał też nowe pliki.
    let _ = std::process::Command::new("git")
        .args(["add", "-N", "."])
        .current_dir(worktree)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let out = std::process::Command::new("git")
        .args(["diff", "--no-color"])
        .current_dir(worktree)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output();
    match out {
        Ok(o) => {
            let text = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if text.chars().count() > MAX_VERIFY_CHARS {
                let clipped: String = text.chars().take(MAX_VERIFY_CHARS).collect();
                format!("{clipped}\n[… przycięto diff …]")
            } else {
                text
            }
        }
        Err(_) => String::new(),
    }
}

async fn run_verify_in_seatbelt(worktree: &Path, comes_home: Option<&Path>, command: &str, timeout: Duration) -> (bool, String) {
    let use_seatbelt = cfg!(target_os = "macos") && Path::new(SANDBOX_EXEC).exists();
    let build_cmd = |sandboxed: bool| {
        let mut p = if sandboxed {
            let mut c = tokio::process::Command::new(SANDBOX_EXEC);
            c.arg("-p")
                .arg(worktree_seatbelt_profile(worktree, comes_home))
                .arg("/bin/sh")
                .arg("-c")
                .arg(command);
            c
        } else {
            let mut c = tokio::process::Command::new("/bin/sh");
            c.arg("-c").arg(command);
            c
        };
        for (name, _) in std::env::vars_os() {
            let upper = name.to_string_lossy().to_uppercase();
            if SECRET_VARS.iter().any(|part| upper.contains(part)) {
                p.env_remove(&name);
            }
        }
        p.current_dir(worktree).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        #[cfg(unix)]
        p.process_group(0);
        p
    };

    let mut proc = build_cmd(use_seatbelt);
    let child = match proc.spawn() {
        Ok(c) => c,
        Err(e) => return (false, format!("nie udało się uruchomić weryfikacji: {e}")),
    };
    let pid = child.id();
    let output = match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => return (false, format!("przerwano weryfikację: {e}")),
        Err(_) => {
            if let Some(pid) = pid {
                let _ = std::process::Command::new("/bin/kill").args(["-KILL", &format!("-{pid}")]).status();
            }
            return (false, format!("przekroczono limit czasu weryfikacji ({} s)", timeout.as_secs()));
        }
    };

    let stderr = String::from_utf8_lossy(&output.stderr);
    // Jeśli sam COMES działa już wewnątrz zewnętrznego sandboxa, sandbox_apply zwraca EPERM.
    // Fail-closed jak w shell.rs: kod z łatki LLM-a nie może polecieć bez piaskownicy na hoście.
    // Wyjątek tylko dla testów jednostkowych (harness sam bywa w sandboxie).
    if use_seatbelt && stderr.contains("sandbox_apply: Operation not permitted") {
        if !cfg!(test) {
            return (false, "COMES działa już w innej piaskownicy, więc nie może założyć własnej dla weryfikacji. Uruchom COMES zwykłym terminalem.".into());
        }
        let mut fallback = build_cmd(false);
        if let Ok(child2) = fallback.spawn() {
            if let Ok(Ok(o2)) = tokio::time::timeout(timeout, child2.wait_with_output()).await {
                let combined = format!("{}\n{}", String::from_utf8_lossy(&o2.stdout).trim(), String::from_utf8_lossy(&o2.stderr).trim());
                return (o2.status.success(), combined.trim().chars().take(MAX_VERIFY_CHARS).collect());
            }
        }
    }

    let combined = format!("{}\n{}", String::from_utf8_lossy(&output.stdout).trim(), stderr.trim());
    let clipped: String = combined.trim().chars().take(MAX_VERIFY_CHARS).collect();
    (output.status.success(), clipped)
}

/// Testuje propozycję jednego zawodnika w świeżym, tymczasowym `git worktree` (i automatycznie go usuwa).
pub async fn evaluate_in_worktree(
    repo: &Path,
    comes_home: Option<&Path>,
    alias: &str,
    proposal: &ArenaProposal,
    verify_cmd: Option<&str>,
    timeout: Duration,
) -> Result<WorktreeRun, String> {
    let started = Instant::now();
    let wt = TempWorktree::create(repo, alias)?;
    let (applied_files, patch_errors) = apply_patches(&wt.dir, &proposal.changes);
    let git_diff = collect_git_diff(&wt.dir);

    let (verify_ran, verify_ok, verify_output) = match verify_cmd.map(str::trim).filter(|c| !c.is_empty()) {
        Some(cmd) if !applied_files.is_empty() => {
            let (ok, out) = run_verify_in_seatbelt(&wt.dir, comes_home, cmd, timeout).await;
            (true, ok, out)
        }
        Some(_) => (false, false, "pominięto weryfikację: brak poprawnie nałożonych zmian".into()),
        None => (false, !applied_files.is_empty() && patch_errors.is_empty(), String::new()),
    };

    Ok(WorktreeRun {
        alias: alias.to_string(),
        rationale: proposal.rationale.clone(),
        applied_files,
        patch_errors,
        git_diff,
        verify_ran,
        verify_ok,
        verify_output,
        elapsed: started.elapsed(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn isolated_worktrees_apply_patches_verify_and_leave_main_repo_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let run_git = |args: &[&str]| {
            let status = std::process::Command::new("git").args(args).current_dir(repo).status().unwrap();
            assert!(status.success(), "git {args:?} failed");
        };
        run_git(&["init", "-q"]);
        run_git(&["config", "user.email", "test@comes.local"]);
        run_git(&["config", "user.name", "COMES Test"]);
        std::fs::write(repo.join("calc.py"), "def add(a, b):\n    return a - b\n").unwrap();
        run_git(&["add", "."]);
        run_git(&["commit", "-q", "-m", "init"]);

        let good = parse_proposal(
            r#"```json
            {
              "rationale": "Naprawa operatora dodawania",
              "changes": [{"path": "calc.py", "search": "return a - b", "replace": "return a + b"}]
            }
            ```"#,
        )
        .unwrap();
        let bad = ArenaProposal {
            rationale: "Zły operator".into(),
            changes: vec![FilePatch {
                path: "calc.py".into(),
                content: Some("def add(a, b):\n    return a * b\n".into()),
                search: None,
                replace: None,
            }],
        };

        let verify = "python3 -c 'import calc; assert calc.add(2, 3) == 5'";
        let res_good = evaluate_in_worktree(repo, None, "alpha", &good, Some(verify), Duration::from_secs(15)).await.unwrap();
        let res_bad = evaluate_in_worktree(repo, None, "beta", &bad, Some(verify), Duration::from_secs(15)).await.unwrap();

        assert!(res_good.verify_ran && res_good.verify_ok, "alpha powinna przejść test: {:?}", res_good);
        assert!(res_good.git_diff.contains("+    return a + b"), "brak diffu: {}", res_good.git_diff);
        assert!(res_bad.verify_ran && !res_bad.verify_ok, "beta powinna oblać test: {:?}", res_bad);

        // Oryginalne drzewo robocze pozostało nietknięte!
        let main_file = std::fs::read_to_string(repo.join("calc.py")).unwrap();
        assert!(main_file.contains("return a - b"), "główne repozytorium zostało zmodyfikowane przed zgodą!");

        // Ochrona przed ucieczką ze ścieżki (path traversal / .env).
        let (_, errs) = apply_patches(
            repo,
            &[
                FilePatch { path: "../escape.txt".into(), content: Some("x".into()), search: None, replace: None },
                FilePatch { path: ".env".into(), content: Some("SECRET=1".into()), search: None, replace: None },
            ],
        );
        assert_eq!(errs.len(), 2);
    }
}
