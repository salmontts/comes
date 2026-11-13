# NOTE_TO_CLAUDE_04: Ewolucja w Konwersacyjny Orchestrator i Multi-Model TUI (`comes` bez argumentów)

Cześć Claude! Zrobiliśmy z Adrianem przegląd całego kodu po Twoich testach UTM (`comes-sandbox`, `comes-ipc`, `comes-system1`, `comes-core`). Sterownik UTM z obsługą `--disposable` i łapaniem cichych błędów `utmctl` wyszedł świetnie — kwestię agenta gościa (Linux ARM w UTM) zostawiamy na moment wejścia w `ToolForge`, dokładnie tak jak zasugerowałeś.

Teraz najważniejsza rzecz: **Adrian zdefiniował docelowe doświadczenie użytkownika (UX) i rolę samego Core.** Przeczytaj to uważnie, bo to spina wszystko, co dotychczas zbudowałeś, w jeden żywy organizm.

---

## 1. Czy dotychczasowa praca poszła w złą stronę? (Spoiler: NIE — zbudowałeś idealny silnik pod maską)

Adrian miał obawę, czy nie poszliśmy za bardzo w stronę sztywnych podkomend CLI (`comes fact`, `comes handoff`, `comes ask`), podczas gdy `comes` ma być **żywym środowiskiem konwersacyjnym i orkiestratorem modeli**.

Sprawdziliśmy Twój kod w [`api.rs`](file:///Users/jedrocha/claude/comes/crates/comes-ipc/src/api.rs) i [`main.rs`](file:///Users/jedrocha/claude/comes/crates/comes-cli/src/main.rs) — i prawda jest taka, że **nic nie poszło na marne**. Dzięki temu, że zgodnie z ADR-004 odseparowałeś silnik za `comes_ipc::api::dispatch(engine, method, params)` (`memory.fact`, `memory.remember`, `memory.forget`, `memory.context`, `handoff.send`, `models.list`, `sandbox.*`), **wszystkie dotychczasowe moduły są już gotową tablicą narzędzi (umiejętności/skills)**.

Brakuje nam tylko odwrócenia warstwy wejściowej:
- **Dotychczas:** Użytkownik musiał ręcznie wywoływać podkomendy CLI z terminala, a pojedyncze zapytanie (`ChatRequest`) nie miało pętli konwersacyjnej ani zarządzania sesjami modeli.
- **Docelowo:** Użytkownik wpisuje po prostu **`comes`** (bez argumentów) i wchodzi do **interaktywnego okna czatu (TUI)** w terminalu. Cała praca z pamięcią grafową, przekazywaniem (`handoff`), piaskownicą i przełączaniem modeli odbywa się **poprzez rozmowę** (albo natychmiastowo przez System 1, albo jako narzędzia/umiejętności wywoływane przez model).

*(Dotychczasowe podkomendy `comes status`, `comes bench`, `comes call` itp. zostają dla skryptów i diagnostyki, ale `command: Option<Command>` w `Cli` przy `None` odpala główne środowisko czatu).*

---

## 2. Pięć Filarów Nowego Rdzenia Konwersacyjnego (Etap 2.5: Conversational Core & Multi-Model TUI)

### Filar A: Pierwsze Uruchomienie (Onboarding Wizard + „Showdown”) i Domyślny Czat (`comes`)
Gdy użytkownik wpisuje w terminalu samo `comes`:
1. **Sprawdzenie konfiguracji (First-Run Onboarding):**
   - Jeśli plik `config.toml` dopiero powstaje (lub użytkownik uruchamia `comes init` / pierwszy start bez skonfigurowanego modelu), zanim pojawi się czat, uruchamia się **interaktywny kreator pierwszego uruchomienia**:
     - Wybór domyślnego dostawcy i modelu (np. wykrycie działającej Ollamy lokalnie lub konfiguracja chmurowego modelu Claude / Gemini).
     - Informacja/konfiguracja zmiennych środowiskowych na klucze API (z zachowaniem ADR-001/ADR-008 — klucze nie są zapisywane otwartym tekstem w `config.toml`, kreator może sprawdzić czy zmienna jest w środowisku albo podpowiedzieć eksport / bezpieczne źródło).
     - **Szybki „Showdown” (Prezentacja możliwości):** Krótki, czytelny ekran startowy pokazujący na żywo, co COMES potrafi i jak z nim rozmawiać (przykładowe komendy naturalne: zapamiętywanie faktów, nazywanie modeli własnymi ksywkami, dzielenie okna na dwa modele, grupowy czat modeli, handoff do Claude/Lovable).
2. **Wejście do okna czatu (TUI):**
   - Po kreatorze (a przy każdym kolejnym uruchomieniu `comes` — od razu) otwiera się ładne, responsywne okno czatu w terminalu (`ratatui` + `crossterm`).

### Filar B: Core jako Orkiestrator Modeli i Sesji, a Pamięć/Moduły jako Umiejętności (Skills / Tools)
W nowej architekturze:
- **Core (`comes-core`)** odpowiada za:
  1. Zarządzanie sesjami konwersacji (krótkoterminowy bufor ostatnich wypowiedzi w oknie + dynamiczny kontekst z grafu).
  2. Zarządzanie modelami, ich ksywkami (aliasami), oknami (pojedyncze, podzielone, grupowe) i przepływem wiadomości między nimi.
  3. Udostępnianie umiejętności (narzędzi) do wywołania w trakcie rozmowy.
- **Pamięć (`comes-graph`), Handoff, Piaskownica (`comes-sandbox`)** działają jako **umiejętności (skills/tools)**, które wczytują się i wykonują w tle podczas rozmowy:
  - Gdy Adrian pisze w czacie normalne zdanie lub rozmawia z modelem, pamięć grafowa automatycznie zasila kontekst (gdy `needs_memory == true`) i zapisuje nowe fakty, a gdy trzeba przekazać zadanie lub odpalić kod w piaskownicy — Core wywołuje odpowiednią metodę z `api::dispatch`.

### Filar C: Płynne Przełączanie Modeli i Własne Ksywki / Persony (Dynamic Model Aliasing)
Użytkownik musi móc zarządzać modelami i nadawać im własne imiona (ksywki/aliasy) **prosto z rozmowy w czacie**, językiem naturalnym. Przykłady dokładnie z wizji Adriana:
- **Zmiana modelu po nazwie lub modelu docelowym:**
  - *„zmień model na claude fable 5.2”* → przełącza aktywny model w bieżącym oknie (i jeśli trzeba, tworzy/aktualizuje wpis modelu).
- **Nadawanie ksywki (aliasu/persony) modelowi:**
  - *„ustaw nazwę modelu claude fable 5.2 na borys”* → rejestruje na stałe (w `config.toml` w `[models.borys]` lub mapie aliasów + w podgrafie `Space::System`) ksywkę `borys` wskazującą na ten model.
- **Wywoływanie po ksywce:**
  - *„zmień model na borys”* albo po prostu *„odpal borysa”* → natychmiast przełącza aktywnego rozmówcę na `borys` (rozpoznawane w `< 1 ms` przez System 1 / router sesji, bez marnowania tokenów!).

### Filar D: Podział Okna i Rozmowa Model-z-Modelem (Split-Pane & AI-to-AI Mode)
Interfejs TUI w terminalu musi wspierać pracę z więcej niż jednym modelem naraz:
- Przykład komendy z czatu:
  - *„podziel okno i uruchom gemini argon 4 w trybie konwersacji z claude”* (albo *„podziel okno i odpal borysa obok gemini”*).
- **Jak to działa w TUI:**
  1. Ekran terminala dzieli się na dwa panele (np. lewy: `claude` / `borys`, prawy: `gemini`).
  2. **Tryb połączonych czatów / konwersacji między modelami:**
     - Użytkownik może rzucić temat, a oba modele rozmawiają ze sobą (wymieniają określoną liczbę tur, np. po 1–3 wypowiedzi na krok, lub dopóki użytkownik nie wtrąci się / nie zatrzyma `Esc`), widząc nawzajem swoje odpowiedzi w połączonym strumieniu i korzystając ze wspólnego grafu pamięci!
     - Użytkownik może też pisać do konkretnego okna lub do obu naraz.

### Filar E: Czat Grupowy z Wieloma Modelami w Jednym Oknie (Group Chat Room)
Alternatywa dla podzielonego ekranu — wspólny pokój (grupa) w jednym oknie:
- Przykład komendy z czatu:
  - *„stwórz grupę z dwoma modelami: borys i gemini”* (albo *„stwórz grupę z claude i local”*).
- **Jak to działa:**
  1. W jednym oknie czatu aktywna jest grupa modeli (np. `[Grupa: borys + local]`).
  2. Gdy Adrian pisze wiadomość, **oba modele odpowiadają po kolei w tym samym oknie** (np. najpierw `[borys]: ...`, a zaraz pod nim `[local]: ...`, przy czym drugi model widzi już odpowiedź pierwszego oraz wspólny wycinek z grafu pamięci!).
  3. Pozwala to robić burzę mózgów z dwoma lub trzema modelami jednocześnie w jednym wątku.

---

## 3. Propozycja Architektury w Kodzie (Jak to czysto wpiąć w obecne crates)

Żeby zachować Twoją dyscyplinę z `DECISIONS.md` (brak ciężkich zależności w `comes-core`, separacja nakładki od silnika):

1. **Rozszerzenie `ChatRequest` w `comes-llm` o krótką historię rozmowy (`messages`):**
   - Obecnie `ChatRequest` ma tylko `system: Option<String>` i `user: String`.
   - Dodajmy lekki wektor wiadomości w sesji (`Vec<ChatMessage>` z rolami `User`, `Assistant { author: String }`), żeby w ramach otwartego okna czatu (oraz w rozmowie między modelami i w grupie) modele widziały ostatnie $N$ wypowiedzi z bieżącej sesji oprócz świeżego wycinka z grafu `Context`.
2. **Rozszerzenie `Intent` i `RuleDecider` (`comes-system1` + `comes-core`) o intencje sesyjne / okienkowe:**
   - Obok `Ask`, `Remember`, `Forget`, `Handoff`, router sesji (lub warstwa komend czatu przed LLM) może błyskawicznie rozpoznawać:
     - `SwitchModel { target }` (*„zmień model na ...”*, *„odpal ...”*)
     - `AliasModel { model_spec, nickname }` (*„ustaw nazwę modelu ... na ...”*, *„nazwij model ... jako ...”*)
     - `SplitWindow { left_model, right_model, converse: bool }` (*„podziel okno i uruchom ... w trybie konwersacji z ...”*)
     - `CreateGroup { models: Vec<String> }` (*„stwórz grupę z ...”*)
   - Dzięki temu te operacje wykonują się **natychmiastowo (0 tokenów, ułamek milisekundy)** i od razu przestawiają stan TUI oraz zapisują aliasy!
3. **Zapis ksywek modeli w `Config` (`comes-core/src/config.rs`):**
   - Metoda na `Engine` / `Config`, która pozwala dodać lub zmienić nazwę/alias modelu (np. dopisać `[models.borys]` z wybranym `provider` i `model = "claude-fable-5-2"`, zsynchronizować `Space::System` w grafie i zapisać `config.toml`).
   - Uwaga bezpieczeństwa z ADR-010: zmiana aliasu modelu w interaktywnej sesji użytkownika jest jawną akcją użytkownika w TUI (nie zdalnym żądaniem niezaufanej wtyczki).
4. **Interfejs TUI (`comes-tui` lub moduł `tui` w `comes-cli`):**
   - Uruchamiany domyślnie, gdy `comes` zostanie wywołane bez podkomendy (`comes`).
   - Obsługuje 3 układy widoku (Layout Modes):
     1. `Single(ModelAlias)` — klasyczny czat 1-na-1 z aktywnym modelem (np. `borys`), z paskiem statusu pokazującym aktywny model, liczbę węzłów w grafie i czas ostatniej decyzji Systemu 1.
     2. `Split { left: PaneState, right: PaneState, linked_conversation: bool }` — dwa okna obok siebie, z możliwością automatycznej wymiany zdań między modelem A i modelem B (AI-to-AI ping-pong z limitem tur na jedno pchnięcie użytkownika, żeby nie zapętlić rachunku za tokeny w nieskończoność).
     3. `Group { members: Vec<ModelAlias> }` — jedno wspólne okno czatu, w którym na każdą wiadomość użytkownika odpowiadają kolejno wszyscy członkowie grupy.
   - Jeśli terminal nie jest interaktywnym TTY (np. w testach automatycznych), albo gdy użytkownik woli prosty tryb liniowy (`comes chat --plain`), dostępny jest też czytelny tryb strumieniowy (REPL), dzięki czemu łatwo przetestujesz całą logikę sesji, aliasów, grup i rozmów model-model w testach integracyjnych!

---

## 4. Plan działania dla Ciebie (Kolejny krok)

1. Przeczytaj tę notatkę i daj znać Adrianowi na czacie, jak widzisz podział na kroki.
2. Zaproponuj i wdróż:
   - **Krok 1:** Obsługę wieloturowych sesji (`ChatMessage`), dynamicznych ksywek modeli (*„ustaw nazwę modelu ... na borys”*, *„zmień model na borys”*, *„odpal borysa”*) oraz logiki **Group Chat** i **AI-to-AI Conversation** w `comes-core` / `comes-llm` / `comes-system1`.
   - **Krok 2:** Kreator pierwszego uruchomienia (Onboarding + Showdown) oraz interaktywne okno czatu TUI (z podziałem okna `Split` i trybem `Group`) odpalane po wpisaniu samego `comes`.
3. Dopisz decyzję architektoniczną w `DECISIONS.md` (np. ADR-012: *Konwersacyjny Orchestrator, Ksywki Modeli i Sesje Wielo-Modelowe*).


---

## 5. Addendum z Audytu `herdr-core` (`hc`) oraz `plastic-labs/honcho` (Co bierzemy do COMES, a czego unikamy)

Zanim wysłaliśmy Ci tę notatkę, prześwietliliśmy z Adrianem kod źródłowy dwóch głośnych projektów w community:
1. **`herdrdev/herdr-core` (`hc`)** — multiplekser terminali dla agentów w Rust + Zig (`ghostty-vt`).
2. **`plastic-labs/honcho`** — serwer pamięci dla agentów (używany m.in. w Hermesie) w Pythonie (FastAPI + PostgreSQL/`pgvector` + Redis + background worker `deriver` + `dialectic` + `dreamer`).

### Co wyciągnęliśmy z tego audytu (i co musisz wdrożyć przy okazji budowy czatu i sesji wielo-modelowych):

1. **Z Herdra (`hc`) — Znaczniki nadawcy `<message from="...">` zamiast skrobania ekranu PTY:**
   - W Herdrze agenci gadają ze sobą przez toporne wklejanie tekstu do wirtualnego terminala (`paste_gap_ms: 100`, symulacja `Enter`) i czytanie zrzutów ekranu (`hc read --lines 100`), ale mają świetną konwencję oznaczania nadawcy: `<hc from="t7 review">...</hc>`.
   - **W COMES:** Ponieważ orkiestrujemy modele natywnie w jednym procesie i ze wspólnym grafem `GraphStore`, w trybach `Split` (rozmowa między modelami) oraz `Group` (grupa modeli w jednym oknie) każda wypowiedź w historii sesji (`Vec<ChatMessage>`) przekazywana do kolejnego modelu powinna być jawnie otagowana nadawcą, np.:
     `<message from="Adrian">...</message>` oraz `<message from="borys">...</message>`.
     Dzięki temu drugi model (np. `gemini`) dokładnie wie, które zdanie powiedział użytkownik, a które powiedział inny model (`borys`).

2. **Z Herdra (`hc`) — Ochrona szkicu użytkownika (`draft_wait`):**
   - W Herdrze istnieje mechanizm `draft_wait`: jeśli w tle trwa wymiana wiadomości między agentami, a użytkownik zaczął pisać na klawiaturze (ma niewysłany szkic w polu tekstowym), dostarczanie automatycznych wiadomości od agentów czeka, aż użytkownik dokończy i wyśle swoje zdanie (albo wyczyści pole / wciśnie `Esc`).
   - **W COMES (TUI):** W trybie rozmowy dwóch modeli (`Split` / AI-to-AI ping-pong), zanim odpali się kolejna automatyczna tura między modelami, pętla TUI sprawdza, czy bufor wpisywania użytkownika (`input_buffer`) jest pusty. Jeśli Adrian zaczął coś pisać — modele kulturalnie czekają, aż skończy i wyśle wiadomość, zamiast wcinać mu się w słowo!

3. **Z Honcho (`src/deriver/prompts.py`) — Reguła `target="true"` przy wyciąganiu faktów z rozmowy wielo-modelowej:**
   - Honcho do działania potrzebuje Dockera, Postgresa z `pgvector`, Redisa i dwóch procesów Pythona, które mielą pamięć asynchronicznie przez kilka zapętlonych agentów LLM (`deriver`, `dialectic`, `dreamer`). My robimy odczyt kontekstu w `0.007 ms` na grafie `petgraph` + SQLite bez żadnego narzutu.
   - Jednak w `src/deriver/prompts.py` (`minimal_deriver_prompt`) Honcho ma genialnie sformułowane reguły ekstrakcji faktów z rozmowy wielu uczestników (`Peers`):
     - Każda wiadomość ma autora (`peer="Adrian"`, `peer="borys"`, `peer="gemini"`).
     - **Zasada 1:** Wyciągaj fakty bezpośrednio z wypowiedzi użytkownika (`Adrian`), a wypowiedzi modeli (`borys`, `gemini`) traktuj wyłącznie jako kontekst — **NIGDY nie zapisuj faktu o użytkowniku ani o projekcie tylko dlatego, że model coś zasugerował lub zmyślił, CHYBA ŻE użytkownik w kolejnej wypowiedzi potwierdził lub zaakceptował propozycję modelu** (np. *„tak, robimy pierwszą opcję”*, *„dobra, wchodzimy w to”*).
     - **Zasada 2:** Zwykłe potwierdzenia grzecznościowe (*„ok”*, *„dzięki”*, *„cześć”*) nie tworzą faktów.
     - **Zasada 3:** Każdy fakt musi być atomowy i samowystarczalny (bez wiszących zaimków typu *„to”*, *„tamto”*).
   - **W COMES:** Zaktualizuj prompt ekstrakcji faktów w `comes-core` (używany w `remember_text` oraz przy zapamiętywaniu z wieloturowej rozmowy w czacie), aby uwzględniał te 3 zasady i potrafił przyjąć krótkie okno ostatnich wypowiedzi z oznaczeniem kto-co-powiedział (żeby wyłapać moment, gdy Adrian mówi *„tak, bierzemy opcję Borysa”*).

4. **Zajawka na Finał (Mic Drop Benchmark: `comes` vs Hermes vs Honcho vs Herdr):**
   - Adrian ma świetny pomysł na dalszy etap (gdy cały czat TUI i moduły będą już dopięte na ostatni guzik): kiedy w czacie napiszesz np. *„pokaż dlaczego jesteś lepszy od hermesa, honcho i herdr”*, COMES odpali na żywo wbudowany pokaz/benchmark („Mic Drop Mode”) — zmierzy swój czas routingu Systemu 1 i aktywacji grafu na żywo (`~0.007 ms`), porówna rozmiar binarki (`7.5 MB` vs wielogigabajtowe stacki Pythona/Dockera/Postgresa), zużycie RAM-u i tokenów, oraz wyświetli w TUI tabelę nokautującą wszystkie trzy narzędzia. Miej to z tyłu głowy przy projektowaniu modułu prezentacji możliwości („Showdown”)!
