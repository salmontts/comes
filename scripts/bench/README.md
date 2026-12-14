# Benchmark: COMES vs Hermes

Powtarzalny pomiar tokenów i czasu dla obu agentów na **tym samym lokalnym modelu** i tych samych zadaniach.

```sh
./run.sh --selftest                                   # proxy na udawanym serwerze, bez modelu (sekundy)
./run.sh --upstream http://127.0.0.1:1234/v1 --model qwen/qwen3.8-27b            # LM Studio
./run.sh --upstream http://127.0.0.1:11434/v1 --model qwen3.8 --hermes-provider custom   # Ollama
./run.sh --agents comes --repeat 5                    # tylko jeden agent
```

Wyniki trafiają do `results/`: `runs-*.jsonl` (każde zapytanie do modelu osobno) i `report-*.md` (tabela median).

## Jak mierzy

Między agentem a serwerem modelu stoi przezroczyste proxy zgodne z OpenAI (`bench.py`, sam stdlib). Dla każdego
`/chat/completions` zapisuje: rozmiar zapytania, liczbę wiadomości, długość promptu systemowego, liczbę i rozmiar
schematów narzędzi, `prompt_tokens`/`completion_tokens` z pola `usage` serwera, czas do pierwszego bajtu i czas całości.
Mierzymy więc to, co agent naprawdę wysyła, a nie to, co o sobie raportuje.

Kolumny raportu:
- **prompt 1. zapytania**: stały narzut agenta (prompt systemowy + narzędzia + pamięć) przy pierwszym wywołaniu,
- **prompt suma**: wszystkie tokeny wejścia w turze (COMES robi kilka zapytań: router, odpowiedź, pamięć w tle),
- **prompt szczyt**: największe pojedyncze okno kontekstu, czyli to, co zabiło MLX w `docs/HERMES_POSTMORTEM.md`,
- **~tok suma**: szacunek bajty/4, gdy serwer nie zwraca `usage`.

## Izolacja

Prawdziwe dane nie są ruszane:
- COMES dostaje `results/work/comes-home`: kopię `config.toml` z dopisanym `[models.bench]` (wskazuje na proxy)
  i migawkę `graph.db` zrobioną przez backup SQLite (bezpieczne przy działającym demonie).
- Hermes dostaje `results/work/hermes-home` jako `HERMES_HOME`: kopię małych plików (config, pamięć, skille,
  `state.db` przez backup), a `hermes-agent/`, `tools/` i `installs/` jako dowiązania (sam kod, ~2.3 GB).
  W kopii `config.yaml` podmieniony jest pierwszy `base_url`.
- `hermes -z` zostawia w tle bramkę; skrypt zatrzymuje tylko tę z własnego `HERMES_HOME` (`pkill -f <ścieżka>`).

## Uczciwość porównania

- Oba agenty dostają ten sam model i te same zadania z `tasks.txt`. Zadania są bez skutków ubocznych, bo Hermes
  biegnie z `--yolo` (tryb `-z` nie ma kogo pytać o zgodę).
- COMES biegnie przez `comes chat --plain` (pełna pętla z narzędziami i pamięcią), Hermes przez `hermes -z`.
- Pierwszy przebieg Hermesa stawia bramkę (zimny start), kolejne trafiają na ciepłą. COMES za każdym razem startuje
  od zera we własnym procesie. Dlatego domyślnie `--repeat 3` i raport podaje mediany.
- Na udawanym serwerze tokeny to bajty/4, nie prawdziwy tokenizer. Wnioski wyciągamy tylko z przebiegu na prawdziwym modelu.
