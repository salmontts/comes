//! `comes mcp-serve`: COMES jako serwer Model Context Protocol (stdio, JSON-RPC 2.0, jedna wiadomość na linię).
//!
//! Dzięki temu Claude Code, Gemini CLI, Cursor czy consil korzystają z tego samego grafu pamięci co COMES.
//! Serwer nie ma własnej logiki pamięci: każde narzędzie to wywołanie metody rdzenia (`api::dispatch`),
//! przez demona (`comes serve`), jeśli działa, albo przez silnik otwarty w tym procesie.
//!
//! Udostępniane narzędzia:
//! - narzędzia wtyczki pamięci (`memory_search`, `memory_timeline`, `memory_expand`, `memory_profile`,
//!   `memory_save`, `memory_update` oraz każde nowe `memory_*` dodane do wtyczki), bez usuwania,
//! - `comes_context`: zdestylowany wycinek grafu dla pytania (to samo, co dostaje model w COMES),
//! - `comes_ask`: pytanie do modelu COMES z kontekstem z grafu (może wysłać dane do chmury, jeśli taki jest model domyślny).

use std::io::{BufRead, Write};

use anyhow::Result;
use serde_json::{json, Value};

/// Wersje protokołu, które serwer rozumie. Pierwsza jest domyślna.
const PROTOCOLS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];
/// Tyle znaków wyniku narzędzia trafia do klienta.
const MAX_TEXT: usize = 60_000;

/// Wywołanie metody rdzenia: `(metoda, parametry) -> wynik`.
pub type CoreCall<'a> = dyn FnMut(&str, Value) -> Result<Value> + 'a;

fn rpc_error(id: &Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn rpc_ok(id: &Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn text_result(text: &str, is_error: bool) -> Value {
    let mut text = text.to_string();
    if text.chars().count() > MAX_TEXT {
        text = text.chars().take(MAX_TEXT).collect::<String>() + "\n[… ucięte …]";
    }
    json!({ "content": [{ "type": "text", "text": text }], "isError": is_error })
}

/// Narzędzia własne serwera (poza tymi z wtyczki pamięci).
fn own_tools() -> Vec<Value> {
    vec![
        json!({
            "name": "comes_context",
            "description": "Zdestylowany wycinek grafu pamięci COMES dla pytania: fakty i powiązania, które COMES dałby modelowi. Nie wywołuje żadnego modelu.",
            "inputSchema": { "type": "object", "properties": { "query": { "type": "string", "description": "Pytanie albo temat" } }, "required": ["query"] },
            "annotations": { "readOnlyHint": true }
        }),
        json!({
            "name": "comes_ask",
            "description": "Zadaje pytanie modelowi COMES (domyślnemu albo wskazanemu ksywką), który odpowiada na podstawie grafu pamięci. Jeśli model jest w chmurze, pytanie i kontekst opuszczają maszynę.",
            "inputSchema": { "type": "object", "properties": {
                "query": { "type": "string" },
                "model": { "type": "string", "description": "Ksywka modelu z konfiguracji COMES (opcjonalnie)" }
            }, "required": ["query"] },
            "annotations": { "readOnlyHint": true, "openWorldHint": true }
        }),
    ]
}

/// Lista narzędzi: pamięć z rdzenia + własne.
fn list_tools(core: &mut CoreCall) -> Result<Vec<Value>> {
    let mut tools: Vec<Value> = core("memory.tools", json!({}))?["tools"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|t| {
            let read_only = matches!(t["name"].as_str(), Some("memory_search" | "memory_timeline" | "memory_expand" | "memory_profile" | "memory_asof"));
            json!({
                "name": t["name"], "description": t["description"], "inputSchema": t["parameters"],
                "annotations": { "readOnlyHint": read_only, "destructiveHint": false }
            })
        })
        .collect();
    tools.extend(own_tools());
    Ok(tools)
}

fn call_tool(core: &mut CoreCall, name: &str, args: Value) -> Value {
    let arg = |key: &str| args.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
    let outcome = match name {
        "comes_context" => core("memory.context", json!({ "query": arg("query") })).map(|v| {
            let text = v["text"].as_str().unwrap_or_default().trim().to_string();
            (if text.is_empty() { "(graf nie ma nic na ten temat)".to_string() } else { text }, false)
        }),
        "comes_ask" => {
            let model = args.get("model").and_then(Value::as_str).filter(|m| !m.trim().is_empty());
            core("session.ask", json!({ "query": arg("query"), "model": model })).map(|v| {
                (format!("{}\n\n— {} ({})", v["text"].as_str().unwrap_or_default(), v["alias"].as_str().unwrap_or("?"), v["model"].as_str().unwrap_or("?")), false)
            })
        }
        tool if tool.starts_with("memory_") => core("memory.tool", json!({ "tool": tool, "arguments": args }))
            .map(|v| (v["text"].as_str().unwrap_or_default().to_string(), !v["ok"].as_bool().unwrap_or(false))),
        other => return text_result(&format!("nieznane narzędzie \"{other}\""), true),
    };
    match outcome {
        Ok((text, is_error)) => text_result(&text, is_error),
        // Błędy wykonania narzędzia zgłaszamy w wyniku (isError), żeby model je zobaczył.
        Err(e) => text_result(&format!("{e:#}"), true),
    }
}

/// Obsługa jednej wiadomości. `None`, gdy to powiadomienie (bez odpowiedzi).
pub fn handle(core: &mut CoreCall, message: &Value) -> Option<Value> {
    let Some(obj) = message.as_object() else {
        return Some(rpc_error(&Value::Null, -32600, "wiadomość musi być obiektem JSON-RPC"));
    };
    let method = obj.get("method").and_then(Value::as_str);
    let id = obj.get("id").cloned();
    let (Some(method), Some(id)) = (method, id) else {
        // Powiadomienie (np. notifications/initialized) albo odpowiedź klienta: nic nie odsyłamy.
        return None;
    };
    let params = obj.get("params").cloned().unwrap_or(json!({}));
    Some(match method {
        "initialize" => {
            let asked = params["protocolVersion"].as_str().unwrap_or_default();
            let version = PROTOCOLS.iter().find(|v| **v == asked).copied().unwrap_or(PROTOCOLS[0]);
            rpc_ok(&id, json!({
                "protocolVersion": version,
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": { "name": "comes", "title": "COMES — pamięć grafowa", "version": env!("CARGO_PKG_VERSION") },
                "instructions": "COMES to lokalna, temporalna pamięć grafowa użytkownika. Zanim zgadniesz preferencje, decyzje albo stan projektu, \
                    zapytaj memory_search lub comes_context. Trwałe ustalenia zapisuj przez memory_save (jedna trójka na wywołanie; \
                    gdy fakt zastępuje stare ustalenie, podaj supersedes)."
            }))
        }
        "ping" => rpc_ok(&id, json!({})),
        "tools/list" => match list_tools(core) {
            Ok(tools) => rpc_ok(&id, json!({ "tools": tools })),
            Err(e) => rpc_error(&id, -32603, &format!("{e:#}")),
        },
        "tools/call" => {
            let Some(name) = params["name"].as_str() else {
                return Some(rpc_error(&id, -32602, "brak params.name"));
            };
            let args = match params.get("arguments") {
                None | Some(Value::Null) => json!({}),
                Some(v @ Value::Object(_)) => v.clone(),
                Some(_) => return Some(rpc_error(&id, -32602, "params.arguments musi być obiektem")),
            };
            rpc_ok(&id, call_tool(core, name, args))
        }
        "resources/list" => rpc_ok(&id, json!({ "resources": [] })),
        "prompts/list" => rpc_ok(&id, json!({ "prompts": [] })),
        other => rpc_error(&id, -32601, &format!("nieznana metoda \"{other}\"")),
    })
}

/// Pętla stdio: czyta linie ze standardowego wejścia, odpowiada na standardowe wyjście. Logi idą na stderr.
pub fn run(core: &mut CoreCall) -> Result<()> {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(message) => handle(core, &message),
            Err(e) => Some(rpc_error(&Value::Null, -32700, &format!("niepoprawny JSON: {e}"))),
        };
        if let Some(reply) = reply {
            writeln!(stdout, "{reply}")?;
            stdout.flush()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Udawany rdzeń: zapamiętuje wywołania i zwraca proste odpowiedzi.
    fn fake(calls: &mut Vec<(String, Value)>) -> impl FnMut(&str, Value) -> Result<Value> + '_ {
        move |method: &str, params: Value| {
            calls.push((method.to_string(), params.clone()));
            Ok(match method {
                "memory.tools" => json!({ "tools": [{ "name": "memory_search", "description": "d", "parameters": { "type": "object" } }] }),
                "memory.tool" => json!({ "ok": true, "text": "wynik" }),
                "memory.context" => json!({ "text": "COMES -[uses]-> Rust" }),
                _ => anyhow::bail!("brak"),
            })
        }
    }

    #[test]
    fn handshake_list_and_call() {
        let mut calls = Vec::new();
        let mut core = fake(&mut calls);
        let init = handle(&mut core, &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}})).unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        assert!(handle(&mut core, &json!({"jsonrpc":"2.0","method":"notifications/initialized"})).is_none());
        let list = handle(&mut core, &json!({"jsonrpc":"2.0","id":2,"method":"tools/list"})).unwrap();
        let names: Vec<&str> = list["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["memory_search", "comes_context", "comes_ask"]);
        let call = handle(&mut core, &json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"memory_search","arguments":{"query":"x"}}})).unwrap();
        assert_eq!(call["result"]["content"][0]["text"], "wynik");
        assert_eq!(call["result"]["isError"], false);
        let ctx = handle(&mut core, &json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"comes_context","arguments":{"query":"x"}}})).unwrap();
        assert!(ctx["result"]["content"][0]["text"].as_str().unwrap().contains("Rust"));
        let bad = handle(&mut core, &json!({"jsonrpc":"2.0","id":5,"method":"nope"})).unwrap();
        assert_eq!(bad["error"]["code"], -32601);
        drop(core);
        assert_eq!(calls[1], ("memory.tool".to_string(), json!({"tool":"memory_search","arguments":{"query":"x"}})));
    }

    #[test]
    fn unknown_protocol_falls_back_to_latest() {
        let mut calls = Vec::new();
        let mut core = fake(&mut calls);
        let init = handle(&mut core, &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"1999-01-01"}})).unwrap();
        assert_eq!(init["result"]["protocolVersion"], PROTOCOLS[0]);
    }
}
