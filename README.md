# COMES

Lokalny orkiestrator modeli AI z własną pamięcią, pisany w Rust. Jeden program w terminalu: rozmawiasz z wybranym modelem (lokalnym albo chmurowym), a COMES pamięta fakty i wcześniejsze rozmowy, przełącza modele, pozwala im rozmawiać ze sobą i pracuje na plikach.

**Stan: wczesna wersja, w budowie.** Działa rozmowa w oknie terminala, zarządzanie modelami i kluczami z poziomu rozmowy, pamięć z małym modelem, historia rozmów oraz wtyczki. Reszta jest opisana w sekcji „Czego jeszcze nie ma”.

## Budowanie i uruchomienie

```bash
cargo build --release
./target/release/comes
```

Samo `comes` otwiera okno rozmowy. `comes chat --plain` uruchamia tryb liniowy (bez okna), który włącza się też sam, gdy wejście lub wyjście nie jest terminalem.

## Rozmowa

Model, z którym rozmawiasz, jest samym COMES. W wiadomości systemowej dostaje swoją tożsamość, listę modeli ze stanem gotowości, instrukcje włączonych wtyczek i narzędzia. Twoich zdań nikt nie zgaduje po słowach kluczowych: model sam decyduje, czy użyć narzędzia, i może to robić kilka razy w jednej wypowiedzi.

Czas wysłania i to, co pamięć dobrała do Twojej wypowiedzi, dochodzą na jej początku, w bloku `<kontekst>`. Blok zostaje w rozmowie bez zmian i podaje tylko to, czego model jeszcze nie dostał. Dzięki temu każde zapytanie zaczyna się dokładnie tak jak poprzednie, a model (lokalny albo u dostawcy) nie przetwarza całej rozmowy od nowa, tylko jej nowy koniec. Pod odpowiedzią widać, ile tokenów wejścia przyszło z pamięci podręcznej modelu.

| Narzędzia modelu | Co robią |
| :--- | :--- |
| `models_list`, `models_switch`, `models_alias`, `models_set_default` | Stan modeli, zmiana rozmówcy (rozmowa zostaje), ksywka, model domyślny. |
| `models_configure` | Dodaje model do konfiguracji i otwiera zamaskowane pole na klucz API. |
| `window_new`, `window_split`, `window_group`, `window_single` | Nowa rozmowa, drugie okno, grupa modeli. |
| `plugins_use`, `plugins_list`, `plugins_reload`, `plugins_toggle` | Wtyczki: przygotowanie do użycia w rozmowie, lista, ponowne wczytanie, włączanie i wyłączanie. |
| `comes_manual` | Ten dokument. |
| narzędzia wtyczek | Pamięć, pliki, eksport grafu i to, co dodadzą wtyczki zewnętrzne (niżej). |

To samo jest dostępne jako komendy. Wpisanie `/` otwiera podpowiedzi, Tab uzupełnia komendę i jej argumenty.

| Komenda | Skutek |
| :--- | :--- |
| `/models` | Modele i ich stan. |
| `/model <nazwa>` | Zmienia rozmówcę. Rozmowa trwa dalej, nowy model widzi wcześniejsze wypowiedzi i wyniki narzędzi. |
| `/new [model]` | Nowa, pusta rozmowa. Poprzednia zostaje w historii. |
| `/resume` | Przywraca ostatnią inną rozmowę, także gdy w bieżącej coś już padło. |
| `/resume list`, `/resume <numer>` | Lista zapisanych rozmów; wczytanie wskazanej. |
| `/retry` | Ponawia ostatnią wiadomość po błędzie modelu albo po przerwaniu klawiszem Esc. Pytanie nie dubluje się w rozmowie. |
| `/key <dostawca\|model> [nazwa-modelu]` | Klucz API w zamaskowanym polu. Dodaje model, jeśli go nie ma, np. `/key gemini <nazwa-modelu>`. |
| `/alias <model> <ksywka>` | Ksywka dla modelu, zapisana w `config.toml`. |
| `/default <model>` | Model, z którym rozmowa zaczyna się następnym razem. |
| `/split <model>` | Drugie, niezależne okno obok. |
| `/talk <model>` | Drugie okno, w którym modele rozmawiają ze sobą. `/next` uruchamia kolejną rundę. |
| `/group <a> <b> ...` | Kilka modeli odpowiada po kolei w jednym oknie. |
| `/single` | Powrót do jednego rozmówcy. |
| `@<nazwa> <treść>` | Wiadomość tylko do jednego modelu z grupy lub okna. |
| `/memory` | Stan pamięci. `/memory <pytanie>` szuka; `/memory model <nazwa>`, `/memory auto on\|off`, `/memory scout on\|off` zmieniają ustawienia; `/memory tidy` robi porządki. |
| `/plugins` | Lista wtyczek. `/plugins enable\|disable <nazwa>`, `/plugins reload`. |
| `/secret <NAZWA>` | Wartość dla wtyczki (np. token serwera MCP) w zamaskowanym polu. Trafia do `.env`, model jej nie widzi. |
| `/handoff <cel> <zadanie>` | Przekazuje zadanie z kontekstem z pamięci do innego narzędzia (schowek, plik). |
| `/help` | Lista komend. |
| `/copy`, `/clear`, `/start`, `/quit` | Tylko w oknie: kopiuje ostatnią odpowiedź, czyści ekran, pokazuje baner, kończy. |

### Okno

- **Pole wpisywania** zawija długi tekst i rośnie do sześciu linii; dłuższy szkic przewija się w środku pola.
- **Kursor:** strzałki w lewo i w prawo, Home, End, Delete i Backspace działają w środku tekstu. Alt ze strzałką skacze o słowo, Ctrl+W usuwa słowo, Ctrl+U i Ctrl+K usuwają do początku i do końca.
- **Strzałki w górę i w dół** chodzą po liniach szkicu, a na jego brzegu przywołują wcześniej wysłane wiadomości.
- **Enter** wysyła, **Esc** przerywa odpowiedź albo czyści szkic, **Ctrl+C** kończy. Gładzik i PgUp/PgDn przewijają rozmowę.
- **Odpowiedzi** są formatowane: `**pogrubienie**`, `*kursywa*`, `` `kod` ``, nagłówki `#`, bloki kodu, listy i cytaty. Szerokość linii liczy się w kolumnach terminala, więc emoji nie rozpychają ramki.
- Okno przechwytuje mysz, więc tekst zaznacza się z wciśniętym klawiszem Option (w niektórych terminalach Shift).

Odpowiedzi modeli lokalnych (Ollama) i Gemini pojawiają się na bieżąco. Odpowiedzi Claude pojawiają się w całości.

Gdy modele rozmawiają ze sobą, a Ty zaczniesz pisać, czekają z kolejną turą, aż wyślesz wiadomość. Liczbę automatycznych odpowiedzi na jedną Twoją wiadomość ogranicza `session.ai_turns`.

## Modele i klucze

Modele to sekcje `[models.<alias>]` w `config.toml`. Dostawcy: `ollama` (lokalnie), `anthropic`, `gemini`.

- **Klucz API** wpisuje się tylko w zamaskowanym polu okna: komendą `/key` albo gdy model wywoła `models_configure`. Trafia do pliku `.env` w katalogu danych (uprawnienia `0600`). Nie przechodzi przez rozmowę z modelem i nie trafia do `config.toml` ani do `outbound.log`.
- Zmienna środowiskowa o tej samej nazwie (`ANTHROPIC_API_KEY`, `GEMINI_API_KEY`) ma pierwszeństwo przed plikiem.
- **Dodanie modelu chmurowego** wymaga potwierdzenia jednym klawiszem. Model chmurowy dostaje Twoje wiadomości i to, co dobrała pamięć; każde takie zapytanie jest zapisywane w `outbound.log`.
- **Modele lokalne z rozumowaniem** (np. `qwen3`) potrafią długo myśleć przed odpowiedzią. Wpis `effort = "low"` albo `effort = "none"` w sekcji modelu skraca ten czas.
- **Pamięć podręczna u dostawcy.** Ollama i Gemini zapamiętują powtarzający się początek zapytania same. Claude dostaje w każdym zapytaniu rozmowy prośbę o zapamiętanie (`cache_control`), więc kolejne tury płacą za powtórzoną część ułamek ceny.

## Wtyczki

Wtyczka to katalog z plikiem `plugin.toml` w `plugins/` w katalogu danych. COMES skanuje ten katalog przy starcie i po `/plugins reload`, bez restartu. Wyłączona wtyczka nie istnieje dla modelu: nie ma jej narzędzi ani instrukcji.

| Wtyczka | Rodzaj | Ładowanie | Co daje |
| :--- | :--- | :--- | :--- |
| `memory` | wbudowana | zawsze | Pamięć: graf faktów, historia rozmów, mały model pamięci. |
| `filesystem` | wbudowana | na żądanie | Pliki: drzewo katalogów, czytanie, szukanie, zapis i edycja. |
| `spacelithium` | wbudowana | na żądanie | Eksport pamięci do Obsidiana i do JSON z podglądem HTML. |

Wtyczka ładowana **na żądanie** (`load = "on_demand"` w manifeście) zajmuje w zapytaniu jedną linię opisu. Gdy model jej potrzebuje, sam wywołuje `plugins_use` i od następnego kroku ma jej narzędzia do końca rozmowy. Dzięki temu nieużywane wtyczki nie kosztują tokenów w każdej turze. `load = "always"` daje narzędzia od razu.

Wtyczki wbudowane mają kod w programie, a manifest je włącza, wyłącza i konfiguruje. Ich manifesty trafiają do katalogu danych przy pierwszym uruchomieniu.

**Wtyczka zewnętrzna** to dowolny program: skrypt albo binarka. Wystarczy katalog `plugins/<nazwa>/` z manifestem, w którym jest `kind = "external"`, `command` oraz lista `[[tools]]`. Gdy model wywoła narzędzie, COMES uruchamia program w katalogu wtyczki, podaje na standardowe wejście `{"tool": "<nazwa>", "arguments": {...}}` i czyta wynik ze standardowego wyjścia. Format manifestu z przykładem jest w [plugins/README.md](plugins/README.md).

**Wtyczka MCP** (`kind = "mcp"`) to serwer narzędzi w standardzie Model Context Protocol, w którym powstały już tysiące gotowych serwerów (pliki, bazy danych, GitHub, przeglądarka i inne). Manifest podaje tylko polecenie, które uruchamia serwer; narzędzia i ich opisy podaje sam serwer. COMES uruchamia go przy pierwszym użyciu wtyczki, trzyma do końca rozmowy i wystawia modelowi jego narzędzia pod nazwami `<wtyczka>__<narzędzie>`. Domyślnie wtyczka MCP jest ładowana na żądanie, a przed każdym narzędziem, którego serwer nie oznaczył jako tylko do odczytu, COMES pyta Cię o zgodę. Token, którego serwer potrzebuje, wpisujesz komendą `/secret <NAZWA>`, a manifest wymienia go w `env`. Przykład jest w [plugins/README.md](plugins/README.md).

Wtyczka zewnętrzna i wtyczka MCP to kod uruchamiany z Twoimi uprawnieniami, więc nie włączają się same: po wrzuceniu do katalogu mają stan „wymaga zatwierdzenia”. Włączasz je komendą `/plugins enable <nazwa>`; gdy o włączenie prosi model, COMES pyta Cię o zgodę i pokazuje całe polecenie. Zatwierdzenie dotyczy konkretnej zawartości katalogu, więc po zmianie plików wtyczki trzeba ją zatwierdzić ponownie. Proces wtyczki nie widzi kluczy API; serwer MCP dostaje tylko zmienne wymienione w jego `env`.

## Pamięć

Pamięć jest wspólna dla wszystkich modeli i trwała. Ma dwie części, obie z datami:

- **Graf faktów** w postaci „podmiot, relacja, obiekt”: fakty o Tobie i projektach, decyzje, zadania i błędy.
- **Historia rozmów.** Każda rozmowa ma własny zapis i streszczenie. Nowa rozmowa nigdy nie nadpisuje poprzedniej.

Pamięcią zarządza **mały model** wskazany w `memory.model` (w konfiguracji albo komendą `/memory model <nazwa>`):

- **Przed odpowiedzią** dostaje Twoją wypowiedź i spis treści pamięci (fakty z datami, lista rozmów ze streszczeniami) i wskazuje, co pasuje znaczeniem i czasem. Dzięki temu „co ustaliliśmy wczoraj” albo „jakie mamy bugi” znajduje właściwe rzeczy bez wspólnych słów. Jeśli model pamięci nie odpowie w `memory.scout_timeout_s` sekund albo odpowie źle, pamięć dobiera kontekst wyszukiwaniem po słowach (FTS5).
- **Po każdej turze** zapisuje nowe fakty, zadania, błędy i decyzje, zamyka zadania, o których powiedziałeś, że są zrobione, i aktualizuje streszczenie rozmowy. Dzieje się to w tle: odpowiedź masz od razu i możesz pisać dalej, a pasek stanu pokazuje, że pamięć pracuje. Wyłączenie: `/memory auto off`.

Im szybszy model pamięci, tym mniej czekania; dobrze sprawdza się mały model lokalny albo szybki model chmurowy. Model pamięci chmurowy dostaje spis treści pamięci i ostatnią wymianę zdań.

Model rozmowy ma też własne narzędzia: `memory_search` (pytanie w zwykłym języku), `memory_timeline` (rozmowy i fakty z ostatnich dni albo cały zapis jednej rozmowy), `memory_expand`, `memory_save`, `memory_update` i `memory_forget`.

Porządek w pamięci:

- **Zadania i błędy mają stan.** Model dostaje listę otwartych na początku rozmowy i ponownie po każdej jej zmianie; zamknięte (`memory_update` ze `status=done` albo automat po turze) znikają z tej listy, ale zostają w pamięci.
- **Podobne węzły.** Gdy model chce zapisać coś, co brzmi jak istniejący węzeł, dostaje listę podobnych i sam decyduje, czy chodzi o to samo.
- **Wycofanie faktu.** `memory_forget` usuwa pojedynczy fakt albo cały węzeł; jedno i drugie wymaga Twojego potwierdzenia.
- **`/memory tidy`.** Model pamięci wskazuje węzły opisujące to samo, a Ty zatwierdzasz każde połączenie.

Gdy rozmowa jest dłuższa niż okno (`session.history_messages`), miejsce starszych wypowiedzi zajmuje streszczenie rozmowy. Okno przesuwa się skokami o połowę swojej długości, a nie co turę, i streszczenie zmienia się tylko przy skoku: między skokami początek zapytania zostaje taki sam.

## Pliki

Wtyczka `filesystem` daje modelowi narzędzia `fs_tree`, `fs_read`, `fs_search`, `fs_write` i `fs_edit`. Ścieżki względne liczą się od katalogu, w którym uruchomiono COMES.

- Czytanie w katalogu roboczym nie wymaga pytania.
- Czytanie poza nim wymaga Twojej zgody, która obowiązuje dla danego katalogu do końca rozmowy.
- Pliki wyglądające na sekrety (`.env`, klucze SSH, `*.pem`) wymagają zgody za każdym razem, a przy szukaniu są pomijane.
- Plik z kluczami API COMES nie jest czytany ani zapisywany nigdy.
- Każdy zapis i każda edycja wymagają zgody; pytanie pokazuje ścieżkę i skrót zmiany.
- `fs_search` szuka dosłownego tekstu, nie wyrażeń regularnych.

## Eksport pamięci

Wtyczka `spacelithium` zapisuje pamięć do obejrzenia poza COMES (oba eksporty wymagają zgody na zapis):

- `graph_export_obsidian`: każdy węzeł jako notatka Markdown z właściwościami, tagami i linkami `[[...]]` do sąsiadów. Katalog otwiera się w Obsidianie jako sejf.
- `graph_export_spacelithium`: cały graf w JSON (węzły, krawędzie, wagi, daty, klastry) oraz plik HTML z interaktywnym podglądem 2D i 3D, który działa w przeglądarce bez internetu.

Wystarczy poprosić w rozmowie, np. „wyeksportuj pamięć do ~/Documents/comes-graf”.

## Dane i konfiguracja

Katalog danych to `$COMES_HOME`, a domyślnie `~/.comes` (uprawnienia `0700`). Jeśli istnieje wcześniejszy katalog `~/Library/Application Support/comes`, a `~/.comes` jeszcze nie, używany jest ten wcześniejszy.

| Plik | Zawartość |
| :--- | :--- |
| `config.toml` | Modele, model domyślny, nazwa użytkownika, ustawienia pamięci i rozmowy. Tworzony przy pierwszym uruchomieniu. |
| `.env` | Klucze API i sekrety wtyczek wpisane w oknie. |
| `identity.md` | Opcjonalnie: Twój opis tego, jaki COMES ma być. Doklejany do wiadomości systemowej. |
| `graph.db` | Pamięć: graf faktów i historia rozmów (SQLite). |
| `plugins/` | Wtyczki, każda w swoim katalogu z `plugin.toml`. |
| `outbound.log` | Każde zapytanie wysłane do modelu: który model, czy chmura, co wysłano. |

## Struktura

| Crate | Rola |
| :--- | :--- |
| `comes-core` | Rdzeń: konfiguracja, klucze, sesja rozmowy z pętlą narzędzi, rejestr wtyczek, wtyczki wbudowane, klient MCP, handoff. |
| `comes-graph` | Graf `petgraph` z zapisem do SQLite, znaczniki czasu, indeks FTS5, dziennik rozmów. |
| `comes-llm` | Adaptery modeli: Ollama, Anthropic, Gemini. Narzędzia i strumieniowanie w formacie każdego dostawcy. |
| `comes-cli` | Polecenie `comes`: okno rozmowy (`ratatui`) i tryb liniowy. |
| `comes-ipc`, `comes-sandbox`, `comes-system1` | Zamrożone. Gniazdo dla innych nakładek, piaskownica UTM i szybki router zdań. Zostają w repozytorium, ale nie są rozwijane, dopóki rdzeń nie jest gotowy. |

Katalog `plugins/` w repozytorium zawiera manifesty wtyczek wbudowanych i opis formatu.

`comes doctor [model]` sprawdza na prawdziwym modelu to, na czym opiera się rozmowa: odpowiedź, wywołanie narzędzia i powrót jego wyniku, strumień oraz tryb bez rozumowania, którym pyta się model pamięci. Wysyła tylko zapytania próbne. Warto go uruchomić po dodaniu modelu.

Poza rozmową istnieją polecenia dla skryptów (`comes fact`, `comes ask`, `comes graph`, `comes handoff`, `comes models` i inne); listę pokazuje `comes --help`.

Decyzje architektoniczne są w [DECISIONS.md](DECISIONS.md), historia projektu w [CONVERSATION_CHRONICLE_AND_HANDOFF.md](CONVERSATION_CHRONICLE_AND_HANDOFF.md), wizja i notatki w [docs/](docs/).

## Czego jeszcze nie ma

- Strumieniowania odpowiedzi Claude.
- Piaskownicy dla wtyczek zewnętrznych i serwerów MCP: działają z uprawnieniami użytkownika, a jedynym zabezpieczeniem jest zatwierdzenie i pytanie przed narzędziami, które coś zmieniają.
- Pełnego MCP: COMES łączy się z serwerami uruchamianymi lokalnie (stdio) i używa ich narzędzi. Nie obsługuje serwerów przez HTTP, logowania OAuth, zasobów, promptów ani obrazów w wynikach (model dostaje tekst).
- Wyrażeń regularnych w `fs_search` i cofania zmian w plikach.
- Narzędzia do uruchamiania poleceń; nie powstanie, dopóki nie ma piaskownicy.
- Automatycznych porządków w pamięci: `/memory tidy` trzeba uruchomić samemu.
- Rozmowy przez demona (`comes serve`); rozmowa działa tylko w jednym procesie.
- Dostawców innych niż Ollama, Anthropic i Gemini.
- Tabel i linków w formatowaniu odpowiedzi; są pokazywane tak, jak przyszły.
- Instalatora: binarkę trzeba zbudować samemu.
