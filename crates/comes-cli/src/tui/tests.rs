use ratatui::backend::{Backend, TestBackend};
use ratatui::buffer::Buffer;
use ratatui::Terminal;

use super::*;

/// Narysowany ekran: bufor komórek i pozycja kursora.
fn render(app: &App, talk: &Talk, status: &Status, width: u16, height: u16) -> (Buffer, (u16, u16)) {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| draw(frame, app, talk, status)).unwrap();
    let cursor = terminal.backend_mut().get_cursor_position().unwrap();
    (terminal.backend().buffer().clone(), (cursor.x, cursor.y))
}

fn rows(buffer: &Buffer) -> Vec<String> {
    let width = buffer.area.width as usize;
    buffer.content().chunks(width).map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>()).collect()
}

fn screen(app: &App, talk: &Talk, status: &Status, width: u16, height: u16) -> String {
    rows(&render(app, talk, status, width, height).0).join("\n")
}

/// Styl komórki, w której zaczyna się podany tekst.
fn style_of(buffer: &Buffer, needle: &str) -> Style {
    for (y, row) in rows(buffer).iter().enumerate() {
        if let Some(byte) = row.find(needle) {
            let x = row[..byte].chars().count() as u16;
            return buffer[(x, y as u16)].style();
        }
    }
    panic!("na ekranie nie ma „{needle}”:\n{}", rows(buffer).join("\n"));
}

fn single() -> Talk {
    Talk::Single("local".into())
}

fn reply(author: &str, text: &str) -> Event {
    Event::Reply {
        author: author.into(),
        text: text.into(),
        model: "m".into(),
        cloud: false,
        input_tokens: Some(10),
        output_tokens: Some(2),
        cached_tokens: None,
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
fn single_window_shows_conversation_tools_input_and_status() {
    let mut app = App::default();
    app.items.push(Item::User("Jakie mam modele?".into()));
    app.apply(Event::ToolUse { author: "borys".into(), tool: "models_list".into(), args: "{}".into() });
    app.apply(reply("borys", "Dwa: local i claude."));
    app.apply(Event::Remembered(vec!["Adrian -[prefers]-> Rust".into()]));
    app.apply(Event::Error { author: None, message: "Nie znam modelu".into() });
    app.apply(Event::Status("pamięć dobiera kontekst".into()));
    type_text(&mut app, "następne pytanie");
    let status = Status { modules: "memory (węzłów: 18)".into(), busy: false };
    let screen = screen(&app, &Talk::Single("borys".into()), &status, 90, 22);
    for expected in [
        "› Jakie mam modele?",
        "⚙ borys: models_list({})",
        "[borys] Dwa: local i claude.",
        "(m, lokalnie, 1.5 s, tokeny: 10 + 2)",
        "· pamięć zapisała: Adrian -[prefers]-> Rust",
        "! Nie znam modelu",
        "… pamięć dobiera kontekst (0 s)",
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
    let both = screen(&app, &talk, &Status::default(), 80, 16);
    let halves: Vec<(String, String)> =
        both.lines().map(|l| (l.chars().take(40).collect::<String>(), l.chars().skip(40).collect::<String>())).collect();
    let left: String = halves.iter().map(|h| h.0.as_str()).collect();
    let right: String = halves.iter().map(|h| h.1.as_str()).collect();
    assert!(left.contains("LEWY") && !left.contains("PRAWY"), "{both}");
    assert!(right.contains("PRAWY") && !right.contains("LEWY"), "{both}");
    assert!(left.contains("Rust czy Zig?") && right.contains("Rust czy Zig?"), "pytanie widać w obu");
    assert!(left.contains("local odpowiada") && !right.contains("odpowiada"), "{both}");

    // Napływająca odpowiedź jest widoczna od razu, w panelu swojego modelu, i znika po całej odpowiedzi.
    app.apply(Event::Delta { author: "local".into(), text: "NAPŁY".into() });
    app.apply(Event::Delta { author: "local".into(), text: "WA".into() });
    assert!(screen(&app, &talk, &Status::default(), 80, 16).contains("[local] NAPŁYWA"));
    app.apply(reply("local", "KONIEC"));
    assert!(app.streaming.is_none() && app.working.is_none());
}

#[test]
fn long_conversation_follows_the_end_and_scrolls_back() {
    let mut app = App::default();
    for i in 0..40 {
        app.apply(Event::Notice(format!("linia {i}")));
    }
    let bottom = screen(&app, &single(), &Status::default(), 60, 14);
    assert!(bottom.contains("linia 39") && !bottom.contains("linia 0 "), "{bottom}");
    for _ in 0..100 {
        app.key(press(KeyCode::PageUp), false);
    }
    let top = screen(&app, &single(), &Status::default(), 60, 14);
    assert!(top.contains("linia 0") && !top.contains("linia 39"), "{top}");

    use ratatui::crossterm::event::MouseEvent;
    let wheel = |kind| event::Event::Mouse(MouseEvent { kind, column: 0, row: 0, modifiers: KeyModifiers::NONE });
    app.scroll = 0;
    app.on_event(wheel(MouseEventKind::ScrollUp), false);
    assert_eq!(app.scroll, WHEEL_STEP);
    app.on_event(wheel(MouseEventKind::ScrollDown), false);
    app.on_event(wheel(MouseEventKind::ScrollDown), false);
    assert_eq!(app.scroll, 0);
}

#[test]
fn input_box_wraps_long_text_grows_and_keeps_the_cursor_in_view() {
    let mut app = App::default();
    let (short, cursor) = render(&app, &single(), &Status::default(), 40, 20);
    assert_eq!(cursor, (2, 17), "pusty szkic: kursor w pierwszej kolumnie pola");
    assert!(rows(&short)[16].starts_with("┌ Wiadomość"), "pole ma trzy wiersze:\n{}", rows(&short).join("\n"));

    // 36 kolumn na tekst. Długie zdanie zawija się na kolejne linie, a ramka pola rośnie.
    let long = "To jest bardzo długa wiadomość, która nie mieści się w jednej linii pola wpisywania i musi się zawinąć.";
    type_text(&mut app, long);
    let (buffer, cursor) = render(&app, &single(), &Status::default(), 40, 20);
    let lines = rows(&buffer);
    let joined = lines.join("\n");
    assert!(lines[14].starts_with("┌ Wiadomość"), "pole urosło do pięciu wierszy:\n{joined}");
    for expected in ["│ To jest bardzo długa wiadomość,", "│ która nie mieści się w jednej linii", "│ pola wpisywania i musi się zawinąć."] {
        assert!(joined.contains(expected), "brak „{expected}” w:\n{joined}");
    }
    assert_eq!(cursor, (2 + "pola wpisywania i musi się zawinąć.".chars().count() as u16, 17), "kursor na końcu ostatniej linii");
    for line in &lines[14..19] {
        assert!(line.ends_with('│') || line.ends_with('┐') || line.ends_with('┘'), "prawa ramka jest na miejscu: „{line}”");
    }

    // Kursor w górę: przechodzi do poprzedniej linii szkicu, a nie do historii.
    app.sent.push("wcześniejsza wiadomość".into());
    app.key(press(KeyCode::Up), false);
    assert_eq!(app.editor.text(), long);
    assert_eq!(render(&app, &single(), &Status::default(), 40, 20).1 .1, 16);

    // Bardzo długi szkic: pole kończy rosnąć na sześciu liniach i przewija się w środku.
    app.editor.end();
    type_text(&mut app, &" kolejne słowa".repeat(20));
    let (buffer, cursor) = render(&app, &single(), &Status::default(), 40, 20);
    let lines = rows(&buffer);
    assert!(lines[11].starts_with("┌ Wiadomość") && lines[18].starts_with('└'), "{}", lines.join("\n"));
    assert_eq!(cursor.1, 17, "kursor zostaje w ostatniej widocznej linii");
    assert!(lines[17].contains("słowa") && !lines.join("\n").contains("To jest bardzo"), "początek szkicu przewinął się poza pole");
    app.key(press(KeyCode::Home), false);
    let (buffer, cursor) = render(&app, &single(), &Status::default(), 40, 20);
    assert_eq!(cursor, (2, 12));
    assert!(rows(&buffer)[12].contains("To jest bardzo"), "po Home widać początek");
}

#[test]
fn cursor_keys_edit_in_the_middle_of_the_draft() {
    let mut app = App::default();
    type_text(&mut app, "ala kota");
    for _ in 0..4 {
        app.key(press(KeyCode::Left), false);
    }
    type_text(&mut app, "ma ");
    assert_eq!(app.editor.text(), "ala ma kota");
    assert_eq!(render(&app, &single(), &Status::default(), 60, 12).1 .0, 2 + 7, "kursor stoi za wstawionym tekstem");
    app.key(press(KeyCode::Home), false);
    app.key(press(KeyCode::Delete), false);
    type_text(&mut app, "A");
    app.key(press(KeyCode::End), false);
    app.key(press(KeyCode::Backspace), false);
    app.key(press(KeyCode::Right), false);
    assert_eq!(app.editor.text(), "Ala ma kot");
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::ALT), false);
    app.key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL), false);
    assert_eq!(app.editor.text(), "Ala kot");
    app.on_event(event::Event::Paste("ma\nładnego ".into()), false);
    assert_eq!(app.editor.text(), "Ala ma ładnegokot", "wklejany tekst trafia w miejsce kursora");
    assert_eq!(app.key(press(KeyCode::Enter), false), Action::Submit("Ala ma ładnegokot".into()));
    assert!(app.editor.is_empty());
}

#[test]
fn keys_submit_cancel_and_recall_history() {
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
    assert!(app.editor.is_empty());

    type_text(&mut app, "drugie");
    app.key(press(KeyCode::Enter), false);
    app.key(press(KeyCode::Up), false);
    assert_eq!(app.editor.text(), "drugie");
    app.key(press(KeyCode::Up), false);
    assert_eq!(app.editor.text(), "żółw");
    app.key(press(KeyCode::Down), false);
    app.key(press(KeyCode::Down), false);
    assert!(app.editor.is_empty());

    assert_eq!(app.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL), false), Action::Quit);
    app.editor.set("/quit");
    assert_eq!(app.key(press(KeyCode::Enter), false), Action::Quit);
}

#[test]
fn two_column_emoji_do_not_push_text_past_the_frame() {
    let mut app = App::default();
    app.apply(reply("local", "🔴 pilne 🟡 ważne ⚪ kiedyś 🔴 pilne 🟡 ważne ⚪ kiedyś 🔴 pilne 🟡 ważne ⚪ kiedyś 🔴🟡⚪🔴🟡⚪🔴🟡⚪🔴🟡⚪🔴🟡⚪🔴🟡⚪🔴🟡⚪"));
    type_text(&mut app, "🔴🟡⚪ status");
    let (buffer, cursor) = render(&app, &single(), &Status::default(), 40, 16);
    let width = buffer.area.width as usize;
    // Każdy wiersz panelu i pola kończy się ramką dokładnie w ostatniej kolumnie.
    for (y, row) in buffer.content().chunks(width).enumerate().take(15) {
        let last = row[width - 1].symbol();
        assert!(["│", "┐", "┘"].contains(&last), "wiersz {y}: ostatnia komórka to „{last}”:\n{}", rows(&buffer).join("\n"));
        assert!(["│", "┌", "└"].contains(&row[0].symbol()), "wiersz {y}: pierwsza komórka");
    }
    assert!(rows(&buffer).iter().filter(|row| row.contains('🔴')).count() >= 4, "tekst z kółkami zawinął się na kilka linii");
    assert_eq!(cursor.0, 2 + 6 + 7, "trzy kółka to sześć kolumn, potem „ status”");
}

#[test]
fn markdown_in_replies_is_styled_instead_of_printed_raw() {
    let mut app = App::default();
    app.apply(reply("local", "# Plan\nTo jest **pogrubienie** i `kodzik` w zdaniu.\n```\nlet x = 1;\n```\n- punkt"));
    app.apply(Event::Delta { author: "local".into(), text: "napływa **mocno**".into() });
    let (buffer, _) = render(&app, &single(), &Status::default(), 70, 20);
    let text = rows(&buffer).join("\n");
    assert!(!text.contains("**") && !text.contains('`') && !text.contains("# Plan"), "znaczniki nie są wypisywane:\n{text}");
    assert!(text.contains("To jest pogrubienie i kodzik w zdaniu.") && text.contains("  let x = 1;") && text.contains("- punkt"), "{text}");

    assert!(style_of(&buffer, "pogrubienie").add_modifier.contains(Modifier::BOLD));
    assert!(!style_of(&buffer, "To jest").add_modifier.contains(Modifier::BOLD));
    assert_eq!(style_of(&buffer, "kodzik").fg, Some(Color::Yellow));
    assert_eq!(style_of(&buffer, "let x").fg, Some(Color::Cyan));
    let header = style_of(&buffer, "Plan").add_modifier;
    assert!(header.contains(Modifier::BOLD) && header.contains(Modifier::UNDERLINED));
    assert!(style_of(&buffer, "mocno").add_modifier.contains(Modifier::BOLD), "napływająca odpowiedź też jest formatowana");
    assert!(style_of(&buffer, "[local]").add_modifier.contains(Modifier::BOLD));
}

#[test]
fn retry_replaces_the_failed_attempt_on_screen() {
    let mut app = App::default();
    app.items.push(Item::User("wcześniej".into()));
    app.apply(reply("local", "ok"));
    app.items.push(Item::User("Pytanie A".into()));
    app.apply(Event::Error { author: Some("local".into()), message: "serwer przeciążony".into() });
    app.apply(Event::Notice("Przerwano.".into()));
    app.apply(Event::Retry { text: "Pytanie A".into() });
    app.apply(reply("local", "odpowiedź"));
    let text = screen(&app, &single(), &Status::default(), 70, 20);
    assert_eq!(text.matches("› Pytanie A").count(), 1, "{text}");
    assert!(!text.contains("serwer przeciążony") && !text.contains("Przerwano."), "nieudana próba znika:\n{text}");
    assert!(text.contains("› wcześniej") && text.contains("Ponawiam ostatnią wiadomość.") && text.contains("[local] odpowiedź"));
}

#[test]
fn slash_opens_a_palette_and_tab_completes_commands_and_their_arguments() {
    let mut app = App { models: vec!["borys".into(), "claude".into(), "local".into()], plugins: vec!["filesystem".into(), "memory".into()], ..Default::default() };
    type_text(&mut app, "/mo");
    let names = |app: &App| app.suggestions().into_iter().map(|s| s.0).collect::<Vec<String>>();
    assert_eq!(names(&app), ["/model", "/models", "/modules"]);
    let palette = screen(&app, &single(), &Status::default(), 90, 20);
    assert!(palette.contains("Tab uzupełnia") && palette.contains("zmienia rozmówcę"), "{palette}");

    app.key(press(KeyCode::Tab), false);
    assert_eq!(app.editor.text(), "/model ");
    assert_eq!(names(&app), ["/model borys", "/model claude", "/model local"]);
    type_text(&mut app, "cl");
    app.key(press(KeyCode::Tab), false);
    assert_eq!(app.editor.text(), "/model claude ");

    app.editor.set("/plugins ");
    assert_eq!(names(&app), ["/plugins enable", "/plugins disable", "/plugins reload"]);
    app.editor.set("/plugins disable m");
    assert_eq!(names(&app), ["/plugins disable memory"]);
    app.editor.set("/memory model c");
    assert_eq!(names(&app), ["/memory model claude"]);
    app.editor.set("/memory auto ");
    assert_eq!(names(&app), ["/memory auto on", "/memory auto off"]);
    app.editor.set("/re");
    assert_eq!(names(&app), ["/resume", "/retry"]);
    app.editor.set("zwykłe zdanie");
    assert!(app.suggestions().is_empty());
}

#[test]
fn secret_prompt_hides_what_is_typed_and_confirm_takes_one_key() {
    let mut app = App::default();
    let (reply, mut answer) = oneshot::channel();
    app.prompt = Some(Prompt { text: "Klucz API dla gemini (GEMINI_API_KEY)".into(), input: String::new(), reply: Reply::Secret(reply) });
    type_text(&mut app, "tajny-klucz");
    app.on_event(event::Event::Paste("-99".into()), false);
    let masked = screen(&app, &single(), &Status::default(), 90, 12);
    assert!(masked.contains("GEMINI_API_KEY") && masked.contains("••••••••••••••"), "{masked}");
    assert!(!masked.contains("tajny"), "sekret nie może być widoczny:\n{masked}");
    assert!(app.editor.is_empty() && app.sent.is_empty(), "sekret nie trafia do szkicu ani historii");
    app.key(press(KeyCode::Enter), false);
    assert_eq!(answer.try_recv().unwrap(), Some("tajny-klucz-99".to_string()));
    assert!(app.prompt.is_none());

    let (reply, mut answer) = oneshot::channel();
    let question = "Zmienić plik /Users/adrian/projekt/src/main.rs?\n- stara linia\n+ nowa linia";
    app.prompt = Some(Prompt { text: question.into(), input: String::new(), reply: Reply::Confirm(reply) });
    let asked = screen(&app, &single(), &Status::default(), 60, 14);
    assert!(asked.contains("Zmienić plik") && asked.contains("- stara linia") && asked.contains("+ nowa linia") && asked.contains("t = tak"), "{asked}");
    app.key(press(KeyCode::Char('x')), true);
    assert!(app.prompt.is_some(), "inne klawisze nie odpowiadają na pytanie");
    app.key(press(KeyCode::Esc), true);
    assert!(!answer.try_recv().unwrap());
}
