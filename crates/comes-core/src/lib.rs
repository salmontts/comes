//! Silnik COMES: konfiguracja, pamięć grafowa i zapytania do modeli.
//!
//! W rozmowie model jest samym COMES: dostaje tożsamość, stan modeli, instrukcje wpiętych
//! modułów i narzędzia, którymi zarządza sobą i pamięcią (`session`, `modules`).

pub mod clock;
mod config;
mod diagnose;
mod engine;
mod extract;
mod handoff;
mod modules;
mod router;
mod session;
mod system;

pub use comes_graph::{Activated, Edge, GraphDiff, GraphSnapshot, GraphStore, Node, NodeId, Space, SqliteGraph, Subgraph};
pub use comes_llm::{
    ChatMessage, ChatRequest, ChatResponse, LlmError, LlmProvider, ModelConfig, ProviderKind, Readiness, ToolCall, ToolDefinition,
    ToolResult,
};
pub use comes_system1::{Decision, Latency, LayerReport, Outcome};
pub use config::{default_home, Autonomy, Config, ContextConfig, MemoryConfig, RouterConfig, SessionConfig, System1Config, DEFAULT_CONFIG};
pub use diagnose::Check;
pub use engine::{tag_message, Answer, Context, Engine, Fact, Handoff, ProviderFactory, Said};
pub use extract::parse_facts;
pub use router::{Depth, Intent, Route};
pub use modules::{
    worktree, CONSOLIDATE_MARK, DREAM_MARK, SCOUT_MARK, TIDY_MARK, Ctx, DreamAudit, DreamModule, Exchange, ExternalModule,
    FilesystemModule, Job, Load, MemoryModule, Module, Plugin, PluginKind, PluginState, Plugins, SpacelithiumModule, ToolOutcome,
};
pub use session::{Event, Layout, Session, SessionSink, HELP, MAX_TOOL_ROUNDS};
pub use handoff::{ConfiguredTarget, HandoffConfig, HandoffTarget, Profile, SinkKind};

#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error(transparent)]
    Graph(#[from] comes_graph::GraphError),
    #[error(transparent)]
    Llm(#[from] LlmError),
    #[error("konfiguracja: {0}")]
    Config(String),
    #[error("błąd pliku: {0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Extraction(String),
    #[error("przekazanie: {0}")]
    Handoff(String),
    #[error("pamięć: {0}")]
    Memory(String),
    #[error("router: {0}")]
    Router(String),
}

pub type Result<T> = std::result::Result<T, CoreError>;
