# COMES

Local-first multi-model AI orchestrator with temporal graph memory, written in Rust.

COMES compiles to a single ~10 MB native binary with zero Python or Node runtime dependencies. Talk to local models (Ollama, LM Studio, `llama.cpp`) and cloud providers (Anthropic Claude, Google Gemini, OpenAI, OpenRouter, DeepSeek, Groq) inside one terminal interface, hot-swap models mid-conversation, run parallel multi-model deliberations (`/council`) or isolated `git worktree` coding duels (`/arena`), and expose the shared temporal SQLite knowledge graph as an MCP server (`comes mcp-serve`)—all backed by macOS Seatbelt sandboxing (`sandbox-exec`), reversible cloud pseudonymization (**Privacy Veil**), and byte-level outbound auditing (`outbound.log` + live web observatory).

> Polish documentation: [docs/README.pl.md](docs/README.pl.md) · Architecture Decision Records (ADR-001..017): [DECISIONS.md](DECISIONS.md) · Reproducible token/latency benchmark: [scripts/bench/README.md](scripts/bench/README.md)

> [!WARNING]
> **Status: v0.3.0 — testing phase (alpha).** COMES is a working prototype, not a finished product. Core paths are covered by 188 tests and verified end-to-end on a local `qwen3.8` (Ollama) on macOS / Apple Silicon, but it has not been battle-tested by other users yet. Expect rough edges and breaking changes. Bug reports and feedback are welcome.

---

## Why COMES Exists

COMES was engineered after a real-world local agent failure documented in [docs/HERMES_POSTMORTEM.md](docs/HERMES_POSTMORTEM.md), where dumping raw tool schemas and unpruned state inflated a single turn to ~50.2k context tokens and stalled local Apple Silicon inference for 25 minutes before crashing.

COMES enforces four hard architectural invariants:

1. **Prefix-Invariant Prompts for KV-Cache Reuse ([ADR-016](DECISIONS.md)):** System instructions contain zero volatile fields (no timestamps, node counters, or shifting summaries). Turn timestamps and newly activated graph facts are attached strictly once inside an incremental `<kontekst>` block on the user turn. Every subsequent request shares an identical byte-for-byte prefix—cutting measured multi-turn prompt prefill across turns 2–6 on local `qwen3.8` (Ollama) from **42.4 s down to 9.4 s** (64%–98% KV-cache hit rate) while unlocking native `cache_control` discounts on Claude.
2. **Bounded Graph Activation & On-Demand Tool Loading ([ADR-003](DECISIONS.md), [ADR-015](DECISIONS.md)):** Memory lives in an in-memory `petgraph` backed by SQLite + FTS5. Only a spreading-activation subgraph within a strict token budget reaches the LLM. Dormant `on_demand` plugins cost a single line until activated via `plugins_use`. Measured through a transparent HTTP proxy ([scripts/bench/](scripts/bench/README.md)), COMES ships **20 tools in 7.9 KB** of JSON schemas (+ 3.5k-char system prompt) vs **32.7 KB** (+ 9.4k-char system prompt) for 19 tools in Hermes (**4.1× smaller schema payload**).
3. **Bitemporal Graph Memory (`supersedes`, Time-Travel & Dream Consolidation):** When an architectural decision or single-valued fact changes (e.g., migrating from Postgres to SQLite or replacing UTM with Seatbelt), COMES marks the old edge with `superseded_at` and `superseded_by` instead of leaving contradictory active edges or erasing history. Superseded facts are excluded from active spreading activation so they never poison current prompts, `memory_asof` / `comes timeline --as-of|--diff` reconstructs exact historical graph snapshots and diffs, `memory_profile` synthesizes user preferences locally, and `/dream` (`comes dream`) audits functional contradictions, bridges disconnected knowledge islands with `Insight` nodes, and writes a morning `Digest`.
4. **Defense-in-Depth & Privacy Veil ([ADR-001](DECISIONS.md), [ADR-013](DECISIONS.md), [ADR-017](DECISIONS.md)):** API keys are typed exclusively into a masked TUI prompt (`0600` `.env`) and never traverse model context. Before any cloud call, **Privacy Veil** deterministically pseudonymizes secrets, API tokens, emails, `/Users/<name>` paths, non-loopback IPs, and Luhn-valid card numbers into cache-stable `[VEIL:KIND_xxxxxx]` tags (FNV-1a) and unmasks streamed replies and tool arguments locally. Shell commands, `/arena` patch verification, and **ToolForge** synthesized tools run inside macOS `/usr/bin/sandbox-exec`. Every packet sent off-machine is recorded (in veiled form) in `outbound.log` and inspectable live via `comes serve --web`.

---

## Comparison with Existing Tools

Grounded strictly in repository code and measured behavior:

| Capability | COMES | Hermes Agent | OpenCode | OpenClaw | Herdr | Honcho |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **Core runtime & disk footprint** | Single Rust binary (~10 MB) | Python + bundled runtimes (~2.6 GB in `~/.hermes`) | Go / TypeScript TUI | TypeScript / Node daemon + chat gateways | Multi-model chat client | Memory service & SDK (Python/TS + hosted/DB server) |
| **Cross-model persistent memory** | Local `petgraph` + SQLite + FTS5 + background small-model hippocampus | Flat `USER.md` / `SOUL.md` + SQLite chat log | Project files (`AGENTS.md`) & session state | Markdown notes & session memory | Shared conversation thread | Dialectic user representation (cloud / self-hosted DB) |
| **Contradiction & fact evolution** | Bitemporal `supersedes` + `memory_asof` time-travel + `/dream` consolidation (`Insight` / `Digest`) | Overwrites profile text | No temporal knowledge graph | No temporal knowledge graph | No temporal knowledge graph | Yes (evolving user/peer representation) |
| **KV-cache prefix invariance** | Guaranteed append-only prefix (measured 42.4 s → 9.4 s prefill) | Mutable system prompt | Provider prompt caching | Plugin-dependent | Not targeted | N/A (memory layer) |
| **First-turn tool schema payload** | **7.9 KB** (`on_demand` plugins lazy-loaded) | **32.7 KB** (all schemas upfront) | Medium–Large (coding + LSP tools) | Large (channels & skills) | Minimal | N/A |
| **Multi-model collaboration** | `/model` hot-swap, `/split`, `/talk` (`⇄`), `/group`, `/council` (blind fan-out), `/arena` (`git worktree` code duel) | Single active model + subagents | Primary model + task subagents | Agent routing across channels | Multi-model group chat | Multi-agent shared session store |
| **OS sandbox, tool synthesis & privacy** | macOS Seatbelt (`shell`, `/arena`, `toolforge`) + reversible **Privacy Veil** + `outbound.log` + Web UI | Skill self-authoring, prompt confirm or `--yolo` (no kernel sandbox / PII veil) | Tool permission prompts | Host permissions / optional Docker | No local shell execution | No local shell execution |
| **MCP ecosystem role** | Both MCP **client** (`kind = "mcp"`) and **server** (`comes mcp-serve` shares temporal graph) | MCP client | MCP client | MCP client / skills | None | MCP server / API |
| **Where alternatives lead** | Fewer turnkey integrations; Seatbelt sandbox is macOS-only | Broad prebuilt skill catalog (browser, media, messaging) | 75+ provider presets, deep LSP & IDE integration | Native messaging bridges (Telegram, Discord, Slack) | Lightweight zero-config multi-chat | Turnkey hosted API for multi-user SaaS apps |

---

## Quick Start

```bash
cargo build --release
./target/release/comes
```

Common invocations:

```bash
comes                        # Launch full-screen Ratatui TUI
comes chat --plain           # Line-mode REPL (auto-selected in pipes and scripts)
comes doctor                 # Verify readiness, tool loop, SSE streaming & quick mode across models
comes serve --web            # Start Unix-socket IPC daemon + local web observatory on 127.0.0.1:7780
comes mcp-serve              # Run stdio MCP server (e.g. `claude mcp add comes -- comes mcp-serve`)
comes timeline --as-of -7d   # Reconstruct historical graph snapshot (or `--diff -14d --to now`)
comes dream                  # Run offline/local graph consolidation (conflicts, Insights, Digest)
comes status                 # Show daemon, graph node/edge counts, and active models
```

On first launch, COMES creates `~/.comes` (permissions `0700`, override via `$COMES_HOME`) with a documented `config.toml`, `graph.db`, and default plugin manifests.

---

## Interactive TUI & Multi-Model Workflows

Type natural language in any language, or type `/` to open the live command palette (`Tab` autocompletes commands, model aliases, and plugin names):

| Command | Behavior |
| :--- | :--- |
| `/models`, `/model <alias>` | Check model readiness; hot-swap the active model while keeping full conversation & tool history. |
| `/council [a+b+...] <question>` | **Parallel Council:** queries multiple models concurrently on the same graph snapshot (blindly, preventing groupthink), then streams a synthesized Markdown comparison table and executive verdict. |
| `/arena [a+b] [--verify <cmd>] <task>` | **Worktree Engineering Arena:** models propose patches concurrently; each patch is applied in an isolated `git worktree`, tested under macOS Seatbelt, scored by a judge on real `git diff` + test output, and applied only after user confirmation. |
| `/dream [--dry-run]` | **Dream Consolidation:** deterministic graph topology audit (functional conflicts, isolated clusters, stale tasks) + local memory-model synthesis creating cross-project `Insight` bridge nodes and a morning `Digest`. |
| `/split <alias>`, `/talk <alias>`, `/next` | Side-by-side independent pane, or linked model-to-model dialogue (`⇄`) bounded by `session.ai_turns`. |
| `/group <a> <b> ...`, `/single` | Sequential multi-model round-table in one pane; return to single-model mode. |
| `@<alias> <message>` | Address a specific model inside a group or split layout. |
| `/key <provider\|alias> [model-id]` | Enter an API key in a masked input box (`0600` `.env`); adds the model to `config.toml` if new. |
| `/alias <model> <nickname>`, `/default <model>` | Persist custom model nicknames and startup default in `config.toml`. |
| `/new [alias]`, `/resume [list\|id]`, `/retry` | Start a clean session (previous sessions remain in SQLite), restore any past session, or retry after error/`Esc`. |
| `/memory [query]`, `/memory tidy` | Inspect memory settings (`model`, `auto`, `scout`), run semantic/FTS search, or merge duplicate nodes with confirmation. |
| `/plugins`, `/secret <ENV_NAME>` | List, `enable`, `disable`, or hot-`reload` plugins; store masked secrets for MCP servers. |
| `/handoff <target> <task>` | Deterministically distill relevant graph facts + task into clipboard, file, or `stdout`. |

The TUI renders streaming Markdown in real time—including **GFM tables** with column alignment (`:---`, `:---:`, `---:`), inline code/emphasis, and multi-line cell wrapping calculated in terminal display columns (`unicode-width`).

---

## Providers & Configuration (`~/.comes/config.toml`)

COMES ships native streaming SSE adapters in `comes-llm` for four provider families:

- **`ollama` / `local`** — Local Ollama daemon (`http://localhost:11434`) or any local OpenAI-compatible server (`provider = "local"` with `base_url` for LM Studio, `llama.cpp`, `vllm`). Automatically disables reasoning tokens (`quick` mode) on background memory calls.
- **`anthropic`** — Native Messages API with full SSE streaming (`text_delta`, `input_json_delta`, multi-chunk `thinking` + `signature_delta`) and automatic `cache_control` breakpoints.
- **`gemini`** — Native Gemini API with SSE streaming, tool calling, and cached token accounting.
- **`openai`** — OpenAI (`max_completion_tokens` aware) and any OpenAI-compatible cloud endpoint via `base_url` + `api_key_env` (OpenRouter, DeepSeek, Groq, Together, Mistral).

---

## Built-in Plugins, MCP Client & Web Observatory

Plugins live in `~/.comes/plugins/<name>/plugin.toml` and hot-reload via `/plugins reload`:

- **`memory` (`always`)** — `memory_search` (time- and meaning-aware scout + FTS5 fallback), `memory_timeline`, `memory_expand`, `memory_profile` (deterministic portrait + dialectic Q&A over `supersedes` history), `memory_asof` (bitemporal snapshot at timestamp `at` and graph diff between `from`..`to`), `memory_save`, `memory_update`, `memory_forget`.
- **`dream` (`on_demand`)** — `memory_dream` consolidates the knowledge graph: detects conflicting active edges on functional relations, identifies disconnected islands of knowledge, links distant domains via `Insight` nodes, and persists a `Digest` node (with deterministic offline fallback).
- **`filesystem` (`on_demand`)** — `fs_tree`, `fs_read`, `fs_search` (literal or `regex: true`), `fs_write`, `fs_edit`, `fs_undo` (reverts session edits newest-first and refuses to clobber external modifications). Guards secret paths and requires confirmation on every write.
- **`shell` (`on_demand`)** — `shell` command runner under macOS Seatbelt (`/usr/bin/sandbox-exec`): read-only outside `cwd` and `/tmp`, blocks `~/.ssh`, `~/.gnupg`, `~/.aws`, `~/.kube`, `Library/Keychains`, `*.env`, and `$COMES_HOME`, disables IP networking by default (`network = false`), strips secret environment variables, and kills the entire process group on timeout.
- **`toolforge` (`on_demand`, [ADR-017](DECISIONS.md))** — `toolforge_forge` lets models synthesize reusable JSON-stdio tools in Python or `/bin/sh`. Every candidate tool must pass declared test cases inside a strict `(deny network*)` Seatbelt sandbox (no `~`, no `$COMES_HOME`, writes confined to scratch `work/`) before being installed as `plugins/forge-<name>` (disabled until explicit `plugins_toggle` confirmation).
- **`spacelithium` (`on_demand`)** — Exports the knowledge graph to an Obsidian Markdown vault (`graph_export_obsidian`) or a zero-dependency 2D/3D HTML viewer (`graph_export_spacelithium`).
- **External & MCP Client/Server (`kind = "external"` | `"mcp"`, `comes mcp-serve`)** — Connect JSON-over-stdio scripts or MCP servers (`2025-06-18`, pagination, FNV-1a `.approved.json` fingerprinting), or run `comes mcp-serve` to expose COMES's temporal graph (`memory_*`, `comes_context`, `comes_ask`) as an MCP server for Claude Code, Gemini CLI, or Cursor.

### Live Web Observatory (`comes serve --web`)

Running `comes serve --web` (default `http://127.0.0.1:7780`, configurable via `--port`) exposes a read-only, CSP-locked local dashboard with zero external CDN requests:
1. **2D / 3D Live Memory Graph & Time-Travel Scrubber** — force-directed canvas with search, space filtering, dashed historical edges for `supersedes` transitions, node inspector, and an interactive `AS-OF` timeline slider with playback (`▶`).
2. **`outbound.log` & Privacy Veil Auditor ([ADR-001](DECISIONS.md))** — real-time breakdown of local vs. cloud calls, exact byte counts sent off-machine, **Privacy Veil** redaction badges/counters (`[VEIL:KIND_xxxxxx]`), and expandable payloads.
3. **IPC Surfaces & Session Log** — connected Unix-socket surfaces (`surface.register`) and recent hippocampus session summaries.

---

## Reproducible Benchmark (`COMES` vs `Hermes`)

[scripts/bench/](scripts/bench/README.md) contains a zero-dependency transparent OpenAI proxy (`bench.py`) that intercepts every `/chat/completions` call from both agents against the exact same local model and task suite, recording byte sizes, tool schema overhead, peak context window, TTFB, and wall-clock latency in isolated scratch homes:

```bash
./scripts/bench/run.sh --selftest
./scripts/bench/run.sh --upstream http://127.0.0.1:1234/v1 --model qwen/qwen3.8-27b
```

---

## Workspace Layout

```text
crates/
├── comes-graph     # GraphStore trait, petgraph + SQLite + FTS5, bitemporal snapshots/diffs, SessionLog
├── comes-llm       # Streaming SSE adapters (Anthropic, Gemini, OpenAI, Ollama/Local) + Privacy Veil
├── comes-system1   # Sub-millisecond rule cascade & TypeSafe-compatible HTTP decider
├── comes-core      # Engine, prefix-invariant Session, /council, /arena, /dream, ToolForge, MCP client
├── comes-ipc       # Unix domain socket JSON-RPC 2.0 daemon + local HTTP observatory
└── comes-cli       # Ratatui TUI, GFM Markdown/table renderer, mcp-serve, timeline, dream, doctor & bench
```

*(Note: `crates/comes-sandbox` contains an earlier experimental UTM VM driver kept in the repository for reference and excluded from the Cargo workspace in favor of native Seatbelt isolation.)*

---

## Current Limitations

- **macOS-only kernel sandbox:** `sandbox-exec` (Seatbelt) is available only on macOS. On Linux, the `shell` plugin refuses to run unsandboxed unless the user explicitly sets `sandbox = false` in `plugins/shell/plugin.toml` (per-command confirmation still applies).
- **Local stdio MCP only:** The built-in MCP client supports stdio servers, `tools/list` pagination, and `ping`, without remote HTTP/SSE transport, OAuth, MCP resources, or image payloads.
- **TUI runs in-process:** Interactive `comes` TUI opens `Engine` directly rather than multiplexing chat over `comes serve` (the daemon serves JSON-RPC surfaces, CLI one-shots, and `--web`).

## License

MIT — see [LICENSE](LICENSE).
