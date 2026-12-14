//! Tekst w terminalu: szerokość znaków, łamanie linii, podstawowy Markdown i pole edycji.
//!
//! Wszystko liczy szerokość w kolumnach terminala, a nie w znakach: emoji i znaki
//! wschodnioazjatyckie zajmują dwie kolumny, znaki łączące żadnej.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Jeden grafem: to, co użytkownik widzi jako jeden znak, ze stylem i szerokością w kolumnach.
#[derive(Clone, Debug, PartialEq)]
pub struct Cell {
    pub text: String,
    pub style: Style,
    pub width: usize,
}

pub type Row = Vec<Cell>;

/// Szerokość tekstu w kolumnach terminala.
pub fn width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

fn row_width(row: &[Cell]) -> usize {
    row.iter().map(|cell| cell.width).sum()
}

/// Dzieli tekst na grafemy. Tabulator staje się czterema spacjami, znaki sterujące znikają.
pub fn cells(text: &str, style: Style) -> Row {
    text.replace('\t', "    ")
        .graphemes(true)
        .filter(|g| !g.chars().all(char::is_control))
        .map(|g| Cell { text: g.to_string(), style, width: width(g) })
        .collect()
}

fn spaces(count: usize) -> Row {
    vec![Cell { text: " ".into(), style: Style::new(), width: 1 }; count]
}

fn is_space(cell: &Cell) -> bool {
    cell.text == " "
}

/// Łamie akapit na linie o szerokości `width` kolumn. Wcięcie akapitu zostaje w każdej linii,
/// a kolejne linie dostają dodatkowo `hanging` spacji (np. pod punktorem listy).
pub fn wrap_cells(paragraph: &[Cell], width: usize, hanging: usize) -> Vec<Row> {
    let width = width.max(8);
    let indent = paragraph.iter().take_while(|c| is_space(c)).count().min(width / 2);
    let continuation = spaces((indent + hanging).min(width / 2));
    let mut rows: Vec<Row> = Vec::new();
    let mut line: Row = spaces(indent);
    let mut empty = true;
    for word in paragraph[indent..].split(is_space).filter(|w| !w.is_empty()) {
        let mut word: Row = word.to_vec();
        loop {
            let used = row_width(&line);
            let needed = row_width(&word) + usize::from(!empty);
            if used + needed <= width {
                if !empty {
                    // Spacja między słowami w tym samym stylu dziedziczy go, żeby podkreślenie nagłówka było ciągłe.
                    let style = match (line.last(), word.first()) {
                        (Some(before), Some(after)) if before.style == after.style => before.style,
                        _ => Style::new(),
                    };
                    line.push(Cell { text: " ".into(), style, width: 1 });
                }
                line.append(&mut word);
                empty = false;
                break;
            }
            if !empty {
                rows.push(std::mem::replace(&mut line, continuation.clone()));
                empty = true;
                continue;
            }
            // Słowo dłuższe niż linia: tniemy je między grafemami.
            let room = width.saturating_sub(used).max(1);
            let mut taken = 0;
            let mut cut = 0;
            for cell in &word {
                if taken + cell.width > room && cut > 0 {
                    break;
                }
                taken += cell.width;
                cut += 1;
            }
            let rest = word.split_off(cut);
            line.append(&mut word);
            rows.push(std::mem::replace(&mut line, continuation.clone()));
            word = rest;
            if word.is_empty() {
                break;
            }
        }
    }
    rows.push(line);
    rows
}

/// Tnie linię co `width` kolumn, bez szukania granic słów. Do bloków kodu, gdzie odstępy mają znaczenie.
fn hard_wrap(line: &[Cell], width: usize, indent: usize) -> Vec<Row> {
    let width = width.max(8);
    let mut rows = vec![Row::new()];
    for cell in line {
        let current = rows.last_mut().expect("jest co najmniej jedna linia");
        if row_width(current) + cell.width > width && !current.is_empty() {
            rows.push(spaces(indent.min(width / 2)));
        }
        rows.last_mut().expect("jest co najmniej jedna linia").push(cell.clone());
    }
    rows
}

/// Skleja sąsiednie grafemy o tym samym stylu w fragmenty linii.
pub fn to_line(row: Row) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut current = String::new();
    let mut style = Style::new();
    for cell in row {
        if cell.style != style && !current.is_empty() {
            spans.push(Span::styled(std::mem::take(&mut current), style));
        }
        style = cell.style;
        current.push_str(&cell.text);
    }
    if !current.is_empty() {
        spans.push(Span::styled(current, style));
    }
    Line::from(spans)
}

/// Łamie zwykły tekst na linie. Każdy akapit (`\n`) zachowuje swoje wcięcie.
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    text.split('\n')
        .flat_map(|paragraph| wrap_cells(&cells(paragraph, Style::new()), width, 0))
        .map(|row| row.into_iter().map(|cell| cell.text).collect())
        .collect()
}

/// Tekst w jednym stylu, połamany na linie.
pub fn styled(text: &str, width: usize, style: Style, hanging: usize) -> Vec<Line<'static>> {
    text.split('\n').flat_map(|paragraph| wrap_cells(&cells(paragraph, style), width, hanging)).map(to_line).collect()
}

fn code_style() -> Style {
    Style::new().fg(Color::Yellow)
}

fn block_style() -> Style {
    Style::new().fg(Color::Cyan)
}

fn header_style() -> Style {
    Style::new().add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
}

/// Pozycja gwiazdki zamykającej kursywę: nie po spacji i nie jako część `**`.
fn closing_star(text: &str) -> Option<usize> {
    text.char_indices().find_map(|(index, c)| {
        let before = &text[..index];
        let alone = !before.ends_with('*') && !text[index + c.len_utf8()..].starts_with('*');
        (c == '*' && index > 0 && alone && !before.ends_with(char::is_whitespace)).then_some(index)
    })
}

/// Formatowanie w obrębie linii: `**pogrubienie**`, `*kursywa*`, `` `kod` ``, `~~skreślenie~~`.
/// Znacznik bez zamknięcia zostaje zwykłym tekstem. Podkreślników nie interpretujemy, bo psułoby to nazwy typu `snake_case`.
pub fn inline(text: &str, base: Style) -> Row {
    let mut out = Row::new();
    let mut plain = String::new();
    let mut index = 0;
    let flush = |plain: &mut String, out: &mut Row| {
        if !plain.is_empty() {
            out.extend(cells(plain, base));
            plain.clear();
        }
    };
    while index < text.len() {
        let rest = &text[index..];
        if let Some(escaped) = rest.strip_prefix('\\').and_then(|after| after.chars().next()).filter(|c| "*`~\\#".contains(*c)) {
            plain.push(escaped);
            index += 1 + escaped.len_utf8();
            continue;
        }
        if let Some((after, end)) = rest.strip_prefix('`').and_then(|after| Some((after, after.find('`').filter(|end| *end > 0)?))) {
            flush(&mut plain, &mut out);
            out.extend(cells(&after[..end], base.patch(code_style())));
            index += end + 2;
            continue;
        }
        let pair = [("**", Modifier::BOLD), ("~~", Modifier::CROSSED_OUT)].into_iter().find_map(|(mark, modifier)| {
            let after = rest.strip_prefix(mark)?;
            Some((after, after.find(mark).filter(|end| *end > 0)?, modifier))
        });
        if let Some((after, end, modifier)) = pair {
            flush(&mut plain, &mut out);
            out.extend(inline(&after[..end], base.add_modifier(modifier)));
            index += end + 4;
            continue;
        }
        if let Some(after) = rest.strip_prefix('*').filter(|after| after.chars().next().is_some_and(|c| !c.is_whitespace() && c != '*')) {
            if let Some(end) = closing_star(after) {
                flush(&mut plain, &mut out);
                out.extend(inline(&after[..end], base.add_modifier(Modifier::ITALIC)));
                index += end + 2;
                continue;
            }
        }
        let next = rest.chars().next().expect("index wskazuje na początek znaku");
        plain.push(next);
        index += next.len_utf8();
    }
    flush(&mut plain, &mut out);
    out
}

/// Szerokość punktora listy razem ze spacją po nim: `- `, `* `, `+ `, `• `, `1. `, `2) `. Zero, gdy linia nie jest punktem listy.
fn marker_width(body: &str) -> usize {
    if ["- ", "* ", "+ ", "• "].iter().any(|marker| body.starts_with(marker)) {
        return 2;
    }
    let digits = body.chars().take_while(char::is_ascii_digit).count();
    let after = &body[digits..];
    if (1..=3).contains(&digits) && (after.starts_with(". ") || after.starts_with(") ")) {
        digits + 2
    } else {
        0
    }
}

/// Wyrównanie kolumny w tabeli Markdown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Align {
    Left,
    Center,
    Right,
}

/// Dzieli wiersz tabeli Markdown na surowe teksty komórek (odrzuca skrajne `|`, obsługuje `\|`).
fn split_table_cells(line: &str) -> Vec<String> {
    let trimmed = line.trim();
    let inner = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let inner = if inner.ends_with('|') && !inner.ends_with("\\|") {
        &inner[..inner.len() - 1]
    } else {
        inner
    };
    let mut cells = Vec::new();
    let mut current = String::new();
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' && chars.peek() == Some(&'|') {
            current.push('|');
            chars.next();
        } else if c == '|' {
            cells.push(current.trim().to_string());
            current.clear();
        } else {
            current.push(c);
        }
    }
    cells.push(current.trim().to_string());
    cells
}

/// Sprawdza, czy linia jest wierszem separatora tabeli GFM (np. `| :--- | :---: | ---: |`).
fn parse_table_delimiter(line: &str) -> Option<Vec<Align>> {
    let trimmed = line.trim();
    if !trimmed.contains('|') || !trimmed.contains('-') {
        return None;
    }
    let parts = split_table_cells(trimmed);
    if parts.is_empty() {
        return None;
    }
    let mut aligns = Vec::with_capacity(parts.len());
    for part in parts {
        let p = part.trim();
        if p.is_empty() {
            return None;
        }
        let left = p.starts_with(':');
        let right = p.ends_with(':');
        let core = p.trim_start_matches(':').trim_end_matches(':');
        if core.len() < 3 || !core.chars().all(|c| c == '-') {
            return None;
        }
        let align = match (left, right) {
            (true, true) => Align::Center,
            (false, true) => Align::Right,
            _ => Align::Left,
        };
        aligns.push(align);
    }
    Some(aligns)
}

/// Rysuje tabelę Markdown (z ramkami Unicode, wyrównaniem kolumn, stylami inline i zawijaniem w wąskim oknie).
fn render_table(header_line: &str, aligns: &[Align], body_lines: &[&str], max_width: usize) -> Vec<Row> {
    let cols = aligns.len().max(1);
    let border_style = Style::new().add_modifier(Modifier::DIM);
    let head_base = Style::new().add_modifier(Modifier::BOLD);

    let parse_row = |raw: &str, base: Style| -> Vec<Row> {
        let mut parsed: Vec<Row> = split_table_cells(raw).into_iter().map(|c| inline(&c, base)).collect();
        parsed.truncate(cols);
        while parsed.len() < cols {
            parsed.push(Row::new());
        }
        parsed
    };

    let header_cells = parse_row(header_line, head_base);
    let body_rows: Vec<Vec<Row>> = body_lines.iter().map(|l| parse_row(l, Style::new())).collect();

    // Naturalna szerokość każdej kolumny (co najmniej 3 kolumny terminala).
    let mut col_widths = vec![3usize; cols];
    for row in std::iter::once(&header_cells).chain(body_rows.iter()) {
        for (i, cell) in row.iter().enumerate() {
            col_widths[i] = col_widths[i].max(row_width(cell));
        }
    }

    // Ramki i odstępy zajmują: 1 (lewa) + cols * 2 (spacje wokół treści) + (cols - 1) (separatory) + 1 (prawa) = 3 * cols + 1.
    let chrome = 3 * cols + 1;
    let available = max_width.saturating_sub(chrome).max(cols * 3);
    while col_widths.iter().sum::<usize>() > available {
        // Zwężamy najszerszą kolumnę o 1, aż tabela zmieści się w oknie terminala (minimum 3 na kolumnę).
        let Some((widest_idx, &w)) = col_widths.iter().enumerate().max_by_key(|(_, &w)| w) else {
            break;
        };
        if w <= 3 {
            break;
        }
        col_widths[widest_idx] -= 1;
    }

    let hrule = |left: &str, mid: &str, right: &str| -> Row {
        let mut s = String::from(left);
        for (i, &w) in col_widths.iter().enumerate() {
            if i > 0 {
                s.push_str(mid);
            }
            s.push_str(&"─".repeat(w + 2));
        }
        s.push_str(right);
        cells(&s, border_style)
    };

    let pad_cell = |content: &Row, target: usize, align: Align| -> Row {
        let w = row_width(content);
        let pad = target.saturating_sub(w);
        let (left_pad, right_pad) = match align {
            Align::Left => (0, pad),
            Align::Right => (pad, 0),
            Align::Center => (pad / 2, pad - pad / 2),
        };
        let mut out = spaces(left_pad);
        out.extend(content.iter().cloned());
        out.extend(spaces(right_pad));
        out
    };

    let render_logical_row = |logical: &[Row]| -> Vec<Row> {
        let wrapped_cols: Vec<Vec<Row>> = logical
            .iter()
            .enumerate()
            .map(|(i, cell)| {
                let w = col_widths[i];
                if cell.is_empty() {
                    vec![Row::new()]
                } else if w >= 8 {
                    wrap_cells(cell, w, 0)
                } else {
                    hard_wrap(cell, w.max(1), 0)
                }
            })
            .collect();
        let height = wrapped_cols.iter().map(Vec::len).max().unwrap_or(1);
        let mut visual_rows = Vec::with_capacity(height);
        for line_idx in 0..height {
            let mut row = cells("│", border_style);
            for (col_idx, col_lines) in wrapped_cols.iter().enumerate() {
                row.extend(spaces(1));
                let empty = Row::new();
                let piece = col_lines.get(line_idx).unwrap_or(&empty);
                let align = aligns.get(col_idx).copied().unwrap_or(Align::Left);
                row.extend(pad_cell(piece, col_widths[col_idx], align));
                row.extend(spaces(1));
                row.extend(cells("│", border_style));
            }
            visual_rows.push(row);
        }
        visual_rows
    };

    let mut out = Vec::new();
    out.push(hrule("┌", "┬", "┐"));
    out.extend(render_logical_row(&header_cells));
    out.push(hrule("├", "┼", "┤"));
    for body_row in &body_rows {
        out.extend(render_logical_row(body_row));
    }
    out.push(hrule("└", "┴", "┘"));
    out
}

/// Odpowiedź modelu z podstawowym Markdownem (w tym tabelami GFM), połamana na linie o szerokości `width`.
/// `prefix` (np. znacznik autora) trafia na początek pierwszej linii.
pub fn markdown(text: &str, width: usize, prefix: Row) -> Vec<Line<'static>> {
    let mut rows: Vec<Row> = Vec::new();
    let mut prefix = Some(prefix).filter(|p| !p.is_empty());
    let mut in_code = false;
    let raw_lines: Vec<&str> = text.split('\n').collect();
    let mut idx = 0;
    while idx < raw_lines.len() {
        let raw = raw_lines[idx];
        let trimmed = raw.trim_start();
        let lead = raw.len() - trimmed.len();
        let fence = trimmed.starts_with("```");

        // Tabela Markdown: wiersz z `|`, a bezpośrednio pod nim poprawny separator kolumn `| --- | --- |`.
        if !in_code && !fence && trimmed.contains('|') {
            if let Some(aligns) = raw_lines.get(idx + 1).and_then(|next| parse_table_delimiter(next)) {
                let header_cols = split_table_cells(trimmed).len();
                if header_cols == aligns.len() {
                    if let Some(prefix) = prefix.take() {
                        rows.push(prefix);
                    }
                    let mut end = idx + 2;
                    while let Some(&candidate) = raw_lines.get(end) {
                        let c_trim = candidate.trim();
                        if c_trim.is_empty() || c_trim.starts_with("```") || !c_trim.contains('|') {
                            break;
                        }
                        end += 1;
                    }
                    rows.extend(render_table(trimmed, &aligns, &raw_lines[idx + 2..end], width));
                    idx = end;
                    continue;
                }
            }
        }

        let hashes = trimmed.chars().take_while(|c| *c == '#').count();
        let header = !in_code && (1..=6).contains(&hashes) && trimmed[hashes..].starts_with(' ');
        let rule = !in_code && trimmed.len() >= 3 && ["-", "*", "_"].iter().any(|c| trimmed.chars().all(|x| c.starts_with(x)));
        // Znacznik autora staje w jednej linii z tekstem; przed nagłówkiem, blokiem kodu i linią poziomą dostaje własną.
        if fence || in_code || header || rule {
            if let Some(prefix) = prefix.take() {
                rows.push(prefix);
            }
        }
        if fence {
            in_code = !in_code;
            idx += 1;
            continue;
        }
        if in_code {
            rows.extend(hard_wrap(&cells(&format!("  {raw}"), block_style()), width, 2));
        } else if header {
            rows.extend(wrap_cells(&inline(trimmed[hashes..].trim(), header_style()), width, 0));
        } else if rule {
            rows.push(cells(&"─".repeat(width.clamp(8, 40)), Style::new().add_modifier(Modifier::DIM)));
        } else {
            let (body, base, quote) = match trimmed.strip_prefix("> ") {
                Some(quoted) => (quoted, Style::new().add_modifier(Modifier::ITALIC), "│ "),
                None => (trimmed, Style::new(), ""),
            };
            let hanging = marker_width(body) + quote.len().min(2);
            // Gwiazdka jako punktor nie może zostać wzięta za początek kursywy.
            let body = match body.strip_prefix("* ") {
                Some(item) => format!("• {item}"),
                None => body.to_string(),
            };
            let mut line = prefix.take().unwrap_or_default();
            line.extend(spaces(lead));
            line.extend(cells(quote, Style::new().add_modifier(Modifier::DIM)));
            line.extend(inline(&body, base));
            rows.extend(wrap_cells(&line, width, hanging));
        }
        idx += 1;
    }
    if let Some(prefix) = prefix {
        rows.push(prefix);
    }
    rows.into_iter().map(to_line).collect()
}

/// Pole edycji: tekst i kursor. Kursor stoi zawsze na granicy grafemu.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Editor {
    text: String,
    /// Pozycja kursora w bajtach.
    cursor: usize,
}

impl Editor {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Podmienia tekst; kursor staje na końcu.
    pub fn set(&mut self, text: &str) {
        self.text = text.to_string();
        self.cursor = self.text.len();
    }

    pub fn take(&mut self) -> String {
        self.cursor = 0;
        std::mem::take(&mut self.text)
    }

    pub fn clear(&mut self) {
        self.take();
    }

    pub fn insert(&mut self, text: &str) {
        self.text.insert_str(self.cursor, text);
        self.cursor += text.len();
    }

    fn previous(&self) -> usize {
        self.text[..self.cursor].grapheme_indices(true).next_back().map_or(0, |(index, _)| index)
    }

    fn next(&self) -> usize {
        self.text[self.cursor..].graphemes(true).next().map_or(self.text.len(), |g| self.cursor + g.len())
    }

    /// Początek słowa przed kursorem.
    fn word_start(&self) -> usize {
        let before = self.text[..self.cursor].trim_end();
        before.rfind(char::is_whitespace).map_or(0, |space| space + before[space..].chars().next().map_or(1, char::len_utf8))
    }

    /// Koniec słowa za kursorem.
    fn word_end(&self) -> usize {
        let after = &self.text[self.cursor..];
        let skipped = after.len() - after.trim_start().len();
        after[skipped..].find(char::is_whitespace).map_or(self.text.len(), |space| self.cursor + skipped + space)
    }

    pub fn left(&mut self) {
        self.cursor = self.previous();
    }

    pub fn right(&mut self) {
        self.cursor = self.next();
    }

    pub fn word_left(&mut self) {
        self.cursor = self.word_start();
    }

    pub fn word_right(&mut self) {
        self.cursor = self.word_end();
    }

    pub fn home(&mut self) {
        self.cursor = 0;
    }

    pub fn end(&mut self) {
        self.cursor = self.text.len();
    }

    /// Usuwa grafem przed kursorem.
    pub fn backspace(&mut self) {
        let start = self.previous();
        self.text.drain(start..self.cursor);
        self.cursor = start;
    }

    /// Usuwa grafem pod kursorem.
    pub fn delete(&mut self) {
        let end = self.next();
        self.text.drain(self.cursor..end);
    }

    pub fn delete_word_back(&mut self) {
        let start = self.word_start();
        self.text.drain(start..self.cursor);
        self.cursor = start;
    }

    pub fn kill_to_start(&mut self) {
        self.text.drain(..self.cursor);
        self.cursor = 0;
    }

    pub fn kill_to_end(&mut self) {
        self.text.truncate(self.cursor);
    }

    /// Zakresy bajtów kolejnych linii po zawinięciu do `width` kolumn. Linia łamie się po spacji,
    /// a gdy słowo jest dłuższe niż pole, w środku słowa. Żaden znak nie znika: to edytor, nie podgląd.
    pub fn lines(&self, width: usize) -> Vec<(usize, usize)> {
        let width = width.max(1);
        let mut ranges = Vec::new();
        let (mut start, mut used, mut after_space) = (0, 0, None::<usize>);
        for (index, grapheme) in self.text.grapheme_indices(true) {
            let columns = self::width(grapheme);
            if used + columns > width && index > start {
                let cut = after_space.filter(|cut| *cut > start && *cut <= index).unwrap_or(index);
                ranges.push((start, cut));
                start = cut;
                used = self::width(&self.text[start..index]);
                after_space = None;
            }
            used += columns;
            if grapheme == " " {
                after_space = Some(index + grapheme.len());
            }
        }
        ranges.push((start, self.text.len()));
        ranges
    }

    /// Wiersz i kolumna kursora w polu o szerokości `width`. Kursor za pełną linią przechodzi na początek następnej.
    pub fn position(&self, width: usize) -> (usize, usize) {
        let width = width.max(1);
        let ranges = self.lines(width);
        let row = ranges.iter().rposition(|(start, _)| *start <= self.cursor).unwrap_or(0);
        let column = self::width(&self.text[ranges[row].0..self.cursor]);
        if column >= width {
            (row + 1, 0)
        } else {
            (row, column)
        }
    }

    /// Ustawia kursor w podanym wierszu, możliwie blisko podanej kolumny.
    fn place(&mut self, range: (usize, usize), column: usize) {
        let mut used = 0;
        self.cursor = range.0;
        for grapheme in self.text[range.0..range.1].graphemes(true) {
            // Koniec linii, która nie jest ostatnia, to już początek następnej: kursor zostaje przed ostatnim znakiem.
            let leaves_line = self.cursor + grapheme.len() >= range.1 && range.1 < self.text.len();
            if used + self::width(grapheme) > column || leaves_line {
                break;
            }
            used += self::width(grapheme);
            self.cursor += grapheme.len();
        }
    }

    /// Przesuwa kursor o wiersz w górę. `false`, gdy kursor jest już w pierwszym wierszu.
    pub fn up(&mut self, width: usize) -> bool {
        let (row, column) = self.position(width);
        let ranges = self.lines(width);
        match row.checked_sub(1).and_then(|above| ranges.get(above)) {
            Some(range) => {
                self.place(*range, column);
                true
            }
            None => false,
        }
    }

    /// Przesuwa kursor o wiersz w dół. `false`, gdy kursor jest już w ostatnim wierszu.
    pub fn down(&mut self, width: usize) -> bool {
        let (row, column) = self.position(width);
        let ranges = self.lines(width);
        match ranges.get(row + 1) {
            Some(range) => {
                self.place(*range, column);
                true
            }
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(lines: &[Line<'static>]) -> Vec<String> {
        lines.iter().map(|line| line.spans.iter().map(|span| span.content.as_ref()).collect()).collect()
    }

    /// Style kolejnych fragmentów linii: (tekst, styl).
    fn spans(line: &Line<'static>) -> Vec<(String, Style)> {
        line.spans.iter().map(|span| (span.content.to_string(), span.style)).collect()
    }

    #[test]
    fn wraps_words_keeps_indent_and_cuts_long_words() {
        assert_eq!(wrap("ala ma kota i psa", 8), ["ala ma", "kota i", "psa"]);
        assert_eq!(wrap("  wcięty tekst jest długi", 12), ["  wcięty", "  tekst jest", "  długi"]);
        assert_eq!(wrap("abcdefghijkl", 8), ["abcdefgh", "ijkl"]);
        assert_eq!(wrap("a\n\nb", 8), ["a", "", "b"]);
    }

    #[test]
    fn wrapping_counts_terminal_columns_not_characters() {
        // Każde kółko zajmuje dwie kolumny: pięć kółek to dziesięć kolumn, choć tylko pięć znaków.
        assert_eq!(width("🔴🟡⚪"), 6);
        assert_eq!(wrap("🔴🟡⚪🔴🟡", 8), ["🔴🟡⚪🔴", "🟡"]);
        for line in wrap("🔴 pilne 🟡 ważne ⚪ kiedyś 🔴 pilne 🟡 ważne ⚪ kiedyś", 12) {
            assert!(width(&line) <= 12, "linia „{line}” ma {} kolumn", width(&line));
        }
        // Znak z akcentem łączącym to jeden grafem o szerokości jednej kolumny.
        assert_eq!(cells("e\u{301}", Style::new()).len(), 1);
        assert_eq!(width("zażółć"), 6);
        assert_eq!(wrap("表示テスト表示テスト", 8), ["表示テス", "ト表示テ", "スト"]);
    }

    #[test]
    fn markdown_turns_marks_into_styles() {
        let lines = markdown("Zwykły **gruby** i `kod` oraz *pochyły* i ~~stary~~.", 80, Row::new());
        let bold = Style::new().add_modifier(Modifier::BOLD);
        assert_eq!(
            spans(&lines[0]),
            [
                ("Zwykły ".to_string(), Style::new()),
                ("gruby".to_string(), bold),
                (" i ".to_string(), Style::new()),
                ("kod".to_string(), code_style()),
                (" oraz ".to_string(), Style::new()),
                ("pochyły".to_string(), Style::new().add_modifier(Modifier::ITALIC)),
                (" i ".to_string(), Style::new()),
                ("stary".to_string(), Style::new().add_modifier(Modifier::CROSSED_OUT)),
                (".".to_string(), Style::new()),
            ]
        );
        assert_eq!(texts(&lines), ["Zwykły gruby i kod oraz pochyły i stary."], "znaczniki nie są wypisywane");

        // Kod w pogrubieniu jest i gruby, i w kolorze kodu; gwiazdki w kodzie zostają.
        let nested = markdown("**ważne `a*b`**", 80, Row::new());
        assert_eq!(spans(&nested[0]), [("ważne".to_string(), bold), (" ".to_string(), Style::new()), ("a*b".to_string(), bold.patch(code_style()))]);

        // Niezamknięte znaczniki, mnożenie i nazwy z podkreślnikami zostają tekstem.
        for literal in ["2 * 3 * 4", "**nie zamknięte", "nazwa snake_case_x i __init__", "sam ` znak", "a ** b"] {
            assert_eq!(texts(&markdown(literal, 80, Row::new())), [literal], "{literal}");
            assert!(spans(&markdown(literal, 80, Row::new())[0]).iter().all(|(_, style)| *style == Style::new()), "{literal}");
        }
        assert_eq!(texts(&markdown("gwiazdka \\* i \\`", 80, Row::new())), ["gwiazdka * i `"]);
    }

    #[test]
    fn markdown_handles_headers_code_blocks_and_lists() {
        let text = "# Plan na dziś\nWstęp.\n```rust\nfn main() {\n    let x = 1;\n}\n```\n- pierwszy punkt jest na tyle długi, że się zawija\n* drugi\n1. trzeci\n> cytat\n---";
        let lines = markdown(text, 30, Row::new());
        assert_eq!(
            texts(&lines),
            [
                "Plan na dziś",
                "Wstęp.",
                "  fn main() {",
                "      let x = 1;",
                "  }",
                "- pierwszy punkt jest na tyle",
                "  długi, że się zawija",
                "• drugi",
                "1. trzeci",
                "│ cytat",
                "──────────────────────────────",
            ]
        );
        assert!(spans(&lines[0]).iter().all(|(_, style)| *style == header_style()), "nagłówek jest gruby i podkreślony, razem ze spacjami");
        assert_eq!(spans(&lines[3]), [("      let x = 1;".to_string(), block_style())], "blok kodu zachowuje wcięcia i ma swój kolor");

        // W bloku kodu nic nie jest interpretowane, a długa linia jest cięta, nie gubiona.
        let code = markdown("```\nlet **x** = `1`; // # nie nagłówek, bardzo długa linia kodu\n```", 24, Row::new());
        assert_eq!(texts(&code), ["  let **x** = `1`; // # ", "  nie nagłówek, bardzo d", "  ługa linia kodu"]);
    }

    #[test]
    fn author_tag_shares_the_first_line_with_the_text() {
        let tag = cells("[borys] ", Style::new().fg(Color::Cyan));
        let lines = markdown("Pierwsze **zdanie** odpowiedzi jest długie.\nDrugie.", 24, tag.clone());
        assert_eq!(texts(&lines), ["[borys] Pierwsze zdanie", "odpowiedzi jest długie.", "Drugie."]);
        assert_eq!(lines[0].spans[0].style.fg, Some(Color::Cyan));
        // Przed nagłówkiem i blokiem kodu znacznik dostaje własną linię.
        assert_eq!(texts(&markdown("# Tytuł\ntekst", 24, tag.clone())), ["[borys] ", "Tytuł", "tekst"]);
        assert_eq!(texts(&markdown("", 24, tag)), ["[borys]"]);
    }

    #[test]
    fn markdown_renders_gfm_tables_with_alignment_inline_styles_and_wrapping() {
        let md = "| Projekt | Pamięć | Tokeny |\n| :--- | :---: | ---: |\n| **COMES** | `SQLite` | 420 |\n| Hermes | plik | 4100 |";
        let tag = cells("[claude] ", Style::new().fg(Color::Cyan));
        let lines = markdown(md, 60, tag);
        let out = texts(&lines);
        assert_eq!(
            out,
            [
                "[claude] ",
                "┌─────────┬────────┬────────┐",
                "│ Projekt │ Pamięć │ Tokeny │",
                "├─────────┼────────┼────────┤",
                "│ COMES   │ SQLite │    420 │",
                "│ Hermes  │  plik  │   4100 │",
                "└─────────┴────────┴────────┘",
            ]
        );

        // W wąskim oknie komórki zawijają się w pionie, a tabela nie rozrywa pionowych ramek.
        let narrow = texts(&markdown("| Kolumna | Opis |\n| --- | --- |\n| COMES | pamięć grafowa w lokalnym SQLite |", 28, Row::new()));
        for row in &narrow {
            assert!(width(row) <= 28, "wiersz za szeroki ({} > 28): {row}", width(row));
        }
        assert!(narrow.len() >= 6, "długa komórka zawinęła się na kilka linii:\n{}", narrow.join("\n"));
    }

    #[test]
    fn editor_moves_the_cursor_and_edits_in_the_middle() {
        let mut editor = Editor::default();
        editor.insert("ac");
        editor.left();
        editor.insert("b");
        assert_eq!((editor.text(), editor.position(80)), ("abc", (0, 2)));
        editor.home();
        editor.delete();
        editor.insert("Ż");
        assert_eq!(editor.text(), "Żbc");
        editor.end();
        editor.backspace();
        editor.left();
        editor.backspace();
        assert_eq!((editor.text(), editor.position(80)), ("b", (0, 0)));
        // Na brzegach nic się nie dzieje.
        editor.left();
        editor.backspace();
        editor.end();
        editor.right();
        editor.delete();
        assert_eq!(editor.text(), "b");

        // Emoji i znak z akcentem łączącym to po jednym kroku kursora i jedno usunięcie.
        editor.set("a🔴e\u{301}b");
        editor.left();
        editor.left();
        assert_eq!(editor.position(80), (0, 3), "kursor stoi za kółkiem, które zajmuje dwie kolumny");
        editor.backspace();
        assert_eq!(editor.text(), "ae\u{301}b");
        editor.delete();
        assert_eq!(editor.text(), "ab");

        editor.set("jedno drugie trzecie");
        editor.word_left();
        editor.word_left();
        editor.insert("X");
        assert_eq!(editor.text(), "jedno Xdrugie trzecie");
        editor.word_right();
        editor.delete_word_back();
        assert_eq!(editor.text(), "jedno  trzecie");
        editor.kill_to_end();
        assert_eq!(editor.text(), "jedno ");
        editor.kill_to_start();
        assert!(editor.is_empty());
    }

    #[test]
    fn editor_wraps_long_text_and_moves_between_visual_lines() {
        let mut editor = Editor::default();
        editor.set("pierwsze drugie trzecie czwarte");
        let lines: Vec<&str> = editor.lines(10).iter().map(|(a, b)| &editor.text()[*a..*b]).collect();
        assert_eq!(lines, ["pierwsze ", "drugie ", "trzecie ", "czwarte"], "łamanie po spacji, bez gubienia znaków");
        assert_eq!(editor.position(10), (3, 7));

        assert!(editor.up(10));
        assert_eq!(editor.position(10), (2, 7));
        editor.insert("!");
        assert_eq!(editor.text(), "pierwsze drugie trzecie! czwarte");
        assert!(editor.up(10) && editor.up(10));
        assert!(!editor.up(10), "z pierwszej linii nie ma dokąd iść w górę");
        assert_eq!(editor.position(10).0, 0);
        assert!(editor.down(10));
        assert_eq!(editor.position(10).0, 1);
        editor.end();
        assert!(!editor.down(10));

        // Słowo dłuższe niż pole jest cięte, a kursor za pełną linią przechodzi do następnej.
        editor.set("abcdefghijklmnopqrstuvwxyz");
        assert_eq!(editor.lines(10), [(0, 10), (10, 20), (20, 26)]);
        editor.set("abcdefghij");
        assert_eq!(editor.position(10), (1, 0));
        // Dwukolumnowe znaki łamią się tak, żeby linia nie wyszła poza pole.
        editor.set("🔴🔴🔴🔴🔴🔴");
        assert_eq!(editor.lines(5), [(0, 8), (8, 16), (16, 24)], "po dwa kółka (cztery kolumny) w polu szerokim na pięć");
    }
}
