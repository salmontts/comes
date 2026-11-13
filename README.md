# COMES

Lokalny orkiestrator modeli AI z pamięcią grafową, pisany w Rust. Trwałą pamięcią jest graf: model dostaje wycinek dobrany do pytania i ograniczony budżetem tokenów, a z bieżącej rozmowy tylko kilka ostatnich wypowiedzi.

Stan: **Etap 2 (System 1 i router), gniazdo IPC, sterownik piaskownicy UTM i rozmowa wielomodelowa w oknie terminala**. Piaskownica startuje i zatrzymuje prawdziwą maszynę, ale nie wykonała jeszcze w żadnej polecenia (brak gościa z agentem). Założenia są w [COMES_FULL_SPECTRUM.md](COMES_FULL_SPECTRUM.md), decyzje w [DECISIONS.md](DECISIONS.md).

## Budowanie

```bash
cargo build --release
cargo test --workspace
```

Binarka: `target/release/comes`.

## Użycie

```bash
comes                                               # okno rozmowy; /pomoc pokazuje polecenia, /koniec kończy
comes init                                          # rozmowa z przeglądem: które modele są gotowe, co wpisać
comes chat --plain                                  # rozmowa w trybie liniowym, bez okna
comes fact Adrian prefers Rust --object-kind Tech   # zapis faktu jako trójki
comes remember "Lokalnie używam Ollamy."            # model sam wyciąga fakty z tekstu
comes ask "Jakiego narzędzia używam lokalnie?"      # pytanie; kontekstem jest tylko graf
comes ask "..." --model claude --show-context       # inny model, z podglądem kontekstu
comes context "..."                                 # co trafiłoby do modelu (nic nie wysyła)
comes graph [--space project|user|system]           # zawartość grafu
comes handoff --to claude --task "Dodaj eksport do Obsidiana"   # zadanie + fakty z grafu do schowka
comes handoff --to stdout --task "..." --dry-run    # podgląd bez wysyłania
comes targets                                       # cele handoffu
comes do "Zapamiętaj, że lokalnie używam Ollamy"    # zwykłe zdanie; router decyduje, co z nim zrobić
comes route "Zaprojektuj eksport dla COMES"         # sama decyzja routera, z warstwami i czasami
comes bench                                         # pomiar czasu decyzji (p50, p95)
comes serve                                         # rdzeń jako demon; nakładki łączą się przez gniazdo
comes status                                        # stan rdzenia i czy działa demon
comes surfaces                                      # nakładki podłączone do demona
comes call memory.context '{"query":"Co lubię?"}'   # dowolna metoda rdzenia, surowy JSON
comes sandbox status                                # maszyny w UTM i stan piaskownicy
comes sandbox start                                 # start w trybie jednorazowym, czeka na agenta gościa
comes sandbox exec -- uname -a                      # polecenie w maszynie; kod wyjścia wraca do powłoki
comes sandbox stop                                  # zatrzymanie; zmiany z sesji przepadają
comes forget Rust                                   # usunięcie węzła z krawędziami
comes models                                        # skonfigurowane modele
comes path                                          # katalog danych
```

## Dane i konfiguracja

Katalog danych to `$COMES_HOME`, a domyślnie `~/.comes` (uprawnienia `0700`). Jeśli istnieje wcześniejszy katalog `~/Library/Application Support/comes`, a `~/.comes` jeszcze nie, używany jest ten wcześniejszy.

| Plik | Zawartość |
| :--- | :--- |
| `config.toml` | Modele, limity kontekstu, nazwa użytkownika. Tworzony przy pierwszym uruchomieniu. |
| `graph.db` | Graf w SQLite. |
| `.env` | Klucze API wpisane w oknie (`NAZWA=wartość`, uprawnienia `0600`). |
| `identity.md` | Opcjonalnie: Twój opis tego, jaki COMES ma być. |
| `outbound.log` | Każde zapytanie wysłane do modelu: alias, model, czy chmura, treść i kontekst. |

Cele handoffu to sekcje `[handoff.<nazwa>]`: `kind` (`clipboard`, `file`, `stdout`) mówi, dokąd trafia treść, a `profile` (`code`, `ui`, `plain`), jak ją opakować. Nowy rodzaj celu to implementacja traitu `HandoffTarget` z `comes-core`.

Modele wskazuje się aliasami z `[models.<alias>]`. Domyślny `local` używa demona Ollama (`ollama serve`). Modele chmurowe czytają klucz ze zmiennej środowiskowej (`ANTHROPIC_API_KEY`, `GEMINI_API_KEY`) albo z pliku `.env` w katalogu danych.

## Struktura

| Crate | Rola |
| :--- | :--- |
| `comes-graph` | Trait `GraphStore`, implementacja `petgraph` + SQLite, rozchodzenie się aktywacji, render kontekstu. |
| `comes-llm` | Trait `LlmProvider` i adaptery: Anthropic, Gemini, Ollama. Wywołania narzędzi w formacie każdego dostawcy. |
| `comes-system1` | Trait `Decider`, warstwa reguł, klient modelu decyzyjnego, kaskada, pomiar opóźnień. Nie zależy od reszty. |
| `comes-core` | Silnik: konfiguracja, budowanie kontekstu, zapytania, ekstrakcja faktów, handoff (`HandoffTarget`), sesja rozmowy z pętlą narzędzi (`Session`), moduły (`Module`, `MemoryModule`), router dla `comes do`, podgraf `system`. |
| `comes-sandbox` | Trait `Sandbox` i sterownik maszyny UTM przez `utmctl`. Nie zależy od reszty. |
| `comes-ipc` | Szyna dla nakładek: metody rdzenia (`api::dispatch`), demon na gnieździe Unix, klient. |
| `comes-cli` | Polecenie `comes`, okno rozmowy (`ratatui`) i tryb liniowy. Jest nakładką: woła metody rdzenia przez gniazdo albo, bez demona, we własnym procesie. |

## Rozmowa

`comes` bez argumentów otwiera okno rozmowy. Model, z którym rozmawiasz, jest samym COMES: w wiadomości systemowej dostaje swoją tożsamość, listę modeli ze stanem gotowości, instrukcje wpiętych modułów oraz narzędzia. Zdania użytkownika nie są nigdzie zgadywane po słowach kluczowych; model sam decyduje, czy użyć narzędzia, i może to robić w pętli (do 8 rund na wypowiedź).

| Narzędzia | Co robią |
| :--- | :--- |
| `models_list`, `models_switch`, `models_alias`, `models_set_default` | Modele: stan, zmiana rozmówcy (rozmowa zostaje), ksywka, model domyślny. |
| `models_configure` | Dodaje model do `config.toml` i otwiera zamaskowane pole na klucz API. |
| `window_new`, `window_split`, `window_group`, `window_single` | Nowa rozmowa, drugie okno, grupa modeli. |
| `memory_search`, `memory_expand`, `memory_save`, `memory_forget` | Moduł pamięci (graf). |
| `modules_list` | Wpięte moduły. |

To samo jest dostępne jako jawne komendy: `/model`, `/models`, `/new`, `/key`, `/alias`, `/default`, `/split`, `/talk`, `/next`, `/group`, `/single`, `/memory`, `/modules`, `/handoff`, a w oknie także `/copy`, `/clear`, `/start`, `/quit`. Wpisanie `/` otwiera podpowiedzi, Tab uzupełnia komendę i nazwę modelu. `@nazwa treść` kieruje wiadomość do jednego modelu z grupy lub okna.

Zasady bezpieczeństwa:
- **Klucz API** wpisuje się tylko w zamaskowanym polu okna (`/key <dostawca>` albo gdy model wywoła `models_configure`). Trafia do pliku `.env` w katalogu danych (uprawnienia `0600`). Nie przechodzi przez rozmowę, nie trafia do `config.toml` ani do `outbound.log`. Zmienna środowiskowa o tej samej nazwie ma pierwszeństwo przed plikiem.
- **Dodanie modelu chmurowego i usunięcie z pamięci** wymagają potwierdzenia jednym klawiszem. W trybie liniowym bez terminala odpowiedzią jest „nie”.

Własny opis tego, jaki COMES ma być, możesz zapisać w pliku `identity.md` w katalogu danych; jest doklejany do wiadomości systemowej.

W oknie: Enter wysyła, Esc przerywa odpowiedź (albo czyści szkic), strzałki w górę i w dół przywołują wysłane wiadomości, PgUp/PgDn przewija, Ctrl+C lub `/quit` kończy. Gdy modele rozmawiają ze sobą, a Ty zaczniesz pisać, czekają z kolejną turą.

Ograniczenia: odpowiedź pojawia się w całości, bez strumieniowania. Wiadomość systemowa z narzędziami ma około 2400 tokenów, więc lokalny model potrzebuje na odpowiedź 12–25 s. Wyników narzędzi model nie pamięta w kolejnych wypowiedziach, pamięta tylko własne odpowiedzi. Wyszukiwanie w pamięci nadal dopasowuje początki słów (FTS5 jeszcze nie ma). Szkic edytuje się tylko od końca. Rozmowa nie działa, gdy uruchomiony jest `comes serve`. Narzędzia w adapterach Anthropic i Gemini są sprawdzone tylko na atrapach.

## Jak powstaje kontekst

1. Słowa pytania są dopasowywane do nazw węzłów (z tolerancją odmiany). Węzeł użytkownika startuje zawsze.
2. Aktywacja rozchodzi się po krawędziach w obu kierunkach. Na każdym skoku jest mnożona przez `waga × 0.5`. Odcięcie: próg 0.1, `max_hops`, `max_nodes`.
3. Fakty są wypisywane od najistotniejszych, dopóki mieszczą się w `context.max_tokens`.
4. Węzły z przestrzeni `system` (opis samego COMES) wchodzą do kontekstu tylko wtedy, gdy pytanie zawiera dokładnie ich nazwę.

## Gniazdo i nakładki

`comes serve` wystawia rdzeń na gnieździe `comes.sock` w katalogu danych (uprawnienia `0600`). Protokół to JSON-RPC 2.0, jedna wiadomość na linię, więc nakładkę da się napisać w dowolnym języku:

```python
import socket, json
s = socket.socket(socket.AF_UNIX); s.connect(path); f = s.makefile("rw")
f.write(json.dumps({"jsonrpc": "2.0", "id": 1, "method": "surface.register",
                    "params": {"name": "ide", "tools": []}}) + "\n"); f.flush()
print(f.readline())
```

- Pierwszym wywołaniem musi być `surface.register { name, instructions, tools[] }`. Odpowiedź zawiera listę metod.
- Metody: `core.status`, `memory.fact`, `memory.remember`, `memory.forget`, `memory.context`, `memory.graph`, `router.route`, `session.ask`, `session.do`, `handoff.send`, `handoff.targets`, `models.list`, `surface.list`.
- Rozłączenie wyrejestrowuje nakładkę i jej narzędzia.
- Nie ma metody zmieniającej konfigurację (ADR-010).
- Gdy demon działa, polecenia `comes` idą przez niego. Dzięki temu graf ma zawsze jednego właściciela.

Ograniczenia: zapytania do silnika są obsługiwane po kolei, więc długa odpowiedź modelu wstrzymuje inne nakładki. Narzędzia nakładek są rejestrowane, ale model ich jeszcze nie woła. Nie ma strumieniowania (`session.delta`). Ścieżka gniazda może mieć najwyżej 103 bajty.

## Piaskownica (UTM)

Piaskownica to maszyna wirtualna z UTM wskazana w `sandbox.vm`. Bez tego wpisu polecenia `comes sandbox` odmawiają działania.

- Maszyna jest uruchamiana z `--disposable`, więc UTM nie zapisuje zmian na jej dysku.
- COMES wykonuje polecenia tylko w maszynie, którą sam tak uruchomił (zapisuje to w pliku `sandbox.session`). Maszyny włączonej przez Ciebie nie dotyka i jej nie zatrzymuje.
- Po starcie czeka, aż agent gościa zacznie odpowiadać (`boot_timeout_s`). Jeśli się nie doczeka, zatrzymuje maszynę.
- W gościu musi działać agent: QEMU guest agent albo narzędzia gościa UTM. Bez niego `utmctl exec` nie działa.

Stan weryfikacji na prawdziwym UTM 5.0.8 (maszyna z Windows, bez agenta gościa):

- Sprawdzone: `list`, `status`, start z `--disposable` (proces maszyny ma flagę `-snapshot`), wykrycie braku agenta, automatyczne zatrzymanie, `stop`.
- Nie sprawdzone: udany `exec` i przesyłanie plików. Wymagają gościa z działającym agentem, więc nadal nie wiadomo, czy `utmctl exec` przekazuje kod wyjścia polecenia.

Dwie rzeczy wyszły dopiero w próbie na żywo. `utmctl` zgłasza własne błędy na stderr z kodem wyjścia 0, więc sterownik rozpoznaje je po treści (`Error from event:`). Flaga `--hide` kończy się błędem uprawnień, więc start jej nie używa i okno UTM może się pojawić.

## Router (System 1)

`comes do` odpowiada na trzy pytania zamknięte, zanim ruszy duży model:

| Pytanie | Odpowiedzi | Skutek |
| :--- | :--- | :--- |
| `intent` | `ask`, `remember`, `forget`, `handoff` | Które polecenie wykonać. |
| `memory` | `graph`, `none` | Czy dołączyć wycinek grafu. |
| `depth` | `fast`, `deep` | Który alias z `[router]` dostaje zapytanie. |

Warstwy są pytane po kolei i każda dostaje tylko to, czego poprzednie nie rozstrzygnęły z pewnością co najmniej `system1.confidence`:

1. **Reguły** w Rust: słowa kluczowe na początku zdania, znak zapytania, powitania, rachunki, długość wejścia.
2. **Graf**: jeśli zdanie trafia w nazwę węzła, pamięć jest potrzebna.
3. **Model decyzyjny** przez HTTP, tylko gdy ustawisz `system1.base_url`. Kontrakt: `POST {base_url}/decisions` w kształcie TypeSafe Jev.

Awaria lub przekroczenie `timeout_ms` w warstwie 3 nie blokuje: zostaje odpowiedź reguł albo domyślna (`ask`, `graph`, `fast`). `forget` router tylko rozpoznaje; usunięcie wymaga jawnego `comes forget`.

## Pomiary (Apple Silicon)

- Binarka release: 9 MB (7 MB przed dodaniem okna TUI).
- Szczytowe zużycie pamięci przy `comes context`: około 9 MB.
- Pytanie do lokalnego `qwen3.8`: 190–530 tokenów wejściowych, 4–9 s.
- Rozmowa na lokalnym `qwen3.8`: 2–16 s na odpowiedź, 170–540 tokenów wejściowych (rośnie z oknem rozmowy).
- Decyzja routera na samych regułach (`comes bench`): p95 0,009 ms przy 18 węzłach i 0,93 ms przy 5000 węzłów (koszt to liniowe przeszukanie nazw węzłów).
- Ta sama decyzja przez gniazdo, z CLI do demona i z powrotem: p95 0,04 ms.
- Narzut klienta HTTP na atrapie serwera decyzyjnego: p95 0,19 ms. To nie jest pomiar modelu: żaden lokalny runtime decyzyjny nie był zainstalowany.

## Czego jeszcze nie ma

Strumieniowanie odpowiedzi, rozmowa przez demona, pokaz porównawczy z innymi narzędziami, pomiar prawdziwego modelu decyzyjnego (wymaga instalacji lokalnego runtime'u), ToolForge, wykonanie polecenia w piaskownicy (wymaga maszyny z agentem gościa), nakładki inne niż CLI, wołanie narzędzi nakładek przez model, streaming odpowiedzi, cele handoffu wysyłające przez API lub webhook. Adaptery Anthropic i Gemini są przetestowane na atrapie serwera, nie na prawdziwym API.
