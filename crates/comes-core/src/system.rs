//! Podgraf architektury własnej (ADR-010).
//!
//! Jest budowany od zera przy każdym starcie z rzeczywistej konfiguracji,
//! więc nie może rozjechać się z kodem.

use std::path::Path;

use comes_graph::{GraphStore, Space};

use crate::{Config, Result};

pub fn sync(graph: &mut dyn GraphStore, config: &Config, home: &Path) -> Result<()> {
    graph.clear_space(Space::System)?;
    let s = Space::System;

    let core = graph.upsert_node(s, "Module", "ComesCore")?;
    graph.set_prop(core, "wersja", env!("CARGO_PKG_VERSION"))?;
    graph.set_prop(core, "katalog_danych", &home.display().to_string())?;

    let store = graph.upsert_node(s, "Module", "GraphStore")?;
    graph.set_prop(store, "backend", "petgraph + SQLite")?;
    graph.set_prop(store, "plik", &home.join("graph.db").display().to_string())?;
    graph.upsert_edge(core, "uses", store, 1.0)?;

    let file = graph.upsert_node(s, "File", "config.toml")?;
    graph.set_prop(file, "ścieżka", &home.join("config.toml").display().to_string())?;
    graph.upsert_edge(core, "configured_by", file, 1.0)?;

    let default_model = graph.upsert_node(s, "Setting", "default_model")?;
    graph.set_prop(default_model, "wartość", &config.default_model)?;
    graph.upsert_edge(file, "defines", default_model, 1.0)?;

    for (alias, model) in &config.models {
        let node = graph.upsert_node(s, "Model", &format!("models.{alias}"))?;
        graph.set_prop(node, "model", &model.model)?;
        graph.set_prop(node, "lokalizacja", if model.provider.is_cloud() { "chmura" } else { "lokalnie" })?;
        graph.upsert_edge(file, "defines", node, 1.0)?;
    }

    for (name, target) in &config.handoff {
        let node = graph.upsert_node(s, "HandoffTarget", &format!("handoff.{name}"))?;
        graph.set_prop(node, "kind", &format!("{:?}", target.kind).to_lowercase())?;
        graph.set_prop(node, "profile", &format!("{:?}", target.profile).to_lowercase())?;
        graph.upsert_edge(file, "defines", node, 1.0)?;
    }

    let system1 = graph.upsert_node(s, "Module", "System1")?;
    graph.set_prop(system1, "warstwy", match &config.system1.base_url {
        Some(url) => format!("reguły, model decyzyjny ({url})"),
        None => "reguły".to_string(),
    }.as_str())?;
    graph.upsert_edge(core, "has_module", system1, 1.0)?;
    for (key, alias) in [("router.fast", &config.router.fast), ("router.deep", &config.router.deep)] {
        let node = graph.upsert_node(s, "Setting", key)?;
        graph.set_prop(node, "wartość", alias.as_deref().unwrap_or(&config.default_model))?;
        graph.upsert_edge(file, "defines", node, 1.0)?;
        graph.upsert_edge(system1, "has_setting", node, 1.0)?;
    }

    let seatbelt_ok = Path::new("/usr/bin/sandbox-exec").exists();
    let toolforge_status = if seatbelt_ok {
        "aktywny (piaskownica Seatbelt, ADR-017)"
    } else {
        "wymaga /usr/bin/sandbox-exec (macOS)"
    };
    let sandbox_status = match config.sandbox.get("vm").and_then(|vm| vm.as_str()) {
        Some(vm) => format!("Seatbelt + maszyna UTM \"{vm}\""),
        None if seatbelt_ok => "macOS Seatbelt (/usr/bin/sandbox-exec, bez sieci i katalogu domowego)".to_string(),
        None => "brak Seatbelt poza macOS".to_string(),
    };
    let veil_status = if config.privacy.veil {
        "włączony (pseudonimizacja FNV-1a do chmury i w outbound.log)"
    } else {
        "wyłączony w config.toml"
    };
    for (name, status) in [
        ("ToolForge", toolforge_status),
        ("Seatbelt_Sandbox", sandbox_status.as_str()),
        ("PrivacyVeil", veil_status),
    ] {
        let module = graph.upsert_node(s, "Module", name)?;
        graph.set_prop(module, "status", status)?;
        graph.upsert_edge(core, "has_module", module, 1.0)?;
    }
    let autonomy = graph.upsert_node(s, "Setting", "toolforge.autonomy")?;
    graph.set_prop(autonomy, "wartość", config.toolforge.autonomy.as_str())?;
    graph.set_prop(autonomy, "zmiana", "wymaga potwierdzenia użytkownika")?;
    graph.upsert_edge(file, "defines", autonomy, 1.0)?;
    if let Some(toolforge) = graph.find_node(s, "ToolForge")? {
        graph.upsert_edge(toolforge.id, "has_setting", autonomy, 1.0)?;
    }
    Ok(())
}
