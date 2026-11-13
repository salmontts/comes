# COMES (Project Manifesto & Architecture Blueprint)

> **"Hermes przynosi wiadomość i znika. Comes idzie z Tobą ramię w ramię."**
> **"Architektura modułowa jak laptop Framework: jeden pancerny silnik, nieskończona liczba wymiennych nakładek."**

---

## 1. Filozofia: Hermes vs Comes

| Wymiar | Hermes Agent | COMES |
| :--- | :--- | :--- |
| **Archetyp** | Transakcyjny posłaniec (wykonaj i zapomnij) | Relacyjny towarzysz (ciągły kontekst i partnerstwo) |
| **Architektura** | Monolit (wszystko w jednym wielkim worze) | **Headless Engine + Dynamic Surfaces** (jak Neovim / Framework) |
| **Pamięć** | Płaskie pliki Markdown (`MEMORY.md` z limitem 2200 znaków) | Dynamiczny Graf Wiedzy (brak limitów znakowych) |
| **Kojarzenie faktów** | Brak (wyszukiwanie słów kluczowych FTS5) | Grafowe trawersowanie relacji (multi-hop reasoning) |
| **Runtime** | Python (spaghetti stan, dziesiątki luźnych plików, powolny) | **Rust** (pancerny, modułowy, natywny, sub-milisekundowy) |
| **Podejmowanie decyzji** | Każdy krok pyta wielkiego LLM-a (strata sekund i tokenów) | **System 1 (Jev/SLM)**: Błyskawiczny decydent w ułamku sekundy |
| **Narzędzia** | Na sztywno wkodowane setki integracji (bloat) | **ToolForge & Dynamic Surfaces**: Narzędzia ładowane w locie |
| **Izolacja wykonania** | Docker/chmura/lokalny z balastem | Bezpośrednia integracja z macOS / wirtualizacją (UTM / Apple Virtualization) |

---

## 2. Wzorzec "Framework Laptop": Headless Engine + Dynamiczne Nakładki

Silnik (`comes-core`) jest bezgłowy, ultrawydajny i lekki (15-20 MB RAM w spoczynku). Nakładki zmienia się jak rękawiczki.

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
│ • CLI / TUI             │ │ • GUI edytora kodu      │ │ • GUI montażu wideo     │
│ • Narzędzia: git, bash  │ │ • Narzędzia: AST,       │ │ • Narzędzia: ffmpeg,    │
│ • Prompt: kod, zwięzłość│ │   linter, debugger      │ │   cięcia, transkrypcja  │
└─────────────────────────┘ └─────────────────────────┘ └─────────────────────────┘
```

### Dynamic Handshake (Zero Pamięciowego Bloatu)
- To **nakładka w momencie połączenia** przesyła do Core instrukcję domenową oraz zestaw specyficznych narzędzi.
- Core nie trzyma w pamięci narzędzi do wideo, gdy pracujesz w terminalu nad kodem w Rust.
- Po odłączeniu nakładki pamięć jest natychmiast zwalniana.

---

## 3. Architektura Decyzyjna: System 1 (Jev) + System 2 (LLM)

```
                       [Zapytanie z Aktywnej Nakładki]
                                      │
                                      ▼
┌──────────────────────────────────────────────────────────────────┐
│ WARSTWA 0: Rust Core Engine (< 1 ms)                             │
│ • Heurystyki, sanitizacja, filtrowanie trywialnych poleceń       │
└─────────────────────────────────────┬────────────────────────────┘
                                      │
                                      ▼
┌──────────────────────────────────────────────────────────────────┐
│ WARSTWA 1: Szybki Decydent "System 1" (Jev / SLM | 20-50 ms)     │
│ • Zwraca czyste decyzje: czy pytać graf? jaki model dobrać?      │
│ • Ułamek centa, kilkadziesiąt milisekund czasu reakcji           │
└─────────────────────────────────────┬────────────────────────────┘
                                      │ (Precyzyjnie wycięty podgraf)
                                      ▼
┌──────────────────────────────────────────────────────────────────┐
│ WARSTWA 2: Model Główny "System 2" (Claude / Gemini / DeepSeek)  │
│ • Głęboka analiza, generowanie kodu, wnioskowanie                │
│ • Model-agnostic: zmiana modelu w locie bez utraty stanu         │
└──────────────────────────────────────────────────────────────────┘
```

---

## 4. Pamięć: Czysty Graf Wiedzy w Rust

- **Single Source of Truth:** Baza grafowa wbudowana w proces (MVP: `petgraph` + SQLite – zob. `DECISIONS.md`, ADR-003).
- Żadnych plików Markdown jako bazy danych.
- **Wizualizacja (View):** Opcjonalny, jednokierunkowy eksport do formatu Obsidian Vault na życzenie (`comes graph export --obsidian`).

---

## 5. Meta-Modułowość: ToolForge

- Gdy aktywna nakładka lub użytkownik potrzebuje narzędzia, którego nie ma w systemie, **ToolForge** autonomicznie wyszukuje dokumentację, pisze serwer MCP, testuje go w UTM i podpina w locie do aktywnej sesji.

---

## 6. Struktura Crates w Rust

```
comes/
├── Cargo.toml
├── crates/
│   ├── comes-core/        # Headless Engine, orkiestracja, trait SurfaceProtocol
│   ├── comes-graph/       # Pamięć grafowa (petgraph + SQLite, trait GraphStore)
│   ├── comes-system1/     # Klient Jev / lokalny klasyfikator decyzyjny
│   ├── comes-llm/         # Uniwersalne adaptery API (Claude, Gemini, Ollama)
│   ├── comes-sandbox/     # Moduł wirtualizacji (UTM / utmctl)
│   ├── comes-toolforge/   # Generator serwerów MCP w locie
│   └── surfaces/
│       ├── surface-cli/   # Nakładka konsolowa (TUI w Ratatui)
│       └── surface-web/   # Nakładka HTTP/WebSocket (Axum pod comes.ai)
```
