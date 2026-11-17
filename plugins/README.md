# Wtyczki COMES

Ten katalog działa jak `mods/` w grze: każdy podkatalog z plikiem `plugin.toml` to jedna wtyczka.

Trzy wtyczki z tego katalogu są wkompilowane w program i przy pierwszym uruchomieniu ich manifesty
trafiają do `plugins/` w katalogu danych COMES (domyślnie `~/.comes/plugins/`). To tamten katalog
COMES skanuje przy starcie i po `/plugins reload`.

## Wtyczka wbudowana

```toml
name = "memory"
kind = "builtin"
enabled = true
```

Kod jest częścią programu; manifest ją włącza, wyłącza i konfiguruje (`[config]`).

## Wtyczka zewnętrzna

Dowolny program: skrypt albo binarka. Wystarczy katalog `~/.comes/plugins/<nazwa>/` z manifestem:

```toml
name = "pogoda"
kind = "external"
description = "Pogoda dla podanego miasta."
instructions = "Używaj, gdy użytkownik pyta o pogodę."
load = "always"            # albo "on_demand": model włącza wtyczkę w rozmowie, gdy jej potrzebuje
command = "./run"          # względem katalogu wtyczki; można też podać program z PATH i args
args = []
timeout_s = 30

[[tools]]
name = "weather_now"
description = "Zwraca bieżącą pogodę dla miasta."
required = ["city"]
confirm = false            # true: pytaj użytkownika przed każdym wywołaniem

[tools.parameters.city]
type = "string"
description = "Nazwa miasta"
```

Gdy model wywoła narzędzie, COMES uruchamia `command` w katalogu wtyczki, podaje na standardowe
wejście JSON `{"tool": "weather_now", "arguments": {"city": "Kraków"}}` i czyta wynik ze
standardowego wyjścia. Kod wyjścia inny niż zero oznacza błąd; jego opisem jest standardowe wyjście błędów.

Przykładowy `run`:

```sh
#!/bin/sh
python3 -c 'import json,sys; r=json.load(sys.stdin); print("W", r["arguments"]["city"], "jest słonecznie.")'
```

## Wtyczka MCP

Serwer narzędzi w standardzie [Model Context Protocol](https://modelcontextprotocol.io). Manifest podaje
tylko, jak go uruchomić; listę narzędzi, ich opisy i argumenty podaje sam serwer.

```toml
name = "dokumenty"
kind = "mcp"
description = "Pliki w katalogu Dokumenty: czytanie, szukanie, zapis."
command = "npx"            # program z PATH albo ścieżka względem katalogu wtyczki (./serwer)
args = ["-y", "@modelcontextprotocol/server-filesystem@2026.7.10", "/Users/ja/Documents"]
load = "on_demand"         # domyślnie: model włącza wtyczkę, gdy jej potrzebuje
confirm = "writes"         # "writes": pytaj przed narzędziami, które serwer nie oznaczył jako tylko do odczytu
                           # "always": przed każdym; "never": nigdy
only = []                  # niepuste: model dostaje tylko te narzędzia serwera, np. ["read_file", "search_files"]
env = []                   # zmienne z .env COMES, które dostanie serwer, np. ["GITHUB_TOKEN"]
timeout_s = 30             # na jedno wywołanie narzędzia; start serwera ma 60 s
```

COMES uruchamia serwer w katalogu wtyczki przy pierwszym użyciu i trzyma go do końca rozmowy.
Rozmowa z serwerem idzie po standardowym wejściu i wyjściu (JSON-RPC, jedna wiadomość na linię).
Narzędzia trafiają do modelu pod nazwami `<wtyczka>__<narzędzie>`, np. `dokumenty__read_file`.
Gdy serwer się zawiesi albo zakończy, następne wywołanie uruchamia go od nowa.

Sekret dla serwera (np. token) wpisujesz komendą `/secret GITHUB_TOKEN`. Trafia do `.env` w katalogu
danych i przy starcie dostaje go tylko serwer, którego `env` go wymienia.

COMES używa z MCP tylko narzędzi. Nie łączy się z serwerami przez HTTP, nie obsługuje logowania OAuth,
zasobów ani promptów, a z wyniku narzędzia przekazuje modelowi tekst (obraz jest pomijany z adnotacją).

## Bezpieczeństwo

Wtyczka zewnętrzna i wtyczka MCP to kod uruchamiany z Twoimi uprawnieniami, więc nie włączają się same.
Po wrzuceniu do katalogu ma stan „wymaga zatwierdzenia”. Włączasz ją komendą `/plugins enable <nazwa>`;
gdy o włączenie prosi model, COMES pyta Cię o zgodę. Zatwierdzenie dotyczy konkretnej zawartości
katalogu: po każdej zmianie plików wtyczki trzeba ją zatwierdzić ponownie.

Proces wtyczki dostaje czyste środowisko (`PATH`, `HOME`, `LANG`, `TMPDIR`, `COMES_PLUGIN_DIR`);
kluczy API z `.env` nie widzi. Serwer MCP dostaje dodatkowo tylko zmienne wymienione w `env`.

Zatwierdzenie obejmuje pliki w katalogu wtyczki, a nie pakiet, który polecenie pobiera przy starcie
(`npx -y`, `uvx`). Bez numeru wersji (`pakiet@1.2.3`) przy kolejnym starcie może przyjść inny kod,
więc w manifeście warto podawać wersję. Opisy narzędzi pisze autor serwera i trafiają one do modelu
tak, jak je podał; włączaj serwery, którym ufasz.
