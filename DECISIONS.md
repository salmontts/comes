# COMES: REJESTR DECYZJI ARCHITEKTONICZNYCH (ADR)

> Rozstrzygnięcia ryzyk projektowych zebranych na starcie projektu.
> Data: 10 listopada 2026 r. Status każdej decyzji: **Przyjęta**, chyba że zaznaczono inaczej.
> Zasada nadrzędna: każda zewnętrzna zależność stoi za traitem, więc decyzja dotyczy *domyślnej implementacji*, nie zamyka drogi.

---

## ADR-001: Local-first

**Decyzja:** Wszystko działa lokalnie domyślnie. Chmura (Claude, Gemini, hostowany Jev) to opcjonalne adaptery włączane w configu.

**Backend lokalny:** wyłącznie demon Ollama (ADR-009).

**Konsekwencje:**
- Graf pamięci, historia i profil użytkownika **nigdy nie opuszczają maszyny**. Do modelu chmurowego trafia wyłącznie wycięty podgraf (esencja, max kilkaset tokenów) – zgodnie z lekcją z `HERMES_POSTMORTEM.md`.
- System uruchamia się i jest użyteczny bez sieci (lokalny System 1 + lokalny model jako fallback System 2).
- Każde wyjście danych do chmury jest jawne: core loguje, który provider dostał jaki kontekst (widoczne w panelu web).

---

## ADR-002: System 1 – kontrakt zgodny z TypeSafe, lokalny runtime domyślnie

**Kontekst:** Jev (TypeSafe) to usługa hostowana, co łamało ADR-001. Istnieją jednak lokalne runtime'y modeli decyzyjnych wystawiające API zgodne z TypeSafe `/v1/systemone` (np. Ollaya, Kev) – zmiana providera sprowadza się do zmiany `base_url`.

**Decyzja:** `comes-system1` definiuje trait `Decider` z implementacjami:
1. `RuleDecider` – Warstwa 0, czyste heurystyki w Rust (< 1 ms). Działa zawsze, bez żadnego modelu.
2. `SystemOneHttpDecider` – klient kontraktu TypeSafe-compatible z konfigurowalnym `base_url`: domyślnie lokalny runtime (localhost), opcjonalnie hostowany Jev.
3. (Później) `CandleDecider` – mały klasyfikator in-process w `candle`, jeśli HTTP do localhost okaże się za wolne.

**Kaskada:** `RuleDecider` → (jeśli niepewny) model decyzyjny → (jeśli trzeba) System 2. Brak/awaria modelu decyzyjnego = degradacja do reguł, nigdy blokada.

**Do weryfikacji w Etapie 2:** rzeczywiste opóźnienie i kalibracja lokalnego runtime'u na Apple Silicon (deklaracje producentów nie są pomiarem). Budżet: p95 < 50 ms.

**Realizacja (Etap 2, 10.11.2026):**
- `comes-system1` nie zależy od grafu ani silnika. Zna pytania zamknięte (`Question`) i warstwy (`Decider`), a funkcja `cascade` pyta je po kolei. Pytania i reguły właściwe dla COMES są w `comes-core::router`.
- Trait przyjmuje kilka pytań naraz, bo API decyzyjne odpowiada na wiele pytań w jednym zapytaniu.
- **Korekta kontraktu:** według dokumentacji endpoint to `POST {base_url}/decisions` z polami `model`, `state`, `questions` (typ `choice`, `criteria` jako mapa odpowiedź → opis), a nie `/v1/systemone`. Odpowiedź: `answers.<klucz>.choice` i `.confidence`. Klient nazywa się `HttpDecider`.
- Między regułami a modelem decyzyjnym jest warstwa „graf”: trafienie zdania w nazwę węzła rozstrzyga, że pamięć jest potrzebna.
- Router wybiera alias modelu z `[router] fast / deep`. Domyślnie oba to `local`, więc automatyczny routing nie wysyła niczego do chmury, dopóki użytkownik sam nie wpisze tam modelu chmurowego. Zapytania do modelu decyzyjnego pod adresem innym niż lokalny trafiają do `outbound.log`.
- `forget` jest rozpoznawane, ale nie wykonywane automatycznie (operacja nieodwracalna).
- **Pomiar:** reguły i graf: p95 poniżej 1 ms przy 5000 węzłów. Narzut klienta HTTP na atrapie: p95 0,19 ms.
- **Nadal otwarte:** opóźnienie i kalibracja prawdziwego modelu decyzyjnego. Żaden lokalny runtime nie jest zainstalowany, a strony z instrukcją instalacji Ollaya nie udało się odczytać. `CandleDecider` nie powstał.

---

## ADR-003: Magazyn grafu na MVP – `petgraph` + SQLite

**Kontekst:**
- **Kùzu odpada** – repozytorium zarchiwizowane w październiku 2025 (ostatnie wydanie 0.11.3), utrzymanie przeszło na forki społecznościowe.
- SurrealDB embedded jest aktywnie rozwijany, ale ciężki kompilacyjnie i pamięciowo jak na MVP.

**Decyzja:**
- Trwałość: SQLite przez `rusqlite` (tabele `nodes`, `edges`, `node_props`; migracje w kodzie).
- Obliczenia: `petgraph` w pamięci – k-hop traversal, BFS, spreading activation.
- Wszystko za traitem `GraphStore`, aby później można było podmienić backend (SurrealDB, LadybugDB) bez zmian w core.

**Dwa grafy:** jeden plik SQLite, rozróżnienie przez etykietę przestrzeni (`project` / `user`) na węzłach; krawędzie między grafami dozwolone (np. `User -[prefers]-> Tech`).

**Wektory:** poza MVP. Gdy będą potrzebne – rozszerzenie `sqlite-vec` w tym samym pliku.

**Spreading Activation – definicja robocza:** start z węzłów dopasowanych do zapytania (aktywacja 1.0), propagacja po krawędziach z mnożnikiem `waga_krawędzi × decay` (np. 0.5), odcięcie poniżej progu lub po `k` skokach; do kontekstu trafia top-N węzłów wg aktywacji, z twardym limitem tokenów.

---

## ADR-004: IPC – Unix Domain Socket + JSON-RPC 2.0

**Decyzja:** Nakładki (Surfaces) to osobne procesy łączące się z `comes-core` przez Unix socket, protokół JSON-RPC 2.0 z ramkowaniem (newline-delimited lub length-prefixed).

**Uzasadnienie:** izolacja awarii (padnięta nakładka nie kładzie core), nakładki w dowolnym języku (wtyczka PyCharm w Kotlinie/Pythonie, TUI w Rust), łatwe debugowanie (`socat`).

**Szczegóły:**
- **Ścieżka gniazda: nie `/tmp/comes.sock`.** `/tmp` jest współdzielony między użytkownikami. Zamiast tego `~/Library/Application Support/comes/comes.sock` (macOS) z uprawnieniami `0600` na pliku i `0700` na katalogu.
- **Dynamic Handshake:** pierwsze wywołanie `surface.register { name, instructions, tools[] }`; narzędzia opisane schematem zgodnym z MCP. Rozłączenie gniazda = automatyczne wyrejestrowanie narzędzi i zwolnienie pamięci.
- Streaming odpowiedzi LLM: notyfikacje JSON-RPC (`session.delta`).
- Cap'n Proto pozostaje opcją, jeśli profilowanie pokaże, że serializacja JSON jest wąskim gardłem (mało prawdopodobne przy tej skali).

**Realizacja (10.11.2026):**
- Crate `comes-ipc`. Ramkowanie: jedna wiadomość JSON na linię, limit 1 MiB.
- Metody rdzenia są jedną funkcją `api::dispatch`. Woła ją demon, a CLI bez demona woła ją we własnym procesie, więc oba tryby mają ten sam kod i te same wyniki.
- **CLI jest nakładką.** Gdy demon działa, CLI nie otwiera grafu, tylko łączy się z gniazdem. Powód: silnik trzyma kopię grafu w pamięci i drugi proces piszący do tego samego pliku by ją rozjechał.
- Rejestr nakładek żyje w demonie. Wpis znika, gdy połączenie się kończy.
- Cel handoffu `stdout` wywołany przez gniazdo zwraca treść do nakładki, zamiast pisać na wyjście demona.
- Start: martwy plik gniazda jest usuwany, działający demon blokuje start drugiego. `SIGINT` i `SIGTERM` usuwają gniazdo.
- Pomiar: decyzja routera przez gniazdo ma p95 0,04 ms. Cap'n Proto nie jest potrzebne.
- **Nie zrobione:** `session.delta` (adaptery modeli nie strumieniują), wołanie zarejestrowanych narzędzi przez model, równoległa obsługa zapytań (silnik jest za jedną blokadą).

---

## ADR-005: ToolForge – szablon, test w UTM, poziom autonomii w configu

**Decyzja:** ToolForge generuje serwery MCP **wyłącznie z szablonów** (scaffolding), kompiluje i testuje je w piaskownicy UTM. Rejestracja zależy od ustawienia:

```toml
[toolforge]
autonomy = "confirm_diff"   # "confirm_diff" | "full_auto_in_sandbox"
```

- `confirm_diff` (**domyślnie**): COMES pokazuje podsumowanie – co wygenerował, wynik testów w UTM, diff i żądane uprawnienia – i czeka na `Y`.
  > „Wygenerowałem narzędzie do Ghidry, przeszło testy w UTM, oto uprawnienia. Rejestrujemy? [Y/n]”
- `full_auto_in_sandbox`: rejestracja automatyczna po zielonych testach.

**Twarde zasady niezależne od trybu:**
- Narzędzie deklaruje uprawnienia (sieć, system plików, procesy) w manifeście; core egzekwuje manifest.
- W trybie `full_auto_in_sandbox` narzędzie **wykonuje się tylko wewnątrz UTM**, nigdy na hoście.
- Zmiana kodu lub manifestu zarejestrowanego narzędzia = ponowna weryfikacja (hash w rejestrze).
- Etap realizacji bez zmian: Etap 3.

> **Aktualizacja 12.12.2026 (ADR-017):** pierwsza działająca wersja ToolForge testuje i uruchamia narzędzia w piaskownicy **Seatbelt** zamiast UTM. Rejestracja zawsze idzie przez zgodę użytkownika (`plugins_toggle`) z odciskiem FNV-1a, czyli odpowiednik `confirm_diff`. UTM zostaje jako przyszła, mocniejsza izolacja.

**Piaskownica – realizacja (10.11.2026):**
- Crate `comes-sandbox`: trait `Sandbox` (`state`, `start`, `stop`, `exec`, `push`, `pull`) i `UtmSandbox` nad `utmctl`. ToolForge będzie korzystał z traitu, nie z UTM wprost.
- **Tryb jednorazowy jest obowiązkowy:** start zawsze z `--disposable`. Polecenia idą tylko do maszyny uruchomionej tak przez COMES (znacznik `sandbox.session` w katalogu danych). Maszyna uruchomiona przez użytkownika jest odrzucana i nie jest zatrzymywana.
- Znane ograniczenie znacznika: jeśli użytkownik zatrzyma maszynę i uruchomi ją ręcznie, zanim COMES zauważy zatrzymanie, znacznik zostanie uznany za aktualny.
- `sandbox.vm` nie ma wartości domyślnej. Wybór maszyny należy do użytkownika i nie da się go zmienić przez gniazdo (ADR-010).
- **Próba na żywo (10.11.2026, za zgodą użytkownika na jego maszynie „Windows”, UTM 5.0.8):** start z `--disposable` działa (proces QEMU ma `-snapshot`), `stop` działa. Maszyna nie ma agenta gościa, więc `exec` nie wykonał żadnego polecenia.
- **Poprawki z próby:** `utmctl` zgłasza własne błędy na stderr z kodem wyjścia 0, więc sterownik rozpoznaje je po prefiksie `Error from event:` (wcześniej uznał maszynę bez agenta za gotową). `--hide` kończy się błędem -10004, więc start go nie używa. Gdy agent nie odpowie w `boot_timeout_s`, maszyna jest zatrzymywana.
- **Nadal nie zweryfikowane:** udany `exec` (w tym to, czy `utmctl` przekazuje kod wyjścia polecenia w gościu) oraz `file push/pull`. Wymagają gościa z agentem.
- **ToolForge nie powstał.**

---

## ADR-006: Budżet pamięci i wydajności (korekta „15–20 MB”)

**Decyzja:** Cel 15–20 MB dotyczy **wyłącznie `comes-core` w spoczynku** – bez załadowanych modeli i bez aktywnych nakładek. Docelowo < 30 MB RSS przy pustym grafie; wzrost z rozmiarem grafu mierzony i raportowany.

Modele lokalne (System 1, lokalny System 2) mają osobny, jawny budżet i działają w osobnych procesach/runtime'ach, ładowane na żądanie. Binarka core: cel < 50 MB.

Metryki mierzone od Etapu 1 (RSS w spoczynku, czas startu, latencja decyzji System 1), a nie deklarowane.

---

## ADR-007: Modele System 2 – bez nazw na sztywno

**Decyzja:** Dokumentacja i kod nie wymieniają konkretnych wersji modeli (np. „Claude 3.5 Sonnet”, „Gemini 1.5 Pro” – nieaktualne). `comes-llm` ma adaptery per provider (Anthropic, Google, OpenAI-compatible/Ollama/MLX), a model wybiera się w configu lub decyzją System 1.

---

## ADR-008: Lokalny panel web – `comes.localhost` zamiast `comes.ai`

**Status:** Proponowana (do potwierdzenia).

**Kontekst:** `comes.ai` to prawdziwa domena w publicznym TLD; nadpisanie w `/etc/hosts` działa, ale wymaga sudo, a przy braku wpisu (inna maszyna, reset pliku) przeglądarka trafi do obcego serwera.

**Propozycja:** domyślnie `http://comes.localhost:<port>` – nazwy `*.localhost` są zarezerwowane dla pętli zwrotnej i współczesne przeglądarki rozwiązują je bez edycji `/etc/hosts`. Alias `comes.ai` przez `/etc/hosts` jako opcja dla chętnych. Serwer Axum nasłuchuje tylko na `127.0.0.1`.

---

## ADR-009: Lokalne modele wyłącznie przez Ollama

**Źródło:** `NOTE_FOR_CLAUDE_POST_ANKIETA.md`, punkt B.

**Decyzja:** Lokalny System 2 łączy się bezpośrednio z demonem Ollama (`http://localhost:11434/v1`, API zgodne z OpenAI). LM Studio nie jest wspierane. Adres jest konfigurowalny, ale innego lokalnego backendu nie utrzymujemy.

**Relacja do ADR-002:** lokalny runtime modelu decyzyjnego (System 1) to osobna sprawa. Ollama obsługuje System 2. Czy da się w niej uruchomić także model decyzyjny, sprawdzimy w Etapie 2.

---

## ADR-010: Podgraf architektury własnej (System Subgraph)

**Źródło:** notatka po ankiecie, punkt C.

**Decyzja:** Graf zawiera trzecią przestrzeń `system` obok `project` i `user`. Opisuje moduły COMES, ich relacje, klucze konfiguracji i ścieżki plików systemowych, np. `(ComesCore) -[configured_by]-> (config.toml)`, `(ToolForge) -[has_flag]-> (toolforge.autonomy)`.

- Podgraf jest **generowany przez core przy starcie** z rzeczywistej konfiguracji i rejestru modułów, a nie pisany ręcznie. Dzięki temu nie rozjedzie się z kodem.
- COMES może zmieniać swój `config.toml` tylko przez typowane polecenie (np. `config.set`), a nie przez dowolną edycję pliku.

**Twarda zasada bezpieczeństwa:** klucze zwiększające uprawnienia (`toolforge.autonomy`, dostęp do sieci, wyjście danych do chmury, sandbox) zmieniają się **wyłącznie po jawnym potwierdzeniu użytkownika** w aktywnej nakładce. Bez tego treść z internetu lub wygenerowanego narzędzia (prompt injection) mogłaby nakłonić agenta, żeby sam przełączył się w tryb pełnej autonomii.

---

## ADR-011: Distillation Pipeline i handoff między modelami

**Źródło:** notatka po ankiecie, punkt 1.

**Status:** Podstawa zrealizowana 10.11.2026 (`comes handoff`, trait `HandoffTarget`). Dual-pane i `comes debate` pozostają na później.

**Idea:** luźna burza mózgów z tanim modelem → destylacja ustaleń do grafu i zwięzłej specyfikacji → `comes handoff --to <model> --task "..."` wysyła do mocnego modelu tylko ekstrakt (rząd 1000 tokenów zamiast dziesiątek tysięcy). Dalej: dual-pane i tryb debaty AI-to-AI (`comes debate`).

**Realizacja:** odbiorcą nie musi być Claude. Każdy cel implementuje trait `HandoffTarget` z `comes-core`: `name()`, `format_payload()` i `dispatch()`, który zwraca `CoreError`, a nie `anyhow`. Wbudowany `ConfiguredTarget` składa się z profilu formatowania (`code`, `ui`, `plain`) i miejsca dostarczenia (`clipboard`, `file`, `stdout`), konfigurowanych w `[handoff.<nazwa>]`. Destylacja jest deterministyczna: zadanie plus fakty wycięte z grafu, bez wywołania modelu. Każde przekazanie trafia do `outbound.log`.

**Wpływ na MVP:** ten mechanizm sprawdza się już w „teście bojowym” Etapu 1, który polega na zapisaniu faktu w grafie i odczytaniu go przez inny model bez historii czatu. Handoff to ten sam przepływ z poleceniem CLI na wierzchu. Model w poleceniu wskazuje się aliasem z configu, nie nazwą wersji na sztywno (ADR-007).

---

## ADR-012: Rozmowa jako główne wejście, ksywki modeli i sesje wielomodelowe

**Źródło:** ustalenia projektowe z 12.11.2026.

**Decyzja:** `comes` bez argumentów otwiera rozmowę. Podkomendy zostają dla skryptów i diagnostyki. Rozmową zarządza `comes_core::Session`, która nie zna interfejsu: zdarzenia oddaje przez trait `SessionSink`, więc tryb liniowy, przyszłe okno TUI i testy używają tego samego kodu.

**Zmiana zasady z Etapu 1:** model dostaje teraz krótkie okno ostatnich wypowiedzi z otwartej sesji (`session.history_messages`, domyślnie 12). Trwałą pamięcią pozostaje graf; okno znika razem z sesją. Polecenia jednorazowe (`comes ask`, `comes do`) nadal nie wysyłają historii.

**Realizacja, krok 1 (12.11.2026):**
- `comes-llm`: `ChatRequest.history` i `ChatMessage`; wszystkie trzy adaptery wysyłają historię.
- **Polecenia okna** (`session::parse_command`): przełączanie modelu, nadawanie ksywki, podział okna, grupa, `dalej`, `@nazwa`. Są rozpoznawane parserem tekstu przed routerem, bez modelu. Nie weszły do `Intent`, bo pytania Systemu 1 są zamknięte, a te polecenia niosą parametry (nazwy modeli).
- **Nazwy modeli z rozmowy** (`Config::resolve_model`): alias, nazwa u dostawcy, te same słowa w innej kolejności, alias w odmianie.
- **Ksywka** (`Engine::add_model_alias`) dopisuje `[models.<ksywka>]` na końcu `config.toml` jako kopię istniejącego wpisu. Plik jest zapisywany dopiero po sprawdzeniu, że nowa treść jest poprawną konfiguracją; komentarze zostają.
- **Układy:** `Single`, `Split` (niezależne okna albo rozmowa model–model), `Group` (wszyscy odpowiadają po kolei). Rozmowa model–model jest ograniczona: `session.ai_turns` odpowiedzi na model po jednej wiadomości użytkownika (1–10, domyślnie 2).
- **Znaczniki nadawcy:** przy więcej niż jednym modelu wypowiedzi innych uczestników trafiają do modelu jako `<message from="...">`. Własne wypowiedzi modelu mają rolę asystenta.
- **Szkic użytkownika:** przed każdą automatyczną turą sesja pyta `SessionSink::user_is_typing()`. Tryb liniowy zawsze odpowiada „nie”; skorzysta z tego TUI.
- **Ekstrakcja faktów** dostaje okno rozmowy. Źródłem faktów są tylko wypowiedzi użytkownika (`target="true"`); propozycja modelu staje się faktem dopiero po potwierdzeniu.

**Świadome ograniczenia:**
- Przełączyć można tylko na model, który już jest w `config.toml`. Rozmowa nie tworzy wpisów dla nowych modeli: dodanie modelu chmurowego to decyzja o wysyłaniu danych poza maszynę i należy do użytkownika edytującego plik (ADR-001, ADR-010).
- Rozmowa działa tylko w procesie CLI, nie przez demona. Zapis ksywki zmienia konfigurację, a gniazdo takiej metody nie ma (ADR-010). Do rozstrzygnięcia razem z TUI.
- Fakty z rozmowy zapisują się na „zapamiętaj…”, nie automatycznie po każdej wypowiedzi. Automat kosztowałby jedno dodatkowe wywołanie modelu na wiadomość.
- Wybór modelu należy w rozmowie do użytkownika; router decyduje tylko o intencji i o dołączeniu grafu.

**Realizacja, krok 2 (12.11.2026):**
- **Okno TUI** (`comes-cli/src/tui.rs`, `ratatui` 0.30 z `crossterm`): jeden panel dla rozmowy i grupy, dwa panele przy podziale. `ratatui` jest zależnością tylko `comes-cli`; `comes-core` nie wie o interfejsie.
- **Pętla:** jedna przyszłość `Session::handle` plus klawiatura w `tokio::select!`. Esc porzuca przyszłość, co zrywa połączenie z modelem; sesja zapisuje wypowiedź modelu dopiero po jej otrzymaniu, więc przerwana tura nie zostawia śladu.
- **Szkic użytkownika:** `user_is_typing()` zwraca prawdę, gdy pole wpisywania nie jest puste albo coś czeka w kolejce. Modele kończą bieżącą odpowiedź i czekają.
- **Pierwsze uruchomienie** nie jest osobnym kreatorem z pytaniami, tylko przeglądem w oknie rozmowy: stan każdego modelu (`comes_llm::check`) i przykłady. Wybór modelu odbywa się tymi samymi zdaniami co zawsze (`zmień model na…`, `ustaw domyślny model na…`). Sprawdzenie gotowości niczego nie wysyła do modeli: dla chmury patrzy tylko na zmienną środowiskową, dla Ollamy pyta lokalnego demona o listę modeli.
- **`ustaw domyślny model na <nazwa>`** (`Engine::set_default_model`) podmienia linię `default_model` w `config.toml`, z tą samą walidacją co ksywki.
- Gdy wejście lub wyjście nie jest terminalem, działa tryb liniowy.

**Nie zrobione:** strumieniowanie odpowiedzi, rozmowa przez demona, pokaz porównawczy („Mic Drop”), edycja szkicu w środku linii. Pokaz porównawczy z innymi narzędziami może podawać tylko liczby zmierzone na tej maszynie; liczb konkurencji nie wpisujemy na sztywno.

**Zweryfikowane:** testy na atrapach modeli, testy rysowania na `TestBackend`, rozmowa na żywo z lokalnym `qwen3.8` w trybie liniowym oraz próba okna w pseudoterminalu (pierwsze uruchomienie, ksywka, podział z rozmową modeli, czekanie na szkic, Esc, wyjście z kodem 0). Okna nie oglądał jeszcze człowiek, więc wygląd (kolory, proporcje) jest niesprawdzony. Modele chmurowe w rozmowie nie były uruchamiane.

---

## ADR-013: Rdzeń z narzędziami zamiast zgadywania zdań

**Źródło:** ustalenia projektowe z 13.11.2026.

**Powód:** w pierwszym teście okna model nie umiał odpowiedzieć na „jakie mam modele do dyspozycji” ani na „can you set api key for gemini?”. Nie miał narzędzi ani wiedzy o sobie, a polecenia były zgadywane po prefiksach zdań (`parse_command`, reguły Systemu 1), co działało tylko dla przewidzianych sformułowań.

**Decyzje:**
- **Model w rozmowie jest samym COMES.** Wiadomość systemowa zawiera tożsamość, opcjonalny `identity.md`, stan modeli, instrukcje wpiętych modułów; na końcu dochodzi to, co moduły dobrały do bieżącej wypowiedzi.
- **Pętla narzędzi** w `Session::speak`, najwyżej `MAX_TOOL_ROUNDS = 8` rund; w ostatniej model nie dostaje narzędzi. Błąd narzędzia wraca do modelu jako wynik.
- **`parse_command` i router wypadają z rozmowy.** Zostają jawne `/komendy`. `comes-system1` jest zamrożony: używa go tylko `comes do`.
- **Moduły:** trait `Module` (nazwa, instrukcja obsługi, narzędzia, stan, wywołanie). Pamięć jest pierwszym modułem (`MemoryModule`). Narzędzia rdzenia (modele, okna) obsługuje sama sesja, bo zmieniają jej stan.
- **Klucze API** (zmiana ADR-001 i ADR-008, decyzja Adriana): plik `.env` w katalogu danych, `0600`. Klucz wpisuje się wyłącznie w zamaskowanym polu interfejsu (`SessionSink::secret`); model dostaje tylko informację o wyniku. Zmienna środowiskowa ma pierwszeństwo.
- **Potwierdzenia** (`SessionSink::confirm`): dodanie modelu chmurowego i `memory_forget`. Interfejs, który nie umie zapytać, odmawia. To zastępuje zasadę z ADR-012, że rozmowa nie dodaje nowych modeli.
- **Zmiana modelu zachowuje rozmowę** (`/model`, `models_switch`); **nowa rozmowa** to `/new` i `window_new`.
- **Katalog danych:** nowe instalacje używają `~/.comes`. Istniejący wcześniejszy katalog pozostaje w użyciu; danych nie przenosimy automatycznie.
- **Zamrożone:** `comes-sandbox`, `comes-ipc`, `comes-system1`. Nie są rozwijane, dopóki rozmowa, pamięć i okno nie działają dobrze.

**Uzupełnienie (13.11.2026, po teście Adriana):**
- `comes-sandbox` odpięty od `comes-core`. Sekcję `[sandbox]` rdzeń przechowuje bez interpretacji; czyta ją `comes-ipc`.
- **FTS5** w `comes-graph`: indeks po nazwie, rodzaju, właściwościach i relacjach, odbudowywany przy pierwszym szukaniu po zmianie grafu. Nazwy są nadal oceniane dokładnie; trafienie tylko przez indeks dostaje ocenę 0,5.
- **Strumieniowanie:** `LlmProvider::complete_stream` z domyślną implementacją bez strumienia. Prawdziwe strumieniowanie mają Ollama i Gemini; Anthropic nie.
- **Zapis rozmowy:** `session.json` (`0600`) po każdej turze; `/resume` przywraca. Wyniki narzędzi zostają w rozmowie jako skrócony zapis, widoczny dla modeli także po zmianie rozmówcy.
- **`comes_manual`:** README jest wkompilowane w program i dostępne modelowi jako narzędzie.
- Przewijanie gładzikiem (przechwycenie myszy).
- Porządki: notatki i dokumenty wizji przeniesione do `docs/`, README bez wyników testów i pomiarów.

**Nadal nie zrobione z notatki 05:** tryb `[memory]` w konfiguracji, cicha ekstrakcja faktów w tle, dostawca `openai`, strumieniowanie Anthropic, instalacja binarki w `$PATH`.

**Nie zweryfikowane:** narzędzia i strumieniowanie na prawdziwym API Anthropic; strumieniowanie na prawdziwym API Gemini (jest test na atrapie i powrót do zwykłego zapytania, gdy strumień ma nieznany kształt).

---

## ADR-014: Pamięć z małym modelem, historia rozmów, wtyczki z `plugin.toml`

**Źródło:** zlecenie Adriana z 16.11.2026 po testach na żywo (pięć obszarów: pamięć, wtyczki, pliki i eksport, `/retry`, okno).

**Powód:** szukanie po słowach nie znajdowało odpowiedzi na pytania typu „co ustaliliśmy wczoraj”; `session.json` był nadpisywany przez pierwszą wiadomość nowej rozmowy; bez wywołania `memory_save` z rozmowy nie zostawało nic; graf nie znał czasu.

**Pamięć:**
- Węzły i krawędzie mają `created_at` i `updated_at`. Stare bazy są migrowane przez `ALTER TABLE`; stare wiersze mają czas zero, czyli nieznany. Nowy albo potwierdzony fakt odświeża oba swoje końce.
- **Historia rozmów** to tabela `sessions` w `graph.db`, obsługiwana przez `SessionLog` z własnym połączeniem. Każda rozmowa ma własny wiersz, tworzony przy pierwszej wypowiedzi; zapis dotyczy tylko tego wiersza. `/resume` przywraca ostatnią inną rozmowę, `/resume list` i `/resume <numer>` wybierają. Stary `session.json` jest importowany raz i zostaje jako `session.json.imported`.
- **Skaut:** przed odpowiedzią model pamięci (`memory.model`) dostaje wypowiedź, bieżącą datę i spis treści pamięci (fakty z datami, rozmowy ze streszczeniami) i zwraca JSON z nazwami węzłów i numerami rozmów. Wskazane węzły są punktami startowymi aktywacji, a wskazane rozmowy trafiają do kontekstu jako wyciągi. Nazwy i numery spoza spisu są pomijane. Gdy model zawiedzie, odpowie nie-JSON-em albo przekroczy `scout_timeout_s`, działa samo FTS5. Przy pustej pamięci skaut nie jest wołany. Kontekst jest liczony raz na turę, także przy wielu modelach.
- **Konsolidacja:** po turze, w której użytkownik coś powiedział, a model odpowiedział, model pamięci zwraca fakty (najwyżej 8) i nowe streszczenie rozmowy. Źródłem faktów są wypowiedzi użytkownika; model dostaje też listę istniejących węzłów i to, co narzędzia już zapisały w tej turze.
- **Tryb bez rozumowania:** zapytania modelu pamięci mają `ChatRequest.quick`. Adapter Ollamy wysyła wtedy `reasoning_effort = "none"` (i ponawia bez tego pola, gdy serwer odpowie 400). Bez tego lokalny model z rozumowaniem zużywał cały limit tokenów na namysł i oddawał pustą odpowiedź po kilkunastu sekundach; z tym trybem odpowiada w około sekundę.
- Narzędzie `memory_timeline` daje modelowi rozmowy i fakty z ostatnich dni albo cały zapis jednej rozmowy. Wiadomość systemowa zawiera bieżącą datę i godzinę.

**Wtyczki:**
- Wtyczka to katalog z `plugin.toml` w `plugins/` w katalogu danych. Manifesty wbudowanych wtyczek (`memory`, `filesystem`, `spacelithium`) są wkompilowane z katalogu `plugins/` repozytorium i dopisywane do katalogu danych, jeśli ich brakuje; istniejących nie nadpisujemy. Nazwa katalogu musi być równa nazwie w manifeście.
- **Katalog `./plugins` z bieżącego katalogu roboczego nie jest skanowany** (odstępstwo od zlecenia). Uruchomienie `comes` w cudzym katalogu nie może ładować stamtąd programów.
- **Wtyczka zewnętrzna** to proces uruchamiany na czas wywołania: JSON na wejściu, wynik na wyjściu, limit czasu, czyste środowisko bez kluczy API. **Nie włącza się sama** (dodane ponad zlecenie): wymaga zatwierdzenia przez użytkownika, a zatwierdzenie jest związane z odciskiem zawartości katalogu, więc każda zmiana kodu wymaga ponownej zgody. Lista zatwierdzeń leży poza manifestem i model nie może jej zapisać narzędziami plików. Powód: model z `fs_write` mógłby inaczej napisać program i od razu go uruchomić z uprawnieniami użytkownika.
- Narzędzie wtyczki nie może mieć nazwy zajętej przez rdzeń albo inną włączoną wtyczkę.

**Pliki (`filesystem`):** czytanie w katalogu roboczym bez pytania; poza nim za zgodą na katalog do końca rozmowy; pliki wyglądające na sekrety za zgodą za każdym razem i pomijane w szukaniu; plik `.env` COMES nigdy; każdy zapis i edycja za zgodą. Ograniczenia czytania poza katalogiem roboczym i ochrona sekretów są dodane ponad zlecenie, które wymagało zgody tylko przy zapisie.

**Eksport (`spacelithium`):** notatki Markdown dla Obsidiana oraz JSON z klastrami (spójne składowe) i samodzielny podgląd HTML bez zewnętrznych zasobów.

**`/retry`:** usuwa ostatnią wypowiedź użytkownika i wszystko po niej, a potem wysyła ją ponownie do tego samego adresata. Pytanie jest zapisywane w dzienniku od razu, więc przetrwa przerwanie odpowiedzi.

**Okno:** pole wpisywania zawija tekst i rośnie do sześciu linii; kursor z edycją w środku tekstu; szerokość liczona w kolumnach terminala (grafemy, `unicode-width`); podstawowy Markdown w odpowiedziach.

**Zweryfikowane:** 133 testy (w tym: wybór pamięci bez wspólnych słów na atrapie modelu, nienadpisywanie rozmów, migracja bazy, wtyczka zewnętrzna jako prawdziwy proces, zgody przy plikach, `/retry` po błędzie i po przerwaniu, okno na `TestBackend`). Na żywo na lokalnym `qwen3.8`: konsolidacja i streszczenie, odpowiedź o wcześniejszych ustaleniach w nowym procesie bez `/resume` z kontekstem wybranym przez model pamięci, `/retry`, wtyczka zewnętrzna po przeładowaniu i zatwierdzeniu, `fs_tree` i `fs_read`, edycja długiego szkicu klawiszami w prawdziwym oknie. Podgląd HTML obejrzany w przeglądarce (2D, 3D, zaznaczanie).

**Nie zweryfikowane:** model pamięci w chmurze (Gemini, Claude); wygląd okna oceniony przez człowieka; eksporty uruchomione z rozmowy na żywo (są testy i ręczna próba podglądu).

**Znane słabości:** lokalny model pamięci bez rozumowania czasem zapisuje fakty także z tury, w której użytkownik tylko pytał (prompt tego zabrania, model nie zawsze słucha), co daje zbliżone do siebie węzły. Konsolidacja wydłuża turę o czas jednego zapytania do modelu pamięci.

---

## ADR-015: Praca pamięci w tle, higiena pamięci, wtyczki na żądanie, `comes doctor`

**Źródło:** propozycje po przebudowie z ADR-014, przyjęte przez Adriana 16.11.2026 („masz pełnomocnictwo”).

**Praca w tle:**
- `Module::after_turn` nie wykonuje już pracy, tylko zwraca `Job`: zadanie `tokio` z zapytaniem do modelu (nie potrzebuje silnika) i funkcję, która nakłada wynik na silnik. `Session::settle` nakłada gotowe wyniki, gdy silnik jest wolny. Okno woła je przed każdym oczekiwaniem na klawisz; tryb liniowy i wyjście z programu czekają na koniec.
- Tury idą do pracy w tle pojedynczo, bo konsolidacja każdej korzysta ze streszczenia zapisanego przez poprzednią.
- Skaut (wybór kontekstu przed odpowiedzią) zostaje synchroniczny: odpowiedź go potrzebuje.

**Higiena pamięci:**
- Węzły rodzaju `Task` i `Bug` mają właściwość `status` (`open` domyślnie, `done`). Otwarte trafiają do kontekstu przed każdą wypowiedzią. Zamyka je model (`memory_update`) albo konsolidacja (pole `done` w odpowiedzi modelu pamięci).
- `memory_save` przed utworzeniem nowego węzła szuka podobnych (co najmniej trzy czwarte słów krótszej nazwy powtarza się w dłuższej, z tolerancją odmiany) i zwraca je modelowi zamiast zapisywać. Decyduje model: ta sama nazwa albo `new=true`. Program sam niczego nie łączy na podstawie podobieństwa.
- Wyjątek: w konsolidacji, gdzie nie ma modelu w pętli, nazwa z dokładnie tych samych słów (inna kolejność, odmiana, wielkość liter) wskazuje na istniejący węzeł. Krótkie słowa i liczby muszą być identyczne, więc „Wydanie 1.0” i „Wydanie 1.1” to różne węzły.
- `memory_forget` usuwa także pojedynczy fakt (`GraphStore::remove_edge`). `memory_update` zmienia status, nazwę (`rename_node`, z zachowaniem dat) i właściwości.
- `/memory tidy`: model pamięci proponuje połączenia węzłów, użytkownik zatwierdza każde. Połączenie przenosi krawędzie i brakujące właściwości, a potem usuwa wchłonięty węzeł. Uruchamiane ręcznie; automatu nie ma.

**Wtyczki na żądanie:** manifest ma `load = "always" | "on_demand"`. Bez wpisu: pamięć zawsze, pozostałe wbudowane na żądanie, zewnętrzne zawsze. Wtyczka na żądanie jest w wiadomości systemowej jedną linią; model włącza ją narzędziem `plugins_use` i od następnej rundy ma jej narzędzia do końca rozmowy. Wiadomość systemowa i lista narzędzi są liczone w każdej rundzie pętli. Pomiar na lokalnym `qwen3.8`: ta sama jednowyrazowa tura kosztuje 3402 tokeny wejścia zamiast 4653 (o 27% mniej).

**Streszczenie zamiast ucinania:** gdy starsze wypowiedzi wypadają z okna `history_messages`, do wiadomości systemowej trafia streszczenie rozmowy pisane przez pamięć.

**`comes doctor`:** `Engine::diagnose` sprawdza na prawdziwym modelu gotowość, odpowiedź, wywołanie narzędzia, powrót wyniku narzędzia, strumień i tryb bez rozumowania. Model, który nie jest gotowy, jest pomijany; wskazany wprost musi przejść. Wysyłane są tylko zapytania próbne.

**Zweryfikowane:** 143 testy. Na żywo na lokalnym `qwen3.8`: `comes doctor` (wszystkie kroki), pomiar tokenów, samodzielne włączenie wtyczki plików przez model, praca pamięci w tle w prawdziwym oknie (druga wiadomość wysłana w trakcie zapisu), zamknięcie błędu i streszczenie rozmowy w bazie, `/memory tidy`.

**Nie zweryfikowane:** `comes doctor` na modelach chmurowych (nie mam kluczy); to właśnie nim Adrian może sprawdzić ścieżki Gemini i Claude.

**Znane słabości:** model rozmowy w próbie zapisał nazwy węzłów po angielsku mimo rozmowy po polsku; prompty każą teraz zostawiać nazwy w języku rozmowy, ale nie sprawdziłem jeszcze skutku. Podstawowy koszt tury to nadal około 3,4 tys. tokenów (14 narzędzi rdzenia i 6 pamięci).

**Odłożone z listy propozycji:** piaskownica dla wtyczek zewnętrznych (a z nią narzędzie do uruchamiania poleceń), lista modeli pobierana od dostawcy, Shift+Enter i tabele w oknie, pamiętanie połamanych linii, miernik jakości pamięci, usunięcie `comes-system1`.

## ADR-016: Stały początek zapytania i wtyczki MCP

**Źródło:** dwie pierwsze propozycje po `comes doctor` na Gemini, przyjęte przez Adriana 17.11.2026 („oba lecisz”).

### Stały początek zapytania

**Problem:** bieżący czas (z minutami) i kontekst dobrany przez pamięć były doklejane na końcu wiadomości systemowej. Ta wiadomość stoi przed opisami narzędzi i całą historią, więc każda tura zmieniała wczesny fragment zapytania. Pomiar na Ollamie 0.40 z `qwen3.8`: zapytanie, które jest poprzednim z dopisanym końcem, przetwarza się w około 0,6 s; zmiana w jego środku kosztuje ponowne przetworzenie (22–27 s dla około 4,2 tys. tokenów). Usuwanie z historii czegoś, co model dostał wcześniej, też psuje pamięć podręczną. Działa tylko zapytanie, które wyłącznie rośnie.

**Decyzja:**
- W wiadomości systemowej nie ma niczego, co zmienia się w trakcie rozmowy: ani czasu, ani liczników (`Module::prompt_status`; pamięć nie podaje tam liczby węzłów), ani streszczenia.
- Czas i kontekst wtyczek idą na początku wypowiedzi użytkownika, w bloku `<kontekst>`. Są zapisane w tej wypowiedzi (`Utterance.at`, `context`, `standing`) i w kolejnych turach wysyłane bez zmian. Wiadomość systemowa mówi modelowi, czym jest ten blok.
- Blok podaje tylko nowe pozycje: z tego, co dobrała pamięć, odpada to, co model ma już w widocznej części rozmowy. Samotna linia „Etykieta: treść” (mapa obszarów pamięci) liczy się po etykiecie, żeby nie wracała po każdej zmianie licznika.
- `Module::standing`: stan, który model ma znać przez całą rozmowę (otwarte zadania i błędy). Idzie w całości na początku i ponownie tylko po zmianie; gdy wszystko jest zamknięte, model dostaje to wprost.
- Okno historii (`history_messages`) przesuwa się skokami o połowę, a nie co turę. Streszczenie wcześniejszej części stoi na początku historii, a nie w wiadomości systemowej, i jest pobierane raz na skok dla każdego modelu.
- Claude: zapytania rozmowy (`ChatRequest.cache`) mają `cache_control` na wiadomości systemowej i na poziomie zapytania (znacznik przesuwa się sam na koniec rozmowy). Zapytania modelu pamięci i `comes doctor` go nie mają, bo nie powtarzają się w tej postaci. Ollama i Gemini zapamiętują początek same.
- `ChatResponse.cached_tokens` (Ollama: `prompt_tokens_details.cached_tokens`, Gemini: `cachedContentTokenCount`, Claude: `cache_read_input_tokens`) jest pokazywany pod odpowiedzią. U Claude `input_tokens` to suma trzech pól, bo samo pole API liczy tylko część spoza pamięci podręcznej.

**Pomiar:** ten sam scenariusz w obu układach na `qwen3.8` (Ollama 0.40): około 5,3 tys. tokenów instrukcji i 20 narzędzi, sześć tur ze stałymi odpowiedziami, a między turami zapytanie modelu pamięci do tego samego modelu. Liczony jest tylko czas przetwarzania wejścia. Pierwsza tura jest w obu układach zimna (20–33 s). Stary układ w turach 2–6: 20,8; 3,8; 4,7; 6,2 i 6,9 s, razem 42,4 s, i rośnie z długością rozmowy. Nowy: 1,9 s w każdej z tych tur, razem 9,4 s.

W prawdziwej rozmowie z siedmiu tur na nowej wersji z pamięci podręcznej przyszło od 64% (druga tura) do 98% (szósta) wejścia; od trzeciej tury zawsze ponad 84%. Czasy całych tur przed zmianą i po niej nie nadają się do porównania, bo zależą głównie od długości odpowiedzi i liczby wywołań narzędzi, które były różne.

### Wtyczki MCP

**Decyzja:** nowy rodzaj wtyczki `kind = "mcp"`. COMES jest klientem Model Context Protocol, dzięki czemu `plugins/` dostaje gotowe serwery narzędzi zamiast pisanych od zera wtyczek.
- Manifest: `command`, `args`, `env`, `confirm`, `only`, `timeout_s`, `load`. Bez `[[tools]]`: narzędzia podaje serwer.
- Transport stdio: JSON-RPC 2.0, jedna wiadomość na linię. Kolejność: `initialize` (COMES zgłasza wersję `2025-06-18` i brak własnych możliwości), `notifications/initialized`, `tools/list` z kolejnymi stronami, `tools/call`. Na pytanie serwera `ping` COMES odpowiada, na inne zwraca „Method not found”. Linie, które nie są JSON-em, są pomijane; ostatnie linie wyjścia błędów serwera trafiają do komunikatu o awarii.
- Cykl życia: serwer startuje przy pierwszym użyciu (`Module::prepare`, wołane przez `plugins_use` i przed każdą wypowiedzią dla wtyczek ładowanych zawsze) i działa do końca rozmowy. Serwer, który się zawiesił albo zakończył, jest zatrzymywany, a następne wywołanie uruchamia go od nowa. Nieudany start jest zgłaszany raz; ponowna próba po `/plugins reload`, `enable` albo `disable`.
- Nazwy narzędzi dla modelu: `<wtyczka>__<narzędzie>`, z niedozwolonymi znakami zamienionymi na `_`, do 64 znaków. Ze schematu argumentów znika pole `$schema`, którego część dostawców nie przyjmuje.
- Wynik: tekst i tekst zasobów; obraz i inne typy są zastępowane adnotacją; `structuredContent`, gdy nie ma tekstu; `isError` wraca do modelu jako błąd.
- Bezpieczeństwo: to samo zatwierdzanie co dla wtyczek zewnętrznych (odcisk katalogu), z pytaniem, które pokazuje całe polecenie i nazwy przekazywanych zmiennych. Domyślnie na żądanie. `confirm = "writes"` (domyślne) pyta przed każdym narzędziem, którego serwer nie oznaczył `readOnlyHint`. Środowisko serwera jest czyste, a sekrety dostaje tylko z listy `env` (z `.env`, wpisane komendą `/secret`, albo ze środowiska). Instrukcje serwera i opisy narzędzi są przycinane (1500 i 1000 znaków). Zatwierdzenie nie obejmuje pakietu pobieranego przy starcie (`npx -y`, `uvx`); dokumentacja zaleca podawanie wersji.

**Nie obsługiwane:** transport HTTP, OAuth, zasoby, prompty, sampling, elicitation, roots, powiadomienia o zmianie listy narzędzi (lista jest czytana przy starcie; przeładowanie wtyczek uruchamia serwer od nowa).

### Weryfikacja

**Zweryfikowane:** 150 testów, w tym test, że kolejne zapytania rozmowy (także z narzędziami i pracą pamięci w tle) zaczynają się co do znaku tak jak poprzednie, oraz atrapa serwera MCP w powłoce (lista w dwóch częściach, powiadomienia, pytanie serwera, zawieszenie, błąd, brak zmiennej). Na żywo z lokalnym `qwen3.8`: serwer notatek napisany na oficjalnym SDK MCP dla Pythona (2.3.0, ze środowiska Hermesa, nic nie było pobierane). Model sam włączył wtyczkę, wywołał dwa narzędzia odczytu bez pytania, a przed narzędziem zapisu COMES poprosił o zgodę.

**Nie zweryfikowane:** pamięć podręczna u Claude (brak klucza) i u Gemini (sprawdzi Adrian; liczba pojawi się pod odpowiedzią); serwery MCP w Node i Go (na maszynie nie ma Node).

---

## ADR-017: ToolForge w Seatbelt i COMES jako serwer MCP (12.12.2026)

**ToolForge (`modules/toolforge.rs`, wtyczka `toolforge`, na żądanie).** Model wywołuje `toolforge_forge(name, description, language, code, parameters, required, tests)`. Kod trafia do `plugins/.forge/<nazwa>/` i każdy test biegnie pod `sandbox-exec` z profilem `sandbox.sb`, w którym:
- nie ma ruchu IP (wyjście ani nasłuch, także localhost),
- nie da się czytać ani zapisywać katalogu domowego ani katalogu danych COMES, poza własnym katalogiem narzędzia,
- zapis jest możliwy tylko w `work/` narzędzia i w katalogach tymczasowych,
- środowisko jest wyczyszczone (zostają PATH, HOME, LANG, LC_ALL, TMPDIR).

Czerwone testy wracają do modelu z wyjściem i stderr, a model poprawia kod kolejnym wywołaniem (najwyżej 8 prób na narzędzie w rozmowie). Zielone testy instalują narzędzie jako zwykłą wtyczkę zewnętrzną `plugins/forge-<nazwa>/`, której `command` to `sandbox-exec -f sandbox.sb`. Narzędzie działa więc w tej samej piaskownicy także po instalacji. Hot-reload zapewniają istniejące `plugins_reload` i `plugins_toggle`; włączenie wymaga zgody użytkownika i zatwierdza odcisk całego katalogu, łącznie z profilem.

**Świadome ograniczenia:** tylko Python i sh. Odczyt plików systemowych poza domem jest dozwolony (bez tego nie działa interpreter). Narzędzia nie dostaną sieci ani dostępu do plików w domu; jeśli będzie trzeba, zrobi się to osobną flagą w manifeście, za zgodą.

**`comes mcp-serve` (`comes-cli/src/mcp_serve.rs`).** Serwer MCP na stdio (JSON-RPC, wersje 2025-06-18 / 2025-03-26 / 2024-11-05, tylko narzędzia). Nie ma własnej logiki: każde narzędzie to metoda rdzenia przez demona (`comes serve`), jeśli działa, albo przez silnik otwarty w procesie. Nowe metody rdzenia `memory.tools` i `memory.tool` wystawiają narzędzia wtyczki pamięci, bez `memory_forget` i `memory_tidy`, bo nakładka nie umie zapytać o zgodę. Każde nowe `memory_*` (np. `memory_asof`) pojawia się w MCP automatycznie. Dochodzą `comes_context` (wycinek grafu, bez modelu) i `comes_ask` (pytanie do modelu COMES; jeśli to model chmurowy, dane opuszczają maszynę). Podpięcie: `claude mcp add comes -- comes mcp-serve`.

**Zweryfikowane:** testy jednostkowe protokołu, E2E przez stdio na świeżym katalogu danych (handshake, `tools/list`, `memory_search`, `memory_save`, `comes_context`, odrzucenie `memory_forget`), testy ToolForge z prawdziwym `sandbox-exec` (pętla naprawy, instalacja, poprawność manifestu oraz sonda, która nie dostała się do `.env`, sieci ani katalogu domowego).

---

## Porządek

- Projekt przeniesiony do `~/claude/comes/` (dokumenty wcześniej wskazywały `~/.gemini/antigravity/scratch/comes/`).
- `NOTE_FOR_CLAUDE_POST_ANKIETA.md` (Gemini + Adrian) wcielona jako ADR-009 do ADR-011 oraz nazewnictwo klucza w ADR-005.
- Pusty plik `M` w katalogu głównym – do usunięcia, jeśli niepotrzebny.

## Źródła (stan na listopad 2026)
- Archiwizacja Kùzu: [The Register](https://www.theregister.com/2025/10/14/kuzudb_abandoned/), [OneUptime](https://oneuptime.com/blog/post/2026-08-12-kuzu-archived-pin-0-11-3-fork-or-migrate/view)
- SurrealDB 3.3 beta: [surrealdb.com/releases/3.3](https://surrealdb.com/releases/3.3.md)
- Lokalne runtime'y zgodne z Jev: [Ollaya (RuntimeWire)](https://runtimewire.com/article/ollaya-local-decision-model-runtime), [Towards AI](https://pub.towardsai.net/can-you-run-jev-locally-we-checked-520-jev-clients-only-193-switch-to-ollaya-with-one-setting-1d7e48e22e05), [dokumentacja Jev](https://docs.aimlapi.com/api-references/decision-models/typesafe/jev)
