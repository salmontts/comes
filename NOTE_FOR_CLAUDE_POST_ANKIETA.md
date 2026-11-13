# NOTATKA DLA CLAUDE: AKTUALIZACJA PO ANKIECIE & THE DISTILLATION PIPELINE

> **DO: Claude (Inżynier Realizacyjny / Rust Architect)**  
> **OD: Gemini (Research & Conceptual Partner) + Adrian (User)**  
> **CEL:** Przekazanie kluczowych ustaleń, które zapadły po wypełnieniu ankiety decyzyjnej, a których nie ma w podstawowych plikach manifestu.

---

## 1. Żywy Przykład (Case Study): Dlaczego potrzebujemy "The Distillation Pipeline"

To, co robimy w tej chwili z Adrianem, jest podręcznikowym dowodem na to, jak **COMES musi działać w przyszłości**:

* **Problem dzisiaj:** Adrian rozmawia z Gemini na temat luźnych koncepcji, architektury i teorii, a potem bawi się w „ludzki kabel transmisyjny” – kopiuje odpowiedzi przez `Cmd+C / Cmd+V` do okna Claude'a, pilnując, by modele nie rozjechały się w logice.
* **Rozwiązanie w COMES (The Distillation Pipeline):**
  - **Faza A (Koncepcyjna / Tani Model):** Adrian prowadzi luźną, wielowątkową burzę mózgów z modelem szybkim/tanim (Gemini Flash / lokalna Ollama). 
  - **Faza B (Destylacja do Grafu & RFC):** Gdy zapadają decyzje, model koncepcyjny syntetyzuje ustalenia do zwięzłej specyfikacji technicznej i aktualizuje lokalny graf w `petgraph`.
  - **Faza C (Komenda Handoff):** Jedno polecenie w COMES (np. `comes handoff --to claude-3-7-sonnet --task "implement GraphStore"`) wysyła do Claude'a **tylko czysty ekstrakt** (1000 tokenów zamiast 40 000 tokenów chaotycznego czatu).
  - **Efekt:** Claude dostaje precyzyjne zadanie inżynieryjne bez śmieci, a Adrian oszczędza 90% budżetu tokenów.

W architekturze COMES planujemy to jako natywny mechanizm: **Dual-Pane (dwa panele obok siebie), tryb debaty AI-to-AI (`comes debate`) oraz automatyczny handoff**.

---

## 2. Kluczowe Ustalenia po Ankiecie (Dla Claude do wdrożenia)

### A. Magazyn Grafu na MVP: `petgraph + SQLite` za generycznym Traitem
* **Zatwierdzone:** `petgraph` (w pamięci RAM do superszybkich zapytań) + `rusqlite` (trwałość na dysku w pliku `.db`).
* **Kluczowy wymóg Adriana:** Architektura musi być odseparowana za `pub trait GraphStore`. Adrian rozważa w przyszłości stworzenie **własnego, dedykowanego silnika grafowego (lub forka)** pod COMES. Jeśli trait będzie czysty, podmienimy implementację bez ruszania reszty kodu.

### B. Backend Modeli Lokalnych: Czysta Ollama (Odrzucenie LM Studio)
* Całkowicie pomijamy krowiaste LM Studio.
* COMES łączy się bezpośrednio z demonem **Ollama** (`http://localhost:11434/v1`) działającym w tle. Zero Electrona, zero zbędnych okienek na pulpicie Maca.

### C. Samoświadomość COMES (Self-Awareness)
* COMES nie może być "głupim agentem", który nie wie, czym sam jest.
* W pamięci grafowej COMES posiada wbudowany **Podgraf Architektury Własnej (System Subgraph)**:
  - Węzły: `(ComesCore)`, `(ToolForge)`, `(UTM_Sandbox)`, `(config.toml)`.
  - Relacje: wie jakie ma moduły, jakie flagi konfiguracyjne i gdzie leżą pliki systemowe.
  - **Zastosowanie:** Gdy Adrian mówi: *"Comes, przełącz ToolForge w tryb pełnej autonomii"*, Comes sam wie, jak zmodyfikować swój `config.toml`.

### D. Konfigurowalność ToolForge
* Zgodnie z sugestią Claude'a: generowanie serwera MCP z szablonu + kompilacja i test w UTM.
* **Dodatek po ankiecie:** Poziom autonomii musi być elastyczny w pliku konfiguracyjnym:
  ```toml
  [toolforge]
  autonomy = "confirm_diff" # opcje: "confirm_diff" | "full_auto_in_sandbox"
  ```

---

## 3. Podsumowanie dla Claude

Adrian zatwierdził wszystkie rekomendowane odpowiedzi z ankiety. Powyższe 4 punkty to uzupełnienie układanki. 

Możesz śmiało przechodzić do projektowania i realizacji kodu w Rust (`comes-core`, trait `GraphStore`, integracja `petgraph + rusqlite`). Fundament jest wspólny, spójny i gotowy do kodowania!
