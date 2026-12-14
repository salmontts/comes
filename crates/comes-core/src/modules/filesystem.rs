//! System plików: drzewo, czytanie, szukanie, zapis i edycja.
//!
//! Zasady dostępu:
//! - czytanie w katalogu roboczym (tam, gdzie uruchomiono COMES) nie wymaga pytania,
//! - czytanie poza nim wymaga zgody, która obowiązuje dla tego katalogu do końca rozmowy,
//! - pliki wyglądające na sekrety wymagają zgody za każdym razem,
//! - plik z kluczami API COMES nie jest czytany ani zapisywany nigdy,
//! - każdy zapis i każda edycja wymagają zgody,
//! - zapis i edycję z tej rozmowy da się cofnąć (`fs_undo`), o ile nikt nie zmienił pliku w międzyczasie.

use std::cell::RefCell;
use std::path::{Component, Path, PathBuf};

use async_trait::async_trait;
use comes_llm::ToolDefinition;
use serde_json::{json, Value};

use super::{arg, clip, number, required, tool, Ctx, Env, Module, ToolOutcome, APPROVALS_FILE};
use crate::session::SessionSink;
use crate::Engine;

const TREE_ENTRIES: usize = 400;
const READ_LINES: usize = 400;
const READ_CHARS: usize = 24_000;
const READ_BYTES: u64 = 5 * 1024 * 1024;
const WRITE_BYTES: usize = 2 * 1024 * 1024;
const SEARCH_MATCHES: usize = 100;
const SEARCH_FILES: usize = 5_000;
const SEARCH_FILE_BYTES: u64 = 1024 * 1024;
/// Ile zmian z rozmowy pamięta `fs_undo`.
const UNDO_STEPS: usize = 50;
const DEFAULT_IGNORE: [&str; 7] = ["target", ".git", "node_modules", ".idea", ".DS_Store", "__pycache__", ".venv"];
/// Nazwy plików i katalogów, które zwykle zawierają sekrety.
const SECRET_NAMES: [&str; 9] = [".netrc", ".npmrc", ".pypirc", "id_rsa", "id_ed25519", "id_ecdsa", "credentials", "credentials.json", "secrets.json"];
const SECRET_DIRS: [&str; 5] = [".ssh", ".gnupg", ".aws", ".kube", "Keychains"];
const SECRET_EXTENSIONS: [&str; 5] = ["pem", "key", "p12", "pfx", "keychain-db"];

/// Zamienia ścieżkę podaną przez model na bezwzględną: `~` to katalog domowy, ścieżka względna
/// liczy się od katalogu roboczego. Składniki `.` i `..` są usuwane bez dotykania dysku.
pub fn resolve_path(root: &Path, raw: &str) -> PathBuf {
    let raw = raw.trim();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let path = match (raw.strip_prefix("~/"), raw == "~", home) {
        (Some(rest), _, Some(home)) => home.join(rest),
        (_, true, Some(home)) => home,
        _ if Path::new(raw).is_absolute() => PathBuf::from(raw),
        _ => root.join(raw),
    };
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                clean.pop();
            }
            other => clean.push(other),
        }
    }
    clean
}

/// Ścieżka po rozwiązaniu dowiązań. Dla pliku, którego jeszcze nie ma, rozwiązywany jest najdłuższy istniejący przodek.
fn canonical(path: &Path) -> PathBuf {
    if let Ok(real) = std::fs::canonicalize(path) {
        return real;
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) if parent != path => canonical(parent).join(name),
        _ => path.to_path_buf(),
    }
}

pub struct FilesystemModule {
    root: PathBuf,
    /// Katalog danych COMES; w nim są pliki, których model nie może ruszać.
    home: Option<PathBuf>,
    ignore: Vec<String>,
    /// Katalogi poza katalogiem roboczym, na których czytanie użytkownik pozwolił w tej rozmowie.
    approved: RefCell<Vec<PathBuf>>,
    /// Zmiany z tej rozmowy, od najstarszej. Ostatnią cofa `fs_undo`.
    undo: RefCell<Vec<Change>>,
}

/// Jeden zapis albo edycja: co było w pliku przed nią i co po niej.
struct Change {
    path: PathBuf,
    /// `None`: pliku wcześniej nie było.
    before: Option<String>,
    after: String,
}

/// Czego szukać w treści plików.
enum Needle {
    Text(String),
    Regex(regex::Regex),
}

impl Needle {
    fn new(pattern: &str, regex: bool) -> Result<Self, String> {
        if regex {
            // Limit rozmiaru chroni przed wzorcem, którego automat zjadłby całą pamięć.
            regex::RegexBuilder::new(pattern)
                .case_insensitive(true)
                .size_limit(1 << 20)
                .build()
                .map(Needle::Regex)
                .map_err(|e| format!("Niepoprawne wyrażenie regularne: {e}"))
        } else {
            Ok(Needle::Text(pattern.to_lowercase()))
        }
    }

    fn matches(&self, line: &str) -> bool {
        match self {
            Needle::Text(text) => line.to_lowercase().contains(text),
            Needle::Regex(regex) => regex.is_match(line),
        }
    }
}

impl FilesystemModule {
    pub fn new(env: &Env, config: &toml::Table) -> Self {
        let ignore = match config.get("ignore").and_then(|v| v.as_array()) {
            Some(names) => names.iter().filter_map(|n| n.as_str()).map(String::from).collect(),
            None => DEFAULT_IGNORE.iter().map(|n| n.to_string()).collect(),
        };
        Self { root: canonical(&env.cwd), home: env.home.as_deref().map(canonical), ignore, approved: RefCell::new(Vec::new()), undo: RefCell::new(Vec::new()) }
    }

    fn resolve(&self, raw: &str) -> PathBuf {
        canonical(&resolve_path(&self.root, raw))
    }

    fn ignored(&self, path: &Path) -> bool {
        path.file_name().is_some_and(|name| self.ignore.iter().any(|i| name.to_string_lossy() == *i))
    }

    /// Plik z kluczami API COMES. Jego treść nie może trafić do rozmowy.
    fn is_keys_file(&self, path: &Path) -> bool {
        self.home.as_ref().is_some_and(|home| path == home.join(".env"))
    }

    /// Pliki, których model nie zapisuje: klucze i lista zatwierdzonych wtyczek.
    fn write_forbidden(&self, path: &Path) -> Option<&'static str> {
        let home = self.home.as_ref()?;
        if path == home.join(".env") {
            return Some("To plik z kluczami API COMES. Klucze wpisuje się tylko w zamaskowanym polu (/key).");
        }
        if path == home.join("plugins").join(APPROVALS_FILE) {
            return Some("To lista wtyczek zatwierdzonych przez użytkownika. Wtyczkę zatwierdza użytkownik komendą /plugins enable.");
        }
        None
    }

    fn looks_secret(path: &Path) -> bool {
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let extension = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        name.starts_with(".env")
            || SECRET_NAMES.contains(&name.as_str())
            || SECRET_EXTENSIONS.contains(&extension.as_str())
            || path.components().any(|c| SECRET_DIRS.contains(&c.as_os_str().to_string_lossy().as_ref()))
    }

    fn inside_allowed(&self, path: &Path) -> bool {
        path.starts_with(&self.root) || self.approved.borrow().iter().any(|dir| path.starts_with(dir))
    }

    /// Sprawdza, czy model może przeczytać tę ścieżkę; w razie potrzeby pyta użytkownika.
    async fn allow_read(&self, ui: &mut dyn SessionSink, path: &Path) -> Result<(), String> {
        if self.is_keys_file(path) {
            return Err("To plik z kluczami API COMES. Nie czytam go: klucze nie mogą trafić do rozmowy.".into());
        }
        if Self::looks_secret(path) && path.is_file() {
            let question = format!("Plik {} może zawierać sekrety (klucze, hasła). Jego treść trafi do modelu. Przeczytać?", path.display());
            if !ui.confirm(&question).await {
                return Err("Użytkownik nie zgodził się na przeczytanie tego pliku.".into());
            }
        }
        if !self.inside_allowed(path) {
            let dir = if path.is_dir() { path.to_path_buf() } else { path.parent().unwrap_or(path).to_path_buf() };
            let question = format!(
                "Model chce czytać poza katalogiem roboczym: {}. Pozwolić na ten katalog do końca rozmowy?",
                dir.display()
            );
            if !ui.confirm(&question).await {
                return Err(format!("Użytkownik nie zgodził się na czytanie poza katalogiem roboczym ({}).", self.root.display()));
            }
            self.approved.borrow_mut().push(dir);
        }
        Ok(())
    }

    fn is_binary(bytes: &[u8]) -> bool {
        bytes.iter().take(8_000).any(|b| *b == 0)
    }

    fn children(&self, dir: &Path) -> Vec<PathBuf> {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
            .map(|entries| entries.filter_map(|e| e.ok().map(|e| e.path())).collect())
            .unwrap_or_default();
        entries.retain(|path| !self.ignored(path));
        // Katalogi przed plikami, potem alfabetycznie.
        entries.sort_by_key(|path| (!path.is_dir(), path.file_name().map(|n| n.to_string_lossy().to_lowercase())));
        entries
    }

    fn tree(&self, dir: &Path, max_depth: usize) -> String {
        fn walk(module: &FilesystemModule, dir: &Path, depth: usize, max_depth: usize, lines: &mut Vec<String>, skipped: &mut usize) {
            for path in module.children(dir) {
                if lines.len() >= TREE_ENTRIES {
                    *skipped += 1;
                    continue;
                }
                let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                let link = std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink());
                let indent = "  ".repeat(depth);
                if link {
                    lines.push(format!("{indent}{name} (dowiązanie)"));
                } else if path.is_dir() {
                    lines.push(format!("{indent}{name}/"));
                    if depth + 1 < max_depth {
                        walk(module, &path, depth + 1, max_depth, lines, skipped);
                    }
                } else {
                    lines.push(format!("{indent}{name}"));
                }
            }
        }
        let mut lines = vec![format!("{}/", dir.display())];
        let mut skipped = 0;
        walk(self, dir, 1, max_depth + 1, &mut lines, &mut skipped);
        if skipped > 0 {
            lines.push(format!("(pominięto pozycji: {skipped}; podaj głębszą ścieżkę albo mniejszą głębokość)"));
        }
        lines.join("\n")
    }

    fn read(path: &Path, start: Option<i64>, end: Option<i64>) -> ToolOutcome {
        let size = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?.len();
        if size > READ_BYTES {
            return Err(format!("Plik ma {size} bajtów; czytam najwyżej {READ_BYTES}. Użyj fs_search, żeby znaleźć potrzebny fragment."));
        }
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        if Self::is_binary(&bytes) {
            return Err(format!("{} to plik binarny.", path.display()));
        }
        let text = String::from_utf8_lossy(&bytes);
        let lines: Vec<&str> = text.lines().collect();
        if lines.is_empty() {
            return Ok(format!("{} jest pusty.", path.display()));
        }
        let first = start.unwrap_or(1).max(1) as usize;
        if first > lines.len() {
            return Err(format!("Plik ma {} linii, a start_line to {first}.", lines.len()));
        }
        let last = end.map_or(first + READ_LINES - 1, |e| e.max(first as i64) as usize).min(lines.len());
        let mut out = String::new();
        let mut shown_to = first - 1;
        for (offset, line) in lines[first - 1..last].iter().enumerate() {
            let numbered = format!("{:>5}  {line}\n", first + offset);
            if out.len() + numbered.len() > READ_CHARS && !out.is_empty() {
                break;
            }
            out.push_str(&numbered);
            shown_to = first + offset;
        }
        out.push_str(&format!("({}: linie {first}–{shown_to} z {}", path.display(), lines.len()));
        if shown_to < lines.len() {
            out.push_str(&format!("; dalej: start_line={}", shown_to + 1));
        }
        out.push(')');
        Ok(out)
    }

    fn search(&self, base: &Path, pattern: &str, needle: &Needle) -> String {
        let mut stack = vec![base.to_path_buf()];
        let (mut matches, mut files_hit, mut scanned, mut cut) = (Vec::new(), 0, 0, false);
        while let Some(path) = stack.pop() {
            if std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) && path != base {
                continue;
            }
            if path.is_dir() {
                // Odwrócona kolejność, bo stos oddaje od końca.
                stack.extend(self.children(&path).into_iter().rev());
                continue;
            }
            if Self::looks_secret(&path) || self.is_keys_file(&path) {
                continue;
            }
            if scanned >= SEARCH_FILES || matches.len() >= SEARCH_MATCHES {
                cut = true;
                break;
            }
            scanned += 1;
            let small = std::fs::metadata(&path).is_ok_and(|m| m.len() <= SEARCH_FILE_BYTES);
            let Some(bytes) = small.then(|| std::fs::read(&path).ok()).flatten().filter(|b| !Self::is_binary(b)) else { continue };
            let text = String::from_utf8_lossy(&bytes);
            let shown = path.strip_prefix(base).ok().filter(|p| !p.as_os_str().is_empty()).unwrap_or(&path).display().to_string();
            let before = matches.len();
            for (number, line) in text.lines().enumerate() {
                if needle.matches(line) {
                    matches.push(format!("{shown}:{}: {}", number + 1, clip(line.trim(), 200)));
                    if matches.len() >= SEARCH_MATCHES {
                        cut = true;
                        break;
                    }
                }
            }
            if matches.len() > before {
                files_hit += 1;
            }
        }
        if matches.is_empty() {
            return format!("Brak trafień dla \"{pattern}\" w {} (przejrzano plików: {scanned}).", base.display());
        }
        let mut out = matches.join("\n");
        out.push_str(&format!("\n(trafień: {} w {files_hit} plikach, w {}", matches.len(), base.display()));
        if cut {
            out.push_str("; wynik obcięty, zawęź ścieżkę albo wzorzec");
        }
        out.push(')');
        out
    }

    fn plugin_warning(&self, path: &Path) -> &'static str {
        match &self.home {
            Some(home) if path.starts_with(home.join("plugins")) => {
                " Uwaga: to katalog wtyczek COMES. Zapisany tu kod będzie mógł zostać uruchomiony, gdy zatwierdzisz wtyczkę."
            }
            _ => "",
        }
    }

    async fn write(&self, ui: &mut dyn SessionSink, path: &Path, content: &str) -> ToolOutcome {
        if let Some(reason) = self.write_forbidden(path) {
            return Err(reason.into());
        }
        if content.len() > WRITE_BYTES {
            return Err(format!("Treść ma {} bajtów; zapisuję najwyżej {WRITE_BYTES}.", content.len()));
        }
        if path.is_dir() {
            return Err(format!("{} to katalog.", path.display()));
        }
        let existing = std::fs::read_to_string(path).ok();
        let what = match &existing {
            Some(old) => format!("Nadpisze istniejący plik ({} linii)", old.lines().count()),
            None => "Nowy plik".to_string(),
        };
        let question = format!(
            "Zapisać plik {}? {what}: {} linii, {} bajtów.{}",
            path.display(),
            content.lines().count(),
            content.len(),
            self.plugin_warning(path)
        );
        if !ui.confirm(&question).await {
            return Err("Użytkownik nie zgodził się na zapis. Plik nie został zmieniony.".into());
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        std::fs::write(path, content).map_err(|e| format!("{}: {e}", path.display()))?;
        self.remember(path, existing, content.to_string());
        Ok(format!("Zapisano {} ({} linii).", path.display(), content.lines().count()))
    }

    async fn edit(&self, ui: &mut dyn SessionSink, path: &Path, old: &str, new: &str) -> ToolOutcome {
        if let Some(reason) = self.write_forbidden(path) {
            return Err(reason.into());
        }
        if self.is_keys_file(path) {
            return Err("To plik z kluczami API COMES.".into());
        }
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        match text.matches(old).count() {
            0 => return Err("Nie znalazłem old_text w pliku. Przeczytaj plik (fs_read) i podaj fragment dokładnie, razem z wcięciami.".into()),
            1 => {}
            count => return Err(format!("old_text występuje w pliku {count} razy. Podaj dłuższy fragment, który wskazuje jedno miejsce.")),
        }
        let preview = |text: &str| {
            let mut lines = text.lines();
            let first = clip(lines.next().unwrap_or_default().trim(), 90);
            match lines.count() {
                0 => first,
                more => format!("{first} (+{more} linii)"),
            }
        };
        let question =
            format!("Zmienić plik {}?\n- {}\n+ {}{}", path.display(), preview(old), preview(new), self.plugin_warning(path));
        if !ui.confirm(&question).await {
            return Err("Użytkownik nie zgodził się na zmianę. Plik nie został zmieniony.".into());
        }
        let changed = text.replacen(old, new, 1);
        std::fs::write(path, &changed).map_err(|e| format!("{}: {e}", path.display()))?;
        self.remember(path, Some(text), changed);
        Ok(format!("Zmieniono {}.", path.display()))
    }

    fn remember(&self, path: &Path, before: Option<String>, after: String) {
        let mut undo = self.undo.borrow_mut();
        undo.push(Change { path: path.to_path_buf(), before, after });
        if undo.len() > UNDO_STEPS {
            undo.remove(0);
        }
    }

    /// Cofa ostatnią zmianę z tej rozmowy. Odmawia, gdy plik od tego czasu zmienił ktoś inny.
    async fn undo(&self, ui: &mut dyn SessionSink) -> ToolOutcome {
        let Some(change) = self.undo.borrow_mut().pop() else {
            return Err("W tej rozmowie nie zmieniłem jeszcze żadnego pliku (albo wszystko już cofnięto).".into());
        };
        let current = std::fs::read_to_string(&change.path).ok();
        if current.as_deref() != Some(change.after.as_str()) {
            return Err(format!(
                "{} zmienił się od mojej ostatniej zmiany (albo zniknął). Nie cofam, żeby nie skasować cudzej pracy.",
                change.path.display()
            ));
        }
        let what = match &change.before {
            Some(before) => format!("Przywrócić poprzednią treść pliku {} ({} linii)?", change.path.display(), before.lines().count()),
            None => format!("Usunąć plik {}, który utworzyłem w tej rozmowie?", change.path.display()),
        };
        if !ui.confirm(&what).await {
            self.undo.borrow_mut().push(change);
            return Err("Użytkownik nie zgodził się na cofnięcie. Plik nie został zmieniony.".into());
        }
        let left = self.undo.borrow().len();
        match &change.before {
            Some(before) => {
                std::fs::write(&change.path, before).map_err(|e| format!("{}: {e}", change.path.display()))?;
                Ok(format!("Przywrócono poprzednią treść {}. Do cofnięcia zostało zmian: {left}.", change.path.display()))
            }
            None => {
                std::fs::remove_file(&change.path).map_err(|e| format!("{}: {e}", change.path.display()))?;
                Ok(format!("Usunięto {}. Do cofnięcia zostało zmian: {left}.", change.path.display()))
            }
        }
    }
}

#[async_trait(?Send)]
impl Module for FilesystemModule {
    fn name(&self) -> &str {
        "filesystem"
    }

    fn instructions(&self) -> String {
        format!(
            "Masz dostęp do plików na komputerze użytkownika. Ścieżki względne liczą się od katalogu roboczego {}. \
             fs_tree pokazuje strukturę katalogu, fs_read czyta plik z numerami linii, fs_search szuka tekstu w treści plików. \
             fs_write tworzy albo nadpisuje plik, fs_edit zamienia jeden fragment pliku na inny, fs_undo cofa ostatnią zmianę z tej rozmowy. Zapis i edycja wymagają zgody \
             użytkownika, więc najpierw powiedz krótko, co i po co zmieniasz, a zanim zmienisz plik, przeczytaj go. \
             Czytanie poza katalogiem roboczym też wymaga zgody.",
            self.root.display()
        )
    }

    fn tools(&self) -> Vec<ToolDefinition> {
        let path = |about: &str| json!({"type": "string", "description": about});
        vec![
            tool(
                "fs_tree",
                "Pokazuje drzewo katalogów i plików. Pomija katalogi robocze narzędzi (target, .git, node_modules).",
                json!({"path": path("Katalog (domyślnie katalog roboczy)"),
                       "max_depth": {"type": "integer", "description": "Ile poziomów w głąb, od 1 do 8 (domyślnie 3)"}}),
                &[],
            ),
            tool(
                "fs_read",
                "Czyta plik tekstowy z numerami linii. Długie pliki czytaj fragmentami.",
                json!({"path": path("Ścieżka pliku"),
                       "start_line": {"type": "integer", "description": "Pierwsza linia (domyślnie 1)"},
                       "end_line": {"type": "integer", "description": "Ostatnia linia (domyślnie 400 linii od początku fragmentu)"}}),
                &["path"],
            ),
            tool(
                "fs_search",
                "Szuka tekstu w treści plików w katalogu, bez rozróżniania wielkości liter. Zwraca plik, numer linii i linię.",
                json!({"path": path("Katalog albo plik (domyślnie katalog roboczy)"),
                       "pattern": {"type": "string", "description": "Szukany tekst (dosłownie, chyba że regex=true)"},
                       "regex": {"type": "boolean", "description": "Traktuj pattern jako wyrażenie regularne (składnia Rust regex), np. \"fn \\w+_test\""}}),
                &["pattern"],
            ),
            tool(
                "fs_write",
                "Tworzy plik albo nadpisuje go w całości. Użytkownik musi to potwierdzić.",
                json!({"path": path("Ścieżka pliku"), "content": {"type": "string", "description": "Cała nowa treść pliku"}}),
                &["path", "content"],
            ),
            tool(
                "fs_edit",
                "Zamienia jeden fragment pliku na inny. old_text musi wystąpić w pliku dokładnie raz. Użytkownik musi to potwierdzić.",
                json!({"path": path("Ścieżka pliku"),
                       "old_text": {"type": "string", "description": "Fragment do zastąpienia, dokładnie jak w pliku"},
                       "new_text": {"type": "string", "description": "Nowa treść tego fragmentu"}}),
                &["path", "old_text", "new_text"],
            ),
            tool(
                "fs_undo",
                "Cofa ostatni zapis albo edycję z tej rozmowy (kolejne wywołania cofają wcześniejsze). Użytkownik musi to potwierdzić.",
                json!({}),
                &[],
            ),
        ]
    }

    fn status(&self, _engine: &Engine) -> String {
        format!("katalog roboczy: {}", self.root.display())
    }

    async fn call(&self, _engine: &mut Engine, ui: &mut dyn SessionSink, _ctx: &Ctx, tool: &str, args: &Value) -> ToolOutcome {
        // Argumentów tekstowych zapisu nie przycinamy: białe znaki w treści pliku są istotne.
        let raw = |key: &str| args.get(key).and_then(Value::as_str).ok_or_else(|| format!("brak argumentu \"{key}\""));
        match tool {
            "fs_tree" => {
                let dir = self.resolve(arg(args, "path").unwrap_or("."));
                if !dir.is_dir() {
                    return Err(format!("{} nie jest katalogiem.", dir.display()));
                }
                self.allow_read(ui, &dir).await?;
                Ok(self.tree(&dir, number(args, "max_depth").unwrap_or(3).clamp(1, 8) as usize))
            }
            "fs_read" => {
                let path = self.resolve(required(args, "path")?);
                if path.is_dir() {
                    return Err(format!("{} to katalog. Użyj fs_tree.", path.display()));
                }
                if !path.exists() {
                    return Err(format!("Nie ma pliku {}.", path.display()));
                }
                self.allow_read(ui, &path).await?;
                Self::read(&path, number(args, "start_line"), number(args, "end_line"))
            }
            "fs_search" => {
                let base = self.resolve(arg(args, "path").unwrap_or("."));
                if !base.exists() {
                    return Err(format!("Nie ma ścieżki {}.", base.display()));
                }
                let pattern = required(args, "pattern")?;
                let regex = args.get("regex").is_some_and(|v| v == true || v == "true");
                let needle = Needle::new(pattern, regex)?;
                self.allow_read(ui, &base).await?;
                Ok(self.search(&base, pattern, &needle))
            }
            "fs_write" => self.write(ui, &self.resolve(required(args, "path")?), raw("content")?).await,
            "fs_edit" => {
                let path = self.resolve(required(args, "path")?);
                let old = raw("old_text")?;
                if old.is_empty() {
                    return Err("old_text nie może być pusty.".into());
                }
                self.edit(ui, &path, old, raw("new_text")?).await
            }
            "fs_undo" => self.undo(ui).await,
            other => Err(format!("wtyczka filesystem nie ma narzędzia \"{other}\"")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::Ui;
    use super::*;

    struct Fixture {
        work: tempfile::TempDir,
        home: tempfile::TempDir,
        outside: tempfile::TempDir,
        engine: Engine,
        module: FilesystemModule,
        ui: Ui,
    }

    fn fixture() -> Fixture {
        let (work, home, outside) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let engine = Engine::open(home.path()).unwrap();
        for (path, content) in [
            ("src/main.rs", "fn main() {\n    println!(\"Cześć\");\n}\n"),
            ("src/lib.rs", "pub fn answer() -> u32 {\n    42\n}\n"),
            ("README.md", "# Projekt\nOdpowiedź to 42.\n"),
            ("target/debug/build.log", "42 42 42\n"),
            (".git/config", "42\n"),
            (".env", "TAJNE=42\n"),
        ] {
            let path = work.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        std::fs::write(outside.path().join("notatka.txt"), "poza katalogiem\n").unwrap();
        let env = Env { home: Some(home.path().to_path_buf()), cwd: work.path().to_path_buf() };
        let module = FilesystemModule::new(&env, &toml::Table::new());
        Fixture { work, home, outside, engine, module, ui: Ui::default() }
    }

    impl Fixture {
        async fn call(&mut self, tool: &str, args: Value) -> ToolOutcome {
            self.module.call(&mut self.engine, &mut self.ui, &Ctx::default(), tool, &args).await
        }
        fn file(&self, path: &str) -> String {
            std::fs::read_to_string(self.work.path().join(path)).unwrap()
        }
    }

    #[tokio::test]
    async fn tree_read_and_search_work_inside_the_working_directory_without_asking() {
        let mut f = fixture();
        let tree = f.call("fs_tree", json!({})).await.unwrap();
        assert!(tree.contains("  src/\n    lib.rs\n    main.rs") && tree.contains("  README.md"), "{tree}");
        assert!(!tree.contains("target") && !tree.contains(".git"), "śmieci są pomijane:\n{tree}");
        let shallow = f.call("fs_tree", json!({"max_depth": 1})).await.unwrap();
        assert!(shallow.contains("src/") && !shallow.contains("main.rs"));

        let read = f.call("fs_read", json!({"path": "src/main.rs"})).await.unwrap();
        assert!(read.starts_with("    1  fn main() {\n    2      println!(\"Cześć\");\n    3  }\n"), "{read}");
        assert!(read.contains("linie 1–3 z 3"));
        let part = f.call("fs_read", json!({"path": "src/main.rs", "start_line": 2, "end_line": "2"})).await.unwrap();
        assert!(part.starts_with("    2      println!") && part.contains("linie 2–2 z 3; dalej: start_line=3"), "{part}");

        let found = f.call("fs_search", json!({"pattern": "42"})).await.unwrap();
        assert!(found.contains("README.md:2: Odpowiedź to 42.") && found.contains("src/lib.rs:2: 42"), "{found}");
        assert!(!found.contains("build.log") && !found.contains(".env"), "szukanie omija śmieci i sekrety:\n{found}");
        assert!(f.call("fs_search", json!({"pattern": "CZEŚĆ"})).await.unwrap().contains("main.rs:2"), "bez rozróżniania wielkości liter");
        assert!(f.call("fs_search", json!({"pattern": "nie ma takiego"})).await.unwrap().starts_with("Brak trafień"));

        assert!(f.ui.asked.is_empty(), "czytanie w katalogu roboczym nie wymaga pytania: {:?}", f.ui.asked);
        for (tool, args) in [("fs_read", json!({"path": "src"})), ("fs_read", json!({"path": "nie-ma.rs"})), ("fs_tree", json!({"path": "README.md"}))] {
            assert!(f.call(tool, args).await.is_err());
        }
    }

    #[tokio::test]
    async fn writing_and_editing_always_need_the_users_yes() {
        let mut f = fixture();
        let refused = f.call("fs_write", json!({"path": "notes/plan.md", "content": "# Plan\n"})).await.unwrap_err();
        assert!(refused.contains("nie zgodził się") && !f.work.path().join("notes").exists());
        assert!(f.ui.asked[0].contains("notes/plan.md") && f.ui.asked[0].contains("Nowy plik: 1 linii"), "{:?}", f.ui.asked);
        let refused = f.call("fs_edit", json!({"path": "src/lib.rs", "old_text": "    42", "new_text": "    43"})).await.unwrap_err();
        assert!(refused.contains("nie zgodził się") && f.file("src/lib.rs").contains("42"));
        assert!(f.ui.asked[1].contains("- 42") && f.ui.asked[1].contains("+ 43"), "{:?}", f.ui.asked);

        f.ui.confirm = true;
        f.call("fs_write", json!({"path": "notes/plan.md", "content": "# Plan\n  wcięcie zostaje\n"})).await.unwrap();
        assert_eq!(f.file("notes/plan.md"), "# Plan\n  wcięcie zostaje\n");
        f.call("fs_write", json!({"path": "notes/plan.md", "content": "nowa treść\n"})).await.unwrap();
        assert!(f.ui.asked.last().unwrap().contains("Nadpisze istniejący plik (2 linii)"));
        f.call("fs_edit", json!({"path": "src/lib.rs", "old_text": "    42", "new_text": "    43"})).await.unwrap();
        assert_eq!(f.file("src/lib.rs"), "pub fn answer() -> u32 {\n    43\n}\n");

        // Fragment musi wskazywać dokładnie jedno miejsce.
        std::fs::write(f.work.path().join("dwa.txt"), "x\nx\n").unwrap();
        assert!(f.call("fs_edit", json!({"path": "dwa.txt", "old_text": "x", "new_text": "y"})).await.unwrap_err().contains("2 razy"));
        assert!(f.call("fs_edit", json!({"path": "dwa.txt", "old_text": "z", "new_text": "y"})).await.unwrap_err().contains("Nie znalazłem"));
        assert!(f.call("fs_edit", json!({"path": "dwa.txt", "old_text": "", "new_text": "y"})).await.is_err());
    }

    #[tokio::test]
    async fn secrets_and_paths_outside_the_working_directory_are_guarded() {
        let mut f = fixture();
        let outside = f.outside.path().join("notatka.txt").display().to_string();

        // Poza katalogiem roboczym: bez zgody nic, ze zgodą katalog jest dostępny do końca rozmowy.
        assert!(f.call("fs_read", json!({"path": outside})).await.unwrap_err().contains("poza katalogiem roboczym"));
        f.ui.confirm = true;
        assert!(f.call("fs_read", json!({"path": outside})).await.unwrap().contains("poza katalogiem"));
        let questions = f.ui.asked.len();
        f.call("fs_tree", json!({"path": f.outside.path().display().to_string()})).await.unwrap();
        assert_eq!(f.ui.asked.len(), questions, "o ten sam katalog nie pyta drugi raz");
        // „..” nie wyprowadza poza katalog po cichu.
        f.ui.confirm = false;
        assert!(f.call("fs_tree", json!({"path": "../.."})).await.is_err());

        // Plik wyglądający na sekret: pytanie za każdym razem, także w katalogu roboczym.
        assert!(f.call("fs_read", json!({"path": ".env"})).await.unwrap_err().contains("nie zgodził się"));
        assert!(f.ui.asked.last().unwrap().contains("sekrety"));

        // Klucze API COMES i lista zatwierdzonych wtyczek: nigdy, nawet za zgodą.
        f.ui.confirm = true;
        std::fs::write(f.home.path().join(".env"), "GEMINI_API_KEY=prawdziwy\n").unwrap();
        let keys = f.home.path().join(".env").display().to_string();
        let asked = f.ui.asked.len();
        assert!(f.call("fs_read", json!({"path": keys})).await.unwrap_err().contains("kluczami API"));
        assert!(f.call("fs_write", json!({"path": keys, "content": "X=1\n"})).await.unwrap_err().contains("kluczami API"));
        assert!(f.call("fs_edit", json!({"path": keys, "old_text": "prawdziwy", "new_text": "x"})).await.is_err());
        let approvals = f.home.path().join("plugins").join(APPROVALS_FILE).display().to_string();
        assert!(f.call("fs_write", json!({"path": approvals, "content": "{}"})).await.unwrap_err().contains("zatwierdza użytkownik"));
        assert_eq!(f.ui.asked.len(), asked, "o zakazane pliki nawet nie pyta");
        assert_eq!(std::fs::read_to_string(f.home.path().join(".env")).unwrap(), "GEMINI_API_KEY=prawdziwy\n");

        // Zapis do katalogu wtyczek jest możliwy, ale pytanie ostrzega, że to kod do uruchomienia.
        let plugin = f.home.path().join("plugins/nowa/run").display().to_string();
        f.call("fs_write", json!({"path": plugin, "content": "#!/bin/sh\n"})).await.unwrap();
        assert!(f.ui.asked.last().unwrap().contains("katalog wtyczek"));
    }

    #[tokio::test]
    async fn search_understands_regular_expressions() {
        let mut f = fixture();
        let found = f.call("fs_search", json!({"pattern": r"fn \w+\(\) -> u\d+", "regex": true})).await.unwrap();
        assert!(found.contains("lib.rs:1:") && !found.contains("main.rs"), "{found}");
        let literal = f.call("fs_search", json!({"pattern": r"\w+\("})).await.unwrap();
        assert!(literal.starts_with("Brak trafień"), "bez regex=true wzorzec jest dosłowny: {literal}");
        let bad = f.call("fs_search", json!({"pattern": "(", "regex": true})).await.unwrap_err();
        assert!(bad.contains("wyrażenie regularne"), "{bad}");
    }

    #[tokio::test]
    async fn undo_reverts_the_sessions_changes_newest_first_and_never_clobbers_foreign_edits() {
        let mut f = fixture();
        f.ui.confirm = true;
        assert!(f.call("fs_undo", json!({})).await.is_err(), "nic jeszcze nie zmieniono");
        f.call("fs_edit", json!({"path": "src/lib.rs", "old_text": "42", "new_text": "43"})).await.unwrap();
        f.call("fs_write", json!({"path": "nowy.txt", "content": "nowy\n"})).await.unwrap();

        // Odmowa zostawia zmianę na stosie.
        f.ui.confirm = false;
        assert!(f.call("fs_undo", json!({})).await.is_err());
        assert!(f.work.path().join("nowy.txt").exists());

        f.ui.confirm = true;
        f.call("fs_undo", json!({})).await.unwrap();
        assert!(!f.work.path().join("nowy.txt").exists(), "plik utworzony w rozmowie znika");
        f.call("fs_undo", json!({})).await.unwrap();
        assert_eq!(f.file("src/lib.rs"), "pub fn answer() -> u32 {\n    42\n}\n");

        // Ktoś zmienił plik po nas: cofnięcie nie nadpisuje jego pracy.
        f.call("fs_edit", json!({"path": "README.md", "old_text": "42", "new_text": "43"})).await.unwrap();
        std::fs::write(f.work.path().join("README.md"), "cudza zmiana\n").unwrap();
        let refused = f.call("fs_undo", json!({})).await.unwrap_err();
        assert!(refused.contains("zmienił się"), "{refused}");
        assert_eq!(f.file("README.md"), "cudza zmiana\n");
    }

    #[test]
    fn paths_are_resolved_against_the_working_directory_and_home() {
        let root = Path::new("/praca/projekt");
        assert_eq!(resolve_path(root, "src/../README.md"), Path::new("/praca/projekt/README.md"));
        assert_eq!(resolve_path(root, "./a/./b"), Path::new("/praca/projekt/a/b"));
        assert_eq!(resolve_path(root, "/etc/hosts"), Path::new("/etc/hosts"));
        assert_eq!(resolve_path(root, "../../.."), Path::new("/"));
        if let Some(home) = std::env::var_os("HOME") {
            assert_eq!(resolve_path(root, "~/notatki.md"), Path::new(&home).join("notatki.md"));
        }
    }
}
