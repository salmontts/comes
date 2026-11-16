//! Okno rozmowy w terminalu. Logika jest w `comes_core::Session`; tu jest stan ekranu,
//! obsługa klawiszy i rysowanie.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::Write;
use std::rc::Rc;
use std::time::{Duration, Instant};

use anyhow::Result;
use async_trait::async_trait;
use comes_core::{Engine, Event, Layout as Talk, Session, SessionSink};
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseEventKind,
};
use ratatui::crossterm::execute;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};
use ratatui::Frame;
use tokio::sync::oneshot;

use crate::chat;

const AUTHOR_COLORS: [Color; 5] = [Color::Cyan, Color::Magenta, Color::Yellow, Color::Green, Color::Blue];
const SCROLL_STEP: usize = 5;
/// O ile linii przewija jeden ruch kółka lub gładzika.
const WHEEL_STEP: usize = 2;
/// Ile podpowiedzi mieści paleta komend.
const PALETTE_ROWS: usize = 8;

/// Komendy pokazywane w palecie po wpisaniu `/`. Druga wartość mówi, czy argumentem jest model.
const COMMANDS: [(&str, bool, &str); 22] = [
    ("/model", true, "zmienia rozmówcę, rozmowa trwa dalej"),
    ("/models", false, "modele i ich stan"),
    ("/new", true, "nowa, pusta rozmowa"),
    ("/key", true, "klucz API w zamaskowanym polu"),
    ("/alias", true, "ksywka dla modelu: /alias <model> <ksywka>"),
    ("/default", true, "model przy następnym uruchomieniu"),
    ("/split", true, "drugie, niezależne okno obok"),
    ("/talk", true, "drugie okno, modele rozmawiają ze sobą"),
    ("/next", false, "kolejna runda rozmowy modeli"),
    ("/group", true, "kilka modeli w jednym oknie"),
    ("/single", false, "powrót do jednego rozmówcy"),
    ("/memory", false, "szukanie w pamięci"),
    ("/modules", false, "wpięte moduły"),
    ("/resume", false, "przywraca rozmowę: /resume, /resume list, /resume <numer>"),
    ("/retry", false, "ponawia ostatnią wiadomość po błędzie albo przerwaniu"),
    ("/plugins", false, "wtyczki: /plugins, enable|disable <nazwa>, reload"),
    ("/handoff", false, "przekazanie zadania: /handoff <cel> <zadanie>"),
    ("/copy", false, "kopiuje ostatnią odpowiedź do schowka"),
    ("/clear", false, "czyści ekran (rozmowa zostaje)"),
    ("/start", false, "baner startowy"),
    ("/help", false, "wszystkie komendy"),
    ("/quit", false, "kończy"),
];

#[derive(Clone, Debug, PartialEq)]
enum Item {
    User(String),
    Notice(String),
    Tool(String),
    Reply { author: String, text: String, meta: String },
    Error(String),
}

/// Co pętla ma zrobić po naciśnięciu klawisza.
#[derive(Debug, PartialEq)]
enum Action {
    None,
    Submit(String),
    /// Przerwij trwającą odpowiedź modelu.
    Cancel,
    Quit,
}

enum Reply {
    Confirm(oneshot::Sender<bool>),
    Secret(oneshot::Sender<Option<String>>),
}

/// Pytanie sesji do użytkownika. Dopóki jest otwarte, klawisze trafiają do niego.
struct Prompt {
    text: String,
    /// Wpisywany sekret. Nigdy nie jest rysowany ani zapisywany w historii.
    input: String,
    reply: Reply,
}

#[derive(Default)]
struct App {
    items: Vec<Item>,
    /// Niewysłany tekst użytkownika.
    draft: String,
    /// Linie wysłane w trakcie odpowiedzi modelu; czekają na swoją kolej.
    pending: VecDeque<String>,
    speaking: Option<(String, Instant)>,
    /// Odpowiedź, która właśnie napływa: autor i dotychczasowy tekst.
    streaming: Option<(String, String)>,
    /// O ile linii widok jest przewinięty w górę od końca.
    scroll: usize,
    prompt: Option<Prompt>,
    /// Wysłane linie, do przywołania strzałkami.
    sent: Vec<String>,
    recall: Option<usize>,
    /// Aliasy modeli do podpowiedzi w palecie.
    models: Vec<String>,
}

impl App {
    fn apply(&mut self, event: Event) {
        match event {
            Event::Notice(text) => self.items.push(Item::Notice(text)),
            Event::Speaking { author } => self.speaking = Some((author, Instant::now())),
            // Praca w tle (pamięć) jest pokazywana tak samo jak oczekiwanie na model.
            Event::Status(text) => self.speaking = Some((text, Instant::now())),
            Event::Remembered(facts) => {
                let lines: Vec<String> = facts.iter().map(|fact| format!("pamięć zapisała: {fact}")).collect();
                self.items.push(Item::Notice(lines.join("\n")));
            }
            Event::Retry { text } => {
                // Z ekranu znika poprzednia próba razem z błędem; pytanie zostaje raz.
                if let Some(index) = self.items.iter().rposition(|item| matches!(item, Item::User(_))) {
                    self.items.truncate(index);
                }
                self.items.push(Item::User(text));
            }
            Event::Delta { author, text } => match &mut self.streaming {
                Some((current, so_far)) if *current == author => so_far.push_str(&text),
                _ => self.streaming = Some((author, text)),
            },
            Event::Replayed { author, text, by_user: true } => {
                let _ = author;
                self.items.push(Item::User(text));
            }
            Event::Replayed { author, text, by_user: false } => {
                self.items.push(Item::Reply { author, text: text.trim().to_string(), meta: "z zapisanej rozmowy".into() });
            }
            Event::ToolUse { author, tool, args } => {
                // Tekst sprzed wywołania narzędzia nie jest jeszcze odpowiedzią.
                self.streaming = None;
                self.items.push(Item::Tool(format!("{author}: {tool}({args})")));
            }
            Event::Reply { author, text, model, cloud, input_tokens, output_tokens, elapsed } => {
                self.speaking = None;
                self.streaming = None;
                let meta = chat::reply_meta(&model, cloud, input_tokens, output_tokens, elapsed);
                self.items.push(Item::Reply { author, text: text.trim().to_string(), meta });
            }
            Event::Error { author, message } => {
                self.speaking = None;
                self.streaming = None;
                self.items.push(Item::Error(match author {
                    Some(author) => format!("[{author}] {message}"),
                    None => message,
                }));
            }
            Event::Paused => self.items.push(Item::Notice("Modele czekają, aż skończysz pisać.".into())),
        }
        self.scroll = 0;
    }

    fn is_typing(&self) -> bool {
        !self.draft.is_empty() || !self.pending.is_empty()
    }

    /// Podpowiedzi do tego, co jest w szkicu: komendy po `/`, modele po komendzie, która ich oczekuje.
    fn suggestions(&self) -> Vec<(String, String)> {
        if !self.draft.starts_with('/') {
            return Vec::new();
        }
        match self.draft.split_once(' ') {
            None => COMMANDS
                .iter()
                .filter(|(name, _, _)| name.starts_with(&self.draft) && *name != self.draft)
                .map(|(name, _, about)| (name.to_string(), about.to_string()))
                .collect(),
            Some((command, typed)) if !typed.contains(' ') => {
                let wants_model = COMMANDS.iter().any(|(name, model, _)| *name == command && *model);
                let typed = typed.to_lowercase();
                self.models
                    .iter()
                    .filter(|m| wants_model && m.starts_with(&typed) && **m != typed)
                    .map(|m| (format!("{command} {m}"), String::new()))
                    .collect()
            }
            Some(_) => Vec::new(),
        }
    }

    fn prompt_key(&mut self, key: KeyEvent) {
        let Some(mut prompt) = self.prompt.take() else { return };
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match (&prompt.reply, key.code) {
            (Reply::Confirm(_), KeyCode::Char('t' | 'T' | 'y' | 'Y')) => {
                if let Reply::Confirm(reply) = prompt.reply {
                    let _ = reply.send(true);
                }
            }
            (Reply::Confirm(_), KeyCode::Char('n' | 'N') | KeyCode::Esc) => {
                if let Reply::Confirm(reply) = prompt.reply {
                    let _ = reply.send(false);
                }
            }
            (Reply::Secret(_), KeyCode::Enter) => {
                if let Reply::Secret(reply) = prompt.reply {
                    let value = prompt.input.trim().to_string();
                    let _ = reply.send((!value.is_empty()).then_some(value));
                }
            }
            (Reply::Secret(_), KeyCode::Esc) => {
                if let Reply::Secret(reply) = prompt.reply {
                    let _ = reply.send(None);
                }
            }
            (Reply::Secret(_), KeyCode::Backspace) => {
                prompt.input.pop();
                self.prompt = Some(prompt);
            }
            (Reply::Secret(_), KeyCode::Char(c)) if !ctrl => {
                prompt.input.push(c);
                self.prompt = Some(prompt);
            }
            _ => self.prompt = Some(prompt),
        }
    }

    fn key(&mut self, key: KeyEvent, busy: bool) -> Action {
        if key.kind != KeyEventKind::Press {
            return Action::None;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if matches!(key.code, KeyCode::Char('c')) && ctrl {
            return Action::Quit;
        }
        if self.prompt.is_some() {
            self.prompt_key(key);
            return Action::None;
        }
        match key.code {
            KeyCode::Char('d') if ctrl && self.draft.is_empty() => Action::Quit,
            KeyCode::Esc if busy => Action::Cancel,
            KeyCode::Esc => {
                self.draft.clear();
                Action::None
            }
            KeyCode::Tab => {
                if let Some((completion, _)) = self.suggestions().into_iter().next() {
                    self.draft = format!("{completion} ");
                }
                Action::None
            }
            KeyCode::Enter => {
                let line = std::mem::take(&mut self.draft);
                self.recall = None;
                match line.trim() {
                    "" => Action::None,
                    "/quit" | "/koniec" | "/exit" => Action::Quit,
                    text => {
                        if self.sent.last().map(String::as_str) != Some(text) {
                            self.sent.push(text.to_string());
                        }
                        Action::Submit(text.to_string())
                    }
                }
            }
            KeyCode::Backspace => {
                self.draft.pop();
                Action::None
            }
            KeyCode::Up if !self.sent.is_empty() => {
                let index = self.recall.map_or(self.sent.len() - 1, |i| i.saturating_sub(1));
                self.recall = Some(index);
                self.draft = self.sent[index].clone();
                Action::None
            }
            KeyCode::Down => {
                match self.recall {
                    Some(i) if i + 1 < self.sent.len() => {
                        self.recall = Some(i + 1);
                        self.draft = self.sent[i + 1].clone();
                    }
                    Some(_) => {
                        self.recall = None;
                        self.draft.clear();
                    }
                    None => {}
                }
                Action::None
            }
            KeyCode::PageUp => {
                self.scroll += SCROLL_STEP;
                Action::None
            }
            KeyCode::PageDown => {
                self.scroll = self.scroll.saturating_sub(SCROLL_STEP);
                Action::None
            }
            KeyCode::Char(c) if !ctrl && !key.modifiers.contains(KeyModifiers::ALT) => {
                self.draft.push(c);
                Action::None
            }
            _ => Action::None,
        }
    }

    fn on_event(&mut self, event: event::Event, busy: bool) -> Action {
        match event {
            event::Event::Key(key) => self.key(key, busy),
            event::Event::Mouse(mouse) => {
                match mouse.kind {
                    MouseEventKind::ScrollUp => self.scroll += WHEEL_STEP,
                    MouseEventKind::ScrollDown => self.scroll = self.scroll.saturating_sub(WHEEL_STEP),
                    _ => {}
                }
                Action::None
            }
            event::Event::Paste(text) => {
                // Wklejony tekst trafia do szkicu (albo do pola sekretu) jako jedna linia.
                let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
                match &mut self.prompt {
                    Some(Prompt { input, reply: Reply::Secret(_), .. }) => input.push_str(&text),
                    Some(_) => {}
                    None => self.draft.push_str(&text),
                }
                Action::None
            }
            _ => Action::None,
        }
    }
}

struct Sink(Rc<RefCell<App>>);

#[async_trait(?Send)]
impl SessionSink for Sink {
    fn event(&mut self, event: Event) {
        self.0.borrow_mut().apply(event);
    }
    fn user_is_typing(&self) -> bool {
        self.0.borrow().is_typing()
    }
    async fn confirm(&mut self, question: &str) -> bool {
        let (reply, answer) = oneshot::channel();
        self.0.borrow_mut().prompt = Some(Prompt { text: question.to_string(), input: String::new(), reply: Reply::Confirm(reply) });
        let yes = answer.await.unwrap_or(false);
        self.0.borrow_mut().apply(Event::Notice(format!("{question} {}", if yes { "Tak." } else { "Nie." })));
        yes
    }
    async fn secret(&mut self, prompt: &str) -> Option<String> {
        let (reply, answer) = oneshot::channel();
        self.0.borrow_mut().prompt = Some(Prompt { text: prompt.to_string(), input: String::new(), reply: Reply::Secret(reply) });
        answer.await.ok().flatten()
    }
}

/// To, co pasek stanu pokazuje poza samą rozmową.
#[derive(Clone, Default)]
struct Status {
    modules: String,
    busy: bool,
}

/// Łamie tekst na linie o podanej szerokości. Zachowuje wcięcie akapitu.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(8);
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let indent: String = paragraph.chars().take_while(|c| *c == ' ').collect();
        let mut line = indent.clone();
        let mut empty = true;
        for word in paragraph.split_whitespace() {
            let mut word = word.to_string();
            loop {
                let used = line.chars().count();
                let needed = word.chars().count() + usize::from(!empty);
                if used + needed <= width {
                    if !empty {
                        line.push(' ');
                    }
                    line.push_str(&word);
                    empty = false;
                    break;
                }
                if !empty {
                    lines.push(std::mem::replace(&mut line, indent.clone()));
                    empty = true;
                    continue;
                }
                // Słowo dłuższe niż linia: tniemy je.
                let room = width.saturating_sub(used).max(1);
                let head: String = word.chars().take(room).collect();
                word = word.chars().skip(room).collect();
                lines.push(format!("{line}{head}"));
                line = indent.clone();
            }
        }
        lines.push(line);
    }
    lines
}

fn author_color(author: &str) -> Color {
    let sum: usize = author.bytes().map(usize::from).sum();
    AUTHOR_COLORS[sum % AUTHOR_COLORS.len()]
}

/// Linie jednego panelu. `hidden` to model, którego odpowiedzi należą do drugiego panelu.
fn pane_lines(app: &App, hidden: Option<&str>, width: usize) -> Vec<Line<'static>> {
    let dim = Style::new().add_modifier(Modifier::DIM);
    let mut lines: Vec<Line<'static>> = Vec::new();
    let styled = |lines: &mut Vec<Line<'static>>, text: String, style: Style| {
        lines.extend(wrap(&text, width).into_iter().map(|l| Line::styled(l, style)));
    };
    for item in &app.items {
        match item {
            Item::User(text) => styled(&mut lines, format!("› {text}"), Style::new().add_modifier(Modifier::BOLD)),
            Item::Notice(text) => styled(&mut lines, format!("· {text}"), dim),
            Item::Error(text) => styled(&mut lines, format!("! {text}"), Style::new().fg(Color::Red)),
            Item::Tool(text) if hidden.is_some_and(|h| text.starts_with(&format!("{h}:"))) => continue,
            Item::Tool(text) => {
                styled(&mut lines, format!("⚙ {text}"), Style::new().fg(Color::DarkGray));
                // Wywołania narzędzi nie są rozdzielane pustą linią.
                continue;
            }
            Item::Reply { author, .. } if hidden == Some(author.as_str()) => continue,
            Item::Reply { author, text, meta } => {
                let tag = format!("[{author}] ");
                let style = Style::new().fg(author_color(author)).add_modifier(Modifier::BOLD);
                for (i, line) in wrap(&format!("{tag}{text}"), width).into_iter().enumerate() {
                    match line.strip_prefix(&tag) {
                        Some(rest) if i == 0 => lines.push(Line::from(vec![Span::styled(tag.clone(), style), Span::raw(rest.to_string())])),
                        _ => lines.push(Line::raw(line)),
                    }
                }
                styled(&mut lines, format!("  ({meta})"), dim);
            }
        }
        lines.push(Line::raw(""));
    }
    if let Some((author, text)) = app.streaming.as_ref().filter(|(author, _)| hidden != Some(author.as_str())) {
        let tag = format!("[{author}] ");
        let style = Style::new().fg(author_color(author)).add_modifier(Modifier::BOLD);
        for (i, line) in wrap(&format!("{tag}{}", text.trim_start()), width).into_iter().enumerate() {
            match line.strip_prefix(&tag) {
                Some(rest) if i == 0 => lines.push(Line::from(vec![Span::styled(tag.clone(), style), Span::raw(rest.to_string())])),
                _ => lines.push(Line::raw(line)),
            }
        }
    }
    if let Some((author, since)) = &app.speaking {
        if hidden != Some(author.as_str()) {
            lines.push(Line::styled(format!("… {author} odpowiada ({} s)", since.elapsed().as_secs()), dim));
        }
    }
    lines
}

fn draw_pane(frame: &mut Frame, area: Rect, title: &str, lines: Vec<Line<'static>>, scroll: usize) {
    let block = Block::bordered().title(format!(" {title} "));
    let height = block.inner(area).height as usize;
    let end = lines.len().saturating_sub(scroll.min(lines.len().saturating_sub(height)));
    let start = end.saturating_sub(height);
    frame.render_widget(Paragraph::new(lines[start..end].to_vec()).block(block), area);
}

fn draw(frame: &mut Frame, app: &App, talk: &Talk, status: &Status) {
    let question = app.prompt.as_ref().map(|p| wrap(&p.text, frame.area().width.saturating_sub(4) as usize));
    let input_height = match (&app.prompt, &question) {
        (Some(Prompt { reply: Reply::Confirm(_), .. }), Some(lines)) => lines.len() as u16 + 2,
        _ => 3,
    };
    let [main, input, bar] =
        Layout::vertical([Constraint::Min(3), Constraint::Length(input_height), Constraint::Length(1)]).areas(frame.area());

    match talk {
        Talk::Split { left, right, linked } => {
            let [a, b] = Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)]).areas(main);
            let note = if *linked { " ⇄" } else { "" };
            for (area, own, other) in [(a, left, right), (b, right, left)] {
                let width = area.width.saturating_sub(2) as usize;
                draw_pane(frame, area, &format!("{own}{note}"), pane_lines(app, Some(other), width), app.scroll);
            }
        }
        _ => {
            let width = main.width.saturating_sub(2) as usize;
            draw_pane(frame, main, &talk.describe(), pane_lines(app, None, width), app.scroll);
        }
    }

    let warn = Style::new().fg(Color::Yellow);
    match &app.prompt {
        Some(Prompt { reply: Reply::Confirm(_), .. }) => {
            let block = Block::bordered().title(" Potwierdź: t = tak, n = nie ").border_style(warn);
            frame.render_widget(Paragraph::new(question.unwrap_or_default().join("\n")).block(block), input);
        }
        Some(Prompt { text, input: secret, reply: Reply::Secret(_) }) => {
            let block = Block::bordered().title(format!(" {text} · Enter zapisuje, Esc anuluje ")).border_style(warn);
            let room = input.width.saturating_sub(4) as usize;
            // Znaków sekretu nie rysujemy; widać tylko, ile ich jest.
            let dots = "•".repeat(secret.chars().count().min(room));
            frame.set_cursor_position((input.x + 2 + dots.chars().count() as u16, input.y + 1));
            frame.render_widget(Paragraph::new(format!(" {dots}")).block(block), input);
        }
        None => {
            let title = if status.busy { " Wiadomość · Esc przerywa odpowiedź " } else { " Wiadomość · Enter wysyła · / komendy " };
            let room = input.width.saturating_sub(4) as usize;
            let count = app.draft.chars().count();
            let shown: String = app.draft.chars().skip(count.saturating_sub(room)).collect();
            frame.set_cursor_position((input.x + 2 + shown.chars().count() as u16, input.y + 1));
            frame.render_widget(Paragraph::new(format!(" {shown}")).block(Block::bordered().title(title)), input);

            let suggestions = app.suggestions();
            if !suggestions.is_empty() {
                let rows = suggestions.len().min(PALETTE_ROWS);
                let height = (rows as u16 + 2).min(main.height);
                let width = input.width.min(72);
                let area = Rect { x: input.x, y: input.y.saturating_sub(height), width, height };
                let lines: Vec<Line> = suggestions
                    .iter()
                    .take(rows)
                    .enumerate()
                    .map(|(i, (name, about))| {
                        let style = if i == 0 { Style::new().add_modifier(Modifier::BOLD) } else { Style::new() };
                        Line::from(vec![Span::styled(format!(" {name:<10}"), style), Span::styled(format!(" {about}"), Style::new().add_modifier(Modifier::DIM))])
                    })
                    .collect();
                frame.render_widget(Clear, area);
                frame.render_widget(Paragraph::new(lines).block(Block::bordered().title(" Tab uzupełnia ")), area);
            }
        }
    }

    let queued = if app.pending.is_empty() { String::new() } else { format!(" │ w kolejce: {}", app.pending.len()) };
    let text = format!(" {} │ {}{queued} │ /help │ PgUp/PgDn │ ↑↓ historia │ /quit", talk.describe(), status.modules);
    frame.render_widget(Paragraph::new(text).style(Style::new().add_modifier(Modifier::REVERSED)), bar);
}

/// Kopiuje tekst do schowka systemowego.
fn copy_to_clipboard(text: &str) -> Result<()> {
    let program = if cfg!(target_os = "macos") { "pbcopy" } else { "wl-copy" };
    let mut child = std::process::Command::new(program).stdin(std::process::Stdio::piped()).spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(text.as_bytes())?;
    }
    child.wait()?;
    Ok(())
}

async fn event_loop(terminal: &mut ratatui::DefaultTerminal, engine: &mut Engine, first_run: bool) -> Result<()> {
    let (tx, mut keys) = tokio::sync::mpsc::unbounded_channel();
    // Czytanie klawiatury blokuje, więc ma własny wątek. Kończy się razem z procesem.
    std::thread::spawn(move || {
        while let Ok(event) = event::read() {
            if tx.send(event).is_err() {
                break;
            }
        }
    });

    let app = Rc::new(RefCell::new(App::default()));
    let mut session = Session::new(engine);
    let intro = chat::banner(engine, &mut session, first_run).await;
    app.borrow_mut().items.push(Item::Notice(intro));
    let mut tick = tokio::time::interval(Duration::from_millis(150));

    loop {
        let talk = session.layout().clone();
        let mut status = Status { modules: session.modules(engine).join(", "), busy: false };
        app.borrow_mut().models = engine.config().models.keys().cloned().collect();
        terminal.draw(|frame| draw(frame, &app.borrow(), &talk, &status))?;

        let queued = app.borrow_mut().pending.pop_front();
        let line = match queued {
            Some(line) => line,
            None => {
                let Some(event) = keys.recv().await else { break };
                let action = app.borrow_mut().on_event(event, false);
                match action {
                    Action::Submit(line) => line,
                    Action::Quit => break,
                    Action::None | Action::Cancel => continue,
                }
            }
        };
        // Komendy samego okna; reszta należy do sesji.
        match line.as_str() {
            "/start" => {
                let text = chat::banner(engine, &mut session, true).await;
                app.borrow_mut().apply(Event::Notice(text));
                continue;
            }
            "/clear" => {
                app.borrow_mut().items.clear();
                continue;
            }
            "/copy" => {
                let notice = match session.last_reply().map(copy_to_clipboard) {
                    Some(Ok(())) => Event::Notice("Ostatnia odpowiedź jest w schowku.".into()),
                    Some(Err(e)) => Event::Error { author: None, message: format!("nie udało się skopiować: {e}") },
                    None => Event::Error { author: None, message: "Nie ma jeszcze odpowiedzi do skopiowania.".into() },
                };
                app.borrow_mut().apply(notice);
                continue;
            }
            _ => {}
        }
        {
            let mut app = app.borrow_mut();
            // Ponowienie pokazuje samo pytanie, a nie komendę.
            if !matches!(line.as_str(), "/retry" | "/ponow" | "/powtorz") {
                app.items.push(Item::User(line.clone()));
            }
            app.scroll = 0;
        }

        status.busy = true;
        let mut quit = false;
        {
            let mut sink = Sink(app.clone());
            let answer = session.handle(engine, &line, &mut sink);
            tokio::pin!(answer);
            loop {
                terminal.draw(|frame| draw(frame, &app.borrow(), &talk, &status))?;
                tokio::select! {
                    _ = &mut answer => break,
                    _ = tick.tick() => {}
                    event = keys.recv() => {
                        let Some(event) = event else { quit = true; break };
                        let action = app.borrow_mut().on_event(event, true);
                        match action {
                            Action::Submit(line) => app.borrow_mut().pending.push_back(line),
                            Action::Quit => { quit = true; break }
                            // Porzucenie przyszłości zrywa połączenie z modelem; sesja nie zapisuje tej tury.
                            Action::Cancel => {
                                let mut app = app.borrow_mut();
                                app.speaking = None;
                                app.streaming = None;
                                app.pending.clear();
                                app.apply(Event::Notice("Przerwano.".into()));
                                break;
                            }
                            Action::None => {}
                        }
                    }
                }
            }
        }
        // Przerwana tura mogła zostawić otwarte pytanie.
        app.borrow_mut().prompt = None;
        if quit {
            break;
        }
    }
    Ok(())
}

pub fn run(mut engine: Engine, runtime: &tokio::runtime::Runtime, first_run: bool) -> Result<()> {
    let mut terminal = ratatui::init();
    // Przechwycenie myszy daje przewijanie gładzikiem. Zaznaczanie tekstu działa wtedy z klawiszem Option (albo Shift).
    let _ = execute!(std::io::stdout(), EnableBracketedPaste, EnableMouseCapture);
    let result = runtime.block_on(event_loop(&mut terminal, &mut engine, first_run));
    let _ = execute!(std::io::stdout(), DisableBracketedPaste, DisableMouseCapture);
    ratatui::restore();
    result
}

#[cfg(test)]
mod tests {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    use super::*;

    fn screen(app: &App, talk: &Talk, status: &Status, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| draw(frame, app, talk, status)).unwrap();
        let buffer = terminal.backend().buffer().clone();
        buffer
            .content()
            .chunks(width as usize)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn reply(author: &str, text: &str) -> Event {
        Event::Reply {
            author: author.into(),
            text: text.into(),
            model: "m".into(),
            cloud: false,
            input_tokens: Some(10),
            output_tokens: Some(2),
            elapsed: Duration::from_millis(1500),
        }
    }

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn type_text(app: &mut App, text: &str) {
        for c in text.chars() {
            app.key(press(KeyCode::Char(c)), false);
        }
    }

    #[test]
    fn wraps_words_keeps_indent_and_cuts_long_words() {
        assert_eq!(wrap("ala ma kota i psa", 8), ["ala ma", "kota i", "psa"]);
        assert_eq!(wrap("  wcięty tekst jest długi", 12), ["  wcięty", "  tekst jest", "  długi"]);
        assert_eq!(wrap("abcdefghijkl", 8), ["abcdefgh", "ijkl"]);
        assert_eq!(wrap("a\n\nb", 8), ["a", "", "b"]);
    }

    #[test]
    fn single_window_shows_conversation_tools_input_and_status() {
        let mut app = App::default();
        app.items.push(Item::User("Jakie mam modele?".into()));
        app.apply(Event::ToolUse { author: "borys".into(), tool: "models_list".into(), args: "{}".into() });
        app.apply(reply("borys", "Dwa: local i claude."));
        app.apply(Event::Error { author: None, message: "Nie znam modelu".into() });
        app.draft = "następne pytanie".into();
        let status = Status { modules: "memory (węzłów: 18)".into(), busy: false };
        let screen = screen(&app, &Talk::Single("borys".into()), &status, 90, 18);
        for expected in [
            "› Jakie mam modele?",
            "⚙ borys: models_list({})",
            "[borys] Dwa: local i claude.",
            "(m, lokalnie, 1.5 s, tokeny: 10 + 2)",
            "! Nie znam modelu",
            "następne pytanie",
            "memory (węzłów: 18)",
        ] {
            assert!(screen.contains(expected), "brak „{expected}” w:\n{screen}");
        }
    }

    #[test]
    fn split_window_puts_each_model_in_its_own_pane() {
        let mut app = App::default();
        app.items.push(Item::User("Rust czy Zig?".into()));
        app.apply(reply("local", "LEWY"));
        app.apply(reply("claude", "PRAWY"));
        app.apply(Event::Speaking { author: "local".into() });
        let talk = Talk::Split { left: "local".into(), right: "claude".into(), linked: true };
        let screen = screen(&app, &talk, &Status::default(), 80, 16);
        let halves: Vec<(String, String)> = screen
            .lines()
            .map(|l| (l.chars().take(40).collect::<String>(), l.chars().skip(40).collect::<String>()))
            .collect();
        let left: String = halves.iter().map(|h| h.0.as_str()).collect();
        let right: String = halves.iter().map(|h| h.1.as_str()).collect();
        assert!(left.contains("LEWY") && !left.contains("PRAWY"), "{screen}");
        assert!(right.contains("PRAWY") && !right.contains("LEWY"), "{screen}");
        assert!(left.contains("Rust czy Zig?") && right.contains("Rust czy Zig?"), "pytanie widać w obu");
        assert!(left.contains("local odpowiada") && !right.contains("odpowiada"), "{screen}");

        // Napływająca odpowiedź jest widoczna od razu, w panelu swojego modelu, i znika po całej odpowiedzi.
        app.apply(Event::Delta { author: "local".into(), text: "NAPŁY".into() });
        app.apply(Event::Delta { author: "local".into(), text: "WA".into() });
        let streaming = super::tests::screen(&app, &talk, &Status::default(), 80, 16);
        assert!(streaming.contains("[local] NAPŁYWA"), "{streaming}");
        app.apply(reply("local", "KONIEC"));
        assert!(app.streaming.is_none() && app.speaking.is_none());
    }

    #[test]
    fn long_conversation_follows_the_end_and_scrolls_back() {
        let mut app = App::default();
        for i in 0..40 {
            app.apply(Event::Notice(format!("linia {i}")));
        }
        let talk = Talk::Single("local".into());
        let bottom = screen(&app, &talk, &Status::default(), 60, 14);
        assert!(bottom.contains("linia 39") && !bottom.contains("linia 0 "), "{bottom}");
        for _ in 0..100 {
            app.key(press(KeyCode::PageUp), false);
        }
        let top = screen(&app, &talk, &Status::default(), 60, 14);
        assert!(top.contains("linia 0") && !top.contains("linia 39"), "{top}");
    }

    #[test]
    fn keys_edit_the_draft_submit_cancel_and_recall_history() {
        let mut app = App::default();
        type_text(&mut app, "żółw!");
        app.key(press(KeyCode::Backspace), false);
        assert!(app.is_typing());
        assert_eq!(app.key(press(KeyCode::Enter), false), Action::Submit("żółw".into()));
        assert!(!app.is_typing());
        assert_eq!(app.key(press(KeyCode::Enter), false), Action::None, "pusta linia nie jest wysyłana");

        // W trakcie odpowiedzi: pisanie trafia do szkicu, Esc przerywa, poza odpowiedzią czyści szkic.
        app.key(press(KeyCode::Char('x')), true);
        assert_eq!(app.key(press(KeyCode::Esc), true), Action::Cancel);
        assert_eq!(app.key(press(KeyCode::Esc), false), Action::None);
        assert!(app.draft.is_empty());

        type_text(&mut app, "drugie");
        app.key(press(KeyCode::Enter), false);
        app.key(press(KeyCode::Up), false);
        assert_eq!(app.draft, "drugie");
        app.key(press(KeyCode::Up), false);
        assert_eq!(app.draft, "żółw");
        app.key(press(KeyCode::Down), false);
        app.key(press(KeyCode::Down), false);
        assert!(app.draft.is_empty());

        app.on_event(event::Event::Paste("dwie\nlinie".into()), false);
        assert_eq!(app.draft, "dwie linie");
        assert_eq!(app.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL), false), Action::Quit);
        app.draft = "/quit".into();
        assert_eq!(app.key(press(KeyCode::Enter), false), Action::Quit);
    }

    #[test]
    fn slash_opens_a_palette_and_tab_completes_commands_and_models() {
        let mut app = App { models: vec!["borys".into(), "claude".into(), "local".into()], ..Default::default() };
        type_text(&mut app, "/mo");
        let names: Vec<String> = app.suggestions().into_iter().map(|s| s.0).collect();
        assert_eq!(names, ["/model", "/models", "/modules"]);
        let screen = screen(&app, &Talk::Single("local".into()), &Status::default(), 90, 20);
        assert!(screen.contains("Tab uzupełnia") && screen.contains("zmienia rozmówcę"), "{screen}");

        app.key(press(KeyCode::Tab), false);
        assert_eq!(app.draft, "/model ");
        let names: Vec<String> = app.suggestions().into_iter().map(|s| s.0).collect();
        assert_eq!(names, ["/model borys", "/model claude", "/model local"]);
        type_text(&mut app, "cl");
        app.key(press(KeyCode::Tab), false);
        assert_eq!(app.draft, "/model claude ");
        app.draft = "zwykłe zdanie".into();
        assert!(app.suggestions().is_empty());
    }

    #[test]
    fn secret_prompt_hides_what_is_typed_and_confirm_takes_one_key() {
        let mut app = App::default();
        let (reply, mut answer) = oneshot::channel();
        app.prompt = Some(Prompt { text: "Klucz API dla gemini (GEMINI_API_KEY)".into(), input: String::new(), reply: Reply::Secret(reply) });
        type_text(&mut app, "tajny-klucz");
        app.on_event(event::Event::Paste("-99".into()), false);
        let masked = screen(&app, &Talk::Single("local".into()), &Status::default(), 90, 12);
        assert!(masked.contains("GEMINI_API_KEY") && masked.contains("••••••••••••••"), "{masked}");
        assert!(!masked.contains("tajny"), "sekret nie może być widoczny:\n{masked}");
        assert!(app.draft.is_empty() && app.sent.is_empty(), "sekret nie trafia do szkicu ani historii");
        app.key(press(KeyCode::Enter), false);
        assert_eq!(answer.try_recv().unwrap(), Some("tajny-klucz-99".to_string()));
        assert!(app.prompt.is_none());

        let (reply, mut answer) = oneshot::channel();
        app.prompt = Some(Prompt { text: "Dodać model chmurowy?".into(), input: String::new(), reply: Reply::Confirm(reply) });
        let asked = screen(&app, &Talk::Single("local".into()), &Status::default(), 90, 12);
        assert!(asked.contains("Dodać model chmurowy?") && asked.contains("t = tak"), "{asked}");
        app.key(press(KeyCode::Char('x')), true);
        assert!(app.prompt.is_some(), "inne klawisze nie odpowiadają na pytanie");
        app.key(press(KeyCode::Esc), true);
        assert!(!answer.try_recv().unwrap());

        use ratatui::crossterm::event::{MouseEvent, MouseEventKind};
        let wheel = |kind| event::Event::Mouse(MouseEvent { kind, column: 0, row: 0, modifiers: KeyModifiers::NONE });
        app.on_event(wheel(MouseEventKind::ScrollUp), false);
        assert_eq!(app.scroll, WHEEL_STEP);
        app.on_event(wheel(MouseEventKind::ScrollDown), false);
        app.on_event(wheel(MouseEventKind::ScrollDown), false);
        assert_eq!(app.scroll, 0);
    }
}
