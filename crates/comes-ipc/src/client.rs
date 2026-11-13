//! Klient synchroniczny. Wystarcza dla CLI i pokazuje, jak mało trzeba, żeby napisać nakładkę.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;

use serde_json::{json, Value};

use crate::RpcError;

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("błąd gniazda: {0}")]
    Io(#[from] std::io::Error),
    #[error("rdzeń zamknął połączenie")]
    Closed,
    #[error("nieoczekiwana odpowiedź rdzenia: {0}")]
    Malformed(String),
    #[error(transparent)]
    Rpc(#[from] RpcError),
}

pub struct Client {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    next_id: u64,
    /// Powiadomienia (wiadomości bez `id`) odebrane w trakcie czekania na odpowiedź.
    pub notifications: Vec<Value>,
}

impl Client {
    /// Łączy się i rejestruje nakładkę. Zwraca też odpowiedź rdzenia na rejestrację.
    pub fn connect(socket: &Path, registration: Value) -> Result<(Self, Value), ClientError> {
        let mut client = Self::connect_raw(socket)?;
        let welcome = client.call("surface.register", registration)?;
        Ok((client, welcome))
    }

    /// Samo połączenie, bez rejestracji.
    pub fn connect_raw(socket: &Path) -> Result<Self, ClientError> {
        let writer = UnixStream::connect(socket)?;
        let reader = BufReader::new(writer.try_clone()?);
        Ok(Self { reader, writer, next_id: 1, notifications: Vec::new() })
    }

    pub fn call(&mut self, method: &str, params: Value) -> Result<Value, ClientError> {
        let id = self.next_id;
        self.next_id += 1;
        let request = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        self.writer.write_all(format!("{request}\n").as_bytes())?;
        loop {
            let mut line = String::new();
            if self.reader.read_line(&mut line)? == 0 {
                return Err(ClientError::Closed);
            }
            let message: Value =
                serde_json::from_str(&line).map_err(|e| ClientError::Malformed(e.to_string()))?;
            if message.get("id").is_none() {
                self.notifications.push(message);
                continue;
            }
            if message["id"] != json!(id) {
                continue;
            }
            if let Some(error) = message.get("error") {
                return Err(RpcError::new(
                    error["code"].as_i64().unwrap_or(0),
                    error["message"].as_str().unwrap_or("błąd bez opisu"),
                )
                .into());
            }
            return message
                .get("result")
                .cloned()
                .ok_or_else(|| ClientError::Malformed("brak pola result i error".into()));
        }
    }
}
