//! Przekazanie zdestylowanego kontekstu do innego narzędzia lub modelu (ADR-011).
//!
//! Odbiorcą nie musi być Claude. Każdy cel implementuje [`HandoffTarget`]:
//! sam decyduje, jak sformatować kontekst i jak go dostarczyć.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::{CoreError, Result};

#[async_trait]
pub trait HandoffTarget: Send + Sync {
    /// Identyfikator celu, np. "claude", "lovable", "cursor".
    fn name(&self) -> &str;

    /// Formatuje zdestylowany kontekst pod potrzeby odbiorcy.
    fn format_payload(&self, distilled_context: &str) -> String;

    /// Dostarcza treść do celu (schowek, plik, API).
    async fn dispatch(&self, formatted_content: String) -> Result<()>;
}

/// Dokąd trafia treść.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SinkKind {
    /// Schowek systemowy. Wklejasz treść tam, gdzie chcesz.
    Clipboard,
    /// Plik pod ścieżką `path`.
    File,
    /// Standardowe wyjście.
    Stdout,
}

/// Dla kogo jest treść. Od tego zależy opakowanie kontekstu.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    /// Sam kontekst, bez dodatkowych instrukcji.
    #[default]
    Plain,
    /// Odbiorca pisze kod (np. Claude, Cursor).
    Code,
    /// Odbiorca buduje interfejs (np. Lovable, v0).
    Ui,
}

/// Wpis `[handoff.<nazwa>]` w `config.toml`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HandoffConfig {
    pub kind: SinkKind,
    #[serde(default)]
    pub profile: Profile,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
}

impl HandoffConfig {
    pub(crate) fn validate(&self, name: &str) -> Result<()> {
        match (self.kind, &self.path) {
            (SinkKind::File, None) => Err(CoreError::Config(format!(
                "[handoff.{name}] ma kind = \"file\", ale brakuje pola path"
            ))),
            (SinkKind::Clipboard | SinkKind::Stdout, Some(_)) => Err(CoreError::Config(format!(
                "[handoff.{name}]: pole path ma sens tylko przy kind = \"file\""
            ))),
            _ => Ok(()),
        }
    }
}

const CODE_HEADER: &str = "\
Przejmujesz zadanie programistyczne. Nie masz dostępu do wcześniejszej rozmowy: \
wszystko, co ustalono, jest poniżej. Trzymaj się podanych decyzji i technologii. \
Jeśli do wykonania zadania brakuje decyzji, zapytaj zamiast zgadywać. \
Oczekiwany wynik: działający kod z testami i krótka lista tego, co zostało niezweryfikowane.";

const UI_HEADER: &str = "\
Zbuduj interfejs użytkownika na podstawie poniższego opisu. Nie masz dostępu do wcześniejszej \
rozmowy: wszystko, co ustalono, jest poniżej. Zaproponuj ekrany, komponenty i ich stany \
(pusty, ładowanie, błąd). Tam, gdzie opis nie mówi o danych, użyj danych przykładowych \
i wyraźnie je oznacz.";

/// Cel zbudowany z konfiguracji: profil formatowania plus miejsce dostarczenia.
#[derive(Clone, Debug)]
pub struct ConfiguredTarget {
    name: String,
    config: HandoffConfig,
}

impl ConfiguredTarget {
    pub fn new(name: &str, config: HandoffConfig) -> Result<Self> {
        config.validate(name)?;
        Ok(Self { name: name.to_string(), config })
    }

    /// Cel dostępny zawsze, także bez wpisu w konfiguracji.
    pub fn stdout() -> Self {
        Self {
            name: "stdout".into(),
            config: HandoffConfig { kind: SinkKind::Stdout, profile: Profile::Plain, path: None },
        }
    }

    pub fn config(&self) -> &HandoffConfig {
        &self.config
    }

    /// Opis miejsca dostarczenia do pokazania użytkownikowi.
    pub fn destination(&self) -> String {
        match (self.config.kind, &self.config.path) {
            (SinkKind::Clipboard, _) => "schowek".into(),
            (SinkKind::File, Some(path)) => format!("plik {}", path.display()),
            (SinkKind::File, None) => "plik".into(),
            (SinkKind::Stdout, _) => "standardowe wyjście".into(),
        }
    }
}

#[async_trait]
impl HandoffTarget for ConfiguredTarget {
    fn name(&self) -> &str {
        &self.name
    }

    fn format_payload(&self, distilled_context: &str) -> String {
        match self.config.profile {
            Profile::Plain => distilled_context.to_string(),
            Profile::Code => format!("{CODE_HEADER}\n\n{distilled_context}"),
            Profile::Ui => format!("{UI_HEADER}\n\n{distilled_context}"),
        }
    }

    async fn dispatch(&self, formatted_content: String) -> Result<()> {
        match (self.config.kind, &self.config.path) {
            (SinkKind::Stdout, _) => {
                println!("{formatted_content}");
                Ok(())
            }
            (SinkKind::File, Some(path)) => {
                if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(path, formatted_content + "\n")?;
                Ok(())
            }
            (SinkKind::File, None) => Err(CoreError::Config(format!(
                "[handoff.{}] nie ma pola path",
                self.name
            ))),
            (SinkKind::Clipboard, _) => copy_to_clipboard(&formatted_content),
        }
    }
}

fn copy_to_clipboard(text: &str) -> Result<()> {
    if !cfg!(target_os = "macos") {
        return Err(CoreError::Handoff(
            "schowek jest obsługiwany tylko na macOS; użyj celu typu file albo stdout".into(),
        ));
    }
    let mut child = Command::new("/usr/bin/pbcopy")
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|e| CoreError::Handoff(format!("nie udało się uruchomić pbcopy: {e}")))?;
    child
        .stdin
        .take()
        .expect("stdin jest ustawiony na potok")
        .write_all(text.as_bytes())?;
    let status = child.wait()?;
    if !status.success() {
        return Err(CoreError::Handoff(format!("pbcopy zakończył się błędem: {status}")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(profile: Profile, kind: SinkKind, path: Option<PathBuf>) -> ConfiguredTarget {
        ConfiguredTarget::new("t", HandoffConfig { kind, profile, path }).unwrap()
    }

    #[test]
    fn profiles_wrap_context_differently() {
        let plain = target(Profile::Plain, SinkKind::Stdout, None).format_payload("KONTEKST");
        assert_eq!(plain, "KONTEKST");
        let code = target(Profile::Code, SinkKind::Stdout, None).format_payload("KONTEKST");
        assert!(code.starts_with("Przejmujesz zadanie programistyczne") && code.ends_with("\n\nKONTEKST"));
        let ui = target(Profile::Ui, SinkKind::Stdout, None).format_payload("KONTEKST");
        assert!(ui.starts_with("Zbuduj interfejs") && ui.ends_with("\n\nKONTEKST"));
    }

    #[tokio::test]
    async fn file_target_writes_payload_and_creates_directories() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out/handoff.md");
        let t = target(Profile::Plain, SinkKind::File, Some(path.clone()));
        assert_eq!(t.destination(), format!("plik {}", path.display()));
        t.dispatch("treść".into()).await.unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "treść\n");
        // Kolejne przekazanie nadpisuje poprzednie.
        t.dispatch("nowa".into()).await.unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "nowa\n");
    }

    #[test]
    fn config_validation_catches_path_mistakes() {
        let no_path = HandoffConfig { kind: SinkKind::File, profile: Profile::Plain, path: None };
        assert!(ConfiguredTarget::new("plik", no_path).unwrap_err().to_string().contains("brakuje pola path"));
        let stray = HandoffConfig { kind: SinkKind::Clipboard, profile: Profile::Code, path: Some("x".into()) };
        assert!(ConfiguredTarget::new("c", stray).is_err());
    }
}
