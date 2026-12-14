# COMES

Lokalny orkiestrator wielu modeli AI z bitemporalną pamięcią grafową w SQLite, pisany w czystym Ruście. Jedna natywna binarka (~10 MB, zero Pythona i Node w rdzeniu): rozmawiasz w terminalu z modelami lokalnymi (Ollama, LM Studio, `llama.cpp`) oraz chmurowymi (Claude, Gemini, OpenAI / OpenRouter / DeepSeek / Groq), przełączasz je w trakcie rozmowy, zwołujesz równoległą naradę (`/council`) albo pojedynek na łatki w izolowanych `git worktree` (`/arena`), a także wystawiasz pamięć jako serwer MCP (`comes mcp-serve`) — wszystko ze wspólnym wersjonowanym grafem wiedzy, piaskownicą macOS Seatbelt (`sandbox-exec`), odwracalną pseudonimizacją chmury (**Privacy Veil**) i pełnym audytem pakietów wychodzących (`outbound.log` + lokalny panel `comes serve --web`).

> Angielska wersja dokumentacji: [../README.md](../README.md) · Decyzje architektoniczne (ADR-001..017): [../DECISIONS.md](../DECISIONS.md) · Benchmark tokenów i czasu vs Hermes: [../scripts/bench/README.md](../scripts/bench/README.md)

> [!WARNING]
> **Status: v0.3.0 — faza testów (alfa).** COMES to działający prototyp, a nie gotowy produkt. Kluczowe ścieżki pokrywa 188 testów i są sprawdzone end-to-end na lokalnym `qwen3.8` (Ollama) na macOS / Apple Silicon, ale projekt nie był jeszcze używany przez innych. Spodziewaj się niedoróbek i zmian łamiących zgodność. Zgłoszenia błędów i uwagi mile widziane.

## Dlaczego COMES (porównanie techniczne)

| Cecha | COMES | Hermes Agent | OpenCode | OpenClaw | Herdr | Honcho |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **Runtime i ślad na dysku** | Pojedyncza binarka Rusta (~10 MB) | Python + bundlowane narzędzia (~2.6 GB w `~/.hermes`) | Go / TypeScript TUI | TypeScript / Node daemon + bramki komunikatorów | Klient multi-model | Usługa / SDK pamięci (Python/TS + serwer) |
| **Pamięć między sesjami i modelami** | Lokalny graf `petgraph` + SQLite + FTS5 + mały model („hipokamp”) w tle | Pliki Markdown (`USER.md` / `SOUL.md`) + historia w SQLite | Kontekst sesji i pliki projektu (`AGENTS.md`) | Pliki Markdown i pamięć sesyjna | Wspólny wątek sesji | Dialektyczne profilowanie użytkownika (chmura / self-hosted DB) |
| **Ewolucja decyzji i podróż w czasie** | Bitemporalne `supersedes` + `memory_asof` (`--as-of`/`--diff`) + cykl snu `/dream` (`Insight` / `Digest`) | Nadpisywanie tekstu profilu | Brak grafu temporalnego | Brak grafu temporalnego | Brak grafu temporalnego | Tak (syntetyczna reprezentacja użytkownika) |
| **Stałość prefiksu KV-cache** | Tak — przyrostowy blok `<kontekst>` w turach (prefill 42,4 s → 9,4 s na `qwen3.8`) | Zmienny prompt systemowy | Częściowy caching dostawców | Zależny od wtyczek | Brak gwarancji | Nie dotyczy (warstwa pamięci) |
| **Narzut schematów na starcie** | 7,9 KB (wtyczki `on_demand` kosztują 1 linię do czasu użycia) | 32,7 KB (pełne schematy ładowane z góry) | Średni/duży (zestaw narzędzi kodu i LSP) | Duży (integracje i kanały) | Minimalny | Nie dotyczy |
| **Wieloagentowość w jednym oknie** | `/model` (hot-swap), `/split`, `/talk` (`⇄`), `/group`, `/council` (ślepa narada), `/arena` (`git worktree` + testy) | Pojedynczy agent + subagenci | Główny agent + subagenci zadań | Routing między agentami | Narada wielu modeli | Współdzielenie sesji między agentami |
| **Piaskownica, synteza narzędzi i prywatność** | macOS `sandbox-exec` (`shell`, `/arena`, `toolforge`) + **Privacy Veil** + `outbound.log` + Web UI | Tworzenie skilli, tryb pytania lub `--yolo` (brak izolacji jądra i pseudonimizacji PII) | Uprawnienia narzędzi w TUI | Uprawnienia hosta / kontenery opcjonalne | Brak lokalnej powłoki | Brak lokalnej powłoki |
| **Rola w ekosystemie MCP** | Jednocześnie **klient** MCP (`kind = "mcp"`) i **serwer** (`comes mcp-serve` udostępnia graf pamięci) | Klient MCP | Klient MCP | Klient MCP / skille | Brak | Serwer MCP / API |
| **Gdzie konkurenci mają przewagę** | Mniej gotowych integracji niż OpenCode/OpenClaw; Seatbelt tylko na macOS | Szeroki zestaw gotowych skilli (przeglądarka, media) | 75+ dostawców out-of-the-box, głęboka integracja z LSP/IDE | Mostki do komunikatorów (Telegram, Discord, Slack) | Nastawienie wyłącznie na szybki czat grupowy | Gotowe SDK chmurowe dla aplikacji wieloużytkownikowych |

## Budowanie i uruchomienie

```bash
cargo build --release
./target/release/comes
```

- `comes` — otwiera okno rozmowy TUI (`ratatui`).
- `comes chat --plain` — tryb liniowy (włącza się automatycznie w potokach i skryptach).
- `comes serve --web` — uruchamia demona IPC na gnieździe Unix (`~/.comes/comes.sock`, `0600`) oraz lokalny panel WWW na `http://127.0.0.1:7780` (żywy graf pamięci 2D/3D z suwakiem podróży w czasie `AS-OF` oraz inspektor `outbound.log` z licznikami Privacy Veil).
- `comes mcp-serve` — serwer MCP na `stdio` (np. `claude mcp add comes -- comes mcp-serve`), dzięki któremu Claude Code, Gemini CLI czy Cursor korzystają ze wspólnego grafu pamięci COMES.
- `comes timeline [--as-of <data> | --diff <od> --to <do>]` — oś czasu rozmów albo bitemporalny wehikuł czasu rekonstruujący stan wiedzy na wybrany dzień i diff zmian w grafie.
- `comes dream [--dry-run]` — uruchamia cykl snu (nocną konsolidację grafu: audyt sprzeczności funkcyjnych, łączenie wysp wiedzy węzłami `Insight` oraz poranny `Digest`).
- `comes doctor [model]` — sprawdza na żywym modelu odpowiedź, wywołanie narzędzi, strumieniowanie SSE oraz tryb szybki bez rozumowania.

## Rozmowa i stały początek zapytania (KV-cache)

Model, z którym rozmawiasz, jest samym COMES: dostaje tożsamość, stan modeli, instrukcje aktywnych wtyczek i pętlę narzędzi (do 8 rund w jednej turze). Wiadomość systemowa nie zawiera czasu, liczników ani zmiennych dopisków. Czas oraz świeże fakty dobrane przez pamięć wchodzą wyłącznie na początek bieżącej wypowiedzi użytkownika w bloku `<kontekst>` i nie są powtarzane w kolejnych turach. Dzięki temu prefiks zapytania wyłącznie rośnie, a lokalny silnik (Ollama / `llama.cpp`) oraz dostawcy chmurowi (`cache_control` w Anthropic, caching Gemini i OpenAI) trafiają w pamięć podręczną KV w 64%–98% tokenów wejściowych.

### Komendy w rozmowie

Wpisanie `/` otwiera paletę podpowiedzi, `Tab` uzupełnia komendę i argumenty:

| Komenda | Działanie |
| :--- | :--- |
| `/models`, `/model <nazwa>` | Stan modeli; zmiana rozmówcy z zachowaniem całej historii i wyników narzędzi. |
| `/new [model]`, `/resume [list\|nr]` | Nowa rozmowa (poprzednia zostaje w SQLite); przywracanie wcześniejszej rozmowy. |
| `/retry` | Ponawia ostatnią wiadomość po błędzie lub `Esc` bez jej dublowania. |
| `/key <dostawca\|alias> [model]` | Wpisanie klucza API w zamaskowanym polu (`0600` w `.env`, klucz nigdy nie trafia do LLM). |
| `/alias <model> <ksywka>`, `/default <model>` | Nadanie ksywki modelowi i wybór modelu startowego w `config.toml`. |
| `/split <model>`, `/talk <model>`, `/next` | Drugie niezależne okno obok albo rozmowa dwóch modeli ze sobą (`⇄`). |
| `/group <a> <b> ...`, `/single` | Odpowiedzi po kolei w jednym oknie; powrót do jednego modelu. |
| `/council [a+b] <pytanie>` | **Równoległa narada**: odpytuje modele jednocześnie na wspólnej pamięci (bez sugerowania się odpowiedziami) i syntetyzuje tabelę różnic oraz werdykt. |
| `/arena [a+b] [--verify <cmd>] <zadanie>` | **Arena inżynieryjna**: modele równolegle proponują łatki; każda jest nakładana w osobnym `git worktree` i weryfikowana pod Seatbelt, sędzia ocenia `git diff` oraz wynik testów, a zwycięska łatka trafia do repozytorium wyłącznie za zgodą użytkownika. |
| `/dream [--dry-run]` | **Cykl snu pamięci**: audytuje sprzeczności relacji funkcyjnych i rozłączne wyspy wiedzy, syntetyzuje węzły-wglądy (`Insight`) i zapisuje poranny `Digest`. |
| `@<nazwa> <treść>` | Skierowanie wypowiedzi do jednego modelu z grupy lub podzielonego okna. |
| `/memory [pytanie]`, `/memory tidy` | Stan pamięci, wyszukiwanie, ustawienia `model` / `auto` / `scout`, łączenie duplikatów za zgodą. |
| `/plugins`, `/secret <NAZWA>` | Zarządzanie wtyczkami (`enable`, `disable`, `reload`) i sekretami dla serwerów MCP. |
| `/handoff <cel> <zadanie>` | Deterministyczna destylacja zadania z podgrafem pamięci do pliku, schowka lub `stdout`. |

Okno TUI formatuje pełny Markdown odpowiedzi na żywo w trakcie strumieniowania SSE (Anthropic, Gemini, OpenAI, Ollama): nagłówki, bloki kodu, listy, cytaty oraz **tabele GFM** z wyrównaniem kolumn i zawijaniem komórek w wąskim terminalu, licząc szerokość w kolumnach Unicode.

## Pamięć grafowa (`comes-graph` + hipokamp)

- **Graf faktów + dziennik sesji w jednym pliku SQLite (`graph.db`)**: `petgraph` w pamięci do natychmiastowego rozchodzenia się aktywacji (*spreading activation*), indeks pełnotekstowy FTS5 z odmianą słów oraz pełne transkrypty sesji.
- **Skaut i konsolidacja w tle**: mały model (`memory.model`) przed wypowiedzią dobiera węzły i dawne rozmowy po znaczeniu i czasie, a po turze w tle (nie blokując pisania) wyciąga fakty, zamyka wykonane zadania (`status = done`) i aktualizuje streszczenie. Gdy model pamięci nie odpowie na czas, system płynnie schodzi do FTS5.
- **Wersjonowanie faktów (`supersedes`) i wehikuł czasu (`memory_asof`)**: zmiana decyzji lub relacji jednoznacznej (np. przejście z Postgresa na SQLite albo z UTM na Seatbelt) nie zostawia dwóch sprzecznych krawędzi ani nie kasuje przeszłości — poprzednia krawędź dostaje `superseded_at` oraz wskaźnik `superseded_by`. Wygasłe fakty nie zatruwają bieżącego kontekstu aktywacji, a `memory_asof` (`comes timeline --as-of` / `--diff` oraz suwak `AS-OF` w `comes serve --web`) pozwala odtworzyć stan wiedzy na dowolną chwilę w przeszłości i porównać różnice.
- **Profil dialektyczny (`memory_profile`) i cykl snu (`memory_dream`)**: `memory_profile` buduje deterministyczny portret użytkownika lub projektu (preferencje, stos, otwarte sprawy, oś zmian `supersedes`), natomiast cykl snu (`/dream`, `comes dream`) wykrywa sprzeczne aktywne krawędzie, znajduje rozłączne wyspy wiedzy, spina odległe projekty węzłami `Insight` i zapisuje poranny `Digest`.

## Wtyczki, ToolForge, Privacy Veil i MCP

- **Privacy Veil (`[privacy] veil = true`)**: przed każdym wywołaniem modelu chmurowego odwracalnie zamienia sekrety (znane z `.env` oraz wzorce `sk-`, `AIza`, `ghp_`, `AKIA`, JWT, Bearer, PEM, `password=`), adresy e-mail, nazwy użytkownika w `/Users/<x>`, publiczne IP i numery kart (Luhn) na deterministyczne znaczniki `[VEIL:KIND_xxxxxx]` (FNV-1a, spójne z KV-cache dostawcy). Odpowiedzi, strumień SSE i argumenty narzędzi są odmaskowywane lokalnie, a `outbound.log` zapisuje postać zamaskowaną wraz z licznikiem zredagowanych pól.

| Wtyczka | Ładowanie | Narzędzia i zabezpieczenia |
| :--- | :--- | :--- |
| `memory` | `always` | `memory_search`, `memory_timeline`, `memory_expand`, `memory_profile`, `memory_asof` (podróż w czasie i diff), `memory_save` (z `supersedes`), `memory_update`, `memory_forget` (wymaga zgody). |
| `dream` | `on_demand` | `memory_dream` — nocna konsolidacja grafu: audyt sprzeczności i klastrów, synteza węzłów `Insight` oraz poranny `Digest` (z deterministycznym trybem offline). |
| `filesystem` | `on_demand` | `fs_tree`, `fs_read`, `fs_search` (z obsługą wyrażeń regularnych `regex: true`), `fs_write`, `fs_edit`, `fs_undo` (cofa edycje z bieżącej sesji, odmawia nadpisania obcych zmian). Ochrona sekretów i zgoda na każdy zapis. |
| `shell` | `on_demand` | `shell` — każde polecenie wymaga zgody i na macOS działa pod `/usr/bin/sandbox-exec` (zapis wyłącznie w katalogu roboczym i `/tmp`, brak dostępu do `~/.ssh`, `~/.aws`, pęku kluczy, `*.env` i `~/.comes`, sieć domyślnie odcięta, zmienne `*KEY*`/`*TOKEN*` usunięte, po timeoucie zabijana cała grupa procesów). |
| `toolforge` | `on_demand` | `toolforge_forge` (ADR-017) — synteza własnych narzędzi JSON-stdio (Python / `/bin/sh`). Kandydat musi przejść testy w piaskownicy Seatbelt z pełnym `(deny network*)`, bez dostępu do `~` i `$COMES_HOME`, zanim trafi do `plugins/forge-<nazwa>` (włączenie wymaga jawnej zgody w `plugins_toggle`). |
| `spacelithium` | `on_demand` | `graph_export_obsidian` (vault Markdown z `[[wikilinkami]]`) oraz `graph_export_spacelithium` (JSON + samodzielny podgląd HTML 2D/3D). |
| `external` / `mcp` | wg `plugin.toml` | Programy JSON-stdio, zewnętrzne serwery MCP (`kind = "mcp"`, FNV-1a `.approved.json`) oraz `comes mcp-serve` wystawiające pamięć COMES dla innych agentów. |

## Dostawcy modeli (`config.toml`)

COMES obsługuje cztery rodzaje adapterów w `[models.<alias>]`:
- `provider = "ollama"` (lub alias `"local"` dla LM Studio, `llama.cpp`, `vllm` na lokalnym `base_url`),
- `provider = "anthropic"` (natywne Messages API ze strumieniowaniem SSE, blokami `thinking` i `cache_control`),
- `provider = "gemini"` (natywne Gemini API ze strumieniowaniem SSE i `cachedContentTokenCount`),
- `provider = "openai"` (OpenAI oraz dowolny kompatybilny dostawca chmurowy przez `base_url` i `api_key_env`: OpenRouter, DeepSeek, Groq, Together, Mistral).

## Struktura repozytorium

- `crates/comes-graph` — magazyn `GraphStore` (`petgraph` + SQLite + FTS5 + bitemporalne migawki/diffy + dziennik rozmów)
- `crates/comes-llm` — natywne adaptery strumieniujące SSE (Anthropic, Gemini, OpenAI-compatible, Ollama/Local) oraz **Privacy Veil**
- `crates/comes-system1` — szybki kaskadowy router regułowy i HTTP (`p95 < 1 ms` dla reguł i grafu)
- `crates/comes-core` — silnik, sesja wielomodelowa (`/talk`, `/group`, `/council`, `/arena`, `/dream`), ToolForge, wtyczki i klient MCP
- `crates/comes-ipc` — demon gniazda Unix (JSON-RPC 2.0) oraz lokalny serwer WWW (`comes serve --web`)
- `crates/comes-cli` — aplikacja terminalowa `comes` (`ratatui`, tryb liniowy, `mcp-serve`, `timeline`, `dream`, `doctor` i `bench`)
- `scripts/bench/` — powtarzalny benchmark proxy OpenAI porównujący zużycie tokenów i opóźnienia COMES vs Hermes
- `docs/` — dokumentacja techniczna, post-mortem Hermesa

## Ograniczenia

- Piaskownica `sandbox-exec` działa wyłącznie na macOS (na Linuksie wtyczka `shell` informuje o braku Seatbelt i wymaga jawnego `sandbox = false` w `plugin.toml`, nadal pytając o zgodę przed każdym poleceniem).
- Klient MCP obsługuje transport lokalny `stdio` (z paginacją `tools/list` i `ping`), bez zdalnego HTTP/OAuth, zasobów i obrazów.
- Pełna interaktywna sesja TUI otwiera silnik bezpośrednio w procesie (`comes serve` obsługuje nakładki JSON-RPC, komendy CLI oraz żywy panel WWW `--web`).
