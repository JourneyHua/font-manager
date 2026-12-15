//! The reconstructible scan index and the user's workspace have separate lifetimes.
use crate::{AppPaths, Workspace, library::Record};
use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use std::{collections::HashMap, path::Path, time::Duration};

pub struct Store {
    pub(crate) db: Connection,
}
impl Store {
    pub fn open(paths: &AppPaths) -> Result<Self> {
        paths.ensure()?;
        let db = Connection::open(&paths.database)?;
        db.busy_timeout(Duration::from_secs(4))?;
        let version: u32 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
        ensure!(version <= 1, "资料库版本过新");
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;
        BEGIN IMMEDIATE;
        CREATE TABLE IF NOT EXISTS files(key TEXT PRIMARY KEY, record TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS workspace(id INTEGER PRIMARY KEY CHECK(id=1), body TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS imports(source TEXT PRIMARY KEY, imported_at TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS receipts(url TEXT NOT NULL, digest TEXT NOT NULL, PRIMARY KEY(url,digest));
        CREATE TABLE IF NOT EXISTS source_pack(id INTEGER PRIMARY KEY CHECK(id=1),body BLOB NOT NULL,digest TEXT NOT NULL,revision INTEGER NOT NULL);
        PRAGMA user_version=1; COMMIT;")?;
        let mut store = Self { db };
        let legacy = paths.root.join("fontmanager2.sqlite3");
        if legacy.is_file() {
            store.import(&legacy, false)?;
        }
        Ok(store)
    }
    pub fn workspace(&self) -> Result<Workspace> {
        let raw: Option<String> = self
            .db
            .query_row("SELECT body FROM workspace WHERE id=1", [], |r| r.get(0))
            .optional()?;
        Ok(raw
            .map(|s| serde_json::from_str(&s))
            .transpose()?
            .unwrap_or_default())
    }
    pub fn save(&self, w: &Workspace) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO workspace VALUES(1,?1)",
            [serde_json::to_string(w)?],
        )?;
        Ok(())
    }
    pub fn records(&self) -> Result<HashMap<String, Record>> {
        let mut q = self.db.prepare("SELECT key,record FROM files")?;
        let rows = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        rows.map(|r| {
            let (k, v) = r?;
            Ok((k, serde_json::from_str(&v)?))
        })
        .collect()
    }
    pub fn save_records(&mut self, records: &HashMap<String, Record>) -> Result<()> {
        let tx = self.db.transaction()?;
        tx.execute("DELETE FROM files", [])?;
        {
            let mut insert = tx.prepare("INSERT INTO files VALUES(?1,?2)")?;
            for (key, r) in records {
                insert.execute(params![key, serde_json::to_string(r)?])?;
            }
        }
        tx.commit()?;
        Ok(())
    }
    pub fn import_v1(&mut self, source: &Path) -> Result<bool> {
        self.import(source, true)
    }
    pub(crate) fn record_receipt(&self, url: &str, digest: &str) -> Result<()> {
        self.db.execute(
            "INSERT OR IGNORE INTO receipts VALUES(?1,?2)",
            [url, digest],
        )?;
        Ok(())
    }
    pub(crate) fn has_receipt(paths: &AppPaths, url: &str, digest: &str) -> Result<bool> {
        let db = Connection::open_with_flags(
            &paths.database,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        Ok(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM receipts WHERE url=?1 AND digest=?2)",
            [url, digest],
            |r| r.get(0),
        )?)
    }
}
