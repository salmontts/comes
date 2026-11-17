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

## Bezpieczeństwo

Wtyczka zewnętrzna to kod uruchamiany z Twoimi uprawnieniami, więc nie włącza się sama.
Po wrzuceniu do katalogu ma stan „wymaga zatwierdzenia”. Włączasz ją komendą `/plugins enable <nazwa>`;
gdy o włączenie prosi model, COMES pyta Cię o zgodę. Zatwierdzenie dotyczy konkretnej zawartości
katalogu: po każdej zmianie plików wtyczki trzeba ją zatwierdzić ponownie.

Proces wtyczki dostaje czyste środowisko (`PATH`, `HOME`, `LANG`, `TMPDIR`, `COMES_PLUGIN_DIR`);
kluczy API z `.env` nie widzi.
