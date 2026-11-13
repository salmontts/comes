//! Demon rdzenia: przyjmuje nakładki na gnieździe Unix.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::future::Future;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use comes_core::Engine;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::Mutex;

use crate::{api, response, RpcError, INVALID_REQUEST, MAX_MESSAGE_BYTES, NOT_REGISTERED, PARSE_ERROR};

#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    #[error("rdzeń już działa na gnieździe {0}")]
    AlreadyRunning(PathBuf),
    #[error("ścieżka gniazda {0} jest za długa (limit systemu to {MAX_SOCKET_PATH} bajty); ustaw krótszy katalog danych w COMES_HOME")]
    PathTooLong(PathBuf),
    #[error("błąd gniazda {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// Najdłuższa ścieżka gniazda Unix przyjmowana przez macOS (`sun_path` ma 104 bajty z zerem na końcu).
const MAX_SOCKET_PATH: usize = 103;

/// Nakładka podłączona do rdzenia. Znika z rejestru razem z połączeniem.
#[derive(Clone, Debug)]
struct Surface {
    name: String,
    instructions: String,
    /// Opisy narzędzi w kształcie MCP: `name`, `description`, `inputSchema`.
    tools: Vec<Value>,
}

#[derive(Default)]
struct Registry {
    next_id: u64,
    surfaces: BTreeMap<u64, Surface>,
}

impl Registry {
    fn list(&self) -> Value {
        let surfaces: Vec<Value> = self
            .surfaces
            .iter()
            .map(|(id, s)| json!({ "id": id, "name": s.name, "instructions": s.instructions, "tools": s.tools }))
            .collect();
        json!({ "surfaces": surfaces })
    }
}

/// Usuwa nakładkę z rejestru, gdy połączenie się kończy, także przy błędzie.
struct Registration {
    id: u64,
    registry: Rc<RefCell<Registry>>,
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.registry.borrow_mut().surfaces.remove(&self.id);
    }
}

fn parse_registration(params: &Value) -> Result<Surface, RpcError> {
    let name = params.get("name").and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty());
    let Some(name) = name else {
        return Err(RpcError::invalid_params("surface.register wymaga niepustego parametru \"name\""));
    };
    let instructions = match params.get("instructions") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(_) => return Err(RpcError::invalid_params("parametr \"instructions\" musi być tekstem")),
    };
    let tools = match params.get("tools") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(tools)) => tools.clone(),
        Some(_) => return Err(RpcError::invalid_params("parametr \"tools\" musi być listą")),
    };
    for tool in &tools {
        if tool.get("name").and_then(Value::as_str).is_none_or(|n| n.trim().is_empty()) {
            return Err(RpcError::invalid_params("każde narzędzie musi mieć pole \"name\""));
        }
    }
    Ok(Surface { name: name.to_string(), instructions, tools })
}

struct Shared {
    /// Zapytania do silnika idą po kolei: graf ma jednego pisarza.
    engine: Mutex<Engine>,
    registry: Rc<RefCell<Registry>>,
}

/// Obsługuje jedną wiadomość. `None` oznacza, że nie należy odpowiadać (powiadomienie).
async fn handle(shared: &Shared, registration: &mut Option<Registration>, line: &str) -> Option<Value> {
    let message: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(e) => return Some(response(&Value::Null, Err(RpcError::new(PARSE_ERROR, format!("to nie jest JSON: {e}"))))),
    };
    let method = message.get("method").and_then(Value::as_str);
    let (Some(method), Some("2.0")) = (method, message.get("jsonrpc").and_then(Value::as_str)) else {
        let id = message.get("id").cloned().unwrap_or(Value::Null);
        return Some(response(&id, Err(RpcError::new(INVALID_REQUEST, "oczekiwano obiektu JSON-RPC 2.0 z polem method"))));
    };
    let params = message.get("params").cloned().unwrap_or(Value::Null);

    let result = match method {
        "surface.register" => parse_registration(&params).map(|surface| {
            let mut registry = shared.registry.borrow_mut();
            // Ponowna rejestracja na tym samym połączeniu podmienia wpis.
            let id = match registration {
                Some(existing) => existing.id,
                None => {
                    registry.next_id += 1;
                    let id = registry.next_id;
                    *registration = Some(Registration { id, registry: shared.registry.clone() });
                    id
                }
            };
            registry.surfaces.insert(id, surface);
            let mut methods = vec!["surface.register", "surface.list"];
            methods.extend(api::METHODS);
            json!({ "surface_id": id, "core_version": env!("CARGO_PKG_VERSION"), "methods": methods })
        }),
        _ if registration.is_none() => {
            Err(RpcError::new(NOT_REGISTERED, "pierwszym wywołaniem musi być surface.register"))
        }
        "surface.list" => Ok(shared.registry.borrow().list()),
        _ => {
            let mut engine = shared.engine.lock().await;
            api::dispatch(&mut engine, method, &params).await
        }
    };
    // Wiadomość bez `id` to powiadomienie: wykonujemy, ale nie odpowiadamy.
    message.get("id").map(|id| response(id, result))
}

async fn connection(shared: Rc<Shared>, stream: UnixStream) {
    let (read, mut write) = stream.into_split();
    let mut reader = BufReader::new(read);
    let mut registration = None;
    loop {
        let mut line = Vec::new();
        let read = (&mut reader).take(MAX_MESSAGE_BYTES as u64 + 1).read_until(b'\n', &mut line).await;
        match read {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let reply = if line.len() > MAX_MESSAGE_BYTES {
            // Za długa wiadomość: odpowiadamy błędem i zamykamy, bo reszta strumienia jest nieczytelna.
            let error = RpcError::new(INVALID_REQUEST, format!("wiadomość dłuższa niż {MAX_MESSAGE_BYTES} bajtów"));
            let _ = write.write_all(format!("{}\n", response(&Value::Null, Err(error))).as_bytes()).await;
            break;
        } else {
            let text = String::from_utf8_lossy(&line);
            if text.trim().is_empty() {
                continue;
            }
            handle(&shared, &mut registration, text.trim()).await
        };
        if let Some(reply) = reply {
            if write.write_all(format!("{reply}\n").as_bytes()).await.is_err() {
                break;
            }
        }
    }
    // `registration` wychodzi z zakresu: nakładka i jej narzędzia znikają z rejestru.
}

fn bind(path: &Path) -> Result<UnixListener, ServeError> {
    let io = |source| ServeError::Io { path: path.to_path_buf(), source };
    if path.as_os_str().len() > MAX_SOCKET_PATH {
        return Err(ServeError::PathTooLong(path.to_path_buf()));
    }
    if path.exists() {
        // Plik po poprzednim procesie. Jeśli ktoś na nim słucha, nie wchodzimy mu w drogę.
        if std::os::unix::net::UnixStream::connect(path).is_ok() {
            return Err(ServeError::AlreadyRunning(path.to_path_buf()));
        }
        std::fs::remove_file(path).map_err(io)?;
    }
    let listener = UnixListener::bind(path).map_err(io)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).map_err(io)?;
    Ok(listener)
}

/// Obsługuje nakładki do chwili, gdy zakończy się `shutdown`. Potem usuwa plik gniazda.
///
/// Musi działać w `tokio::task::LocalSet`: silnik nie jest współdzielony między wątkami.
///
/// `ready` jest wołane, gdy gniazdo już przyjmuje połączenia.
pub async fn serve(
    engine: Engine,
    path: &Path,
    ready: impl FnOnce(),
    shutdown: impl Future<Output = ()>,
) -> Result<(), ServeError> {
    let listener = bind(path)?;
    ready();
    let shared = Rc::new(Shared { engine: Mutex::new(engine), registry: Rc::default() });
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            _ = &mut shutdown => break,
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    tokio::task::spawn_local(connection(shared.clone(), stream));
                }
                Err(source) => {
                    let _ = std::fs::remove_file(path);
                    return Err(ServeError::Io { path: path.to_path_buf(), source });
                }
            },
        }
    }
    let _ = std::fs::remove_file(path);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::time::Duration;

    use super::*;
    use crate::{Client, ClientError, CORE_ERROR, INVALID_PARAMS, METHOD_NOT_FOUND};

    /// Uruchamia demona w osobnym wątku na katalogu tymczasowym.
    struct Daemon {
        dir: tempfile::TempDir,
        stop: Option<tokio::sync::oneshot::Sender<()>>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl Daemon {
        fn start() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let engine_home = dir.path().to_path_buf();
            let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
            let thread = std::thread::spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                let local = tokio::task::LocalSet::new();
                local.block_on(&runtime, async {
                    let engine = Engine::open(&engine_home).unwrap();
                    let path = crate::socket_path(&engine_home);
                    serve(engine, &path, || {}, async { let _ = stopped.await; }).await.unwrap();
                });
            });
            let daemon = Self { dir, stop: Some(stop), thread: Some(thread) };
            for _ in 0..200 {
                if std::os::unix::net::UnixStream::connect(daemon.socket()).is_ok() {
                    return daemon;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("demon nie wystartował");
        }

        fn socket(&self) -> PathBuf {
            crate::socket_path(self.dir.path())
        }

        fn client(&self, name: &str) -> Client {
            Client::connect(&self.socket(), json!({ "name": name })).unwrap().0
        }

        fn stop(&mut self) {
            if let Some(stop) = self.stop.take() {
                let _ = stop.send(());
                self.thread.take().unwrap().join().unwrap();
            }
        }
    }

    impl Drop for Daemon {
        fn drop(&mut self) {
            self.stop();
        }
    }

    fn rpc_code(result: Result<Value, ClientError>) -> i64 {
        match result {
            Err(ClientError::Rpc(e)) => e.code,
            other => panic!("oczekiwano błędu RPC, jest {other:?}"),
        }
    }

    #[test]
    fn facts_written_by_one_surface_are_visible_to_another() {
        let daemon = Daemon::start();
        let mut cli = daemon.client("cli");
        let mut ide = daemon.client("ide");

        let fact = cli
            .call("memory.fact", json!({ "subject": "Adrian", "relation": "prefers", "object": "Rust", "object_kind": "Tech" }))
            .unwrap();
        assert_eq!(fact["object"], "Rust");

        let context = ide.call("memory.context", json!({ "query": "Co lubię?" })).unwrap();
        assert_eq!(context["text"], "Adrian (User) -[prefers]-> Rust (Tech)");
        let route = ide.call("router.route", json!({ "text": "Zapamiętaj, że używam Ollamy" })).unwrap();
        assert_eq!((route["intent"].as_str(), route["model"].as_str()), (Some("remember"), Some("local")));
        let handoff = ide.call("handoff.send", json!({ "to": "stdout", "task": "Opisz Rust" })).unwrap();
        assert_eq!((handoff["sent"].as_bool(), handoff["print"].as_bool()), (Some(true), Some(true)));
        assert!(handoff["payload"].as_str().unwrap().contains("- Adrian (User) -[prefers]-> Rust (Tech)"));

        assert_eq!(ide.call("memory.forget", json!({ "name": "Rust" })).unwrap()["removed"], true);
        assert_eq!(cli.call("core.status", json!({})).unwrap()["edges"].as_u64(), Some(
            // Zostają tylko krawędzie podgrafu systemowego.
            cli.call("memory.graph", json!({ "space": "system" })).unwrap()["edges"].as_array().unwrap().len() as u64
        ));
    }

    #[test]
    fn registration_is_required_and_disconnect_unregisters_tools() {
        let daemon = Daemon::start();
        let mut raw = Client::connect_raw(&daemon.socket()).unwrap();
        assert_eq!(rpc_code(raw.call("core.status", json!({}))), NOT_REGISTERED);
        assert_eq!(rpc_code(raw.call("surface.register", json!({ "name": " " }))), INVALID_PARAMS);
        assert_eq!(rpc_code(raw.call("surface.register", json!({ "name": "x", "tools": [{}] }))), INVALID_PARAMS);

        let tool = json!({ "name": "open_file", "description": "Otwiera plik w edytorze", "inputSchema": { "type": "object" } });
        let (ide, welcome) = Client::connect(
            &daemon.socket(),
            json!({ "name": "ide", "instructions": "Użytkownik pracuje w edytorze.", "tools": [tool] }),
        )
        .unwrap();
        assert!(welcome["methods"].as_array().unwrap().contains(&json!("session.ask")));

        let mut cli = daemon.client("cli");
        let listed = cli.call("surface.list", json!({})).unwrap();
        let names: Vec<&str> = listed["surfaces"].as_array().unwrap().iter().map(|s| s["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["ide", "cli"]);
        assert_eq!(listed["surfaces"][0]["tools"][0]["name"], "open_file");

        drop(ide);
        // Wyrejestrowanie następuje po zauważeniu rozłączenia przez demona.
        for _ in 0..200 {
            if cli.call("surface.list", json!({})).unwrap()["surfaces"].as_array().unwrap().len() == 1 {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("nakładka nie została wyrejestrowana po rozłączeniu");
    }

    #[test]
    fn bad_input_gets_an_error_and_never_kills_the_daemon() {
        let daemon = Daemon::start();
        let mut cli = daemon.client("cli");
        assert_eq!(rpc_code(cli.call("nie.ma", json!({}))), METHOD_NOT_FOUND);
        assert_eq!(rpc_code(cli.call("memory.fact", json!({ "subject": "a" }))), INVALID_PARAMS);
        assert_eq!(rpc_code(cli.call("memory.graph", json!({ "space": "kosmos" }))), INVALID_PARAMS);
        assert_eq!(rpc_code(cli.call("handoff.send", json!({ "to": "cursor", "task": "x" }))), CORE_ERROR);
        assert_eq!(rpc_code(cli.call("session.do", json!({ "text": "zapomnij o Rust" }))), INVALID_PARAMS);

        // Surowe śmieci, powiadomienie i za długa wiadomość na osobnym połączeniu.
        let mut stream = std::os::unix::net::UnixStream::connect(daemon.socket()).unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut read = || {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            serde_json::from_str::<Value>(&line).unwrap()
        };
        stream.write_all(b"to nie json\n").unwrap();
        assert_eq!(read()["error"]["code"], PARSE_ERROR);
        stream.write_all(b"[1,2]\n").unwrap();
        assert_eq!(read()["error"]["code"], INVALID_REQUEST);
        // Powiadomienie (bez id) rejestruje nakładkę, ale nie dostaje odpowiedzi.
        stream.write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"surface.register\",\"params\":{\"name\":\"cichy\"}}\n").unwrap();
        stream.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":\"a\",\"method\":\"surface.list\"}\n").unwrap();
        let listed = read();
        assert_eq!(listed["id"], "a");
        assert_eq!(listed["result"]["surfaces"].as_array().unwrap().len(), 2);
        stream.write_all(&vec![b'x'; MAX_MESSAGE_BYTES + 10]).unwrap();
        stream.write_all(b"\n").unwrap();
        assert_eq!(read()["error"]["code"], INVALID_REQUEST);

        // Demon nadal odpowiada.
        assert_eq!(cli.call("core.status", json!({})).unwrap()["version"], env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn socket_is_private_exclusive_and_removed_on_shutdown() {
        let mut daemon = Daemon::start();
        let socket = daemon.socket();
        assert_eq!(std::fs::metadata(&socket).unwrap().permissions().mode() & 0o777, 0o600);

        // Drugi demon na tym samym gnieździe odmawia startu.
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let second = Engine::with_parts(
            comes_core::Config::parse(comes_core::DEFAULT_CONFIG).unwrap(),
            Box::new(comes_core::SqliteGraph::in_memory().unwrap()),
        )
        .unwrap();
        let err = tokio::task::LocalSet::new()
            .block_on(&runtime, serve(second, &socket, || {}, std::future::pending()))
            .unwrap_err();
        assert!(matches!(err, ServeError::AlreadyRunning(_)));

        daemon.stop();
        assert!(!socket.exists());
        let long = daemon.dir.path().join("x".repeat(120));
        assert!(matches!(bind(&long), Err(ServeError::PathTooLong(_))));
        // Martwy plik po poprzednim procesie nie blokuje startu.
        std::fs::write(&socket, b"").unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        tokio::task::LocalSet::new().block_on(&runtime, async {
            bind(&socket).unwrap();
        });
    }
}
