use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::{ExecOutput, Result, Sandbox, SandboxConfig, SandboxError, VmState};

pub const DEFAULT_UTMCTL: &str = "/Applications/UTM.app/Contents/MacOS/utmctl";
/// Krótkie polecenia sterujące (list, status, start, stop).
const CONTROL_TIMEOUT: Duration = Duration::from_secs(60);
const PROBE_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Clone, Debug, PartialEq)]
pub struct VmInfo {
    pub uuid: String,
    pub state: VmState,
    pub name: String,
}

fn parse_state(word: &str) -> Result<VmState> {
    Ok(match word.trim() {
        "stopped" => VmState::Stopped,
        "started" => VmState::Started,
        "paused" => VmState::Paused,
        "starting" | "stopping" | "pausing" | "resuming" => VmState::Busy,
        other => return Err(SandboxError::Malformed(format!("nieznany stan maszyny: {other}"))),
    })
}

/// Wynik `utmctl list`: nagłówek, potem `UUID stan nazwa` (nazwa może zawierać spacje).
fn parse_list(output: &str) -> Result<Vec<VmInfo>> {
    output
        .lines()
        .skip(1)
        .filter(|l| !l.trim().is_empty())
        .map(|line| {
            let mut parts = line.split_whitespace();
            let (Some(uuid), Some(state)) = (parts.next(), parts.next()) else {
                return Err(SandboxError::Malformed(format!("wiersz listy: {line}")));
            };
            Ok(VmInfo { uuid: uuid.into(), state: parse_state(state)?, name: parts.collect::<Vec<_>>().join(" ") })
        })
        .collect()
}

/// Maszyna wirtualna UTM sterowana przez `utmctl`.
///
/// Maszyna jest uruchamiana z `--disposable`: UTM nie zapisuje wtedy zmian na
/// dysku. Polecenia są wykonywane tylko w maszynie, którą w tym trybie
/// uruchomił COMES; świadczy o tym plik znacznika w katalogu danych.
pub struct UtmSandbox {
    utmctl: PathBuf,
    vm: String,
    config: SandboxConfig,
    marker: PathBuf,
}

struct Raw {
    status: i32,
    stdout: Vec<u8>,
    stderr: String,
}

impl UtmSandbox {
    /// `marker` to plik, w którym COMES zapisuje, że sam uruchomił maszynę jako jednorazową.
    pub fn new(config: &SandboxConfig, marker: &Path) -> Result<Self> {
        let vm = config.vm.as_deref().map(str::trim).filter(|v| !v.is_empty()).ok_or(SandboxError::NotConfigured)?;
        let utmctl = Self::utmctl_path(config)?;
        Ok(Self { utmctl, vm: vm.to_string(), config: config.clone(), marker: marker.to_path_buf() })
    }

    fn utmctl_path(config: &SandboxConfig) -> Result<PathBuf> {
        let path = config.utmctl.clone().unwrap_or_else(|| PathBuf::from(DEFAULT_UTMCTL));
        if path.is_file() {
            Ok(path)
        } else {
            Err(SandboxError::UtmctlMissing(path))
        }
    }

    /// Maszyny zarejestrowane w UTM. Działa także bez ustawionego `sandbox.vm`.
    pub async fn list(config: &SandboxConfig) -> Result<Vec<VmInfo>> {
        let utmctl = Self::utmctl_path(config)?;
        let raw = run(&utmctl, &["list".to_string()], None, CONTROL_TIMEOUT).await?;
        parse_list(&String::from_utf8_lossy(&check("list", raw)?.stdout))
    }

    async fn control(&self, args: &[&str]) -> Result<Raw> {
        let args: Vec<String> = args.iter().map(|a| (*a).to_string()).collect();
        check(args[0].as_str(), run(&self.utmctl, &args, None, CONTROL_TIMEOUT).await?)
    }

    /// Czy działającą maszynę uruchomił COMES jako jednorazową.
    fn started_by_us(&self) -> bool {
        std::fs::read_to_string(&self.marker).is_ok_and(|vm| vm.trim() == self.vm)
    }

    async fn raw_exec(&self, command: &[String], env: &[(String, String)], stdin: Option<&[u8]>, timeout: Duration) -> Result<Raw> {
        let mut args = vec!["exec".to_string(), self.vm.clone()];
        if stdin.is_some() {
            args.push("--input".into());
        }
        for (name, value) in env {
            args.push("--env".into());
            args.push(format!("{name}={value}"));
        }
        args.push("--cmd".into());
        args.extend(command.iter().cloned());
        run(&self.utmctl, &args, stdin, timeout).await
    }

    async fn require_disposable(&self) -> Result<()> {
        match self.state().await? {
            VmState::Started if self.started_by_us() => Ok(()),
            VmState::Started => Err(SandboxError::NotDisposable(self.vm.clone())),
            _ => Err(SandboxError::NotRunning(self.vm.clone())),
        }
    }
}

/// Początek komunikatu, którym utmctl zgłasza błąd operacji.
const EVENT_ERROR: &str = "Error from event:";

fn check(command: &str, raw: Raw) -> Result<Raw> {
    if raw.status == 0 {
        Ok(raw)
    } else {
        Err(SandboxError::Utmctl { command: command.to_string(), status: raw.status, stderr: raw.stderr.trim().to_string() })
    }
}

async fn run(utmctl: &Path, args: &[String], stdin: Option<&[u8]>, timeout: Duration) -> Result<Raw> {
    let mut child = Command::new(utmctl)
        .args(args)
        .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // Po przekroczeniu limitu czasu proces nie zostaje w tle.
        .kill_on_drop(true)
        .spawn()?;
    if let (Some(data), Some(mut pipe)) = (stdin, child.stdin.take()) {
        pipe.write_all(data).await?;
        pipe.shutdown().await?;
    }
    match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(output) => {
            let output = output?;
            let stderr = String::from_utf8_lossy(&output.stderr);
            // Prawdziwy utmctl (5.0.8) zgłasza własne błędy na stderr z kodem wyjścia 0,
            // np. gdy agent gościa nie działa. Bez tego wyglądałyby jak udane polecenie.
            if output.stdout.is_empty() && stderr.trim_start().starts_with(EVENT_ERROR) {
                return Err(SandboxError::Utmctl { command: args[0].clone(), status: output.status.code().unwrap_or(-1), stderr: stderr.trim().to_string() });
            }
            Ok(Raw {
                // Proces zabity sygnałem nie ma kodu wyjścia.
                status: output.status.code().unwrap_or(-1),
                stdout: output.stdout,
                stderr: String::from_utf8_lossy(&output.stderr).to_string(),
            })
        }
        Err(_) => Err(SandboxError::Timeout(args[0].clone(), timeout.as_secs())),
    }
}

#[async_trait]
impl Sandbox for UtmSandbox {
    fn name(&self) -> &str {
        &self.vm
    }

    async fn state(&self) -> Result<VmState> {
        let raw = match self.control(&["status", &self.vm]).await {
            Ok(raw) => raw,
            Err(SandboxError::Utmctl { .. }) => {
                // utmctl nie rozróżnia błędów kodem, więc sprawdzamy, czy maszyna w ogóle istnieje.
                let known = Self::list(&self.config).await?;
                if !known.iter().any(|vm| vm.name == self.vm || vm.uuid.eq_ignore_ascii_case(&self.vm)) {
                    return Err(SandboxError::UnknownVm(self.vm.clone()));
                }
                self.control(&["status", &self.vm]).await?
            }
            Err(e) => return Err(e),
        };
        let state = parse_state(&String::from_utf8_lossy(&raw.stdout))?;
        if state == VmState::Stopped {
            // Zatrzymana maszyna nie jest już „naszą” jednorazową sesją.
            let _ = std::fs::remove_file(&self.marker);
        }
        Ok(state)
    }

    async fn start(&self) -> Result<()> {
        match self.state().await? {
            VmState::Started if self.started_by_us() => return Ok(()),
            VmState::Stopped => {}
            _ => return Err(SandboxError::NotDisposable(self.vm.clone())),
        }
        // Bez `--hide`: w UTM 5.0.8 ta flaga kończy się błędem uprawnień (-10004), choć maszyna startuje.
        self.control(&["start", &self.vm, "--disposable"]).await?;
        std::fs::write(&self.marker, &self.vm)?;

        // Maszyna „działa” na długo przed tym, zanim agent gościa zacznie odpowiadać.
        let probe: Vec<String> = self.config.os.probe().iter().map(|p| (*p).to_string()).collect();
        let deadline = Instant::now() + Duration::from_secs(self.config.boot_timeout_s);
        loop {
            if let Ok(raw) = self.raw_exec(&probe, &[], None, Duration::from_secs(15)).await {
                if raw.status == 0 {
                    return Ok(());
                }
            }
            if Instant::now() >= deadline {
                // Bez agenta z maszyną nic nie zrobimy, więc nie zostawiamy jej włączonej.
                let _ = self.control(&["stop", &self.vm]).await;
                let _ = std::fs::remove_file(&self.marker);
                return Err(SandboxError::AgentNotReady(self.vm.clone(), self.config.boot_timeout_s));
            }
            tokio::time::sleep(PROBE_INTERVAL).await;
        }
    }

    async fn stop(&self) -> Result<()> {
        if self.state().await? == VmState::Stopped {
            return Ok(());
        }
        // Cudzej sesji nie zatrzymujemy: mogłaby mieć niezapisaną pracę użytkownika.
        if !self.started_by_us() {
            return Err(SandboxError::NotDisposable(self.vm.clone()));
        }
        self.control(&["stop", &self.vm]).await?;
        let _ = std::fs::remove_file(&self.marker);
        Ok(())
    }

    async fn exec(&self, command: &[String], env: &[(String, String)], stdin: Option<&[u8]>) -> Result<ExecOutput> {
        if command.is_empty() {
            return Err(SandboxError::Malformed("puste polecenie".into()));
        }
        self.require_disposable().await?;
        let raw = self.raw_exec(command, env, stdin, Duration::from_secs(self.config.exec_timeout_s)).await?;
        Ok(ExecOutput { status: raw.status, stdout: String::from_utf8_lossy(&raw.stdout).to_string(), stderr: raw.stderr })
    }

    async fn push(&self, guest_path: &str, content: &[u8]) -> Result<()> {
        self.require_disposable().await?;
        let args = ["file".to_string(), "push".into(), self.vm.clone(), guest_path.to_string()];
        check("file push", run(&self.utmctl, &args, Some(content), Duration::from_secs(self.config.exec_timeout_s)).await?)?;
        Ok(())
    }

    async fn pull(&self, guest_path: &str) -> Result<Vec<u8>> {
        self.require_disposable().await?;
        let args = ["file".to_string(), "pull".into(), self.vm.clone(), guest_path.to_string()];
        Ok(check("file pull", run(&self.utmctl, &args, None, Duration::from_secs(self.config.exec_timeout_s)).await?)?.stdout)
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    /// Atrapa `utmctl`: stan trzyma w plikach obok siebie, a `exec` wykonuje
    /// polecenie lokalnie. Pierwsze wywołania `exec` udają, że agent gościa jeszcze nie wstał.
    const FAKE: &str = r#"#!/bin/sh
dir=$(dirname "$0"); sub=$1; shift
echo "$sub $*" >> "$dir/log"
case "$sub" in
  list) printf 'UUID                                 Status   Name\nAAAA-1111 %s  Test VM\nBBBB-2222 stopped  Inna\n' "$(cat "$dir/state")" ;;
  status) [ "$1" = "Test VM" ] || { echo "Virtual machine not found." >&2; exit 1; }; cat "$dir/state" ;;
  start) echo started > "$dir/state" ;;
  stop) echo stopped > "$dir/state" ;;
  exec)
    left=$(cat "$dir/not_ready"); if [ "$left" -gt 0 ]; then echo $((left - 1)) > "$dir/not_ready"; echo "Error from event: agent not running" >&2; exit 0; fi
    shift; while [ "$1" != "--cmd" ]; do case "$1" in --env) export "$2"; shift 2 ;; *) shift ;; esac; done; shift
    exec "$@" ;;
  file) op=$1; shift 2; case "$op" in push) cat > "$dir/guest_file" ;; pull) cat "$dir/guest_file" ;; esac ;;
esac
"#;

    struct Fixture {
        dir: tempfile::TempDir,
        sandbox: UtmSandbox,
    }

    fn fixture(vm: &str, not_ready: u32) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let utmctl = dir.path().join("utmctl");
        std::fs::write(&utmctl, FAKE).unwrap();
        std::fs::set_permissions(&utmctl, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(dir.path().join("state"), "stopped\n").unwrap();
        std::fs::write(dir.path().join("not_ready"), not_ready.to_string()).unwrap();
        let config = SandboxConfig { vm: Some(vm.into()), utmctl: Some(utmctl), boot_timeout_s: 20, ..Default::default() };
        let sandbox = UtmSandbox::new(&config, &dir.path().join("marker")).unwrap();
        Fixture { dir, sandbox }
    }

    fn cmd(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|p| (*p).to_string()).collect()
    }

    #[test]
    fn parses_real_utmctl_list_output() {
        let listed = parse_list(
            "UUID                                 Status   Name\n\
             07408DAC-30AE-4AB3-B5B9-DF5DAF023D08 stopped  Windows\n\
             11111111-2222-3333-4444-555555555555 started  Ubuntu 24.04 ARM\n",
        )
        .unwrap();
        assert_eq!(listed[0], VmInfo { uuid: "07408DAC-30AE-4AB3-B5B9-DF5DAF023D08".into(), state: VmState::Stopped, name: "Windows".into() });
        assert_eq!((listed[1].state, listed[1].name.as_str()), (VmState::Started, "Ubuntu 24.04 ARM"));
        assert!(parse_list("nagłówek\nabc dziwny Stan\n").is_err());
    }

    #[tokio::test]
    async fn starts_disposable_waits_for_agent_and_runs_commands() {
        let f = fixture("Test VM", 2);
        assert_eq!(f.sandbox.state().await.unwrap(), VmState::Stopped);
        // Przed startem nic się nie wykonuje.
        assert!(matches!(f.sandbox.exec(&cmd(&["true"]), &[], None).await, Err(SandboxError::NotRunning(_))));

        f.sandbox.start().await.unwrap();
        let log = std::fs::read_to_string(f.dir.path().join("log")).unwrap();
        assert!(log.contains("start Test VM --disposable\n"), "{log}");
        // Dwie nieudane próby i jedna udana.
        assert_eq!(log.matches("exec Test VM --cmd /bin/sh -c exit 0").count(), 3, "{log}");

        let out = f.sandbox.exec(&cmd(&["/bin/sh", "-c", "echo $KTO; cat; echo błąd >&2; exit 3"]), &[("KTO".into(), "comes".into())], Some(b"wejscie")).await.unwrap();
        assert_eq!(out, ExecOutput { status: 3, stdout: "comes\nwejscie".into(), stderr: "błąd\n".into() });
        assert!(!out.success());

        f.sandbox.push("/tmp/x", b"dane \x00\xff").await.unwrap();
        assert_eq!(f.sandbox.pull("/tmp/x").await.unwrap(), b"dane \x00\xff");

        // Ponowny start działającej sesji nic nie robi.
        f.sandbox.start().await.unwrap();
        f.sandbox.stop().await.unwrap();
        assert_eq!(f.sandbox.state().await.unwrap(), VmState::Stopped);
        assert!(!f.dir.path().join("marker").exists());
    }

    #[tokio::test]
    async fn refuses_to_touch_a_vm_it_did_not_start() {
        let f = fixture("Test VM", 0);
        // Użytkownik sam uruchomił maszynę, zwykle, nie jako jednorazową.
        std::fs::write(f.dir.path().join("state"), "started\n").unwrap();
        for result in [
            f.sandbox.exec(&cmd(&["true"]), &[], None).await.map(|_| ()),
            f.sandbox.push("/x", b"").await,
            f.sandbox.start().await,
            f.sandbox.stop().await,
        ] {
            assert!(matches!(result, Err(SandboxError::NotDisposable(_))), "{result:?}");
        }
        let log = std::fs::read_to_string(f.dir.path().join("log")).unwrap();
        assert!(!log.contains("exec") && !log.contains("stop") && !log.contains("file"), "{log}");

        // Znacznik po sesji, która już nie żyje, jest sprzątany.
        std::fs::write(f.dir.path().join("marker"), "Test VM").unwrap();
        std::fs::write(f.dir.path().join("state"), "stopped\n").unwrap();
        f.sandbox.state().await.unwrap();
        assert!(!f.dir.path().join("marker").exists());
    }

    #[tokio::test]
    async fn reports_missing_vm_missing_utmctl_and_agent_timeout() {
        let f = fixture("Nie ma takiej", 0);
        assert!(matches!(f.sandbox.state().await, Err(SandboxError::UnknownVm(vm)) if vm == "Nie ma takiej"));

        let config = SandboxConfig { vm: Some("x".into()), utmctl: Some("/nie/ma/utmctl".into()), ..Default::default() };
        assert!(matches!(UtmSandbox::new(&config, Path::new("/tmp/m")), Err(SandboxError::UtmctlMissing(_))));
        assert!(matches!(UtmSandbox::new(&SandboxConfig::default(), Path::new("/tmp/m")), Err(SandboxError::NotConfigured)));

        let mut f = fixture("Test VM", 1000);
        f.sandbox.config.boot_timeout_s = 1;
        assert!(matches!(f.sandbox.start().await, Err(SandboxError::AgentNotReady(_, 1))));
        // Maszyna bez agenta nie zostaje włączona, a exec nie udaje sukcesu.
        assert_eq!(f.sandbox.state().await.unwrap(), VmState::Stopped);
        assert!(!f.dir.path().join("marker").exists());

        let listed = UtmSandbox::list(&f.sandbox.config).await.unwrap();
        assert_eq!(listed.iter().map(|v| v.name.as_str()).collect::<Vec<_>>(), ["Test VM", "Inna"]);
    }
}
