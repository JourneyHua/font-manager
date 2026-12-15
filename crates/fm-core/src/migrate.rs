use crate::{
    AttestationKind, Instance, OperationEntry, Project, Store,
    evidence::{Grant, Scope},
    project::now,
    scan::{face_id, valid_hash},
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags, params};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

fn strings(db: &Connection, sql: &str) -> Result<Vec<String>> {
    Ok(db
        .prepare(sql)?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}
fn orphan(id: &str) -> Instance {
    Instance {
        id: format!("legacy:{id}"),
        label: format!("待找回 · {id}"),
        ..Instance::default()
    }
}
fn legacy_files(source: &Connection, v1: bool) -> Result<HashMap<String, Instance>> {
    let sql = if v1 {
        "SELECT id,json_extract(payload,'$.sha256'), face_index,json_extract(payload,'$.full_name'),json_extract(payload,'$.path') FROM fonts"
    } else {
        "SELECT id,sha256,face_index,full_name,path FROM fonts"
    };
    let mut q = source.prepare(sql)?;
    Ok(q.query_map([], |r| {
        let old: String = r.get(0)?;
        let hash: String = r.get(1)?;
        let id = if valid_hash(&hash) {
            face_id(&hash, r.get(2)?)
        } else {
            orphan(&old).id
        };
        Ok((
            old,
            Instance {
                id,
                label: r.get(3)?,
                original: PathBuf::from(r.get::<_, String>(4)?),
                ..Instance::default()
            },
        ))
    })?
    .collect::<rusqlite::Result<_>>()?)
}
impl Store {
    pub(crate) fn import(&mut self, path: &Path, v1: bool) -> Result<bool> {
        let key = path.canonicalize()?.to_string_lossy().to_lowercase();
        if self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM imports WHERE source=?1)",
            [&key],
            |r| r.get(0),
        )? {
            return Ok(false);
        }
        let mut src = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .context("只读打开旧库失败")?;
        let source = src.transaction()?;
        let version: u32 = source.pragma_query_value(None, "user_version", |r| r.get(0))?;
        ensure!(
            if v1 {
                version == 1
            } else {
                matches!(version, 2 | 3)
            },
            "旧数据库版本不匹配"
        );
        let mut w = self.workspace()?;
        let map = legacy_files(&source, v1)?;
        let resolve = |id: &str| map.get(id).cloned().unwrap_or_else(|| orphan(id));
        for folder in strings(&source, "SELECT path FROM folders")?
            .into_iter()
            .map(PathBuf::from)
            .chain(
                map.values()
                    .filter_map(|f| f.original.parent().map(Path::to_owned))
                    .filter(|dir| {
                        dir.starts_with(path.parent().unwrap_or(Path::new("")).join("downloads"))
                    }),
            )
        {
            if !w.folders.contains(&folder) {
                w.folders.push(folder);
            }
        }
        for old in strings(&source, "SELECT font_id FROM favorites")? {
            w.favorites.insert(resolve(&old).id);
        }
        let (names, members) = if v1 {
            (
                "SELECT name FROM groups",
                "SELECT font_id FROM group_members WHERE group_name=?1",
            )
        } else {
            (
                "SELECT name FROM collections",
                "SELECT font_id FROM collection_members WHERE collection_name=?1",
            )
        };
        let active_groups = if v1 {
            vec![]
        } else {
            strings(&source, "SELECT name FROM collections WHERE active <> 0")?
        };
        let mut covered = std::collections::HashSet::new();
        for name in strings(&source, names)? {
            let mut project = Project::new(name.clone());
            for old in source
                .prepare(members)?
                .query_map([&name], |r| r.get::<_, String>(0))?
            {
                let item = resolve(&old?);
                if !project.draft.fonts.iter().any(|s| s.same(&item)) {
                    project.draft.fonts.push(item);
                }
            }
            if active_groups.contains(&name) {
                w.active.insert(project.id.clone());
                covered.extend(project.draft.fonts.iter().map(|s| s.hash().to_owned()));
            }
            w.projects.push(project);
        }
        if v1 {
            w.historical_evidence
                .extend(strings(&source, "SELECT payload FROM evidence")?);
            let dir = path
                .parent()
                .context("找不到旧资料目录")?
                .join("operations");
            if dir.is_dir() {
                for e in std::fs::read_dir(dir)? {
                    let e = e?;
                    if e.file_type()?.is_file() && e.path().extension().is_some_and(|x| x == "json")
                    {
                        let raw = std::fs::read_to_string(e.path())?;
                        if let Ok(mut op) = serde_json::from_str::<OperationEntry>(&raw) {
                            op.id = format!("v1-{}", op.id);
                            w.history.push(op);
                        } else {
                            w.historical_evidence.push(raw);
                        }
                    }
                }
            }
        } else {
            for old in strings(
                &source,
                "SELECT id FROM fonts WHERE activated <> 0 ORDER BY face_index",
            )? {
                let item = resolve(&old);
                if covered.insert(item.hash().to_owned()) {
                    w.manual.insert(item.id);
                }
            }
            if version == 3 {
                for grant in source
                    .prepare("SELECT sha256,kind,note,updated_at FROM user_attestations")?
                    .query_map([], |r| {
                        let kind = AttestationKind::from_db(&r.get::<_, String>(1)?);
                        let scope = if kind == AttestationKind::ClientAuthorized {
                            Scope::Unassigned
                        } else {
                            Scope::Global
                        };
                        Ok(Grant {
                            hash: r.get::<_, String>(0)?.to_ascii_lowercase(),
                            kind,
                            note: r.get(2)?,
                            created: r.get(3)?,
                            scope,
                            ..Grant::default()
                        })
                    })?
                {
                    w.grants.push(grant?);
                }
                w.historical_evidence.extend(strings(&source,
                    "SELECT json_object('sha256',sha256,'family',family_name,'id',family_id,
                         'kind',license_kind,'source',source_url,'license',license_url,'time',verified_at)
                     FROM verified_hashes")?);
            }
            let mut operations = source.prepare(
                "SELECT id,created_at,kind,scope,status,path,backup_path,message
                    FROM operations ORDER BY created_at DESC",
            )?;
            for op in operations.query_map([], |r| {
                Ok(OperationEntry {
                    id: r.get(0)?,
                    created_at: r.get(1)?,
                    kind: r.get(2)?,
                    scope: r.get(3)?,
                    status: r.get(4)?,
                    path: PathBuf::from(r.get::<_, String>(5)?),
                    backup_path: r.get::<_, Option<String>>(6)?.map(PathBuf::from),
                    message: r.get(7)?,
                    ..Default::default()
                })
            })? {
                w.history.push(op?);
            }
        }
        source.commit()?;
        let tx = self.db.transaction()?;
        tx.execute("INSERT INTO imports VALUES(?1,?2)", params![key, now()])?;
        tx.execute(
            "INSERT OR REPLACE INTO workspace VALUES(1,?1)",
            [serde_json::to_string(&w)?],
        )?;
        tx.commit()?;
        Ok(true)
    }
}
