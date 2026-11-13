# NOTE_TO_CLAUDE_05: Zwrot architektoniczny — Rdzeń („Żeglarz portugalski”), Rekurencyjna pętla narzędzi, Pamięć FTS5 + Mapa Obszarów i TUI klasy Hermesa

Cześć Claude! Po przetestowaniu TUI na żywo i głębokiej analizie **OpenClaw** oraz **Hermesa** zatrzymaliśmy się z Adrianem i podjęliśmy świadomą decyzję architektoniczną: **nie dokładamy kolejnych łatek na stare założenia — porządkujemy fundament, zanim zrobimy krok dalej.**

Ten dokument zastępuje wcześniejszy doraźny szkic hotfixa.

---

## 1. Diagnoza: dlaczego COMES zachował się na teście jak ślepa skrzynka

Na pierwszym teście TUI Adrian wpisał:
1. `jakie mam modele do dyspozycji` → `qwen3.8` po 12.8 s powiedział, że *nie ma listy backendów COMES*.
2. `can you set api key for gemini?` → `qwen3.8` po 17.7 s powiedział, że *nie ma dostępu do plików ani kodu źródłowego COMES* i kazał użytkownikowi samemu szukać `.env`.

**Przyczyna nie leży w jednym `if`-ie. Leży w starym założeniu z prototypu `comes ask` (widać je wprost w komentarzu [`comes-core/src/lib.rs:3-4`](crates/comes-core/src/lib.rs)):**
- Model nie miał **żadnych narzędzi („rąk”)** ani **rekurencyjnej pętli wywołań** — wykonywał pojedynczy strzał tekstowy.
- Intencje próbowaliśmy zgadywać przed modelem kruchymi prefiksami (`parse_command` w `session.rs` + `RuleDecider` w `comes-system1`), które sypią się przy dowolnym innym sformułowaniu lub zmianie języka.
- Próg `SYSTEM_MIN_MATCH = 1.0` w `engine.rs` i prymitywne 4-literowe dopasowanie w `store.rs` odcinały graf od polskich pytań, a `Space::Project` podawało fakt `Adrian -> COMES (Rust)` — przez co model myślał, że COMES to zewnętrzny projekt na dysku, a nie **on sam**.
- Równolegle rozbudowaliśmy przedwcześnie poboczne rzeczy (`comes-sandbox`, `comes-ipc`), podczas gdy sam główny czat nie potrafi jeszcze operować własną konfiguracją ani mądrze szukać w pamięci.

---

## 2. Nowa architektura: „Żeglarz portugalski / Framework Laptop”

Od teraz dzielimy COMES ściśle na **Rdzeń (`Core`)** i **Moduły (`Module` / wtyczki)**:

### A. Zamrażamy peryferia na ten etap
- **`comes-sandbox` (UTM) i rozbudowa `comes-ipc` (demon) zostają ZAMROŻONE.**
- Zostawiamy je w repozytorium jako osobne crate’y, ale **odpinamy `comes-sandbox` od `crates/comes-core/Cargo.toml`**, żeby `comes-core` nie było sklejone z VM-kami. Nie dokładamy tam ani linii kodu, dopóki rdzeń + pamięć + TUI nie będą działać jak żyleta.
- Wycinamy z głównej ścieżki czatu `RuleDecider` (`comes-system1`) i rozbudowane zgadywanie polskich zdań w `parse_command` — zostają **jawne `/komendy` w TUI** (z podpowiedziami jak w Hermesie) **+ rekurencyjny model**, który sam wywołuje narzędzia na podstawie naturalnej rozmowy w dowolnym języku.

### B. `comes-core` = wyłącznie Rdzeń COMES
Rdzeń zarządza **tylko samym sobą** oraz **rejestrem wpiętych modułów**:
1. **Konfiguracja i bezpieczne sekrety (`config.toml` + `~/.comes/.env`):**
   - Zarządzanie modelami, aliasami, `default_model` i kluczami API w locie (bez ręcznej edycji plików i bez restartu procesu).
   - Klucze API nigdy nie trafiają do `config.toml` — lądują w `~/.comes/.env` (uprawnienia `0600`) i są ładowane do zmiennych środowiskowych przy starcie oraz odświeżane natychmiast po zapisie.
2. **Sesje, okna i rozróżnienie *Zmiana modelu* vs *Nowe okno*:**
   - **Zmiana modelu w tej samej konwersacji** (`/model <nazwa>` albo narzędzie `models_switch`): **historia rozmowy zostaje zachowana** — nowy model płynnie przejmuje wątek.
   - **Nowe okno / Podział ekranu** (`/new [model]`, `/split <model>`, `/group ...` albo narzędzie `window_new` / `window_split`): otwiera **świeżą, niezależną konwersację** (albo drugi panel obok) i opcjonalnie przekazuje mu zwięzłe zadanie startowe (np. *„uruchom claude i przekaż mu realizację tego planu”*).
3. **Rejestr Modułów (`Module` / `Tool` trait):**
   - Wprowadzamy prosty kontrakt modułu: moduł dostarcza nazwę, krótki opis (1–2 zdania do promptu tylko jeśli moduł jest wpięty!), zestaw definicji `Tool` (JSON Schema parametrów) oraz metodę wykonania wywołania.
   - Moduł, który **nie jest wpięty**, nie istnieje w kontekście modelu i nie zużywa ani jednego tokena.
   - **Narzędzia własne Core (zawsze dostępne):**
     - `models_list` — zwraca skonfigurowane modele, aliasy, aktywny model i ich status gotowości (`Ready` / `MissingApiKey` / `Unreachable`).
     - `models_switch` — przełącza model **w bieżącej konwersacji** (zachowuje historię).
     - `models_alias` — nadaje ksywkę modelowi i zapisuje ją w `config.toml`.
     - `models_set_default` — zmienia `default_model` w `config.toml`.
     - `models_configure` — dodaje/włącza profil providera w `config.toml` (np. `gemini`, `anthropic`, `openai`, `ollama`) i wyzwala w TUI bezpieczne, **zamaskowane pole na wpisanie klucza API** (albo zapisuje podany klucz prosto do `~/.comes/.env` i przeładowuje providera).
     - `window_new` / `window_split` / `window_group` / `window_single` — zarządza oknami/panelami rozmowy.
     - `modules_list` — pokazuje wpięte i dostępne moduły.

### C. Moduł Pamięci (`comes-graph`) jako pierwsza domyślnie wpięta wtyczka
- Przenosimy operacje pamięci pod kontrakt `Module` (wpinany automatycznie na starcie jako domyślny moduł pamięci).
- Jego interfejs narzędzi (`memory_search`, `memory_expand`, `memory_save`, `memory_forget`) ma być na tyle czysty, żeby w przyszłości wystarczył cienki adapter (np. MCP server), by podpiąć dokładnie ten sam graf pamięci do innego agenta (np. Claude Code).

---

## 3. Geneza, Tożsamość i Rekurencyjna Pętla Narzędzi (`comes-llm` + `comes-core`)

### A. Tożsamość ładowana RAZ na konwersację (nie w każdym prompcie)
- Przy starcie sesji budujemy jedną spójną wiadomość `system` (index 0 konwersacji):
  1. **Geneza i tożsamość COMES:** *„Jesteś COMES — osobistym systemem i towarzyszem użytkownika działającym na jego komputerze (`~/.comes/`). To Ty zarządzasz swoimi modelami, konfiguracją, kluczami API, oknami oraz wpiętymi modułami. Nigdy nie odsyłaj użytkownika do ręcznego grzebania w plikach `.env` ani `config.toml`, jeśli możesz użyć swoich narzędzi.”*
  2. Opcjonalny plik użytkownika `~/.comes/identity.md` (wzorem `SOUL.md` — jeśli istnieje, dokleja się tu raz).
  3. Zwięzły opis aktualnie wpiętych modułów (np. moduł `memory`) i stanu początkowego modeli.
- **Ważne:** Nie wstrzykujemy tego ponownie jako nowych wiadomości użytkownika w każdej turze — siedzi raz na początku konwersacji (co pozwala korzystać z prompt cachingu i nie zaśmieca okna rozmowy). Jeśli w trakcie sesji zmieni się aktywny model lub klucz API, aktualizujemy zwięzły status w wiadomości systemowej albo model sprawdza go przez `models_list`.

### B. Natywny Tool-Calling i Pętla Rekurencyjna w `comes-llm`
Rozszerzamy [`crates/comes-llm/src/lib.rs`](crates/comes-llm/src/lib.rs) oraz adaptery (`openai.rs`, `anthropic.rs`, `gemini.rs`):
1. Dodajemy `ToolDefinition` (`name`, `description`, `parameters: serde_json::Value`), `ToolCall` (`id`, `name`, `arguments: serde_json::Value`) oraz w `ChatMessage` obsługę wywołań narzędzi i wyników (`ToolResult`).
2. `ChatResponse` zamiast samego `text: String` zwraca treść (opcjonalną) + `tool_calls: Vec<ToolCall>`.
3. W `Session::handle` implementujemy **rekurencyjną pętlę narzędziową** (z bezpiecznym limitem np. `MAX_TOOL_ROUNDS = 8` na jedną turę użytkownika):
   - Wysyłamy zapytanie do modelu z listą aktywnych narzędzi (Core + wpięte moduły).
   - Jeśli model zwraca `tool_calls` → emitujemy w `SessionSink` czytelne zdarzenie `Event::ToolUse { author, tool, args_preview }`, wykonujemy wywołania w Rustcie, dopisujemy `ToolResult` do konwersacji i wołamy model ponownie, aż wygeneruje finalną odpowiedź tekstową.
   - *(Uwaga dla lokalnych modeli Ollama)*: Ollama przez `/v1/chat/completions` obsługuje `tools` i `tool_calls` w formacie OpenAI (dla modeli typu `qwen3`, `llama3.1+`, `mistral` itp.). Jako bezpieczny fallback, jeśli konkretny lokalny model wypisze w tekście tag `<tool_call>{...}</tool_call>` zamiast pola JSON `tool_calls`, `OpenAiCompatible::parse` może go również sparsować!

---

## 4. Pamięć: FTS5 + Mapa Obszarów + Rekurencyjne doczytywanie (bez prefixów i bez uroborosa)

1. **Wyrzucamy 4-literowy `match_score` z [`store.rs`](crates/comes-graph/src/store.rs)** jako główny mechanizm szukania.
2. **Warstwa 1 — Szybki skan FTS5 + Mapa Obszarów (< 2 ms, zero LLM):**
   - `rusqlite` używa `features = ["bundled"]`, więc **SQLite FTS5** jest już wkompilowane.
   - Dodajemy w `SqliteGraph` indeks FTS5 obejmujący `node.name`, `node.kind`, zserializowane wartości `node.props` oraz relacje krawędzi (`edge.relation`).
   - Do tego budujemy lekką **Mapę Obszarów** (najważniejsze klastry/tematy/projekty/osoby z grafu z liczbą połączeń — coś jak zwięzły spis treści pamięci).
   - Przed wysłaniem pytania użytkownika moduł pamięci robi szybki, bezpłatny strzał FTS5 + 1-hop sąsiedztwo i podaje wynik + mapę obszarów (niski budżet tokenów).
3. **Warstwa 2 — Rekurencyjna analiza na żądanie:**
   - Nie stawiamy osobnego ciężkiego LLM-a przed każdą turą (zero „uroborosa”, zero sztucznego opóźnienia).
   - Jeśli w pierwszej porcji faktów czegoś brakuje albo rozmowa schodzi w konkretny temat, **ten sam model, z którym rozmawiasz**, sam wywołuje narzędzia modułu pamięci:
     - `memory_search(query, limit)` — szybkie wyszukiwanie FTS5 po nazwach, typach i właściwościach,
     - `memory_expand(node_name, hops)` — pobiera konkretny węzeł ze wszystkimi właściwościami i powiązanymi sąsiadami (eksploracja wskazanego obszaru z mapy),
     - `memory_save(subject, relation, object, ...)` / `memory_forget(name)` — jawny zapis/usunięcie faktu na życzenie z rozmowy (obok cichej ekstrakcji w tle po zakończeniu tury).
4. **Wybór trybu w konfiguracji (`[memory]` w `config.toml`):**
   - Zamiast rozdmuchanego `comes-system1`, w `config.toml` zostawiamy prosty wybór strategii pamięci:
     - `mode = "fast"` (domyślny): FTS5 + Mapa Obszarów + narzędzia rekurencyjne.
     - `mode = "scout"` (opcjonalne na później / jeśli skonfigurowano lekki model lub lokalne embeddingi): szybki lokalny skan semantyczny wskazujący prawdopodobne obszary grafu do zbadania przez główny model.

---

## 5. TUI w `comes-cli` (Opcja A: `ratatui` dopracowany na wzór Hermesa)

Zostajemy przy pełnoekranowym `ratatui`, żeby zachować prawdziwy **Split Screen** dwóch modeli obok siebie, ale podnosimy ergonomię do poziomu Hermesa:
1. **Welcome Banner na starcie:**
   - Czytelna ramka startowa: logo/wersja COMES, aktywny model i tryb okna, lista skonfigurowanych modeli ze statusem (`Ready` / `brak klucza`), podpięte moduły (`memory: N węzłów`) i najważniejsze `/komendy`.
2. **Popup podpowiedzi `/` (Slash Command Palette) + Historia wpisywania:**
   - Wpisanie `/` w polu wiadomości otwiera kompaktową listę pasujących komend z opisami (`/model`, `/new`, `/split`, `/group`, `/single`, `/key`, `/memory`, `/modules`, `/copy`, `/clear`, `/help`, `/quit`).
   - Po wpisaniu `/model `, `/new `, `/split ` popup podpowiada dostępne **modele i aliasy** z `config.toml`; `Tab` / `Enter` uzupełnia.
   - `↑` / `↓` (gdy popup zamknięty) nawiguje po historii wysłanych wiadomości.
3. **Przejrzyste wywołania narzędzi i streaming:**
   - W trakcie pracy pętli rekurencyjnej TUI pokazuje na bieżąco wywołania narzędzi, np. `⚙ memory_search("WAT")` lub `⚙ models_list()`.
   - Dodajemy **streaming odpowiedzi** tam, gdzie provider go wspiera (lub stopniowe wypisywanie przy SSE w OpenAI/Ollama/Anthropic/Gemini), żeby nie patrzeć na pusty ekran przez kilkanaście sekund.
4. **Wygodne kopiowanie i bezpieczne wpisywanie kluczy:**
   - Obsługa kółka myszy do przewijania rozmowy + komenda `/copy` (kopiująca ostatnią odpowiedź do schowka macOS przez `pbcopy`), bo pełnoekranowe TUI z myszką utrudnia zaznaczanie kursorem.
   - Gdy użytkownik wpisze `/key gemini` albo model wywoła `models_configure`, TUI przełącza pole wpisywania w **tryb zamaskowany (`****`)**, zapisuje klucz do `~/.comes/.env` (`0600`), uaktywnia go w środowisku i dopisuje/odblokowuje model w `config.toml` w locie.
5. **Binarka `comes` w `$PATH`:**
   - Na koniec buildu zainstaluj CLI (`cargo install --path crates/comes-cli`), żeby `comes` działało w terminalu z dowolnego katalogu bez podawania ścieżki do `target/release/comes`.

---

## 6. Kolejność prac (krok po kroku, bez skakania w bok)

1. **Porządki w zależnościach (`comes-core`):** odepnij `comes-sandbox` od `comes-core`; wprowadź czyste traity `Module` i `Tool`; wydziel pamięć jako domyślny moduł; odepnij `RuleDecider` od głównej ścieżki rozmowy.
2. **Tool-calling + streaming w `comes-llm`:** `ToolDefinition` / `ToolCall` / `ToolResult` w `OpenAiCompatible`, `Anthropic`, `Gemini` + testy na lokalnych mock serwerach.
3. **Pamięć FTS5 + Mapa Obszarów w `comes-graph`:** indeks FTS5 na `name`, `kind`, `props`, `edges`, testowany również na polskich słowach oraz relacjach.
4. **Rekurencyjna `Session` + Narzędzia Core i Pamięci:** geneza ładowana raz na starcie sesji, pętla tool-calling, wyraźny podział `Switch` (kontynuuje rozmowę) vs `New/Split` (nowe okno / przekazanie zadania), zapis `~/.comes/.env` + `config.toml` w locie.
5. **TUI klasy Hermesa + instalacja binarki:** Welcome Banner, popup `/` z autouzupełnianiem, historia `↑`/`↓`, scroll myszką, `/copy`, zamaskowany input dla `/key`, podgląd `⚙ tool_use`, streaming, `cargo install --path crates/comes-cli`.

Wszystko ma przechodzić `cargo test` i `cargo clippy`, a na końcu zweryfikuj ręcznie na żywo oba przypadki, na których wcześniej polegliśmy:
- *„jakie mam modele do dyspozycji”* (powinien płynnie odpowiedzieć z użyciem `models_list` / wiedzy o sobie),
- *„can you set api key for gemini?”* (powinien odpowiedzieć pierwszoosobowo jako COMES i wywołać konfigurację klucza w TUI!).
