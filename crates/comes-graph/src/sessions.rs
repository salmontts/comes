//! Historia rozmów. Każda rozmowa to osobny wiersz; nowa nigdy nie nadpisuje poprzedniej.
//!
//! Dziennik ma własne połączenie z tym samym plikiem co graf, więc rdzeń może go używać
//! niezależnie od wybranego silnika grafowego.

use std::path::Path;

use rusqlite::{params, Connection, OptionalExtension};

use crate::store::Result;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS sessions (
    id              INTEGER PRIMARY KEY,
    started_at      INTEGER NOT NULL,
    updated_at      INTEGER NOT NULL,
    layout          TEXT NOT NULL,
    summary         TEXT NOT NULL DEFAULT '',
    messages        INTEGER NOT NULL DEFAULT 0,
    transcript_json TEXT NOT NULL DEFAULT '[]'
);
CREATE INDEX IF NOT EXISTS sessions_updated ON sessions(updated_at);
";

/// Nagłówek rozmowy: kiedy była, ile ma wypowiedzi i o czym.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionInfo {
    pub id: i64,
    pub started_at: i64,
    pub updated_at: i64,
    /// Krótkie streszczenie pisane przez model pamięci. Puste, dopóki go nie ma.
    pub summary: String,
    /// Liczba wypowiedzi widocznych dla użytkownika.
    pub messages: usize,
}

/// Cała rozmowa. `layout` i `transcript` to JSON, którego kształt zna tylko rdzeń.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionRecord {
    pub info: SessionInfo,
    pub layout: String,
    pub transcript: String,
}

pub struct SessionLog {
    conn: Connection,
}

impl SessionLog {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        Self::init(conn)
    }

    /// Dziennik bez pliku na dysku, do testów.
    pub fn in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.busy_timeout(std::time::Duration::from_secs(2))?;
        conn.execute_batch(SCHEMA)?;
        Ok(Self { conn })
    }

    /// Zakłada nową, pustą rozmowę i zwraca jej numer.
    pub fn create(&self, at: i64, layout: &str) -> Result<i64> {
        self.conn.execute("INSERT INTO sessions (started_at, updated_at, layout) VALUES (?1, ?1, ?2)", params![at, layout])?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Zapisuje bieżący stan rozmowy. Dotyka tylko jej własnego wiersza.
    pub fn save(&self, id: i64, at: i64, layout: &str, transcript: &str, messages: usize) -> Result<()> {
        self.conn.execute(
            "UPDATE sessions SET updated_at = ?2, layout = ?3, transcript_json = ?4, messages = ?5 WHERE id = ?1",
            params![id, at, layout, transcript, messages as i64],
        )?;
        Ok(())
    }

    pub fn set_summary(&self, id: i64, summary: &str) -> Result<()> {
        self.conn.execute("UPDATE sessions SET summary = ?2 WHERE id = ?1", params![id, summary.trim()])?;
        Ok(())
    }

    fn info(row: &rusqlite::Row<'_>) -> rusqlite::Result<SessionInfo> {
        Ok(SessionInfo {
            id: row.get(0)?,
            started_at: row.get(1)?,
            updated_at: row.get(2)?,
            summary: row.get(3)?,
            messages: row.get::<_, i64>(4)?.max(0) as usize,
        })
    }

    /// Niepuste rozmowy, od najnowszej.
    pub fn list(&self, limit: usize) -> Result<Vec<SessionInfo>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, started_at, updated_at, summary, messages FROM sessions
             WHERE messages > 0 ORDER BY updated_at DESC, id DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], Self::info)?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    pub fn get(&self, id: i64) -> Result<Option<SessionRecord>> {
        let record = self
            .conn
            .query_row(
                "SELECT id, started_at, updated_at, summary, messages, layout, transcript_json FROM sessions WHERE id = ?1",
                params![id],
                |row| Ok(SessionRecord { info: Self::info(row)?, layout: row.get(5)?, transcript: row.get(6)? }),
            )
            .optional()?;
        Ok(record)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sessions_are_kept_side_by_side_and_listed_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("graph.db");
        let log = SessionLog::open(&path).unwrap();
        let first = log.create(100, "A").unwrap();
        log.save(first, 150, "A", "[1]", 2).unwrap();
        log.set_summary(first, "  o grafie  ").unwrap();
        let second = log.create(200, "B").unwrap();
        log.save(second, 250, "B", "[2]", 4).unwrap();
        let empty = log.create(300, "C").unwrap();

        // Zapis jednej rozmowy nie rusza drugiej.
        assert_eq!(log.get(first).unwrap().unwrap().transcript, "[1]");
        let listed: Vec<(i64, usize)> = log.list(10).unwrap().iter().map(|s| (s.id, s.messages)).collect();
        assert_eq!(listed, [(second, 4), (first, 2)], "pusta rozmowa nie jest pokazywana");
        assert_eq!(log.list(1).unwrap().len(), 1);
        assert!(log.get(empty).unwrap().is_some() && log.get(999).unwrap().is_none());

        // Dane przetrwają ponowne otwarcie i współistnieją z grafem w tym samym pliku.
        drop(log);
        let mut graph = crate::SqliteGraph::open(&path).unwrap();
        crate::GraphStore::upsert_node(&mut graph, crate::Space::Project, "Tech", "Rust").unwrap();
        let reopened = SessionLog::open(&path).unwrap();
        let record = reopened.get(first).unwrap().unwrap();
        assert_eq!((record.info.summary.as_str(), record.info.started_at, record.info.updated_at), ("o grafie", 100, 150));
    }
}
