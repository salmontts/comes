//! Czas w postaci zrozumiałej dla ludzi i modeli. Graf przechowuje sekundy od epoki Unix;
//! tu zamieniamy je na lokalne daty, bo „wczoraj” ma sens tylko w strefie użytkownika.

use chrono::{Datelike, Local, LocalResult, NaiveTime, TimeZone};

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
    }
}
