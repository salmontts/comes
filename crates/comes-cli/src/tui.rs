//! Okno rozmowy w terminalu. Logika jest w `comes_core::Session`; tu jest stan ekranu,
//! obsługa klawiszy i rysowanie. Łamanie tekstu, Markdown i pole edycji są w `text`.

use std::cell::{Cell, RefCell};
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
use crate::text::{self, Editor};

const AUTHOR_COLORS: [Color; 5] = [Color::Cyan, Color::Magenta, Color::Yellow, Color::Green, Color::Blue];
const SCROLL_STEP: usize = 5;
/// O ile linii przewija jeden ruch kółka lub gładzika.
const WHEEL_STEP: usize = 2;
/// Ile podpowiedzi mieści paleta komend.
const PALETTE_ROWS: usize = 8;
/// Najwięcej tylu linii tekstu pokazuje pole wpisywania; dłuższy szkic przewija się w środku.
const INPUT_ROWS: usize = 6;

/// Co podpowiadać po komendzie.
#[derive(Clone, Copy, PartialEq)]
enum Arg {
    None,
    Model,
    Plugins,
    Resume,
    Memory,
}

/// Komendy pokazywane w palecie po wpisaniu `/`.
const COMMANDS: [(&str, Arg, &str); 26] = [
    ("/model", Arg::Model, "zmienia rozmówcę, rozmowa trwa dalej"),
    ("/models", Arg::None, "modele i ich stan"),
    ("/new", Arg::Model, "nowa, pusta rozmowa"),
    ("/resume", Arg::Resume, "przywraca rozmowę: ostatnią, z listy albo o numerze"),
    ("/retry", Arg::None, "ponawia ostatnią wiadomość po błędzie albo przerwaniu"),
    ("/key", Arg::Model, "klucz API w zamaskowanym polu"),
    ("/alias", Arg::Model, "ksywka dla modelu: /alias <model> <ksywka>"),
    ("/default", Arg::Model, "model przy następnym uruchomieniu"),
    ("/split", Arg::Model, "drugie, niezależne okno obok"),
    ("/talk", Arg::Model, "drugie okno, modele rozmawiają ze sobą"),
    ("/next", Arg::None, "kolejna runda rozmowy modeli"),
    ("/group", Arg::Model, "kilka modeli w jednym oknie"),
    ("/council", Arg::None, "równoległa narada modeli + synteza werdyktu"),
    ("/arena", Arg::None, "pojedynek modeli w git worktree + testy Seatbelt"),
    ("/dream", Arg::None, "cykl snu pamięci: audyt sprzeczności, Insight i Digest"),
    ("/single", Arg::None, "powrót do jednego rozmówcy"),
    ("/memory", Arg::Memory, "pamięć: stan, szukanie, model pamięci"),
    ("/modules", Arg::None, "to samo co /plugins"),
    ("/plugins", Arg::Plugins, "wtyczki: lista, enable, disable, reload"),
    ("/secret", Arg::None, "wartość dla wtyczki w zamaskowanym polu: /secret <NAZWA>"),
    ("/handoff", Arg::None, "przekazanie zadania: /handoff <cel> <zadanie>"),
    ("/copy", Arg::None, "kopiuje ostatnią odpowiedź do schowka"),
    ("/clear", Arg::None, "czyści ekran (rozmowa zostaje)"),
    ("/start", Arg::None, "baner startowy"),
    ("/help", Arg::None, "wszystkie komendy"),
    ("/quit", Arg::None, "kończy"),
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

/// To, na co użytkownik teraz czeka: odpowiedź modelu albo praca w tle (np. pamięć).
struct Working {
    label: String,
    /// Model, który odpowiada; przy podzielonym oknie wskazuje panel.
    author: Option<String>,
    since: Instant,
}

#[derive(Default)]
struct App {
    items: Vec<Item>,
    /// Niewysłany tekst użytkownika, z kursorem.
    editor: Editor,
    /// Linie wysłane w trakcie odpowiedzi modelu; czekają na swoją kolej.
    pending: VecDeque<String>,
    working: Option<Working>,
    /// Odpowiedź, która właśnie napływa: autor i dotychczasowy tekst.
    streaming: Option<(String, String)>,
    /// O ile linii widok jest przewinięty w górę od końca.
    scroll: usize,
    prompt: Option<Prompt>,
    /// Wysłane linie, do przywołania strzałkami.
    sent: Vec<String>,
    recall: Option<usize>,
    /// Aliasy modeli i nazwy wtyczek do podpowiedzi w palecie.
    models: Vec<String>,
    plugins: Vec<String>,
    /// Szerokość pola wpisywania z ostatniego rysowania; od niej zależy ruch kursora w górę i w dół.
    input_width: Cell<usize>,
    /// Pierwsza widoczna linia szkicu, gdy jest dłuższy niż pole.
    input_top: Cell<usize>,
}

impl App {
    fn apply(&mut self, event: Event) {
        match event {
            Event::Notice(text) => self.items.push(Item::Notice(text)),
            Event::Speaking { author } => {
                self.working = Some(Working { label: format!("{author} odpowiada"), author: Some(author), since: Instant::now() });
            }
            // Praca w tle (np. pamięć) jest pokazywana tak samo jak oczekiwanie na model.
            Event::Status(text) => self.working = Some(Working { label: text, author: None, since: Instant::now() }),
            Event::Delta { author, text } => match &mut self.streaming {
                Some((current, so_far)) if *current == author => so_far.push_str(&text),
                _ => self.streaming = Some((author, text)),
            },
            Event::Replayed { text, by_user: true, .. } => self.items.push(Item::User(text)),
            Event::Replayed { author, text, by_user: false } => {
                self.items.push(Item::Reply { author, text: text.trim().to_string(), meta: "z zapisanej rozmowy".into() });
            }
            Event::ToolUse { author, tool, args } => {
                // Tekst sprzed wywołania narzędzia nie jest jeszcze odpowiedzią.
                self.streaming = None;
                self.items.push(Item::Tool(format!("{author}: {tool}({args})")));
            }
            Event::Reply { author, text, model, cloud, input_tokens, output_tokens, cached_tokens, elapsed } => {
                self.working = None;
                self.streaming = None;
                let meta = chat::reply_meta(&model, cloud, input_tokens, output_tokens, cached_tokens, elapsed);
                self.items.push(Item::Reply { author, text: text.trim().to_string(), meta });
            }
            Event::Remembered(facts) => {
                let lines: Vec<String> = facts.iter().map(|fact| format!("pamięć zapisała: {fact}")).collect();
                self.items.push(Item::Notice(lines.join("\n")));
            }
            Event::Retry { text } => {
                // Z ekranu znika poprzednia próba razem z błędem albo przerwaniem; pytanie zostaje raz.
                if let Some(index) = self.items.iter().rposition(|item| matches!(item, Item::User(_))) {
                    self.items.truncate(index);
                }
                self.items.push(Item::Notice("Ponawiam ostatnią wiadomość.".into()));
                self.items.push(Item::User(text));
            }
            Event::Error { author, message } => {
                self.working = None;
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
        !self.editor.is_empty() || !self.pending.is_empty()
    }

    /// Podpowiedzi do tego, co jest w szkicu: komendy po `/`, potem ich argumenty.
    fn suggestions(&self) -> Vec<(String, String)> {
        let draft = self.editor.text();
        if !draft.starts_with('/') {
            return Vec::new();
        }
        let words: Vec<&str> = draft.split(' ').collect();
        let kind = COMMANDS.iter().find(|(name, _, _)| *name == words[0]).map(|(_, kind, _)| *kind);
        let options: Vec<String> = match (words.len(), kind) {
            (1, _) => {
                return COMMANDS
                    .iter()
                    .filter(|(name, _, _)| name.starts_with(draft) && *name != draft)
                    .map(|(name, _, about)| (name.to_string(), about.to_string()))
                    .collect();
            }
            (2, Some(Arg::Model)) => self.models.clone(),
            (2, Some(Arg::Plugins)) => ["enable", "disable", "reload"].map(String::from).to_vec(),
            (2, Some(Arg::Resume)) => vec!["list".into()],
            (2, Some(Arg::Memory)) => ["model", "auto", "scout"].map(String::from).to_vec(),
            (3, Some(Arg::Plugins)) if matches!(words[1], "enable" | "disable") => self.plugins.clone(),
            (3, Some(Arg::Memory)) if words[1] == "model" => self.models.clone(),
            (3, Some(Arg::Memory)) if matches!(words[1], "auto" | "scout") => ["on", "off"].map(String::from).to_vec(),
            _ => Vec::new(),
        };
        let typed = words.last().copied().unwrap_or_default().to_lowercase();
        let head = words[..words.len() - 1].join(" ");
        options
            .into_iter()
            .filter(|option| option.starts_with(&typed) && *option != typed)
            .map(|option| (format!("{head} {option}"), String::new()))
            .collect()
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

    /// Strzałka w górę albo w dół poza szkicem: wcześniejsze i późniejsze wysłane wiadomości.
    fn recall(&mut self, older: bool) {
        match (older, self.recall) {
            (true, _) if !self.sent.is_empty() => {
                let index = self.recall.map_or(self.sent.len() - 1, |i| i.saturating_sub(1));
                self.recall = Some(index);
                self.editor.set(&self.sent[index].clone());
            }
            (false, Some(i)) if i + 1 < self.sent.len() => {
                self.recall = Some(i + 1);
                self.editor.set(&self.sent[i + 1].clone());
            }
            (false, Some(_)) => {
                self.recall = None;
                self.editor.clear();
            }
            _ => {}
        }
    }

    fn key(&mut self, key: KeyEvent, busy: bool) -> Action {
        if key.kind != KeyEventKind::Press {
            return Action::None;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        if matches!(key.code, KeyCode::Char('c')) && ctrl {
            return Action::Quit;
        }
        if self.prompt.is_some() {
            self.prompt_key(key);
            return Action::None;
        }
        // Przed pierwszym rysowaniem szerokość pola nie jest znana; wtedy szkic liczy się jako jedna linia.
        let width = match self.input_width.get() {
            0 => usize::MAX / 2,
            width => width,
        };
        match key.code {
            KeyCode::Char('d') if ctrl && self.editor.is_empty() => return Action::Quit,
            KeyCode::Esc if busy => return Action::Cancel,
            KeyCode::Esc => {
                self.editor.clear();
                self.recall = None;
            }
            KeyCode::Tab => {
                if let Some((completion, _)) = self.suggestions().into_iter().next() {
                    self.editor.set(&format!("{completion} "));
                }
            }
            KeyCode::Enter => {
                let line = self.editor.take();
                self.recall = None;
                return match line.trim() {
                    "" => Action::None,
                    "/quit" | "/koniec" | "/exit" => Action::Quit,
                    text => {
                        if self.sent.last().map(String::as_str) != Some(text) {
                            self.sent.push(text.to_string());
                        }
                        Action::Submit(text.to_string())
                    }
                };
            }
            KeyCode::Backspace if alt => self.editor.delete_word_back(),
            KeyCode::Backspace => self.editor.backspace(),
            KeyCode::Delete => self.editor.delete(),
            KeyCode::Left if alt || ctrl => self.editor.word_left(),
            KeyCode::Right if alt || ctrl => self.editor.word_right(),
            KeyCode::Left => self.editor.left(),
            KeyCode::Right => self.editor.right(),
            KeyCode::Home => self.editor.home(),
            KeyCode::End => self.editor.end(),
            KeyCode::Char('a') if ctrl => self.editor.home(),
            KeyCode::Char('e') if ctrl => self.editor.end(),
            KeyCode::Char('u') if ctrl => self.editor.kill_to_start(),
            KeyCode::Char('k') if ctrl => self.editor.kill_to_end(),
            KeyCode::Char('w') if ctrl => self.editor.delete_word_back(),
            // W wielolinijkowym szkicu strzałki chodzą po liniach; na brzegu szkicu przywołują historię.
            KeyCode::Up => {
                if !self.editor.up(width) {
                    self.recall(true);
                }
            }
            KeyCode::Down => {
                if !self.editor.down(width) {
                    self.recall(false);
                }
            }
            KeyCode::PageUp => self.scroll += SCROLL_STEP,
            KeyCode::PageDown => self.scroll = self.scroll.saturating_sub(SCROLL_STEP),
            KeyCode::Char(c) if !ctrl && !alt => self.editor.insert(c.encode_utf8(&mut [0; 4])),
            _ => {}
        }
        Action::None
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
            event::Event::Paste(pasted) => {
                // Wklejony tekst trafia w miejsce kursora (albo do pola sekretu) jako jedna linia.
                let pasted = pasted.split_whitespace().collect::<Vec<_>>().join(" ");
                match &mut self.prompt {
                    Some(Prompt { input, reply: Reply::Secret(_), .. }) => input.push_str(&pasted),
                    Some(_) => {}
                    None => self.editor.insert(&pasted),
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

fn author_color(author: &str) -> Color {
    let sum: usize = author.bytes().map(usize::from).sum();
    AUTHOR_COLORS[sum % AUTHOR_COLORS.len()]
}

/// Odpowiedź modelu: kolorowy znacznik autora i treść z Markdownem.
fn reply_lines(author: &str, body: &str, width: usize) -> Vec<Line<'static>> {
    let tag = text::cells(&format!("[{author}] "), Style::new().fg(author_color(author)).add_modifier(Modifier::BOLD));
    text::markdown(body, width, tag)
}

/// Linie jednego panelu. `hidden` to model, którego odpowiedzi należą do drugiego panelu.
fn pane_lines(app: &App, hidden: Option<&str>, width: usize) -> Vec<Line<'static>> {
    let dim = Style::new().add_modifier(Modifier::DIM);
    let mut lines: Vec<Line<'static>> = Vec::new();
    for item in &app.items {
        match item {
            Item::User(body) => lines.extend(text::styled(&format!("› {body}"), width, Style::new().add_modifier(Modifier::BOLD), 2)),
            Item::Notice(body) => lines.extend(text::styled(&format!("· {body}"), width, dim, 0)),
            Item::Error(body) => lines.extend(text::styled(&format!("! {body}"), width, Style::new().fg(Color::Red), 2)),
            Item::Tool(body) if hidden.is_some_and(|h| body.starts_with(&format!("{h}:"))) => continue,
            Item::Tool(body) => {
                lines.extend(text::styled(&format!("⚙ {body}"), width, Style::new().fg(Color::DarkGray), 2));
                // Wywołania narzędzi nie są rozdzielane pustą linią.
                continue;
            }
            Item::Reply { author, .. } if hidden == Some(author.as_str()) => continue,
            Item::Reply { author, text: body, meta } => {
                lines.extend(reply_lines(author, body, width));
                lines.extend(text::styled(&format!("  ({meta})"), width, dim, 2));
            }
        }
        lines.push(Line::raw(""));
    }
    if let Some((author, body)) = app.streaming.as_ref().filter(|(author, _)| hidden != Some(author.as_str())) {
        lines.extend(reply_lines(author, body.trim_start(), width));
    }
    if let Some(working) = app.working.as_ref().filter(|w| w.author.as_deref().is_none_or(|a| hidden != Some(a))) {
        lines.push(Line::styled(format!("… {} ({} s)", working.label, working.since.elapsed().as_secs()), dim));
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

/// Pole wpisywania: widoczne linie zawiniętego szkicu i pozycja kursora względem pierwszej z nich.
struct InputView {
    rows: Vec<String>,
    cursor: (u16, u16),
}

fn input_view(app: &App, inner_width: usize) -> InputView {
    let editor = &app.editor;
    let ranges = editor.lines(inner_width);
    let (row, column) = editor.position(inner_width);
    let total = ranges.len().max(row + 1);
    let visible = total.min(INPUT_ROWS);
    // Przewijamy tylko tyle, żeby kursor był widoczny.
    let mut top = app.input_top.get().min(total - visible);
    if row < top {
        top = row;
    } else if row >= top + visible {
        top = row + 1 - visible;
    }
    app.input_top.set(top);
    let rows = (top..top + visible).map(|i| ranges.get(i).map_or(String::new(), |(a, b)| editor.text()[*a..*b].to_string())).collect();
    InputView { rows, cursor: (column as u16, (row - top) as u16) }
}

fn draw(frame: &mut Frame, app: &App, talk: &Talk, status: &Status) {
    let area = frame.area();
    // Ramka i po jednej spacji odstępu z każdej strony.
    let inner_width = area.width.saturating_sub(4).max(1) as usize;
    app.input_width.set(inner_width);
    let question = app.prompt.as_ref().map(|p| text::wrap(&p.text, inner_width));
    let view = input_view(app, inner_width);
    let input_height = match (&app.prompt, &question) {
        (Some(Prompt { reply: Reply::Confirm(_), .. }), Some(lines)) => (lines.len() as u16).min(10) + 2,
        (Some(_), _) => 3,
        (None, _) => view.rows.len() as u16 + 2,
    };
    let [main, input, bar] = Layout::vertical([Constraint::Min(3), Constraint::Length(input_height), Constraint::Length(1)]).areas(area);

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
            let lines: Vec<Line> = question.unwrap_or_default().into_iter().map(|l| Line::raw(format!(" {l}"))).collect();
            frame.render_widget(Paragraph::new(lines).block(block), input);
        }
        Some(Prompt { text: label, input: secret, reply: Reply::Secret(_) }) => {
            let block = Block::bordered().title(format!(" {label} · Enter zapisuje, Esc anuluje ")).border_style(warn);
            // Znaków sekretu nie rysujemy; widać tylko, ile ich jest.
            let dots = "•".repeat(secret.chars().count().min(inner_width));
            frame.set_cursor_position((input.x + 2 + dots.chars().count() as u16, input.y + 1));
            frame.render_widget(Paragraph::new(format!(" {dots}")).block(block), input);
        }
        None => {
            let title = if status.busy { " Wiadomość · Esc przerywa odpowiedź " } else { " Wiadomość · Enter wysyła · / komendy " };
            let lines: Vec<Line> = view.rows.iter().map(|row| Line::raw(format!(" {row}"))).collect();
            frame.render_widget(Paragraph::new(lines).block(Block::bordered().title(title)), input);
            frame.set_cursor_position((input.x + 2 + view.cursor.0, input.y + 1 + view.cursor.1));

            let suggestions = app.suggestions();
            if !suggestions.is_empty() {
                let rows = suggestions.len().min(PALETTE_ROWS);
                let height = (rows as u16 + 2).min(main.height);
                let width = input.width.min(76);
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
    let bar_text = format!(" {} │ {}{queued} │ /help │ PgUp/PgDn │ ↑↓ historia │ /quit", talk.describe(), status.modules);
    frame.render_widget(Paragraph::new(bar_text).style(Style::new().add_modifier(Modifier::REVERSED)), bar);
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

/// Krótki stan wtyczek na pasek: pamięć w całości, reszta jako liczba.
fn bar_modules(session: &Session, engine: &Engine) -> String {
    let modules = session.modules(engine);
    match modules.iter().find(|m| m.starts_with("memory")) {
        Some(memory) => format!("{memory} │ wtyczek: {}", modules.len()),
        None => format!("wtyczek: {}", modules.len()),
    }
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
        // Silnik jest teraz wolny: nakładamy to, co wtyczki skończyły robić w tle.
        session.settle(engine, &mut Sink(app.clone()), false).await;
        let talk = session.layout().clone();
        let background = session.background().map(|label| format!(" │ {label}…")).unwrap_or_default();
        let mut status = Status { modules: format!("{}{background}", bar_modules(&session, engine)), busy: false };
        {
            let mut app = app.borrow_mut();
            app.models = engine.config().models.keys().cloned().collect();
            app.plugins = session.plugin_names();
        }
        terminal.draw(|frame| draw(frame, &app.borrow(), &talk, &status))?;

        let queued = app.borrow_mut().pending.pop_front();
        let line = match queued {
            Some(line) => line,
            None => {
                // Gdy coś pracuje w tle, budzimy się co chwilę, żeby nałożyć wynik zaraz po jego nadejściu.
                let event = tokio::select! {
                    event = keys.recv() => event,
                    _ = tick.tick(), if session.background().is_some() => continue,
                };
                let Some(event) = event else { break };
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
                let banner = chat::banner(engine, &mut session, true).await;
                app.borrow_mut().apply(Event::Notice(banner));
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
                            // Porzucenie przyszłości zrywa połączenie z modelem. Pytanie zostaje w rozmowie, więc /retry je ponowi.
                            Action::Cancel => {
                                let mut app = app.borrow_mut();
                                app.pending.clear();
                                app.apply(Event::Notice("Przerwano. /retry ponawia wiadomość.".into()));
                                break;
                            }
                            Action::None => {}
                        }
                    }
                }
            }
        }
        {
            // Po turze nic już nie trwa; przerwana tura mogła też zostawić otwarte pytanie.
            let mut app = app.borrow_mut();
            app.working = None;
            app.streaming = None;
            app.prompt = None;
        }
        if quit {
            break;
        }
    }
    // Zapis ustaleń z ostatniej tury kończy się przed wyjściem, żeby nic nie przepadło.
    if session.background().is_some() {
        app.borrow_mut().apply(Event::Notice("Kończę zapis ustaleń z ostatniej tury…".into()));
        let talk = session.layout().clone();
        terminal.draw(|frame| draw(frame, &app.borrow(), &talk, &Status::default()))?;
        session.settle(engine, &mut Sink(app.clone()), true).await;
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
mod tests;
