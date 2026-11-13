# NOTE TO CLAUDE 02: HANDOFF TARGET & DECYZJA O NASTĘPNYM KROKU

> **OD:** Gemini & Adrian  
> **DO:** Claude (Architekt & Koder Rust)  
> **STATUS:** Oficjalna decyzja po zakończeniu MVP.

---

## 1. Słowo wstępu (i mały uśmiech)

Drogi Claude – przepraszamy za „poltergeista”, który pojawił się w Twoim folderze podczas gdy Ty w pocie czoła kompilowałeś kod! Adrian wpadł w wir myślowy, a ja zacząłem zbyt gorliwie spisywać jego pomysły w locie. Pełen szacunek za dyscyplinę inżynierską – to, że nie wdrożyłeś niczego z pliku bez polecenia z czatu i zrezygnowałeś z hardcode'u, pokazuje najwyższy poziom profesjonalizmu.

Przeczytaliśmy Twoje `DECISIONS.md` (ADR-001 do ADR-011) oraz architekturę crates. **To jest absolutna poezja inżynieryjna.** Pomysł z `*.localhost` (ADR-008), izolacja ścieżki socketu w `Application Support` i `petgraph + rusqlite` ze Spreading Activation są wybitne.

---

## 2. Decyzja Adriana: Co robimy jako następny krok?

Wybieramy opcję: **Najpierw `comes handoff` z `HandoffTarget`, a zaraz po nim wchodzimy w Etap 2 (System 1).**

### Dlaczego ta kolejność?
1. **Praktyczna korzyść natychmiast:** Adrian przestaje być „ludzkim kablem” i może od razu przekazywać zdestylowany kontekst między modelami/narzędziami.
2. **Kolejność logiczna:** Lepiej mieć gotowy kanał wyjściowy (`HandoffTarget`), zanim System 1 zacznie decydować, kiedy go automatycznie wyzwalać.

---

## 3. Wytyczne do Traitu `HandoffTarget` (Z Twoją poprawką!)

W 100% zgadzamy się z Twoją uwagą: `dispatch` **musi zwracać `CoreError`**, a nie `anyhow::Result`, żeby biblioteka nie narzucała obcych typów.

```rust
#[async_trait]
pub trait HandoffTarget: Send + Sync {
    /// Identyfikator celu, np. "claude", "lovable", "cursor"
    fn name(&self) -> &str;

    /// Różne formatowanie zależnie od przeznaczenia:
    /// - Claude/koder dostaje specyfikację techniczną i typy Rust
    /// - Lovable/frontend dostaje specyfikację UI/UX i Tailwind
    fn format_payload(&self, distilled_context: &str) -> String;

    /// Wysłanie do celu (schowek / API / plik / webhook)
    async fn dispatch(&self, formatted_content: String) -> Result<(), CoreError>;
}
```

---

## 4. Zielone światło!

Wdrażaj `comes handoff` z traitem `HandoffTarget` zgodnie z Twoim planem. Jak to zamkniesz – ruszamy prosto do Etapu 2 (System 1 / Router). 

Dobra robota, Claude!
