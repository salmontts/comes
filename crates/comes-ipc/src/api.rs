//! Metody rdzenia dostępne dla nakładek.
//!
//! Tu nie ma metody zmieniającej konfigurację. Ustawienia podnoszące
//! uprawnienia zmienia tylko użytkownik (ADR-010).

use async_trait::async_trait;
use comes_sandbox::{Sandbox, SandboxConfig, SandboxError, UtmSandbox};
use comes_core::{
    Answer, Context, CoreError, Engine, Fact, GraphStore, HandoffTarget, Intent, Route, SinkKind, Space,
};
use serde_json::{json, Value};

use crate::{RpcError, METHOD_NOT_FOUND};

/// Metody obsługiwane przez [`dispatch`].
pub const METHODS: &[&str] = &[
    "core.status",
    "memory.fact",
    "memory.remember",
    "memory.forget",
    "memory.context",
    "memory.graph",
    "router.route",
    "session.ask",
    "session.do",
    "handoff.send",
    "handoff.targets",
    "models.list",
    "sandbox.status",
    "sandbox.start",
    "sandbox.stop",
    "sandbox.exec",
];

type Rpc<T> = Result<T, RpcError>;

fn sandbox_error(e: SandboxError) -> RpcError {
    RpcError { code: crate::CORE_ERROR, message: e.to_string() }
}

/// Sekcja `[sandbox]` z konfiguracji rdzenia, który sam jej nie interpretuje.
fn sandbox_config(engine: &Engine) -> Rpc<SandboxConfig> {
    let section = serde_json::to_value(&engine.config().sandbox).map_err(|e| RpcError::invalid_params(e.to_string()))?;
    serde_json::from_value(section).map_err(|e| RpcError { code: crate::CORE_ERROR, message: format!("[sandbox] w config.toml: {e}") })
}

fn sandbox(engine: &Engine) -> Rpc<UtmSandbox> {
    let home = engine.home().ok_or_else(|| RpcError { code: crate::CORE_ERROR, message: "piaskownica wymaga katalogu danych".into() })?;
    UtmSandbox::new(&sandbox_config(engine)?, &home.join("sandbox.session")).map_err(sandbox_error)
}

fn text<'a>(params: &'a Value, key: &str) -> Rpc<&'a str> {
    match params.get(key) {
        Some(Value::String(s)) => Ok(s),
        Some(_) => Err(RpcError::invalid_params(format!("parametr \"{key}\" musi być tekstem"))),
        None => Err(RpcError::invalid_params(format!("brak parametru \"{key}\""))),
    }
}

fn opt_text<'a>(params: &'a Value, key: &str) -> Rpc<Option<&'a str>> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s)),
        Some(_) => Err(RpcError::invalid_params(format!("parametr \"{key}\" musi być tekstem"))),
    }
}

fn flag(params: &Value, key: &str) -> Rpc<bool> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(RpcError::invalid_params(format!("parametr \"{key}\" musi być wartością logiczną"))),
    }
}

fn space(params: &Value, default: Option<Space>) -> Rpc<Option<Space>> {
    match opt_text(params, "space")? {
        Some(s) => s.parse().map(Some).map_err(RpcError::invalid_params),
        None => Ok(default),
    }
}

fn ms(d: std::time::Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn fact_json(fact: &Fact) -> Value {
    json!({ "subject": fact.subject, "relation": fact.relation, "object": fact.object })
}

fn context_json(context: &Context, max_tokens: usize) -> Value {
    let nodes: Vec<Value> = context
        .subgraph
        .nodes
        .iter()
        .map(|n| json!({
            "name": n.node.name, "kind": n.node.kind, "space": n.node.space.as_str(),
            "activation": n.activation, "hops": n.hops,
        }))
        .collect();
    json!({ "text": context.text, "chars": context.text.chars().count(), "max_tokens": max_tokens, "nodes": nodes })
}

fn route_json(route: &Route) -> Value {
    let intent = match route.intent {
        Intent::Ask => "ask",
        Intent::Remember => "remember",
        Intent::Forget => "forget",
        Intent::Handoff => "handoff",
    };
    let decisions: Vec<Value> = route
        .outcome
        .decisions
        .iter()
        .map(|d| json!({ "question": d.question, "choice": d.choice, "confidence": d.confidence, "layer": d.layer }))
        .collect();
    let layers: Vec<Value> = route
        .outcome
        .layers
        .iter()
        .map(|l| json!({ "name": l.name, "asked": l.asked, "elapsed_ms": ms(l.elapsed), "error": l.error }))
        .collect();
    json!({
        "text": route.text, "intent": intent, "needs_memory": route.needs_memory,
        "depth": if route.depth == comes_core::Depth::Deep { "deep" } else { "fast" },
        "model": route.model, "decisions": decisions, "layers": layers, "elapsed_ms": ms(route.elapsed),
    })
}

fn answer_json(answer: &Answer) -> Value {
    json!({
        "text": answer.response.text.trim(), "model": answer.response.model, "alias": answer.alias,
        "cloud": answer.cloud, "input_tokens": answer.response.input_tokens,
        "output_tokens": answer.response.output_tokens, "context": answer.context.text,
    })
}

/// Cel `stdout` po stronie rdzenia pisałby na wyjście demona, nie nakładki.
/// Dlatego treść wraca w odpowiedzi, a wypisuje ją nakładka.
struct ReturnToCaller<'a>(&'a dyn HandoffTarget);

#[async_trait]
impl HandoffTarget for ReturnToCaller<'_> {
    fn name(&self) -> &str {
        self.0.name()
    }
    fn format_payload(&self, distilled_context: &str) -> String {
        self.0.format_payload(distilled_context)
    }
    async fn dispatch(&self, _: String) -> comes_core::Result<()> {
        Ok(())
    }
}

async fn handoff(engine: &Engine, to: &str, task: &str, dry_run: bool) -> Rpc<Value> {
    let target = engine.handoff_target(to)?;
    let to_caller = target.config().kind == SinkKind::Stdout;
    let handoff = if dry_run {
        engine.prepare_handoff(&target, task)?
    } else if to_caller {
        engine.handoff(&ReturnToCaller(&target), task).await?
    } else {
        engine.handoff(&target, task).await?
    };
    Ok(json!({
        "target": target.name(), "destination": target.destination(), "sent": !dry_run,
        // Nakładka wypisuje treść, gdy to podgląd albo cel `stdout`.
        "print": dry_run || to_caller,
        "payload": handoff.payload, "chars": handoff.payload.chars().count(),
        "facts": handoff.context.text.lines().count(),
    }))
}

async fn remember(engine: &mut Engine, model: Option<&str>, text: &str, space: Space) -> Rpc<Value> {
    let facts = engine.remember_text(model, text, space).await?;
    Ok(json!({ "facts": facts.iter().map(fact_json).collect::<Vec<_>>() }))
}

/// Wykonuje jedną metodę na silniku. Wynik i błąd są gotowe do wysłania jako JSON-RPC.
pub async fn dispatch(engine: &mut Engine, method: &str, params: &Value) -> Rpc<Value> {
    match method {
        "core.status" => {
            let config = engine.config();
            Ok(json!({
                "version": env!("CARGO_PKG_VERSION"),
                "home": engine.home().map(|h| h.display().to_string()),
                "nodes": engine.graph().nodes(None).map_err(CoreError::from)?.len(),
                "edges": engine.graph().edges().map_err(CoreError::from)?.len(),
                "default_model": config.default_model,
                "decision_model": config.system1.base_url,
            }))
        }
        "memory.fact" => {
            let weight = match params.get("weight") {
                None | Some(Value::Null) => 1.0,
                Some(v) => v.as_f64().filter(|w| (0.0..=1.0).contains(w)).ok_or_else(|| {
                    RpcError::invalid_params("parametr \"weight\" musi być liczbą od 0 do 1")
                })? as f32,
            };
            let fact = Fact {
                subject: text(params, "subject")?.into(),
                subject_kind: opt_text(params, "subject_kind")?.unwrap_or_default().into(),
                relation: text(params, "relation")?.into(),
                object: text(params, "object")?.into(),
                object_kind: opt_text(params, "object_kind")?.unwrap_or_default().into(),
                weight,
            };
            engine.remember(&fact, space(params, Some(Space::Project))?.unwrap_or(Space::Project))?;
            Ok(fact_json(&fact))
        }
        "memory.remember" => {
            let space = space(params, Some(Space::Project))?.unwrap_or(Space::Project);
            remember(engine, opt_text(params, "model")?, text(params, "text")?, space).await
        }
        "memory.forget" => {
            let space = space(params, Some(Space::Project))?.unwrap_or(Space::Project);
            Ok(json!({ "removed": engine.forget(space, text(params, "name")?)? }))
        }
        "memory.context" => {
            let context = engine.context(text(params, "query")?)?;
            Ok(context_json(&context, engine.config().context.max_tokens))
        }
        "memory.graph" => {
            let graph: &dyn GraphStore = engine.graph();
            let nodes = graph.nodes(space(params, None)?).map_err(CoreError::from)?;
            let name = |id| nodes.iter().find(|n| n.id == id).map(|n| n.name.as_str());
            // Przy filtrze po przestrzeni zostają krawędzie, których oba końce są widoczne.
            let edges: Vec<Value> = graph
                .edges()
                .map_err(CoreError::from)?
                .iter()
                .filter_map(|e| Some(json!({
                    "from": name(e.from)?, "relation": e.relation, "weight": e.weight, "to": name(e.to)?,
                })))
                .collect();
            let nodes: Vec<Value> = nodes
                .iter()
                .map(|n| json!({ "space": n.space.as_str(), "name": n.name, "kind": n.kind, "props": n.props }))
                .collect();
            Ok(json!({ "nodes": nodes, "edges": edges }))
        }
        "router.route" => Ok(route_json(&engine.route(text(params, "text")?).await?)),
        "session.ask" => {
            let answer = engine.ask(opt_text(params, "model")?, text(params, "query")?).await?;
            Ok(answer_json(&answer))
        }
        "session.do" => {
            let route = engine.route(text(params, "text")?).await?;
            let (action, result) = match route.intent {
                Intent::Ask => ("ask", answer_json(&engine.ask_routed(&route).await?)),
                Intent::Remember => {
                    ("remember", remember(engine, Some(&route.model), &route.text, Space::Project).await?)
                }
                Intent::Handoff => {
                    let Some(name) = engine.handoff_target_in(&route.text) else {
                        return Err(RpcError::invalid_params(format!(
                            "nie wiem, do którego celu przekazać; wymień w zdaniu jeden z: {}",
                            engine.handoff_names().join(", ")
                        )));
                    };
                    let name = name.as_str();
                    ("handoff", handoff(engine, name, &route.text, false).await?)
                }
                // Usuwanie z pamięci jest nieodwracalne, więc router go nie wykonuje sam.
                Intent::Forget => {
                    return Err(RpcError::invalid_params(
                        "usuwanie z pamięci wymaga jawnego polecenia: comes forget <nazwa węzła>",
                    ))
                }
            };
            Ok(json!({ "route": route_json(&route), "action": action, "result": result }))
        }
        "handoff.send" => handoff(engine, text(params, "to")?, text(params, "task")?, flag(params, "dry_run")?).await,
        "handoff.targets" => {
            let config = engine.config();
            let mut targets = Vec::new();
            for (name, target) in &config.handoff {
                targets.push(json!({
                    "name": name, "destination": engine.handoff_target(name)?.destination(),
                    "profile": format!("{:?}", target.profile).to_lowercase(),
                }));
            }
            if !config.handoff.contains_key("stdout") {
                targets.push(json!({ "name": "stdout", "destination": "standardowe wyjście", "profile": "plain" }));
            }
            Ok(json!({ "targets": targets }))
        }
        "models.list" => {
            let config = engine.config();
            let models: Vec<Value> = config
                .models
                .iter()
                .map(|(alias, m)| json!({
                    "alias": alias, "model": m.model, "cloud": m.provider.is_cloud(),
                    "default": *alias == config.default_model,
                }))
                .collect();
            Ok(json!({ "models": models }))
        }
        "sandbox.status" => {
            let config = &sandbox_config(engine)?;
            // Lista maszyn pomaga wybrać sandbox.vm, więc pokazujemy ją także bez konfiguracji.
            let (machines, problem) = match UtmSandbox::list(config).await {
                Ok(list) => (list, None),
                Err(e) => (Vec::new(), Some(e.to_string())),
            };
            let machines: Vec<Value> = machines
                .iter()
                .map(|m| json!({ "name": m.name, "uuid": m.uuid, "state": m.state.as_str() }))
                .collect();
            let state = match (&config.vm, &problem) {
                (Some(_), None) => Some(sandbox(engine)?.state().await.map_err(sandbox_error)?.as_str()),
                _ => None,
            };
            Ok(json!({ "vm": config.vm, "state": state, "machines": machines, "problem": problem }))
        }
        "sandbox.start" | "sandbox.stop" => {
            let sandbox = sandbox(engine)?;
            if method == "sandbox.start" {
                sandbox.start().await.map_err(sandbox_error)?;
            } else {
                sandbox.stop().await.map_err(sandbox_error)?;
            }
            Ok(json!({ "vm": sandbox.name(), "state": sandbox.state().await.map_err(sandbox_error)?.as_str() }))
        }
        "sandbox.exec" => {
            let command: Vec<String> = match params.get("command") {
                Some(Value::Array(parts)) if !parts.is_empty() && parts.iter().all(Value::is_string) => {
                    parts.iter().filter_map(Value::as_str).map(str::to_string).collect()
                }
                _ => return Err(RpcError::invalid_params("parametr \"command\" musi być niepustą listą tekstów")),
            };
            let env: Vec<(String, String)> = match params.get("env") {
                None | Some(Value::Null) => Vec::new(),
                Some(Value::Object(map)) if map.values().all(Value::is_string) => {
                    map.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string())).collect()
                }
                Some(_) => return Err(RpcError::invalid_params("parametr \"env\" musi być obiektem z tekstami")),
            };
            let stdin = opt_text(params, "stdin")?;
            let out = sandbox(engine)?.exec(&command, &env, stdin.map(str::as_bytes)).await.map_err(sandbox_error)?;
            Ok(json!({ "status": out.status, "stdout": out.stdout, "stderr": out.stderr }))
        }
        other => Err(RpcError::new(METHOD_NOT_FOUND, format!("nieznana metoda \"{other}\""))),
    }
}
