# PROTOKÓŁ PRZEKAZANIA KONTEKSTU I KRONIKA ROZMOWY (AGENT HANDOFF & CHRONICLE)

> **DLA MODELU AI / AUDYTORA:**  
> Ten dokument stanowi rygorystyczny, chronologiczny zapis genezy, ewolucji myśli, badań kodu źródłowego oraz decyzji architektonicznych podjętych podczas projektowania systemu **COMES**.  
> Został spisany z perspektywy asystenta AI prowadzącego tę sesję, aby umożliwić dowolnemu innemu modelowi natychmiastowe wejście w kontekst bez utraty niuansów, weryfikację założeń oraz wskazanie ewentualnych ślepych plamek.

---

## 1. Metadane Sesji i Profil Użytkownika

- **Data sesji:** 9–10 listopada 2026 r.
- **Środowisko:** macOS (Apple Silicon / aarch64), zsh, Rust toolchain.
- **Profil Użytkownika (Inżynier / Projektant):**
  - Student Wojskowej Akademii Technicznej (WAT).
  - Podejście inżynierskie: zasada pierwszych zasad (*first principles*), niechęć do bezmyślnego wkuwania i czarnych skrzynek.
  - Nastawienie: pragmatyczny buntownik, odrzuca rynkowy marketing i hype, wymaga weryfikacji w kodzie źródłowym i metrykach wykonania.
  - Cel: budowa własnego, modułowego „Jarvisa / Systemu Operacyjnego AI” w języku **Rust**, szytego pod własny workflow, bez narzutu niepotrzebnych zależności.

---

## 2. Chronologiczny Przebieg Konwersacji

### Etap 1: Iskierka początkowa – Graf pamięci dla AI
- **Pytanie Użytkownika:** Czy da się stworzyć graf pamięci, który model AI sam buduje i łączy fakty między sobą?
- **Odpowiedź AI:** Tak, to koncepcja Knowledge Graph Memory / GraphRAG. Przedstawiono podział na węzły (encje) i krawędzie (relacje), proces ekstrakcji trójek, deduplikację (Entity Resolution) oraz trawersowanie wieloskokowe (*multi-hop reasoning*). Wymieniono biblioteki: Mem0, Zep (Graphiti), Neo4j, Kùzu.

### Etap 2: Rozszerzenie wizji, Rust i pytanie o matematykę
- **Zwrot akcji ze strony Użytkownika:**
  - Użytkownik ujawnia, że to moduł docelowego, własnego projektu w **Rust**.
  - Kluczowy wymóg: **Model-Agnostic** – możliwość przeskakiwania między Claude, Gemini a modelami lokalnymi bez konieczności ponownego tłumaczenia kontekstu.
  - Pytanie off-top: Na ile jest w tym akademickiej teorii grafów z matematyki?
  - Dodatkowe pomysły: Drugi graf (profil kognitywny użytkownika, kim jest, inspiracja Honcho), modularność („po co buty do biegania, jeśli nie biegasz”) oraz wirtualizacja sandboxa w UTM na macOS.
- **Analiza AI:**
  - Teoria grafów: Wytłumaczono, że w praktyce nie ma tu ciężkiej analizy matematycznej – liczą się tylko $k$-hop neighborhood, Directed Acyclic Graphs (DAG) oraz najkrótsza ścieżka (BFS). Baza grafowa realizuje algebrę pod spodem.
  - Zaproponowano architekturę dwóch grafów: *Work Graph* (stan projektów) + *Cognitive Graph* (tożsamość usera).
  - Wskazano bazy embedded w Rust: SurrealDB (grafy + wektory + dokumenty) lub Kùzu.
  - Potwierdzono sterowanie UTM przez `utmctl` / Apple Virtualization.

### Etap 3: Sklonowanie i analiza repozytorium NousResearch/hermes-agent
- **Krok badawczy:** Użytkownik poprosił o pobranie repozytorium `https://github.com/NousResearch/hermes-agent` i jego analizę.
- **Fakty z kodu:**
  - AI pobrało repozytorium do katalogu scratch.
  - Odkrycie: Projekt w Pythonie, potężny monolit (24 000+ obiektów, 370 plików w `agent/`, 300 w `tools/`, 50 plików `hermes_state_*.py` w katalogu głównym).
  - Wzorzec godny uwagi: Kontrakt `MemoryProvider` (`prefetch`, `sync_turn`, `on_pre_compress`, filtr trywialnych promptów).

### Etap 4: Demaskowanie pamięci Hermesa (Zderzenie z brutalną prawdą)
- **Kluczowe pytanie Użytkownika:** Jak dokładnie działa pamięć Hermesa od środka? Czy to graf, czy statyczna baza, gdzie są limity?
- **Ustalenia z kodu źródłowego (`tools/memory_tool_store.py`, `hermes_state_fts.py`):**
  - **Zero grafów.** Słowo „graf” w kontekście Hermesa nie istnieje.
  - Wbudowana pamięć to dosłownie dwa pliki Markdown: `MEMORY.md` (limit 2200 znaków) oraz `USER.md` (limit 1375 znaków), gdzie wpisy rozdzielane są znakiem paragrafu `\n§\n`.
  - Pamięć historii sesji to **SQLite z FTS5** (zwykłe wyszukiwanie słów kluczowych).
  - Honcho to zewnętrzny, płatny plugin SaaS przez API HTTP.
  - Wnioski: Hermetyczne limity znakowe, kruchość edycji stringów (replace), brak logicznych relacji między faktami.

### Etap 5: Narodziny projektu COMES i archetypy
- **Reakcja Użytkownika:** Rozczarowanie prymitywizmem Hermesa („fuszerka, zero finezji”).
- **Wprowadzenie nazwy i archetypu:** **COMES** (z łac. *towarzysz podróży, zaufany druh*):
  - *Hermes:* Transakcyjny posłaniec – przynosi informację i znika, zapomina kontekst.
  - *Comes:* Relacyjny kompan – idzie ramię w ramię, pamięta decyzje z miesięcy pracy.
- **Koncepcje interfejsowe i decyzyjne Użytkownika:**
  - Przekierowanie `comes.ai` na `127.0.0.1` przez `/etc/hosts` dla lokalnego dashboardu.
  - Pytanie o modele decyzyjne (np. koncepcja decydentów zamiast wielkich LLM tracących sekundy na proste decyzje).
- **Akcja AI:** Stworzenie pliku [`COMES_MANIFESTO.md`](COMES_MANIFESTO.md).

### Etap 6: Odkrycie Jev (NetworkChuck), Meta-narzędzia i pokusa Obsidianu
- **Źródło:** Użytkownik podsyła repozytorium `https://github.com/theNetworkChuck/jev-guide`.
- **Analiza Jev:** Model decyzyjny „System 1” od TypeSafe. Nie generuje zdań, zwraca wybór, prawdopodobieństwo i scoring w ułamku sekundy za ułamek centa (zainspirowane Kahnemanem *Thinking, Fast and Slow*).
- **Dwa pomysły Użytkownika:**
  1. *Meta-modułowość (ToolForge):* Zamiast setek narzędzi – jeden moduł, który sam tworzy serwery MCP w locie (np. szuka dokumentacji Ghidry, pisze serwer MCP, testuje w piaskownicy i rejestruje narzędzie).
  2. *Wizualizacja grafu w Obsidianie:* Wykorzystanie grafu Obsidianu do wizualizacji wiedzy agenta.

### Etap 7: ZWROT AKCJI – Użytkownik wyłapuje pułapkę Obsidianu
- **Interwencja Użytkownika:** Użytkownik zauważa ryzyko: jeśli oprzemy pamięć na Obsidianie, stworzymy kolejnego kloca opartego na plikach Markdown, zmuszając model do pilnowania formatowania i narażając się na błędy synchronizacji.
- **Wspólna konkluzja architektoniczna:**
  - **Single Source of Truth:** Baza grafowa w 100% natywna w Rust (binarna, w procesie).
  - Obsidian to wyłącznie opcjonalny, jednokierunkowy eksport/widok (`comes graph export --obsidian`).

### Etap 8: Zrzut z lokalnego terminala i sekcja zwłok awarii (Crash Post-Mortem)
- **Dowód empiryczny:** Użytkownik wkleja pełny log ze swojej sesji CLI Hermesa na Macu (Qwen 2.8-27B przez MLX w LM Studio).
- **Metryki awarii:**
  - Czas jednej tury: **25 minut i 30 sekund**!
  - Prędkość: **6 t/s**.
  - Rozmiar kontekstu: **50 200 tokenów** (Hermes wpychał zrzuty SQLite i JSON-y do promptu).
  - Skutek: Zawał pamięci RAM (OOM) w silniku Apple MLX i zgon procesu (`Exit code: null`).
  - Stan dysku w `~/.hermes`: Prawie 2.6 GB śmieci (Python 3.14, Node 26, Chromium, 50 skilli).
- **Akcja AI:** Spisanie analizy w [`HERMES_POSTMORTEM.md`](HERMES_POSTMORTEM.md).

### Etap 9: Wzorzec "Framework Laptop" (Headless Core + Surfaces)
- **Koncepcja Użytkownika:** Modułowość jak laptop Framework. Zbudowany lekki `comes-core`, do którego można wpinać nakładki (Surfaces) zależnie od potrzeb: terminal CLI, edytor kodu typu PyCharm, czy program do edycji wideo.
- **Kluczowy detal:** Instrukcja domenowa i specyficzne narzędzia stoją **po stronie nakładki** i są dynamicznie wczytywane podczas połączenia, a po odpięciu zwalniane z RAM-u (Core w spoczynku ma 15–20 MB RAM).
- **Akcja AI:** Aktualizacja manifestu i stworzenie syntetycznego dokumentu [`COMES_FULL_SPECTRUM.md`](COMES_FULL_SPECTRUM.md).

---

## 3. Stan Bieżący Projektu (Zbiór Artefaktów na Dysku)

W katalogu `/Users/jedrocha/claude/comes/` znajdują się:
1. `COMES_MANIFESTO.md` – pierwotny manifest filozoficzny i założenia.
2. `HERMES_POSTMORTEM.md` – analiza awarii modelu 27B i audyt śladu dyskowego Hermesa.
3. `COMES_FULL_SPECTRUM.md` – pełna specyfikacja 6 filarów i 4-etapowa roadmapa wdrożenia.
4. `CONVERSATION_CHRONICLE_AND_HANDOFF.md` – niniejszy dokument.
5. `DECISIONS.md` – rejestr decyzji architektonicznych (rozstrzygnięcia ryzyk z sekcji 4).

---

## 4. Audyt Krytyczny dla Nowego Modela AI (Ślepe Plamki i Ryzyka)

> **Status (10.11.2026): wszystkie cztery punkty rozstrzygnięte – zob. [`DECISIONS.md`](DECISIONS.md) (ADR-002 do ADR-005).**

Model przejmujący tę rozmowę powinien zweryfikować poniższe kwestie techniczne, w których mogły pojawić się uproszczenia:

1. **Zależność od Jev (System 1):**
   - *Ryzyko:* Jev od TypeSafe to usługa chmurowa (API HTTP). Jeśli COMES ma być 100% niezależny i lokalny, uzależnienie od zewnętrznego API decydenta łamie tę zasadę.
   - *Rekomendacja do zbadania:* Użycie lokalnego mikro-modelu (np. klasyfikator BERT/ONNX lub mały SLM w bibliotece `candle` w Rust) działającego lokalnie na procesorze w 5 ms.

2. **Dojrzałość SurrealDB Embedded w Rust:**
   - *Ryzyko:* SurrealDB w Rust dynamicznie się rozwija, ale wersja embedded z silnikiem RocksDB/Surrealkv bywa ciężka kompilacyjnie i może powodować problemy na macOS aarch64.
   - *Rekomendacja do zbadania:* Alternatywy w postaci `kuzudb` (bardzo lekki silnik grafowy w C++/Rust) lub prostej hybrydy `petgraph` + SQLite z wektorami.

3. **Determinizm ToolForge (JIT MCP):**
   - *Ryzyko:* Generowanie kodu serwerów MCP w locie przez LLM może rodzić błędy składniowe, podatności bezpieczeństwa lub nieoczekiwane zachowania.
   - *Rekomendacja do zbadania:* Ścisłe szablony (templates/scaffolding) i obowiązkowa kompilacja/test w piaskownicy UTM przed rejestracją narzędzia.

4. **Architektura IPC dla Dynamic Surfaces:**
   - *Pytanie techniczne:* Jak najefektywniej łączyć nakładki z `comes-core`?
   - *Opcje:* Unix Domain Sockets ze strumieniowaniem JSON-RPC / Cap'n Proto, czy bezpośrednie linkowanie jako dynamiczna biblioteka (`cdylib` / Rust crate)?

---

## 5. Stan po Etapie 2 (10.11.2026)

**Etap 1 (MVP) jest zrealizowany** w `/Users/jedrocha/claude/comes/` – opis w [`README.md`](README.md):
- Workspace Cargo: `comes-graph`, `comes-llm`, `comes-core`, `comes-cli`.
- Trait `GraphStore` + `petgraph`/SQLite, rozchodzenie się aktywacji, podgraf `system`.
- Adaptery Anthropic, Gemini, Ollama; ekstrakcja faktów z tekstu.
- Test bojowy przeszedł na lokalnym `qwen3.8` przez Ollamę: fakt zapisany w grafie trafił do modelu bez historii rozmowy.

**Po MVP (decyzja z `NOTE_TO_CLAUDE_02.md`):** dodane `comes handoff` z traitem `HandoffTarget` (cele: schowek, plik, stdout; profile: code, ui, plain).

**Etap 2 (System 1 i router) jest zrealizowany 10.11.2026**, z jednym otwartym punktem:
- Nowy crate `comes-system1`: trait `Decider`, `RuleDecider`, `HttpDecider` (kontrakt `POST {base_url}/decisions`), kaskada z degradacją, pomiar p50/p95.
- `comes-core::router` i polecenia `comes do`, `comes route`, `comes bench`.
- Pomiar: decyzja na regułach i grafie ma p95 poniżej 1 ms. **Otwarte:** pomiar prawdziwego modelu decyzyjnego, bo żaden lokalny runtime nie jest zainstalowany (szczegóły w ADR-002).

**`NOTE_TO_CLAUDE_03.md` (mikrojądro, pamięć DNA, samo-przebudowa)** to kierunek, nie zlecenie. Nic z niej nie jest wdrożone. Wzięta pod uwagę jedna zasada: `comes-system1` nie zależy od rdzenia.

**Gniazdo IPC (ADR-004) jest zrealizowane 10.11.2026:** crate `comes-ipc`, polecenia `comes serve`, `status`, `surfaces`, `call`. CLI jest nakładką i przy działającym demonie idzie przez gniazdo. Brakuje strumieniowania, wołania narzędzi nakładek przez model i równoległej obsługi zapytań.

**Etap 3, część pierwsza (10.11.2026):** crate `comes-sandbox` i polecenia `comes sandbox status/start/exec/stop`. Sterownik jest sprawdzony na atrapie `utmctl`; na prawdziwej maszynie nie był uruchamiany, bo jedyna maszyna w UTM to prywatny Windows użytkownika.

**Próba na żywo (10.11.2026):** użytkownik zgodził się na użycie maszyny „Windows”. Start w trybie jednorazowym i zatrzymanie działają. Maszyna nie ma agenta gościa, więc żadne polecenie się w niej nie wykonało. Próba ujawniła dwa błędy sterownika, oba poprawione (szczegóły w ADR-005). Maszyna wygląda na świeżą instalację: ma podpięty obraz instalatora Windows i obraz narzędzi gościa UTM.

**Następny krok:** zapewnić gościa z agentem (zainstalować narzędzia gościa UTM w Windowsie albo przygotować maszynę z Linuksem ARM), sprawdzić `exec` i przesyłanie plików, a potem ToolForge (ADR-005).

**Rozmowa i sesje wielomodelowe, krok 1 (12.11.2026, `NOTE_TO_CLAUDE_04.md`, ADR-012):** `comes` bez argumentów otwiera rozmowę w trybie liniowym. Działają: historia sesji, ksywki modeli zapisywane w `config.toml`, przełączanie modelu, grupa, podział okna, rozmowa model–model z limitem tur, ekstrakcja faktów z okna rozmowy. Sprawdzone na żywo na lokalnym `qwen3.8`. Piaskownica i ToolForge są odłożone do czasu, aż Adrian przygotuje maszynę z Linuksem.

**Krok 2 (12.11.2026):** okno TUI po wpisaniu `comes` (panele przy podziale, pasek stanu, Esc przerywa, modele czekają na szkic użytkownika), przegląd pierwszego uruchomienia (`comes init`, `/start`), polecenie `ustaw domyślny model na…`. Sprawdzone testami i próbą w pseudoterminalu na lokalnym `qwen3.8`; wyglądu nie oceniał jeszcze Adrian.

**Następny krok:** uwagi Adriana po obejrzeniu okna. Dalej do wyboru: strumieniowanie odpowiedzi, rozmowa przez demona (ADR-010 kontra zapis ksywek), albo powrót do piaskownicy i ToolForge, gdy będzie maszyna z Linuksem.

**Zwrot po pierwszym teście okna (13.11.2026, `NOTE_TO_CLAUDE_05.md`, ADR-013):** model w rozmowie nie miał narzędzi ani wiedzy o sobie. Przebudowane: tożsamość COMES w wiadomości systemowej, pętla narzędzi we wszystkich trzech adapterach, narzędzia rdzenia (modele, okna, klucz API w zamaskowanym polu, `.env`), pamięć jako moduł z instrukcją obsługi, `/komendy` z paletą zamiast zgadywania zdań. Piaskownica, gniazdo i System 1 są zamrożone. Oba zdania, na których test poległ, działają na żywo na lokalnym `qwen3.8`.

**Po teście Adriana (13.11.2026):** tożsamość, dodawanie modelu i pole klucza działają u niego na żywo, także z Gemini. Dołożone: FTS5, strumieniowanie (Ollama, Gemini), zapis i przywracanie rozmowy, zapis wyników narzędzi między modelami, przewijanie gładzikiem, dostęp modelu do README, odpięcie piaskownicy od rdzenia. Folder jest lokalnym repozytorium git; notatki są w `docs/notes/`. Repozytorium na GitHubie nie powstało, bo na maszynie nie ma `gh` ani logowania do GitHuba.

**Repozytorium:** Adrian wypchnął projekt na GitHub (`origin`, prywatne).

**Przebudowa po testach bojowych (16.11.2026, ADR-014):** pamięć z małym modelem (wybór kontekstu po znaczeniu i czasie, zapis ustaleń i streszczenie po każdej turze), znaczniki czasu w grafie, historia rozmów w SQLite bez nadpisywania, wtyczki z `plugin.toml` (wbudowane i zewnętrzne z zatwierdzaniem), wtyczki `filesystem` i `spacelithium`, `/retry`, przebudowane okno (zawijanie pola, kursor, szerokość Unicode, Markdown). Sprawdzone testami i na żywo na lokalnym `qwen3.8`.

**Dalsze poprawki (16–17.11.2026, ADR-015):** zapis ustaleń w tle, stany zadań i błędów, ochrona przed duplikatami, wycofywanie faktów, `/memory tidy`, wtyczki ładowane na żądanie (27% mniej tokenów w prostej turze), streszczenie w miejsce uciętej rozmowy, `comes doctor`.

**`comes doctor` na Gemini (17.11.2026):** Adrian uruchomił go na `gemini-3.5-flash-lite`; wszystkie sześć kroków przeszło (odpowiedź, wywołanie narzędzia, wynik, strumień, tryb bez rozumowania). Ścieżka Claude nadal jest niesprawdzona.

**Stały początek zapytania i wtyczki MCP (17.11.2026, ADR-016):** czas i kontekst z pamięci przeszły z wiadomości systemowej do wypowiedzi użytkownika i zostają w rozmowie bez zmian, więc kolejne zapytania tylko rosną i model korzysta z pamięci podręcznej; Claude dostaje `cache_control`. Nowy rodzaj wtyczki `kind = "mcp"`: COMES jest klientem MCP (stdio, narzędzia), z pytaniem przed narzędziami, które coś zmieniają, i `/secret` na tokeny. Sprawdzone testami, pomiarem na lokalnym `qwen3.8` i na żywo z serwerem napisanym na oficjalnym SDK MCP dla Pythona.

**Następny krok:** Adrian podłącza prawdziwy serwer MCP, którego chce używać, i sprawdza Claude (`comes doctor claude`), gdy będzie miał klucz. Odłożone: piaskownica dla wtyczek i serwerów MCP, MCP przez HTTP, lista modeli od dostawcy, ulepszenia okna, miernik jakości pamięci.
