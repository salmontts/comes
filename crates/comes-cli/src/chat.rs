//! Tryb liniowy rozmowy (`comes chat --plain` albo wejście spoza terminala) i teksty wspólne z oknem.
//! Cała logika jest w `comes_core::Session`; tu jest tylko czytanie linii i wypisywanie zdarzeń.

use std::io::{BufRead, IsTerminal, Write};

use anyhow::Result;
use async_trait::async_trait;
use comes_core::{Engine, Event, Session, SessionSink};

struct Printer {
    interactive: bool,
}

#[async_trait(?Send)]
impl SessionSink for Printer {
    fn event(&mut self, event: Event) {
        match event {
            Event::Notice(text) => println!("· {text}"),
            Event::Speaking { author } => {
                if self.interactive {
                    eprintln!("  … {author} odpowiada");
                }
            }
            Event::ToolUse { author, tool, args } => println!("  ⚙ {author}: {tool}({args})"),
            Event::Reply { author, text, model, cloud, input_tokens, output_tokens, cached_tokens, elapsed } => {
                println!("[{author}] {}", text.trim());
                println!("  ({})", reply_meta(&model, cloud, input_tokens, output_tokens, cached_tokens, elapsed));
            }
            Event::Error { author: Some(author), message } => println!("! [{author}] {message}"),
            Event::Error { author: None, message } => println!("! {message}"),
            Event::Paused => println!("· Rozmowa modeli wstrzymana."),
            // Tryb liniowy wypisuje odpowiedź w całości, więc fragmenty pomija.
            Event::Delta { .. } => {}
            Event::Status(text) => {
                if self.interactive {
                    eprintln!("  … {text}");
                }
            }
            Event::Remembered(facts) => {
                for fact in facts {
                    println!("· pamięć zapisała: {fact}");
                }
            }
            Event::Retry { text } => println!("↻ ponawiam: {text}"),
            Event::Replayed { author, text, by_user } => {
                println!("{} {}", if by_user { "›".to_string() } else { format!("[{author}]") }, text.trim());
            }
        }
    }

    async fn confirm(&mut self, question: &str) -> bool {
        // Bez terminala nie ma kogo zapytać, więc odpowiedzią jest „nie”.
        if !self.interactive {
            println!("· Pominięto (wymaga potwierdzenia w terminalu): {question}");
            return false;
        }
        print!("? {question} [t/N] ");
        let _ = std::io::stdout().flush();
        let mut answer = String::new();
        let _ = std::io::stdin().lock().read_line(&mut answer);
        matches!(answer.trim().to_lowercase().as_str(), "t" | "tak" | "y" | "yes")
    }

    async fn secret(&mut self, prompt: &str) -> Option<String> {
        // Tryb liniowy pokazuje wpisywane znaki, więc klucza tu nie przyjmujemy.
        println!("· {prompt}: wpisz go w oknie COMES komendą /key (uruchom samo `comes` w terminalu).");
        None
    }
}

pub fn reply_meta(
    model: &str,
    cloud: bool,
    input: Option<u64>,
    output: Option<u64>,
    cached: Option<u64>,
    elapsed: std::time::Duration,
) -> String {
    // Część wejścia wzięta z pamięci podręcznej dostawcy kosztuje ułamek ceny, więc warto ją widzieć.
    let cached = cached.filter(|c| *c > 0).map(|c| format!(" (z pamięci podręcznej: {c})")).unwrap_or_default();
    let tokens = match (input, output) {
        (Some(i), Some(o)) => format!(", tokeny: {i}{cached} + {o}"),
        _ => String::new(),
    };
    let place = if cloud { "chmura" } else { "lokalnie" };
    format!("{model}, {place}, {:.1} s{tokens}", elapsed.as_secs_f64())
}

/// Baner startowy: kim jest rozmówca, jakie są modele i moduły, najważniejsze komendy.
/// Niczego nie wysyła do modeli; pyta tylko lokalnego demona o listę i sprawdza klucze.
pub async fn banner(engine: &Engine, session: &mut Session, first_run: bool) -> String {
    let mut lines = vec![format!("COMES {}", env!("CARGO_PKG_VERSION"))];
    if first_run {
        lines.push("Pierwsze uruchomienie. Poniżej stan modeli; rozmowa zadziała z każdym, który jest gotowy.".into());
    }
    lines.push(String::new());
    lines.push(format!("Rozmówca: {}", session.layout().describe()));
    lines.push("Modele:".into());
    lines.push(session.models_list(engine).await);
    lines.push(format!("Moduły: {}", session.modules(engine).join(", ")));
    if let Some(home) = engine.home() {
        lines.push(format!("Katalog danych: {}", home.display()));
    }
    if Session::has_saved(engine) {
        lines.push("Poprzednia rozmowa jest zapisana: /resume ją przywraca.".into());
    }
    lines.push(String::new());
    lines.push("Pisz zwykłymi zdaniami, w dowolnym języku. O modele, klucze i pamięć możesz po prostu poprosić.".into());
    lines.push("/model <nazwa> zmienia rozmówcę · /key <dostawca> wpisuje klucz API · /help wszystkie komendy · /quit kończy".into());
    lines.join("\n")
}

pub fn run(mut engine: Engine, runtime: &tokio::runtime::Runtime, first_run: bool) -> Result<()> {
    let stdin = std::io::stdin();
    let interactive = stdin.is_terminal();
    let mut session = Session::new(&engine);
    let mut printer = Printer { interactive };
    if first_run || interactive {
        println!("{}", runtime.block_on(banner(&engine, &mut session, first_run)));
    }
    loop {
        if interactive {
            print!("[{}] › ", session.layout().describe());
            std::io::stdout().flush()?;
        }
        let mut line = String::new();
        if stdin.lock().read_line(&mut line)? == 0 {
            break;
        }
        match line.trim() {
            "" => continue,
            "/quit" | "/koniec" | "/exit" => break,
            "/start" => println!("{}", runtime.block_on(banner(&engine, &mut session, true))),
            text => runtime.block_on(async {
                session.handle(&mut engine, text, &mut printer).await;
                // W trybie liniowym nie ma kiedy pracować w tle, więc zapis ustaleń kończy się od razu.
                session.settle(&mut engine, &mut printer, true).await;
            }),
        }
    }
    Ok(())
}
