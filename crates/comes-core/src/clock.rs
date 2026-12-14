//! Czas w postaci zrozumiałej dla ludzi i modeli. Graf przechowuje sekundy od epoki Unix;
//! tu zamieniamy je na lokalne daty, bo „wczoraj” ma sens tylko w strefie użytkownika.

use chrono::{DateTime, Datelike, Local, LocalResult, NaiveDate, NaiveDateTime, NaiveTime, TimeZone};

pub use comes_graph::unix_now as now;

const WEEKDAYS: [&str; 7] = ["poniedziałek", "wtorek", "środa", "czwartek", "piątek", "sobota", "niedziela"];

fn local(ts: i64) -> Option<chrono::DateTime<Local>> {
    match Local.timestamp_opt(ts, 0) {
        LocalResult::Single(t) | LocalResult::Ambiguous(t, _) => Some(t),
        LocalResult::None => None,
    }
}

/// „2026-11-16 20:15”. Zero oznacza czas nieznany.
pub fn date_time(ts: i64) -> String {
    match local(ts).filter(|_| ts > 0) {
        Some(t) => t.format("%Y-%m-%d %H:%M").to_string(),
        None => "data nieznana".into(),
    }
}

/// „16.11” albo „?” dla czasu nieznanego. Do zwartych spisów.
pub fn short_date(ts: i64) -> String {
    match local(ts).filter(|_| ts > 0) {
        Some(t) => t.format("%d.%m").to_string(),
        None => "?".into(),
    }
}

/// „2026-11-16, poniedziałek, godzina 20:15”.
pub fn today(now: i64) -> String {
    match local(now) {
        Some(t) => format!("{}, {}, godzina {}", t.format("%Y-%m-%d"), WEEKDAYS[t.weekday().num_days_from_monday() as usize], t.format("%H:%M")),
        None => "data nieznana".into(),
    }
}

/// Ile dni kalendarzowych temu był `ts`, licząc w strefie użytkownika.
pub fn days_ago(ts: i64, now: i64) -> Option<i64> {
    let (then, today) = (local(ts).filter(|_| ts > 0)?, local(now)?);
    Some((today.date_naive() - then.date_naive()).num_days())
}

/// „dzisiaj”, „wczoraj”, „3 dni temu”.
pub fn relative_day(ts: i64, now: i64) -> String {
    match days_ago(ts, now) {
        Some(0) => "dzisiaj".into(),
        Some(1) => "wczoraj".into(),
        Some(2) => "przedwczoraj".into(),
        Some(days) if days > 0 => format!("{days} dni temu"),
        _ => "data nieznana".into(),
    }
}

/// Początek dnia (lokalna północ) `days_back` dni przed `now`.
pub fn day_start(now: i64, days_back: i64) -> i64 {
    let Some(today) = local(now) else { return 0 };
    let day = today.date_naive() - chrono::Duration::days(days_back.max(0));
    match Local.from_local_datetime(&day.and_time(NaiveTime::MIN)) {
        LocalResult::Single(t) | LocalResult::Ambiguous(t, _) => t.timestamp(),
        LocalResult::None => now - days_back.max(0) * 86_400,
    }
}

/// Koniec dnia (`23:59:59` strefy lokalnej) `days_back` dni przed `now`.
pub fn day_end(now: i64, days_back: i64) -> i64 {
    let Some(today) = local(now) else { return now };
    let day = today.date_naive() - chrono::Duration::days(days_back.max(0));
    let end = NaiveTime::from_hms_opt(23, 59, 59).unwrap_or(NaiveTime::MIN);
    match Local.from_local_datetime(&day.and_time(end)) {
        LocalResult::Single(t) | LocalResult::Ambiguous(t, _) => t.timestamp(),
        LocalResult::None => now - days_back.max(0) * 86_400,
    }
}

/// Zamienia opis czasu na sekundy od epoki Unix względem `now`.
/// Rozumie: sekundy Unix (`1797115000`), przesunięcia względne (`-7d`, `-12h`, `-30m`, `7d`),
/// słowa (`now`, `teraz`, `today`, `dzisiaj`, `yesterday`, `wczoraj`), RFC3339,
/// lokalny zapis `YYYY-MM-DD HH:MM[:SS]` oraz samą datę `YYYY-MM-DD` (jako koniec tego dnia, `23:59:59`,
/// żeby pytanie „co wiedziałem 2026-11-16” obejmowało cały ten dzień).
pub fn parse_timestamp(spec: &str, now: i64) -> Result<i64, String> {
    let raw = spec.trim();
    if raw.is_empty() {
        return Err("brak określenia czasu".into());
    }
    let lower = raw.to_lowercase();
    match lower.as_str() {
        "now" | "teraz" | "dzisiaj" | "today" => return Ok(now),
        "yesterday" | "wczoraj" => return Ok(day_end(now, 1)),
        "przedwczoraj" => return Ok(day_end(now, 2)),
        _ => {}
    }
    if let Ok(ts) = raw.parse::<i64>() {
        if ts >= 0 {
            return Ok(ts);
        }
    }
    let rel = lower.strip_prefix('-').unwrap_or(&lower);
    if let Some((num_str, mul)) = rel
        .strip_suffix('d')
        .map(|s| (s, 86_400_i64))
        .or_else(|| rel.strip_suffix('h').map(|s| (s, 3_600)))
        .or_else(|| rel.strip_suffix('m').map(|s| (s, 60)))
        .or_else(|| rel.strip_suffix('s').map(|s| (s, 1)))
    {
        if let Ok(amount) = num_str.trim().parse::<i64>() {
            if amount >= 0 {
                return Ok((now - amount.saturating_mul(mul)).max(0));
            }
        }
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(raw) {
        return Ok(dt.timestamp());
    }
    for fmt in ["%Y-%m-%d %H:%M:%S", "%Y-%m-%d %H:%M", "%Y-%m-%dT%H:%M:%S", "%Y-%m-%dT%H:%M"] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(raw, fmt) {
            if let LocalResult::Single(t) | LocalResult::Ambiguous(t, _) = Local.from_local_datetime(&naive) {
                return Ok(t.timestamp());
            }
        }
    }
    if let Ok(date) = NaiveDate::parse_from_str(raw, "%Y-%m-%d") {
        let end = NaiveTime::from_hms_opt(23, 59, 59).unwrap_or(NaiveTime::MIN);
        if let LocalResult::Single(t) | LocalResult::Ambiguous(t, _) = Local.from_local_datetime(&date.and_time(end)) {
            return Ok(t.timestamp());
        }
    }
    Err(format!(
        "nie rozumiem zapisu czasu \"{raw}\"; podaj datę YYYY-MM-DD, YYYY-MM-DD HH:MM, przesunięcie (np. -7d, -24h, wczoraj) albo sekundy Unix"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_are_counted_on_the_calendar_not_in_24_hour_blocks() {
        // Południe pewnego dnia w strefie lokalnej; dzień wcześniej o 23:00 to „wczoraj”, choć minęło tylko 13 godzin.
        let noon = Local.with_ymd_and_hms(2026, 11, 16, 12, 0, 0).unwrap().timestamp();
        let late_yesterday = Local.with_ymd_and_hms(2026, 11, 15, 23, 0, 0).unwrap().timestamp();
        let early_today = Local.with_ymd_and_hms(2026, 11, 16, 0, 5, 0).unwrap().timestamp();
        assert_eq!(relative_day(late_yesterday, noon), "wczoraj");
        assert_eq!(relative_day(early_today, noon), "dzisiaj");
        assert_eq!(relative_day(noon - 5 * 86_400, noon), "5 dni temu");
        assert_eq!((relative_day(0, noon), date_time(0), short_date(0)), ("data nieznana".into(), "data nieznana".into(), "?".into()));
        assert_eq!(today(noon), "2026-11-16, poniedziałek, godzina 12:00");
        assert_eq!(date_time(late_yesterday), "2026-11-15 23:00");
        assert_eq!(short_date(late_yesterday), "15.11");

        assert_eq!(day_start(noon, 0), Local.with_ymd_and_hms(2026, 11, 16, 0, 0, 0).unwrap().timestamp());
        assert!(day_start(noon, 1) <= late_yesterday && late_yesterday < day_start(noon, 0));

        assert_eq!(parse_timestamp("teraz", noon).unwrap(), noon);
        assert_eq!(parse_timestamp("-2h", noon).unwrap(), noon - 7_200);
        assert_eq!(parse_timestamp("7d", noon).unwrap(), noon - 7 * 86_400);
        assert_eq!(parse_timestamp("1700000000", noon).unwrap(), 1_700_000_000);
        assert_eq!(
            parse_timestamp("2026-11-15", noon).unwrap(),
            Local.with_ymd_and_hms(2026, 11, 15, 23, 59, 59).unwrap().timestamp()
        );
        assert_eq!(
            parse_timestamp("2026-11-15 08:30", noon).unwrap(),
            Local.with_ymd_and_hms(2026, 11, 15, 8, 30, 0).unwrap().timestamp()
        );
        assert!(parse_timestamp("nie-data", noon).is_err());
    }
}
