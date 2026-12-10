//! Relational SQLite store (typed columns + indexes, no JSON-blob bucket).
use crate::{
    model::{
        AppPaths, AttestationKind, CachedVerifiedHash, Collection, FontFace, FontOrigin,
        LicenseKind, OperationEntry, UserAttestation,
    },
    scan::path_key,
};
use anyhow::{Context, Result};
use rusqlite::{Connection, TransactionBehavior, params};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
    time::Duration,
};

const SCHEMA_VERSION: i64 = 3;

pub struct Store {
    conn: Mutex<Connection>,
}

impl Store {
    pub fn open(paths: &AppPaths) -> Result<Self> {
        paths.ensure()?;
        let mut conn = Connection::open(&paths.database).context("open sqlite database")?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;

        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version: i64 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
        anyhow::ensure!(
            version <= SCHEMA_VERSION,
            "database schema {version} is newer than supported {SCHEMA_VERSION}"
        );
        if version == 0 {
            tx.execute_batch(
                "
                CREATE TABLE fonts (
                    id TEXT PRIMARY KEY NOT NULL,
                    path_key TEXT NOT NULL,
                    path TEXT NOT NULL,
                    face_index INTEGER NOT NULL,
                    family TEXT NOT NULL,
                    subfamily TEXT NOT NULL,
                    full_name TEXT NOT NULL,
                    version TEXT NOT NULL,
                    manufacturer TEXT NOT NULL,
                    sha256 TEXT NOT NULL,
                    origin TEXT NOT NULL,
                    format TEXT NOT NULL,
                    glyph_count INTEGER NOT NULL,
                    is_variable INTEGER NOT NULL,
                    activated INTEGER NOT NULL DEFAULT 0,
                    UNIQUE(path_key, face_index)
                );
                CREATE INDEX idx_fonts_sha256 ON fonts(sha256);
                CREATE INDEX idx_fonts_family ON fonts(family COLLATE NOCASE);
                CREATE INDEX idx_fonts_origin ON fonts(origin);

                CREATE TABLE collections (
                    name TEXT PRIMARY KEY NOT NULL COLLATE NOCASE,
                    active INTEGER NOT NULL DEFAULT 0
                );
                CREATE TABLE collection_members (
                    collection_name TEXT NOT NULL COLLATE NOCASE
                        REFERENCES collections(name) ON DELETE CASCADE,
                    font_id TEXT NOT NULL,
                    PRIMARY KEY (collection_name, font_id)
                );
                CREATE TABLE favorites (
                    font_id TEXT PRIMARY KEY NOT NULL
                );
                CREATE TABLE folders (
                    path_key TEXT PRIMARY KEY NOT NULL,
                    path TEXT NOT NULL
                );
                CREATE TABLE settings (
                    key TEXT PRIMARY KEY NOT NULL,
                    value TEXT NOT NULL
                );
                CREATE TABLE operations (
                    id TEXT PRIMARY KEY NOT NULL,
                    created_at TEXT NOT NULL,
                    kind TEXT NOT NULL,
                    scope TEXT NOT NULL,
                    status TEXT NOT NULL,
                    path TEXT NOT NULL,
                    backup_path TEXT,
                    message TEXT NOT NULL
                );
                PRAGMA user_version = 2;
                ",
            )?;
        }
        if version < 3 {
            tx.execute_batch(
                "
                ALTER TABLE fonts ADD COLUMN copyright TEXT NOT NULL DEFAULT '';
                ALTER TABLE fonts ADD COLUMN license_text TEXT NOT NULL DEFAULT '';
                ALTER TABLE fonts ADD COLUMN license_url TEXT NOT NULL DEFAULT '';
                CREATE TABLE IF NOT EXISTS verified_hashes (
                    sha256 TEXT PRIMARY KEY NOT NULL,
                    family_id TEXT NOT NULL,
                    family_name TEXT NOT NULL,
                    license_kind TEXT NOT NULL,
                    source_url TEXT NOT NULL,
                    license_url TEXT NOT NULL,
                    verified_at TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS user_attestations (
                    sha256 TEXT PRIMARY KEY NOT NULL,
                    kind TEXT NOT NULL,
                    note TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );
                PRAGMA user_version = 3;
                ",
            )?;
        }
        tx.commit()?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|_| anyhow::anyhow!("database lock poisoned"))
    }

    pub fn upsert_fonts(&self, faces: &[FontFace]) -> Result<()> {
        let mut conn = self.lock()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO fonts (
                    id, path_key, path, face_index, family, subfamily, full_name,
                    version, manufacturer, copyright, license_text, license_url,
                    sha256, origin, format, glyph_count, is_variable, activated
                 ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18)
                 ON CONFLICT(path_key, face_index) DO UPDATE SET
                    path=excluded.path, family=excluded.family, subfamily=excluded.subfamily,
                    full_name=excluded.full_name, version=excluded.version,
                    manufacturer=excluded.manufacturer, copyright=excluded.copyright,
                    license_text=excluded.license_text, license_url=excluded.license_url,
                    sha256=excluded.sha256, origin=excluded.origin, format=excluded.format,
                    glyph_count=excluded.glyph_count, is_variable=excluded.is_variable",
            )?;
            for f in faces {
                stmt.execute(params![
                    f.id,
                    path_key(&f.path),
                    f.path.to_string_lossy().as_ref(),
                    f.face_index,
                    f.family,
                    f.subfamily,
                    f.full_name,
                    f.version,
                    f.manufacturer,
                    f.copyright,
                    f.license_text,
                    f.license_url,
                    f.sha256,
                    f.origin.as_str(),
                    f.format,
                    f.glyph_count,
                    i32::from(f.is_variable),
                    i32::from(f.activated),
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn load_fonts(&self) -> Result<Vec<FontFace>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT id, path, face_index, family, subfamily, full_name, version,
                    manufacturer, copyright, license_text, license_url,
                    sha256, origin, format, glyph_count, is_variable, activated
             FROM fonts ORDER BY family COLLATE NOCASE, subfamily COLLATE NOCASE",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(FontFace {
                id: row.get(0)?,
                path: PathBuf::from(row.get::<_, String>(1)?),
                face_index: row.get(2)?,
                family: row.get(3)?,
                subfamily: row.get(4)?,
                full_name: row.get(5)?,
                version: row.get(6)?,
                manufacturer: row.get(7)?,
                copyright: row.get(8)?,
                license_text: row.get(9)?,
                license_url: row.get(10)?,
                sha256: row.get(11)?,
                origin: FontOrigin::from_db(&row.get::<_, String>(12)?),
                format: row.get(13)?,
                glyph_count: row.get(14)?,
                is_variable: row.get::<_, i32>(15)? != 0,
                activated: row.get::<_, i32>(16)? != 0,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .context("load fonts from sqlite")
    }

    pub fn remove_font_by_path(&self, path: &Path) -> Result<usize> {
        let deleted = self.lock()?.execute(
            "DELETE FROM fonts WHERE path_key = ?1",
            [path_key(path)],
        )?;
        Ok(deleted)
    }

    /// Removes database rows whose physical font file no longer exists on disk.
    pub fn prune_missing_files(&self) -> Result<usize> {
        let fonts = self.load_fonts()?;
        let mut removed = 0usize;
        let conn = self.lock()?;
        for f in fonts {
            if !f.path.is_file() {
                removed += conn.execute("DELETE FROM fonts WHERE id = ?1", [&f.id])?;
            }
        }
        Ok(removed)
    }

    pub fn set_font_activated(&self, path: &Path, active: bool) -> Result<()> {
        self.lock()?.execute(
            "UPDATE fonts SET activated = ?1 WHERE path_key = ?2",
            params![i32::from(active), path_key(path)],
        )?;
        Ok(())
    }

    pub fn add_folder(&self, path: &Path) -> Result<()> {
        self.lock()?.execute(
            "INSERT OR IGNORE INTO folders (path_key, path) VALUES (?1, ?2)",
            params![path_key(path), path.to_string_lossy().as_ref()],
        )?;
        Ok(())
    }

    pub fn folders(&self) -> Result<Vec<PathBuf>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare("SELECT path FROM folders ORDER BY path")?;
        let rows = stmt.query_map([], |r| Ok(PathBuf::from(r.get::<_, String>(0)?)))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn toggle_favorite(&self, font_id: &str) -> Result<bool> {
        let conn = self.lock()?;
        let exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM favorites WHERE font_id = ?1)",
            [font_id],
            |r| r.get(0),
        )?;
        if exists {
            conn.execute("DELETE FROM favorites WHERE font_id = ?1", [font_id])?;
            Ok(false)
        } else {
            conn.execute("INSERT INTO favorites (font_id) VALUES (?1)", [font_id])?;
            Ok(true)
        }
    }

    pub fn favorites(&self) -> Result<HashSet<String>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare("SELECT font_id FROM favorites")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        Ok(rows.collect::<rusqlite::Result<HashSet<_>>>()?)
    }

    pub fn create_collection(&self, name: &str) -> Result<()> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        self.lock()?.execute(
            "INSERT OR IGNORE INTO collections (name, active) VALUES (?1, 0)",
            [trimmed],
        )?;
        Ok(())
    }

    pub fn collections(&self) -> Result<Vec<Collection>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT c.name, c.active, COUNT(m.font_id)
             FROM collections c
             LEFT JOIN collection_members m ON c.name = m.collection_name
             GROUP BY c.name
             ORDER BY c.name COLLATE NOCASE",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(Collection {
                name: r.get(0)?,
                active: r.get::<_, i32>(1)? != 0,
                member_count: r.get::<_, i64>(2)? as usize,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn toggle_collection_member(&self, collection: &str, font_id: &str) -> Result<bool> {
        let conn = self.lock()?;
        let exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM collection_members WHERE collection_name = ?1 AND font_id = ?2)",
            params![collection, font_id],
            |r| r.get(0),
        )?;
        if exists {
            conn.execute(
                "DELETE FROM collection_members WHERE collection_name = ?1 AND font_id = ?2",
                params![collection, font_id],
            )?;
            Ok(false)
        } else {
            conn.execute(
                "INSERT INTO collection_members (collection_name, font_id) VALUES (?1, ?2)",
                params![collection, font_id],
            )?;
            Ok(true)
        }
    }

    pub fn collection_members(&self, collection: &str) -> Result<HashSet<String>> {
        let conn = self.lock()?;
        let mut stmt =
            conn.prepare("SELECT font_id FROM collection_members WHERE collection_name = ?1")?;
        let rows = stmt.query_map([collection], |r| r.get::<_, String>(0))?;
        Ok(rows.collect::<rusqlite::Result<HashSet<_>>>()?)
    }

    pub fn all_collection_memberships(&self) -> Result<HashMap<String, HashSet<String>>> {
        let conn = self.lock()?;
        let mut stmt =
            conn.prepare("SELECT collection_name, font_id FROM collection_members")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut map: HashMap<String, HashSet<String>> = HashMap::new();
        for pair in rows {
            let (col, fid) = pair?;
            map.entry(col).or_default().insert(fid);
        }
        Ok(map)
    }

    pub fn set_collection_active(&self, collection: &str, active: bool) -> Result<()> {
        self.lock()?.execute(
            "UPDATE collections SET active = ?1 WHERE name = ?2",
            params![i32::from(active), collection],
        )?;
        Ok(())
    }

    pub fn record_operation(&self, entry: &OperationEntry) -> Result<()> {
        self.lock()?.execute(
            "INSERT OR REPLACE INTO operations
             (id, created_at, kind, scope, status, path, backup_path, message)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
            params![
                entry.id,
                entry.created_at,
                entry.kind,
                entry.scope,
                entry.status,
                entry.path.to_string_lossy().as_ref(),
                entry
                    .backup_path
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned()),
                entry.message,
            ],
        )?;
        Ok(())
    }

    pub fn recent_operations(&self, limit: usize) -> Result<Vec<OperationEntry>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT id, created_at, kind, scope, status, path, backup_path, message
             FROM operations ORDER BY created_at DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map([limit as i64], |r| {
            Ok(OperationEntry {
                id: r.get(0)?,
                created_at: r.get(1)?,
                kind: r.get(2)?,
                scope: r.get(3)?,
                status: r.get(4)?,
                path: PathBuf::from(r.get::<_, String>(5)?),
                backup_path: r.get::<_, Option<String>>(6)?.map(PathBuf::from),
                message: r.get(7)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn save_verified_hash(&self, rec: &CachedVerifiedHash) -> Result<()> {
        let kind_json = serde_json::to_string(&rec.license_kind)?;
        self.lock()?.execute(
            "INSERT OR REPLACE INTO verified_hashes
             (sha256, family_id, family_name, license_kind, source_url, license_url, verified_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![
                rec.sha256.to_ascii_lowercase(),
                rec.family_id,
                rec.family_name,
                kind_json,
                rec.source_url,
                rec.license_url,
                rec.verified_at,
            ],
        )?;
        Ok(())
    }

    pub fn load_verified_hashes(&self) -> Result<HashMap<String, CachedVerifiedHash>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT sha256, family_id, family_name, license_kind, source_url, license_url, verified_at
             FROM verified_hashes",
        )?;
        let rows = stmt.query_map([], |r| {
            let kind_str: String = r.get(3)?;
            let license_kind: LicenseKind =
                serde_json::from_str(&kind_str).unwrap_or(LicenseKind::Unknown);
            Ok(CachedVerifiedHash {
                sha256: r.get(0)?,
                family_id: r.get(1)?,
                family_name: r.get(2)?,
                license_kind,
                source_url: r.get(4)?,
                license_url: r.get(5)?,
                verified_at: r.get(6)?,
            })
        })?;
        let mut map = HashMap::new();
        for rec in rows {
            let rec = rec?;
            map.insert(rec.sha256.to_ascii_lowercase(), rec);
        }
        Ok(map)
    }

    pub fn save_attestation(&self, att: &UserAttestation) -> Result<()> {
        self.lock()?.execute(
            "INSERT OR REPLACE INTO user_attestations (sha256, kind, note, updated_at)
             VALUES (?1,?2,?3,?4)",
            params![
                att.sha256.to_ascii_lowercase(),
                att.kind.as_str(),
                att.note,
                att.updated_at,
            ],
        )?;
        Ok(())
    }

    pub fn delete_attestation(&self, sha256: &str) -> Result<()> {
        self.lock()?.execute(
            "DELETE FROM user_attestations WHERE sha256 = ?1",
            [sha256.to_ascii_lowercase()],
        )?;
        Ok(())
    }

    pub fn load_attestations(&self) -> Result<HashMap<String, UserAttestation>> {
        let conn = self.lock()?;
        let mut stmt =
            conn.prepare("SELECT sha256, kind, note, updated_at FROM user_attestations")?;
        let rows = stmt.query_map([], |r| {
            let kind_str: String = r.get(1)?;
            Ok(UserAttestation {
                sha256: r.get(0)?,
                kind: AttestationKind::from_db(&kind_str),
                note: r.get(2)?,
                updated_at: r.get(3)?,
            })
        })?;
        let mut map = HashMap::new();
        for att in rows {
            let att = att?;
            map.insert(att.sha256.to_ascii_lowercase(), att);
        }
        Ok(map)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relational_store_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::new(dir.path().to_path_buf());
        let store = Store::open(&paths).unwrap();
        let face = FontFace {
            id: "f1".into(),
            path: dir.path().join("demo.ttf"),
            face_index: 0,
            family: "Demo".into(),
            subfamily: "Regular".into(),
            full_name: "Demo Regular".into(),
            version: "1.0".into(),
            manufacturer: "Acme".into(),
            copyright: "Copyright Acme".into(),
            license_text: String::new(),
            license_url: String::new(),
            sha256: "0".repeat(64),
            origin: FontOrigin::Folder,
            format: "TTF".into(),
            glyph_count: 256,
            is_variable: false,
            activated: false,
        };
        store.upsert_fonts(&[face]).unwrap();
        assert_eq!(store.load_fonts().unwrap().len(), 1);
        assert!(store.toggle_favorite("f1").unwrap());
        store.create_collection("海报项目").unwrap();
        assert!(store.toggle_collection_member("海报项目", "f1").unwrap());
        assert_eq!(store.collections().unwrap()[0].member_count, 1);

        let att = UserAttestation {
            sha256: "0".repeat(64),
            kind: AttestationKind::PurchasedCommercial,
            note: "订单 #2026-01".into(),
            updated_at: "2026-12-10T00:00:00Z".into(),
        };
        store.save_attestation(&att).unwrap();
        assert_eq!(store.load_attestations().unwrap().len(), 1);
        store.delete_attestation(&"0".repeat(64)).unwrap();
        assert!(store.load_attestations().unwrap().is_empty());
    }
}
