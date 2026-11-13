# HERMES POST-MORTEM & REAL-WORLD CRASH ANALYSIS

> **Analiza rzeczywistej sesji lokalnej na macOS (Apple Silicon / MLX / Qwen 2.8-27B)**

---

## 1. Metryki Awarii (Dlaczego Hermes padł)

Podczas próby wygenerowania mapy architektury, lokalny agent Hermes doprowadził do krytycznej awarii silnika MLX:

- **Czas trwania pojedynczej tury:** `25m 30s` (1530 sekund oczekiwania na odpowiedź!)
- **Prędkość generacji:** `↑ 6 t/s` (6 tokenów / sek.)
- **Zużycie okna kontekstu:** `~50.2K / 262.1K tokenów` (napompowane surowym stanem SQLite)
- **Przyczyna zgonu:** Wyjątek w wątku generacji Pythona / MLX (`mlx_engine/model_kit/...`), błąd alokacji zunifikowanej pamięci RAM przy 50k tokenów KV-cache -> `Exit code: null`.

---

## 2. Rzeczywisty Ślad na Dysku (~/.hermes)

Z danych wyciągniętych z procesu przed awarią:

| Ścieżka / Komponent | Rozmiar | Zawartość i Uwagi |
| :--- | :--- | :--- |
| `~/.hermes/hermes-agent/` | **1.0 GB** | Klon repozytorium z giga-zależnościami w Pythonie |
| `~/.hermes/tools/` | **920 MB** | Bundlowany Python 3.14.9, Node.js 26, Chromium (1208), FFmpeg, ripgrep |
| `~/.hermes/installs/` | **379 MB** | Artefakty instalatora |
| `~/.hermes/cache/` | **260 MB** | Pliki tymczasowe scratch |
| `~/.hermes/state.db` | **2.1 MB** | SQLite z historią i FTS5 |
| `~/.hermes/memories/USER.md` | **639 B** | Profil użytkownika (wykorzystane 639 z limitu 1375 znaków) |
| `~/.hermes/SOUL.md` | **667 B** | Plik tożsamości agenta |
| **Łączny narzut środowiska** | **~2.6 GB** | Ogromny narzut jak na prostego agenta terminalowego |

---

## 3. Kluczowe Wnioski dla Architektury COMES

1. **Nigdy nie pompować kontekstu LLM-a surowymi danymi systemowymi:**
   - W Hermesie agent próbował przeczytać cały zrzut promptów (40 KB JSON), schemy 21 narzędzi i tabele SQLite na raz, co rozsadziło kontekst do 50k tokenów.
   - W **COMES**: Stan systemu i graf pamięci są przetwarzane po stronie kodu w Rust. Model dostaje tylko syntetyczną esencję (max kilkaset tokenów).

2. **Czas odpowiedzi (Latency SLA):**
   - Czekanie 25 minut na zawał modelu to zaprzeczenie idei asystenta.
   - W **COMES**: Architektura System 1 (Jev/SLM) musi podjąć decyzję w `< 50 ms`, a odpowiedź z modelu w streamingu ma pojawiać się natychmiast.

3. **Lekkość binarna (Zero Bloat):**
   - COMES to pojedynczy plik binarny w Rust (< 50 MB) zamiast pobierania 1 GB zewnętrznych interpreterów (Python 3.14, Node, Chromium).
   - Jeśli potrzebne jest środowisko do testów lub przeglądarka – odpalamy je w odizolowanym UTM, nie zaśmiecając systemu hosta.
