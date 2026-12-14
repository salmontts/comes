//! Szyna między rdzeniem a nakładkami (ADR-004).
//!
//! Gniazdo Unix, JSON-RPC 2.0, jedna wiadomość na linię. Nakładka to dowolny
//! proces, który umie otworzyć gniazdo i pisać JSON; nie musi być w Rust.
//!
//! - [`api`]: metody rdzenia jako funkcja `dispatch`. Używa jej serwer,
//!   a CLI woła ją bezpośrednio, gdy demon nie działa.
//! - [`server`]: demon obsługujący gniazdo.
//! - [`client`]: prosty klient synchroniczny.

pub mod api;
pub mod client;
pub mod server;

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

pub use client::{Client, ClientError};
pub use server::{serve, serve_with_web, ServeError, DEFAULT_WEB_PORT};

/// Nazwa pliku gniazda w katalogu danych.
pub const SOCKET_NAME: &str = "comes.sock";
/// Najdłuższa przyjmowana wiadomość. Chroni rdzeń przed zapchaniem pamięci.
pub const MAX_MESSAGE_BYTES: usize = 1024 * 1024;

pub fn socket_path(home: &Path) -> PathBuf {
    home.join(SOCKET_NAME)
}

pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
/// Błąd zgłoszony przez rdzeń (graf, model, konfiguracja).
pub const CORE_ERROR: i64 = -32000;
/// Nakładka nie zaczęła od `surface.register`.
pub const NOT_REGISTERED: i64 = -32001;

#[derive(Clone, Debug, PartialEq, thiserror::Error)]
#[error("{message} (kod {code})")]
pub struct RpcError {
    pub code: i64,
    pub message: String,
}

impl RpcError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }

    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(INVALID_PARAMS, message)
    }
}

impl From<comes_core::CoreError> for RpcError {
    fn from(e: comes_core::CoreError) -> Self {
        Self::new(CORE_ERROR, e.to_string())
    }
}

pub(crate) fn response(id: &Value, result: Result<Value, RpcError>) -> Value {
    match result {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err(e) => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": e.code, "message": e.message } }),
    }
}
