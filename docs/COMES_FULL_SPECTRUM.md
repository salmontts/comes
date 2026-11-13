# COMES: PEŁNE SPEKTRUM PROJEKTU (MASTER ARCHITECTURE & ROADMAP)

> **"Hermes przynosi wiadomość i znika. Comes idzie z Tobą ramię w ramię."**  
> **"Modułowość Framework Laptop: jeden pancerny, bezgłowy silnik (Core) + wymienne nakładki kontekstowe (Surfaces)."**
>
> **Decyzje architektoniczne i rozstrzygnięte ryzyka: [`DECISIONS.md`](DECISIONS.md).**

---

## SPIS TREŚCI
1. [Zderzenie z Rzeczywistością (Hermes Reality Check & Post-Mortem)](#1-zderzenie-z-rzeczywistością)
2. [Filozofia i Archetyp: Hermes vs COMES](#2-filozofia-i-archetyp-hermes-vs-comes)
3. [Sześć Filarów Architektury COMES](#3-sześć-filarów-architektury-comes)
   - [Filar I: Wzorzec "Framework Laptop" (Headless Core + Dynamic Surfaces)](#filar-i-wzorzec-framework-laptop)
   - [Filar II: Pamięć Grafowa w Rust (Brak limitów & Single Source of Truth)](#filar-ii-pamięć-grafowa-w-rust)
   - [Filar III: Kaskadowa Inteligencja (System 1 + System 2)](#filar-iii-kaskadowa-inteligencja-system-1--system-2)
   - [Filar IV: Meta-Narzędzia (ToolForge – JIT MCP)](#filar-iv-meta-narzędzia-toolforge--jit-mcp)
   - [Filar V: Bezpieczna Piaskownica (macOS UTM)](#filar-v-bezpieczna-piaskownica-macos-utm)
   - [Filar VI: Środowisko i Networking (`comes.ai`)](#filar-vi-środowisko-i-networking-comesai)
4. [Pragmatyczna Roadmapa Wdrożenia (Od MVP do Pełnego Systemu)](#4-pragmatyczna-roadmapa-wdrożenia)
5. [Struktura Repozytorium w Rust (Workspace)](#5-struktura-repozytorium-w-rust)

---

## 1. Zderzenie z Rzeczywistością

Analiza kodu źródłowego Hermesa oraz awaria w środowisku lokalnym na macOS (Apple Silicon / MLX / Qwen 2.8-27B) obnażyły kluczowe wady współczesnych agentów:

- **Marketing vs Rzeczywistość:** Wbudowana „pamięć” to po prostu dwa pliki Markdown (`MEMORY.md` z limitem 2200 znaków i `USER.md` z limitem 1375 znaków) dzielone znakiem paragrafu `§`. Brak relacji, brak grafów, brak inteligencji powiązań.
- **Narzut Środowiska (2.6 GB):** 920 MB narzędzi zewnętrznych (Chromium, Node 26, Python 3.14), 1 GB repozytorium z zależnościami.
- **Przyczyna Awarii:** Próba zrzucenia stanu systemu i tabel SQLite napompowała kontekst do **50 200 tokenów**. Lokalny model 27B w MLX mieli odpowiedź przez **25 minut i 30 sekund** przy prędkości **6 t/s**, po czym nastąpił zawał pamięci RAM (OOM / thread crash).

---

## 2. Filozofia i Archetyp: Hermes vs COMES

| Cecha | Hermes Agent (Posłaniec) | COMES (Towarzysz Broni) |
| :--- | :--- | :--- |
| **Relacja z użytkownikiem** | Transakcyjna (wykonaj polecenie i zapomnij) | Ciągła, relacyjna (wspólna droga przez miesiące) |
| **Pamięć** | Płaski plik `.md` z limitem znaków | Czysty, natywny Graf Wiedzy w Rust |
| **Architektura** | Monolit (wszystko skompilowane w jednym procesie) | **Headless Core** + Wymienne Nakładki (**Surfaces**) |
| **Zużycie zasobów** | Gigabajty RAM-u, bloatware | 15–20 MB RAM w spoczynku, czysty kod w Rust |
| **Decyzyjność** | Każdy krok pyta wielkiego LLM-a (strata czasu i tokenów) | Kaskadowa inteligencja (System 1: 30 ms -> System 2: LLM) |

---

## 3. Sześć Filarów Architektury COMES

```
                  ┌──────────────────────────────────────────────┐
                  │             COMES-CORE (Engine)              │
                  │  • Baza grafowa (tożsamość, projekty)        │
                  │  • System 1 (szybki router Jev / SLM)        │
                  │  • Pętla orkiestracji LLM                    │
                  │  • Izolacja wykonania (UTM sandbox)          │
                  └──────────────────────┬───────────────────────┘
                                         │
             IPC / Unix Domain Socket (/tmp/comes.sock) lub C-ABI
                                         │
     ┌───────────────────────────────────┼───────────────────────────────────┐
     ▼                                   ▼                                   ▼
┌─────────────────────────┐ ┌─────────────────────────┐ ┌─────────────────────────┐
│ NAKŁADKA: TERMINAL DEV  │ │ NAKŁADKA: IDE (PyCharm) │ │ NAKŁADKA: WIDEO / MEDIA   │
├─────────────────────────┤ ├─────────────────────────┤ ├─────────────────────────┤
│ • CLI / TUI (Ratatui)   │ │ • GUI edytora kodu      │ │ • GUI montażu wideo     │
│ • Narzędzia: git, bash  │ │ • Narzędzia: AST,       │ │ • Narzędzia: ffmpeg,    │
│ • Prompt: kod, zwięzłość│ │   linter, debugger      │ │   cięcia, transkrypcja  │
└─────────────────────────┘ └─────────────────────────┘ └─────────────────────────┘
```

### Filar I: Wzorzec "Framework Laptop"
- **Silnik (`comes-core`):** Niezależny proces/biblioteka w Rust. Odpowiada za logikę, pamięć, bezpieczeństwo i komunikację z modelami.
- **Dynamiczne Nakładki (Surfaces):** Uruchamiasz terminal? Wpinasz CLI. Potrzebujesz IDE? Odpalasz nakładkę IDE.
- **Dynamic Handshake:** To nakładka przy połączeniu definiuje instrukcje domenowe i podaje swoje narzędzia. Po jej wyłączeniu narzędzia natychmiast znikają z pamięci RAM.

### Filar II: Pamięć Grafowa w Rust
- **Single Source of Truth:** Wbudowana baza grafowa (MVP: `petgraph` + SQLite za traitem `GraphStore`, zob. ADR-003).
- **Struktura Dwóch Grafów:**
  1. *Graf Projektów:* Repozytoria, pliki, zależności, historia decyzji architektonicznych.
  2. *Graf Użytkownika:* Styl pracy, preferencje, nawyki, cele.
- **Spreading Activation:** Zamiast ładować cały graf, silnik wycina podgraf istotny dla danego tematu na podstawie siły powiązań ($k$-hop traversal).
- **Obsidian View:** Opcjonalny, jednokierunkowy eksport grafu do formatu Obsidian Vault na życzenie użytkownika.

### Filar III: Kaskadowa Inteligencja (System 1 + System 2)
- **Warstwa 0 (< 1 ms | Rust):** Regexy, sanitizacja wejścia, filtry trywialnych komend.
- **Warstwa 1 (20–50 ms | model decyzyjny, API zgodne z Jev, lokalnie domyślnie – ADR-002):** Szybki decydent (System 1). Podejmuje decyzje w ułamku sekundy: *Czy zapytanie wymaga sięgnięcia do grafu? Który model dobrać? Czy odpalić UTM?*
- **Warstwa 2 (1–3 s | Duży LLM):** Dowolny provider (Anthropic, Google, lokalny przez Ollama/MLX), wybór w configu (ADR-007). Odpowiada za głębokie rozumowanie, syntezę i generowanie kodu.

### Filar IV: Meta-Narzędzia (ToolForge – JIT MCP)
- Comes nie ma wbudowanych setek niepotrzebnych wtyczek.
- Gdy zachodzi potrzeba użycia nowego narzędzia (np. Ghidra), moduł **ToolForge** przeszukuje sieć za dokumentacją, pisze serwer MCP, testuje go w piaskownicy UTM i rejestruje w locie w aktywnej sesji.

### Filar V: Bezpieczna Piaskownica (macOS UTM)
- Zamiast ciężkiego kontenera Dockera: integracja z macOS przez `utmctl`.
- Agent wykonuje niebezpieczny kod, testy i instalacje w maszynie wirtualnej – system hosta pozostaje nietknięty.

### Filar VI: Środowisko i Networking (`comes.ai`)
- Domyślnie `comes.localhost` (bez edycji `/etc/hosts`), opcjonalnie alias `comes.ai` – ADR-008.
- Serwer w Rust (Axum) serwuje lekki panel webowy: podgląd decyzji Systemu 1 na żywo, wizualizacja aktywnego podgrafu i streaming odpowiedzi.

---

## 4. Pragmatyczna Roadmapa Wdrożenia

```
[Etap 1: MVP] ──► [Etap 2: System 1 & Routing] ──► [Etap 3: Sandbox & ToolForge] ──► [Etap 4: Nakładki]
```

1. **Etap 1: MVP (Minimal Viable Product)**
   - Inicjalizacja Cargo workspace.
   - Implementacja `comes-graph` (`petgraph` + SQLite: węzły User, Project, Tech).
   - Implementacja `comes-llm` (adaptery Claude / Gemini).
   - **Test Bojowy:** Zapisanie faktu do grafu i odpytanie innego modelu bez historii w oknie czatu.

2. **Etap 2: System 1 & Dynamiczny Kontekst**
   - `Decider`: reguły + klient API zgodnego z TypeSafe (lokalny runtime domyślnie).
   - Algorytm ekstrakcji podgrafu (Spreading Activation).
   - Weryfikacja opóźnień decyzyjnych (< 50 ms).

3. **Etap 3: Bezpieczeństwo i Meta-narzędzia**
   - Implementacja `comes-sandbox` z obsługą `utmctl`.
   - Implementacja `comes-toolforge` do generowania serwerów MCP w locie.

4. **Etap 4: Nakładki i Ekosystem**
   - Implementacja `surface-cli` (interfejs TUI w Ratatui).
   - Implementacja `surface-web` (panel `comes.ai` na Axum + WebSockets).

---

## 5. Struktura Repozytorium w Rust

```
comes/
├── Cargo.toml
├── crates/
│   ├── comes-core/        # Headless Engine, orkiestracja sesji, trait SurfaceProtocol
│   ├── comes-graph/       # Pamięć grafowa (petgraph + SQLite, trait GraphStore)
│   ├── comes-system1/     # Trait Decider: reguły + API zgodne z TypeSafe
│   ├── comes-llm/         # Uniwersalne adaptery API (Claude, Gemini, Ollama)
│   ├── comes-sandbox/     # Zarządzanie wirtualizacją UTM (utmctl)
│   ├── comes-toolforge/   # Dynamiczny generator serwerów MCP w locie
│   └── surfaces/
│       ├── surface-cli/   # Nakładka konsolowa (TUI w Ratatui)
│       └── surface-web/   # Nakładka HTTP/WebSocket pod domenę comes.ai
```
