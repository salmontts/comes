# COMES

Lokalny orkiestrator modeli AI z własną pamięcią, pisany w Rust. Jeden program w terminalu: rozmawiasz z wybranym modelem (lokalnym albo chmurowym), a COMES pamięta fakty między rozmowami, przełącza modele i pozwala im rozmawiać ze sobą.

**Stan: wczesna wersja, w budowie.** Działa rozmowa w oknie terminala, zarządzanie modelami i kluczami z poziomu rozmowy oraz pamięć grafowa. Reszta jest opisana w sekcji „Czego jeszcze nie ma”.

## Budowanie i uruchomienie

```bash
cargo build --release
./target/release/comes
```

Samo `comes` otwiera okno rozmowy. `comes chat --plain` uruchamia tryb liniowy (bez okna), który włącza się też sam, gdy wejście lub wyjście nie jest terminalem.

## Rozmowa

Model, z którym rozmawiasz, jest samym COMES. W wiadomości systemowej dostaje swoją tożsamość, listę modeli ze stanem gotowości, instrukcje wpiętych modułów i narzędzia. Twoich zdań nikt nie zgaduje po słowach kluczowych: model sam decyduje, czy użyć narzędzia, i może to robić kilka razy w jednej wypowiedzi.

| Narzędzia modelu | Co robią |
| :--- | :--- |
| `models_list`, `models_switch`, `models_alias`, `models_set_default` | Stan modeli, zmiana rozmówcy (rozmowa zostaje), ksywka, model domyślny. |
| `models_configure` | Dodaje model do konfiguracji i otwiera zamaskowane pole na klucz API. |
| `window_new`, `window_split`, `window_group`, `window_single` | Nowa rozmowa, drugie okno, grupa modeli. |
| `memory_search`, `memory_expand`, `memory_save`, `memory_forget` | Pamięć. |
| `modules_list`, `comes_manual` | Wpięte moduły; ten dokument. |

To samo jest dostępne jako komendy. Wpisanie `/` otwiera podpowiedzi, Tab uzupełnia komendę i nazwę modelu.

| Komenda | Skutek |
| :--- | :--- |
| `/models` | Modele i ich stan. |
| `/model <nazwa>` | Zmienia rozmówcę. Rozmowa trwa dalej, nowy model widzi wcześniejsze wypowiedzi i wyniki narzędzi. |
| `/new [model]` | Nowa, pusta rozmowa. |
| `/key <dostawca\|model> [nazwa-modelu]` | Klucz API w zamaskowanym polu. Dodaje model, jeśli go nie ma, np. `/key gemini <nazwa-modelu>`. |
| `/alias <model> <ksywka>` | Ksywka dla modelu, zapisana w `config.toml`. |
| `/default <model>` | Model, z którym rozmowa zaczyna się następnym razem. |
| `/split <model>` | Drugie, niezależne okno obok. |
| `/talk <model>` | Drugie okno, w którym modele rozmawiają ze sobą. `/next` uruchamia kolejną rundę. |
| `/group <a> <b> ...` | Kilka modeli odpowiada po kolei w jednym oknie. |
| `/single` | Powrót do jednego rozmówcy. |
| `@<nazwa> <treść>` | Wiadomość tylko do jednego modelu z grupy lub okna. |
| `/memory <słowa>` | Szukanie w pamięci. |
| `/resume` | Przywraca ostatnią zapisaną rozmowę. |
| `/handoff <cel> <zadanie>` | Przekazuje zadanie z kontekstem z pamięci do innego narzędzia (schowek, plik). |
| `/modules`, `/help` | Wpięte moduły; lista komend. |
| `/copy`, `/clear`, `/start`, `/quit` | Tylko w oknie: kopiuje ostatnią odpowiedź, czyści ekran, pokazuje baner, kończy. |

Klawisze w oknie: Enter wysyła, Esc przerywa odpowiedź albo czyści szkic, strzałki w górę i w dół przywołują wysłane wiadomości, gładzik i PgUp/PgDn przewijają, Ctrl+C kończy. Okno przechwytuje mysz, więc tekst zaznacza się z wciśniętym klawiszem Option (w niektórych terminalach Shift).

Odpowiedzi modeli lokalnych (Ollama) i Gemini pojawiają się na bieżąco, w miarę pisania. Odpowiedzi Claude pojawiają się w całości.

Gdy modele rozmawiają ze sobą, a Ty zaczniesz pisać, czekają z kolejną turą, aż wyślesz wiadomość. Liczbę automatycznych odpowiedzi na jedną Twoją wiadomość ogranicza `session.ai_turns`.

## Modele i klucze

Modele to sekcje `[models.<alias>]` w `config.toml`. Dostawcy: `ollama` (lokalnie), `anthropic`, `gemini`.

- **Klucz API** wpisuje się tylko w zamaskowanym polu okna: komendą `/key` albo gdy model wywoła `models_configure`. Trafia do pliku `.env` w katalogu danych (uprawnienia `0600`). Nie przechodzi przez rozmowę z modelem i nie trafia do `config.toml` ani do `outbound.log`.
- Zmienna środowiskowa o tej samej nazwie (`ANTHROPIC_API_KEY`, `GEMINI_API_KEY`) ma pierwszeństwo przed plikiem.
- **Dodanie modelu chmurowego** wymaga potwierdzenia jednym klawiszem. Model chmurowy dostaje Twoje wiadomości i fakty z pamięci; każde takie zapytanie jest zapisywane w `outbound.log`.

## Pamięć

Pamięć to graf faktów w postaci „podmiot, relacja, obiekt”, wspólny dla wszystkich modeli i trwały między rozmowami. Jest pierwszym modułem COMES.

- Przed każdą wypowiedzią model dostaje fakty dobrane do Twojego zdania oraz mapę obszarów pamięci (węzły z największą liczbą powiązań).
- Gdy to nie wystarcza, model sam szuka (`memory_search`) i rozwija węzły (`memory_expand`).
- Fakty zapisuje model przez `memory_save`, gdy podasz coś trwałego o sobie lub projekcie albo poprosisz o zapamiętanie.
- Usunięcie (`memory_forget`) wymaga Twojego potwierdzenia.
- Szukanie obejmuje nazwy węzłów (z tolerancją odmiany), ich rodzaje, właściwości i relacje. Działa na indeksie pełnotekstowym SQLite (FTS5) i nie wymaga polskich znaków.

Sama rozmowa też jest zapisywana po każdej turze (`session.json`). Nowe uruchomienie zaczyna pustą rozmowę; `/resume` przywraca poprzednią.

## Dane i konfiguracja

Katalog danych to `$COMES_HOME`, a domyślnie `~/.comes` (uprawnienia `0700`). Jeśli istnieje wcześniejszy katalog `~/Library/Application Support/comes`, a `~/.comes` jeszcze nie, używany jest ten wcześniejszy.

| Plik | Zawartość |
| :--- | :--- |
| `config.toml` | Modele, model domyślny, nazwa użytkownika, limity. Tworzony przy pierwszym uruchomieniu. |
| `.env` | Klucze API wpisane w oknie. |
| `identity.md` | Opcjonalnie: Twój opis tego, jaki COMES ma być. Doklejany do wiadomości systemowej. |
| `graph.db` | Pamięć (SQLite). |
| `session.json` | Ostatnia rozmowa. |
| `outbound.log` | Każde zapytanie wysłane do modelu: który model, czy chmura, co wysłano. |

## Struktura

| Crate | Rola |
| :--- | :--- |
| `comes-core` | Rdzeń: konfiguracja, klucze, sesja rozmowy z pętlą narzędzi, moduły, handoff. |
| `comes-graph` | Moduł pamięci: graf `petgraph` z zapisem do SQLite, indeks FTS5, dobieranie kontekstu. |
| `comes-llm` | Adaptery modeli: Ollama, Anthropic, Gemini. Narzędzia i strumieniowanie w formacie każdego dostawcy. |
| `comes-cli` | Polecenie `comes`: okno rozmowy (`ratatui`) i tryb liniowy. |
| `comes-ipc`, `comes-sandbox`, `comes-system1` | Zamrożone. Gniazdo dla innych nakładek, piaskownica UTM i szybki router zdań. Zostają w repozytorium, ale nie są rozwijane, dopóki rdzeń nie jest gotowy. Rdzeń nie zależy od piaskownicy. |

Poza rozmową istnieją polecenia dla skryptów (`comes fact`, `comes ask`, `comes graph`, `comes handoff`, `comes models` i inne); listę pokazuje `comes --help`.

Decyzje architektoniczne są w [DECISIONS.md](DECISIONS.md), historia projektu w [CONVERSATION_CHRONICLE_AND_HANDOFF.md](CONVERSATION_CHRONICLE_AND_HANDOFF.md), wizja i notatki w [docs/](docs/).

## Czego jeszcze nie ma

- Strumieniowania odpowiedzi Claude.
- Rozmowy przez demona (`comes serve`); rozmowa działa tylko w jednym procesie.
- Edycji szkicu w środku linii (kursor jest zawsze na końcu).
- Cichego zapisywania faktów w tle; fakty zapisuje model, gdy uzna to za potrzebne.
- Dostawców innych niż Ollama, Anthropic i Gemini.
- ToolForge (tworzenie własnych narzędzi) i pracy w piaskownicy.
- Instalatora: binarkę trzeba zbudować samemu.
