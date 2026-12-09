//! SQLite-backed library metadata. Font files are never changed by this module.
use crate::{
    model::{AppPaths, FontFace, FontOrigin, LicenseEvidence},
    scan::path_key,
};
use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
    time::Duration,
};

const SCHEMA_VERSION: i64 = 1;

/// Connections are serialized so UI and worker threads can safely share a store.
pub struct Store {
    connection: Mutex<Connection>,
}

impl Store {
    pub fn open(paths: &AppPaths) -> Result<Self> {
        paths.ensure()?;
        if let Some(parent) = paths.database.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut connection = Connection::open(&paths.database).context("open library database")?;
        connection.busy_timeout(Duration::from_secs(5))?;
        connection.pragma_update(None, "foreign_keys", "ON")?;
        connection.pragma_update(None, "journal_mode", "WAL")?;
        connection.pragma_update(None, "synchronous", "NORMAL")?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version: i64 =
            transaction.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version > SCHEMA_VERSION {
            bail!("database schema {version} is newer than supported schema {SCHEMA_VERSION}");
        }
        if version == 0 {
            transaction.execute_batch("
                CREATE TABLE fonts (
                    id TEXT PRIMARY KEY NOT NULL, path_key TEXT NOT NULL, face_index INTEGER NOT NULL,
                    origin TEXT NOT NULL, payload TEXT NOT NULL, UNIQUE(path_key, face_index)
                );
                CREATE INDEX fonts_origin ON fonts(origin);
                CREATE TABLE evidence (id TEXT PRIMARY KEY NOT NULL, payload TEXT NOT NULL);
                CREATE TABLE favorites (font_id TEXT PRIMARY KEY NOT NULL);
                CREATE TABLE groups (name TEXT PRIMARY KEY NOT NULL COLLATE NOCASE);
                CREATE TABLE group_members (
                    group_name TEXT NOT NULL COLLATE NOCASE REFERENCES groups(name) ON DELETE CASCADE,
                    font_id TEXT NOT NULL, PRIMARY KEY(group_name, font_id)
                );
                CREATE TABLE settings (key TEXT PRIMARY KEY NOT NULL, value TEXT NOT NULL);
                CREATE TABLE folders (path_key TEXT PRIMARY KEY NOT NULL, path TEXT NOT NULL);
                PRAGMA user_version = 1;
            ")?;
        }
        transaction.commit()?;
        Ok(Self {
            connection: Mutex::new(connection),
        })
    }

    fn connection(&self) -> Result<MutexGuard<'_, Connection>> {
        self.connection
            .lock()
            .map_err(|_| anyhow::anyhow!("library database lock poisoned"))
    }

    pub fn load_fonts(&self) -> Result<Vec<FontFace>> {
        let connection = self.connection()?;
        let mut query =
            connection.prepare("SELECT payload FROM fonts ORDER BY path_key, face_index")?;
        let rows = query.query_map([], |row| row.get::<_, String>(0))?;
        rows.map(|row| serde_json::from_str(&row?).context("decode stored font"))
            .collect()
    }

    /// Upsert discovered faces without deleting fonts belonging to any previous scan.
    pub fn save_fonts(&self, faces: &[FontFace]) -> Result<()> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        Self::upsert_fonts(&transaction, faces)?;
        transaction.commit()?;
        Ok(())
    }

    /// Replace one complete origin snapshot atomically. Never call with a cancelled/partial scan.
    /// Favorites and group membership intentionally survive a missing file or an empty scan.
    pub fn replace_scan_origin(&self, origin: FontOrigin, faces: &[FontFace]) -> Result<()> {
        self.replace_scan_origins(&[origin], faces)
    }

    /// Replace several complete origin snapshots in one transaction, including empty origins.
    /// A cancelled scan or a scan with traversal errors must use save_fonts instead.
    pub fn replace_scan_origins(&self, origins: &[FontOrigin], faces: &[FontFace]) -> Result<()> {
        if faces.iter().any(|face| !origins.contains(&face.origin)) {
            bail!("scan origin does not match replacement origins");
        }
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for origin in origins {
            transaction.execute(
                "DELETE FROM fonts WHERE origin = ?1",
                [serde_json::to_string(origin)?],
            )?;
        }
        Self::upsert_fonts(&transaction, faces)?;
        transaction.commit()?;
        Ok(())
    }

    fn upsert_fonts(connection: &Connection, faces: &[FontFace]) -> Result<()> {
        for face in faces {
            if face.id.trim().is_empty() {
                bail!("font identity cannot be empty");
            }
            let key = path_key(&face.path);
            // Preserve the first stable identity if a caller supplies a new ID for the same face.
            let existing: Option<String> = connection
                .query_row(
                    "SELECT id FROM fonts WHERE path_key = ?1 AND face_index = ?2",
                    params![key, face.face_index],
                    |row| row.get(0),
                )
                .optional()?;
            let mut stored = face.clone();
            if let Some(id) = existing {
                stored.id = id;
            }
            connection.execute(
                "INSERT INTO fonts(id, path_key, face_index, origin, payload) VALUES(?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(id) DO UPDATE SET path_key=excluded.path_key, face_index=excluded.face_index,
                     origin=excluded.origin, payload=excluded.payload",
                params![stored.id, key, stored.face_index, serde_json::to_string(&stored.origin)?, serde_json::to_string(&stored)?],
            )?;
        }
        Ok(())
    }

    pub fn load_evidence(&self) -> Result<Vec<LicenseEvidence>> {
        let connection = self.connection()?;
        let mut query = connection.prepare("SELECT payload FROM evidence ORDER BY id")?;
        let rows = query.query_map([], |row| row.get::<_, String>(0))?;
        rows.map(|row| serde_json::from_str(&row?).context("decode license evidence"))
            .collect()
    }

    /// Identical provenance is idempotent; conflicting documents are kept for assessment.
    pub fn add_evidence(&self, evidence: &LicenseEvidence) -> Result<()> {
        let mut canonical = evidence.clone();
        canonical.sha256.make_ascii_lowercase();
        canonical.acquired_at.clear();
        canonical.file_path = PathBuf::new();
        let id = format!("{:x}", Sha256::digest(serde_json::to_vec(&canonical)?));
        self.connection()?.execute(
            "INSERT INTO evidence(id, payload) VALUES(?1, ?2) ON CONFLICT(id) DO NOTHING",
            params![id, serde_json::to_string(evidence)?],
        )?;
        Ok(())
    }

    pub fn favorites(&self) -> Result<HashSet<String>> {
        let connection = self.connection()?;
        let mut query = connection.prepare("SELECT font_id FROM favorites")?;
        let rows = query.query_map([], |row| row.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<_>>().map_err(Into::into)
    }

    /// Return the resulting favorite state. A single transaction prevents concurrent lost toggles.
    pub fn toggle_favorite(&self, font_id: &str) -> Result<bool> {
        let font_id = checked_identifier(font_id, "font identity")?;
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let removed = transaction.execute("DELETE FROM favorites WHERE font_id = ?1", [font_id])?;
        if removed == 0 {
            transaction.execute("INSERT INTO favorites(font_id) VALUES(?1)", [font_id])?;
        }
        transaction.commit()?;
        Ok(removed == 0)
    }

    pub fn groups(&self) -> Result<Vec<String>> {
        let connection = self.connection()?;
        let mut query =
            connection.prepare("SELECT name FROM groups ORDER BY name COLLATE NOCASE")?;
        let rows = query.query_map([], |row| row.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<_>>().map_err(Into::into)
    }

    pub fn create_group(&self, name: &str) -> Result<()> {
        let name = checked_identifier(name, "group name")?;
        if name.chars().count() > 120 {
            bail!("group name exceeds 120 characters");
        }
        self.connection()?.execute(
            "INSERT INTO groups(name) VALUES(?1) ON CONFLICT(name) DO NOTHING",
            [name],
        )?;
        Ok(())
    }

    pub fn group_members(&self, group: &str) -> Result<HashSet<String>> {
        let connection = self.connection()?;
        let mut query = connection
            .prepare("SELECT font_id FROM group_members WHERE group_name=?1 COLLATE NOCASE")?;
        let rows = query.query_map([group.trim()], |row| row.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<_>>().map_err(Into::into)
    }

    /// Arguments are (group_name, font_id). The group must have been explicitly created.
    pub fn add_to_group(&self, group: &str, font_id: &str) -> Result<()> {
        let group = checked_identifier(group, "group name")?;
        let font_id = checked_identifier(font_id, "font identity")?;
        self.connection()?.execute(
            "INSERT INTO group_members(group_name, font_id) VALUES(?1, ?2) ON CONFLICT(group_name, font_id) DO NOTHING",
            params![group, font_id],
        )?;
        Ok(())
    }

    /// Toggle membership atomically. Returns whether the font now belongs to the group.
    /// Removing a membership never moves or deletes the font file.
    pub fn toggle_group_member(&self, group: &str, font_id: &str) -> Result<bool> {
        let group = checked_identifier(group, "group name")?;
        let font_id = checked_identifier(font_id, "font identity")?;
        let mut connection = self.connection()?;
        let transaction = connection.transaction()?;
        let removed = transaction.execute(
            "DELETE FROM group_members WHERE group_name=?1 COLLATE NOCASE AND font_id=?2",
            params![group, font_id],
        )?;
        if removed == 0 {
            transaction.execute(
                "INSERT INTO group_members(group_name, font_id) VALUES(?1, ?2)",
                params![group, font_id],
            )?;
        }
        transaction.commit()?;
        Ok(removed == 0)
    }

    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        self.connection()?
            .query_row("SELECT value FROM settings WHERE key=?1", [key], |row| {
                row.get(0)
            })
            .optional()
            .map_err(Into::into)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        let key = checked_identifier(key, "setting key")?;
        self.connection()?.execute(
            "INSERT INTO settings(key, value) VALUES(?1, ?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn folders(&self) -> Result<Vec<PathBuf>> {
        let connection = self.connection()?;
        let mut query = connection.prepare("SELECT path FROM folders ORDER BY path_key")?;
        let rows = query.query_map([], |row| Ok(PathBuf::from(row.get::<_, String>(0)?)))?;
        rows.collect::<rusqlite::Result<_>>().map_err(Into::into)
    }

    pub fn add_folder(&self, path: &Path) -> Result<()> {
        if path.as_os_str().is_empty() {
            bail!("folder path cannot be empty");
        }
        let absolute = if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()?.join(path)
        };
        let absolute = std::fs::canonicalize(&absolute).unwrap_or(absolute);
        let text = absolute
            .to_str()
            .context("folder path cannot be encoded as UTF-8")?;
        self.connection()?.execute(
            "INSERT INTO folders(path_key, path) VALUES(?1, ?2) ON CONFLICT(path_key) DO NOTHING",
            params![path_key(&absolute), text],
        )?;
        Ok(())
    }
}

fn checked_identifier<'a>(value: &'a str, label: &str) -> Result<&'a str> {
    let value = value.trim();
    if value.is_empty() || value.contains('\0') {
        bail!("{label} cannot be empty or contain NUL");
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::LicenseKind;
    use tempfile::tempdir;

    fn face(path: PathBuf) -> FontFace {
        FontFace {
            id: "stable-id".into(),
            path,
            face_index: 0,
            family: "Example".into(),
            subfamily: "Regular".into(),
            full_name: "Example Regular".into(),
            postscript_name: String::new(),
            version: "1".into(),
            manufacturer: String::new(),
            license_text: None,
            license_url: None,
            embedding_flags: Some(0),
            sha256: "a".repeat(64),
            origin: FontOrigin::Folder,
            format: "TTF".into(),
            glyph_count: 2,
            is_variable: false,
        }
    }

    #[test]
    fn metadata_persists_and_upserts_deduplicate() {
        let dir = tempdir().unwrap();
        let paths = AppPaths::new(dir.path().join("data"));
        let mut font = face(dir.path().join("Example.ttf"));
        {
            let store = Store::open(&paths).unwrap();
            store.save_fonts(&[font.clone(), font.clone()]).unwrap();
            assert!(store.toggle_favorite(&font.id).unwrap());
            store.create_group("  项目字体  ").unwrap();
            store.create_group("项目字体").unwrap();
            store.add_to_group("项目字体", &font.id).unwrap();
            store.add_to_group("项目字体", &font.id).unwrap();
            store.set_setting("preview", "中文预览").unwrap();
            store.add_folder(dir.path()).unwrap();
            store.add_folder(&dir.path().join(".")).unwrap();
            font.version = "2".into();
            font.id = "caller-changed-id".into();
            store.save_fonts(&[font.clone()]).unwrap();
        }
        let store = Store::open(&paths).unwrap();
        let fonts = store.load_fonts().unwrap();
        assert_eq!(fonts.len(), 1);
        assert_eq!(fonts[0].version, "2");
        assert_eq!(fonts[0].id, "stable-id");
        assert!(store.favorites().unwrap().contains("stable-id"));
        assert_eq!(store.groups().unwrap(), ["项目字体"]);
        assert_eq!(store.group_members("项目字体").unwrap().len(), 1);
        assert_eq!(
            store.setting("preview").unwrap().as_deref(),
            Some("中文预览")
        );
        assert_eq!(store.folders().unwrap().len(), 1);
        assert!(!store.toggle_favorite("stable-id").unwrap());
    }

    #[test]
    fn group_membership_is_reversible_and_persists_without_touching_files() {
        let dir = tempdir().unwrap();
        let paths = AppPaths::new(dir.path().join("data"));
        let path = dir.path().join("keep.ttf");
        std::fs::write(&path, b"original font bytes").unwrap();
        let font = face(path.clone());
        let store = Store::open(&paths).unwrap();
        store.save_fonts(std::slice::from_ref(&font)).unwrap();
        store.create_group("Project").unwrap();
        assert!(store.toggle_group_member(" project ", &font.id).unwrap());
        assert!(!store.toggle_group_member("PROJECT", &font.id).unwrap());
        assert!(store.group_members("Project").unwrap().is_empty());
        assert!(store.toggle_group_member("Project", &font.id).unwrap());
        drop(store);
        let reopened = Store::open(&paths).unwrap();
        assert!(
            reopened
                .group_members("Project")
                .unwrap()
                .contains(&font.id)
        );
        assert_eq!(std::fs::read(path).unwrap(), b"original font bytes");
        assert_eq!(reopened.load_fonts().unwrap().len(), 1);
        assert!(reopened.toggle_group_member("missing", &font.id).is_err());
        assert_eq!(reopened.groups().unwrap(), ["Project"]);
    }

    #[test]
    fn evidence_deduplicates_provenance_but_preserves_conflicts() {
        let dir = tempdir().unwrap();
        let paths = AppPaths::new(dir.path().into());
        let mut evidence = LicenseEvidence {
            sha256: "a".repeat(64),
            family: "Example".into(),
            file_path: "a.ttf".into(),
            source_url: "https://github.com/google/fonts".into(),
            download_url: String::new(),
            revision: "rev".into(),
            license_kind: LicenseKind::OfL,
            license_text: "first license".into(),
            acquired_at: "now".into(),
        };
        let store = Store::open(&paths).unwrap();
        store.add_evidence(&evidence).unwrap();
        evidence.acquired_at = "later".into();
        evidence.file_path = "b.ttf".into();
        store.add_evidence(&evidence).unwrap();
        assert_eq!(store.load_evidence().unwrap().len(), 1);
        evidence.license_text = "conflicting license".into();
        store.add_evidence(&evidence).unwrap();
        assert_eq!(store.load_evidence().unwrap().len(), 2);
        drop(store);
        assert_eq!(
            Store::open(&paths).unwrap().load_evidence().unwrap().len(),
            2
        );
    }

    #[test]
    fn replace_is_origin_scoped_and_preserves_user_metadata() {
        let dir = tempdir().unwrap();
        let store = Store::open(&AppPaths::new(dir.path().into())).unwrap();
        let font = face(dir.path().join("folder.ttf"));
        let mut installed = face(dir.path().join("installed.ttf"));
        installed.id = "installed-id".into();
        installed.origin = FontOrigin::UserInstalled;
        store.save_fonts(&[font.clone(), installed]).unwrap();
        store.toggle_favorite(&font.id).unwrap();
        store.replace_scan_origin(FontOrigin::Folder, &[]).unwrap();
        assert_eq!(store.load_fonts().unwrap().len(), 1);
        assert!(store.favorites().unwrap().contains(&font.id));
        assert!(
            store
                .replace_scan_origin(FontOrigin::Downloaded, &[font])
                .is_err()
        );
        assert!(store.create_group("  ").is_err());
        assert!(store.add_to_group("missing", "id").is_err());
    }

    #[test]
    fn multi_origin_replacement_rolls_back_as_one_snapshot() {
        let dir = tempdir().unwrap();
        let store = Store::open(&AppPaths::new(dir.path().into())).unwrap();
        let folder = face(dir.path().join("folder.ttf"));
        let mut installed = face(dir.path().join("installed.ttf"));
        installed.id = "installed".into();
        installed.origin = FontOrigin::UserInstalled;
        store.save_fonts(&[folder.clone(), installed]).unwrap();
        let origins = [FontOrigin::Folder, FontOrigin::UserInstalled];
        let mut invalid = folder.clone();
        invalid.id.clear();
        assert!(store.replace_scan_origins(&origins, &[invalid]).is_err());
        assert_eq!(store.load_fonts().unwrap().len(), 2);
        store.replace_scan_origins(&origins, &[folder]).unwrap();
        let remaining = store.load_fonts().unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].origin, FontOrigin::Folder);
    }

    #[test]
    fn future_schema_is_rejected_without_losing_data() {
        let dir = tempdir().unwrap();
        let paths = AppPaths::new(dir.path().into());
        let store = Store::open(&paths).unwrap();
        store.set_setting("kept", "yes").unwrap();
        store
            .connection()
            .unwrap()
            .pragma_update(None, "user_version", 99)
            .unwrap();
        drop(store);
        assert!(Store::open(&paths).is_err());
        let connection = Connection::open(&paths.database).unwrap();
        let kept: String = connection
            .query_row("SELECT value FROM settings WHERE key='kept'", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(kept, "yes");
    }
}
