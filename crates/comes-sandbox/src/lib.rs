//! Piaskownica: miejsce, w którym COMES uruchamia kod, któremu nie ufa.
//!
//! Rdzeń zna tylko trait [`Sandbox`]. Jedyną implementacją jest [`UtmSandbox`],
//! która steruje maszyną wirtualną UTM przez `utmctl`. Nic z tego crate'a nie
//! wykonuje poleceń na hoście poza samym `utmctl`.

mod utm;

use std::path::PathBuf;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

pub use utm::{UtmSandbox, VmInfo, DEFAULT_UTMCTL};

#[derive(Debug, thiserror::Error)]
pub enum SandboxError {
    #[error("piaskownica nie jest skonfigurowana: ustaw sandbox.vm w config.toml (nazwa maszyny z UTM)")]
    NotConfigured,
    #[error("nie znaleziono utmctl pod ścieżką {0}; zainstaluj UTM albo ustaw sandbox.utmctl")]
    UtmctlMissing(PathBuf),
    #[error("w UTM nie ma maszyny \"{0}\"")]
    UnknownVm(String),
    #[error("utmctl {command} zakończył się kodem {status}: {stderr}")]
    Utmctl { command: String, status: i32, stderr: String },
    #[error("utmctl {0} nie odpowiedział w ciągu {1} s")]
    Timeout(String, u64),
    #[error(
        "maszyna \"{0}\" już działa i nie została uruchomiona przez COMES w trybie jednorazowym, \
         więc zmiany zostałyby na jej dysku; zatrzymaj ją i uruchom przez: comes sandbox start"
    )]
    NotDisposable(String),
    #[error("maszyna \"{0}\" nie działa; uruchom ją przez: comes sandbox start")]
    NotRunning(String),
    #[error("maszyna \"{0}\" wystartowała, ale agent gościa nie odpowiedział w ciągu {1} s; maszyna została zatrzymana")]
    AgentNotReady(String, u64),
    #[error("nieoczekiwana odpowiedź utmctl: {0}")]
    Malformed(String),
    #[error("błąd wejścia/wyjścia: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, SandboxError>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VmState {
    Stopped,
    Started,
    Paused,
    /// Stan przejściowy: uruchamianie, zatrzymywanie, wznawianie.
    Busy,
}

impl VmState {
    pub fn as_str(self) -> &'static str {
        match self {
            VmState::Stopped => "zatrzymana",
            VmState::Started => "działa",
            VmState::Paused => "wstrzymana",
            VmState::Busy => "w trakcie zmiany stanu",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GuestOs {
    #[default]
    Linux,
    Macos,
    Windows,
}

impl GuestOs {
    /// Polecenie bez skutków, którym sprawdzamy, czy agent gościa już odpowiada.
    pub fn probe(self) -> &'static [&'static str] {
        match self {
            GuestOs::Linux | GuestOs::Macos => &["/bin/sh", "-c", "exit 0"],
            GuestOs::Windows => &["cmd.exe", "/c", "exit 0"],
        }
    }
}

/// Sekcja `[sandbox]` w `config.toml`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SandboxConfig {
    /// Nazwa albo UUID maszyny w UTM. Bez tego piaskownica jest wyłączona.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vm: Option<String>,
    pub os: GuestOs,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub utmctl: Option<PathBuf>,
    pub boot_timeout_s: u64,
    pub exec_timeout_s: u64,
}

impl Default for SandboxConfig {
    fn default() -> Self {
        Self { vm: None, os: GuestOs::default(), utmctl: None, boot_timeout_s: 120, exec_timeout_s: 300 }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ExecOutput {
    /// Kod wyjścia polecenia w gościu.
    pub status: i32,
    pub stdout: String,
    pub stderr: String,
}

impl ExecOutput {
    pub fn success(&self) -> bool {
        self.status == 0
    }
}

#[async_trait]
pub trait Sandbox: Send + Sync {
    /// Nazwa maszyny lub środowiska.
    fn name(&self) -> &str;

    async fn state(&self) -> Result<VmState>;

    /// Uruchamia środowisko tak, żeby zmiany nie przetrwały zatrzymania, i czeka na gotowość.
    async fn start(&self) -> Result<()>;

    async fn stop(&self) -> Result<()>;

    /// Wykonuje polecenie w środowisku. Kod różny od zera nie jest błędem tej metody.
    async fn exec(&self, command: &[String], env: &[(String, String)], stdin: Option<&[u8]>) -> Result<ExecOutput>;

    /// Zapisuje plik w środowisku.
    async fn push(&self, guest_path: &str, content: &[u8]) -> Result<()>;

    /// Odczytuje plik ze środowiska.
    async fn pull(&self, guest_path: &str) -> Result<Vec<u8>>;
}
