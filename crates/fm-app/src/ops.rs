//! Asynchronous background operations (scanning, preview scheduling, install/uninstall/replace/restore).

use crate::{
    FontManagerApp, Message, NavTab, ScanOutput, UndoAction,
    preview::{self, PreviewBitmap},
};
use anyhow::Result;
use chrono::Utc;
use fm_core::{
    CachedVerifiedHash, CatalogIndex, FontFace, FontOrigin, OperationEntry, Store, scan_paths,
};
use fm_platform::{InstallScope, PlatformOp};
use iced::{Task, widget::image};
use std::{collections::HashSet, path::PathBuf, sync::atomic::AtomicBool};

impl FontManagerApp {
    pub(crate) fn spawn_full_scan(&mut self, label: &str) -> Task<Message> {
        if self.scanning {
            return Task::none();
        }
        self.scanning = true;
        self.status_line = "正在后台扫描系统与外部字体目录（界面保持可交互）…".into();
        let mut roots = fm_platform::standard_scan_roots();
        if let Ok(folders) = self.store.folders() {
            for f in folders {
                roots.push((f, FontOrigin::Folder));
            }
        }
        let label = label.to_string();
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    let report = scan_paths(&roots, &AtomicBool::new(false));
                    ScanOutput {
                        faces: report.faces,
                        issues: report.issues.len(),
                        label,
                    }
                })
                .await
                .unwrap_or_else(|_| ScanOutput {
                    faces: Vec::new(),
                    issues: 1,
                    label: "后台扫描任务异常中断".into(),
                })
            },
            Message::ScanFinished,
        )
    }

    pub(crate) fn spawn_folder_scan(&mut self, folder: PathBuf) -> Task<Message> {
        self.scanning = true;
        self.status_line = format!("正在后台扫描外部目录 {}…", folder.display());
        let label = format!("已添加外部目录 {}", folder.display());
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    let report =
                        scan_paths(&[(folder, FontOrigin::Folder)], &AtomicBool::new(false));
                    ScanOutput {
                        faces: report.faces,
                        issues: report.issues.len(),
                        label,
                    }
                })
                .await
                .unwrap_or_else(|_| ScanOutput {
                    faces: Vec::new(),
                    issues: 1,
                    label: "目录扫描异常中断".into(),
                })
            },
            Message::ScanFinished,
        )
    }

    pub(crate) fn schedule_previews(&mut self) -> Task<Message> {
        let mut tasks = Vec::new();
        let generation = self.sample_gen;
        let sample = self.sample.clone();
        let dark = self.dark;
        let backend = self.render_backend;
        let variations = self.current_variations();

        // 1. Schedule selected detail preview asynchronously
        if let Some(sel_id) = self.selected_font_id.clone() {
            let key = self.detail_cache_key(&sel_id);
            if !self.detail_cache.contains_key(&key)
                && !self.pending_details.contains(&key)
                && let Some(face) = self.fonts.iter().find(|f| f.id == sel_id).cloned()
            {
                self.pending_details.insert(key.clone());
                let size = self.font_size;
                let text_copy = sample.clone();
                let vars_copy = variations.clone();
                tasks.push(Task::perform(
                    async move {
                        let result = tokio::task::spawn_blocking(move || {
                            preview::render_face_preview(
                                &face, &text_copy, size, 640, dark, backend, &vars_copy,
                            )
                            .map(
                                |PreviewBitmap {
                                     width,
                                     height,
                                     rgba,
                                     coverage,
                                 }| {
                                    (image::Handle::from_rgba(width, height, rgba), coverage)
                                },
                            )
                        })
                        .await
                        .map_err(|e| format!("渲染线程异常: {e}"))
                        .and_then(|r| r.map_err(|e| format!("{e:#}")));
                        (generation, key, sel_id, result)
                    },
                    |(generation, cache_key, font_id, result)| Message::DetailRendered {
                        generation,
                        cache_key,
                        font_id,
                        result,
                    },
                ));
            }
        }

        // 2. Schedule visible list thumbnails asynchronously (matches current visible_limit)
        if matches!(self.tab, NavTab::Local | NavTab::Favorites) {
            let visible_faces: Vec<FontFace> = self
                .filtered_fonts()
                .into_iter()
                .take(self.visible_limit)
                .cloned()
                .collect();

            for face in visible_faces {
                let fid = face.id.clone();
                if self.thumb_cache.contains_key(&fid)
                    || self.pending_thumbs.contains(&fid)
                    || self.thumb_errors.contains_key(&fid)
                {
                    continue;
                }
                self.pending_thumbs.insert(fid.clone());
                let text_copy = sample.clone();
                tasks.push(Task::perform(
                    async move {
                        let result = tokio::task::spawn_blocking(move || {
                            preview::render_thumbnail(&face, &text_copy, dark, backend).map(
                                |PreviewBitmap {
                                     width,
                                     height,
                                     rgba,
                                     coverage,
                                 }| {
                                    (image::Handle::from_rgba(width, height, rgba), coverage)
                                },
                            )
                        })
                        .await
                        .map_err(|e| format!("渲染线程异常: {e}"))
                        .and_then(|r| r.map_err(|e| format!("{e:#}")));
                        (generation, fid, result)
                    },
                    |(generation, font_id, result)| Message::ThumbRendered {
                        generation,
                        font_id,
                        result,
                    },
                ));
            }
        }

        Task::batch(tasks)
    }

    pub(crate) fn spawn_uninstall_single(
        &mut self,
        font_id: String,
        font_name: String,
        scope: InstallScope,
    ) -> Task<Message> {
        if self.busy_catalog_op {
            return Task::none();
        }
        let Some(face) = self.fonts.iter().find(|f| f.id == font_id).cloned() else {
            return Task::none();
        };
        self.busy_catalog_op = true;
        self.status_line = format!("正在卸载「{font_name}」（自动备份中）…");
        let paths = self.paths.clone();
        Task::perform(
            async move {
                let res = tokio::task::spawn_blocking(move || {
                    let store = Store::open(&paths)?;
                    let op = fm_platform::execute_op(
                        &paths,
                        PlatformOp::Uninstall {
                            target: face.path.clone(),
                            scope,
                            keep_backup: true,
                        },
                    )?;
                    let _ = store.remove_font_by_path(&face.path);
                    let undo = op.backup_path.clone().map(|bp| {
                        (
                            "立即恢复".to_string(),
                            UndoAction::RestoreBackup {
                                backup_source: bp,
                                original_target: face.path.clone(),
                                scope,
                            },
                        )
                    });
                    let _ = store.record_operation(&OperationEntry {
                        id: op.id,
                        created_at: op.created_at,
                        kind: op.kind,
                        scope: op.scope,
                        status: op.status,
                        path: op.path,
                        backup_path: op.backup_path,
                        message: op.message.clone(),
                    });
                    Ok::<_, anyhow::Error>((format!("已卸载「{font_name}」（已自动备份）"), undo))
                })
                .await;
                match res {
                    Ok(Ok((msg, undo))) => (true, msg, undo),
                    Ok(Err(err)) => (false, format!("卸载失败：{err:#}"), None),
                    Err(err) => (false, format!("卸载线程异常：{err}"), None),
                }
            },
            |(ok, message, undo)| Message::AsyncCatalogOpFinished { ok, message, undo },
        )
    }

    pub(crate) fn spawn_batch_uninstall(&mut self) -> Task<Message> {
        if self.busy_catalog_op {
            return Task::none();
        }
        let selected: Vec<FontFace> = self
            .fonts
            .iter()
            .filter(|f| {
                self.checked_fonts.contains(&f.id)
                    && matches!(
                        f.origin,
                        FontOrigin::UserInstalled | FontOrigin::SystemInstalled
                    )
            })
            .cloned()
            .collect();
        self.busy_catalog_op = true;
        self.status_line = format!("正在批量卸载 {} 个字体（自动备份中）…", selected.len());
        let paths = self.paths.clone();
        Task::perform(
            async move {
                let res = tokio::task::spawn_blocking(move || -> Result<String> {
                    let store = Store::open(&paths)?;
                    let mut seen_paths = HashSet::new();
                    let (mut ok_cnt, mut err_cnt) = (0usize, 0usize);
                    for face in selected {
                        if !seen_paths.insert(face.path.clone()) {
                            continue;
                        }
                        let scope = if face.origin == FontOrigin::SystemInstalled {
                            InstallScope::Global
                        } else {
                            InstallScope::User
                        };
                        match fm_platform::execute_op(
                            &paths,
                            PlatformOp::Uninstall {
                                target: face.path.clone(),
                                scope,
                                keep_backup: true,
                            },
                        ) {
                            Ok(op) => {
                                let _ = store.remove_font_by_path(&face.path);
                                let _ = store.record_operation(&OperationEntry {
                                    id: op.id,
                                    created_at: op.created_at,
                                    kind: op.kind,
                                    scope: op.scope,
                                    status: op.status,
                                    path: op.path,
                                    backup_path: op.backup_path,
                                    message: op.message,
                                });
                                ok_cnt += 1;
                            }
                            Err(_) => err_cnt += 1,
                        }
                    }
                    Ok(format!(
                        "批量卸载完成（已自动备份，可在操作记录中恢复）：成功 {ok_cnt} 个，跳过/受保护 {err_cnt} 个"
                    ))
                })
                .await;
                match res {
                    Ok(Ok(msg)) => (true, msg),
                    Ok(Err(err)) => (false, format!("批量卸载失败：{err:#}")),
                    Err(err) => (false, format!("批量卸载线程异常：{err}")),
                }
            },
            |(ok, message)| Message::AsyncCatalogOpFinished {
                ok,
                message,
                undo: None,
            },
        )
    }

    pub(crate) fn spawn_repair_face(&mut self, font_id: String) -> Task<Message> {
        if self.busy_catalog_op {
            return Task::none();
        }
        let Some(face) = self.fonts.iter().find(|f| f.id == font_id).cloned() else {
            return Task::none();
        };
        let scope = match face.origin {
            FontOrigin::UserInstalled => InstallScope::User,
            FontOrigin::SystemInstalled => InstallScope::Global,
            _ => {
                self.set_toast("仅已安装字体支持覆盖修复，外部文件请直接安装", None);
                return Task::none();
            }
        };
        self.busy_catalog_op = true;
        self.status_line = format!("正在用官方原版覆盖修复「{}」…", face.full_name);
        let paths = self.paths.clone();
        Task::perform(
            async move {
                let res = tokio::task::spawn_blocking(move || -> Result<String> {
                    let idx = CatalogIndex::load(&paths)?;
                    let store = Store::open(&paths)?;
                    let (fam, new_source, sha256) =
                        idx.download_matching_official_file(&paths, &face)?;
                    let op = fm_platform::execute_op(
                        &paths,
                        PlatformOp::Replace {
                            old_target: face.path.clone(),
                            new_source,
                            scope,
                        },
                    )?;
                    let _ = store.remove_font_by_path(&face.path);
                    let _ = store.save_verified_hash(&CachedVerifiedHash {
                        sha256,
                        family_id: fam.id,
                        family_name: fam.name.clone(),
                        license_kind: fam.license_kind,
                        source_url: fam.source_url,
                        license_url: fam.license_url,
                        verified_at: Utc::now().format("%Y-%m-%d").to_string(),
                    });
                    let _ = store.record_operation(&OperationEntry {
                        id: op.id,
                        created_at: op.created_at,
                        kind: op.kind,
                        scope: op.scope,
                        status: op.status,
                        path: op.path.clone(),
                        backup_path: op.backup_path,
                        message: op.message.clone(),
                    });
                    if let Some(ext) = op.path.extension().and_then(|s| s.to_str())
                        && let Ok(new_faces) =
                            fm_core::scan::scan_single_file(&op.path, ext, face.origin)
                    {
                        let _ = store.upsert_fonts(&new_faces);
                    }
                    Ok(format!(
                        "已替换为官方原版「{}」（旧版已自动备份）",
                        fam.name
                    ))
                })
                .await;
                match res {
                    Ok(Ok(msg)) => (true, msg),
                    Ok(Err(err)) => (false, format!("覆盖修复失败：{err:#}")),
                    Err(err) => (false, format!("后台修复线程异常：{err}")),
                }
            },
            |(ok, message)| Message::AsyncCatalogOpFinished {
                ok,
                message,
                undo: None,
            },
        )
    }

    pub(crate) fn spawn_restore_backup(
        &mut self,
        backup_source: PathBuf,
        original_target: PathBuf,
        scope: InstallScope,
    ) -> Task<Message> {
        if self.busy_catalog_op {
            return Task::none();
        }
        self.busy_catalog_op = true;
        self.status_line = "正在从备份恢复字体…".into();
        let paths = self.paths.clone();
        Task::perform(
            async move {
                let res = tokio::task::spawn_blocking(move || -> Result<String> {
                    let store = Store::open(&paths)?;
                    let op = fm_platform::execute_op(
                        &paths,
                        PlatformOp::Restore {
                            backup_source,
                            original_target,
                            scope,
                        },
                    )?;
                    let origin = match scope {
                        InstallScope::User => FontOrigin::UserInstalled,
                        InstallScope::Global => FontOrigin::SystemInstalled,
                    };
                    if let Some(ext) = op.path.extension().and_then(|s| s.to_str())
                        && let Ok(new_faces) =
                            fm_core::scan::scan_single_file(&op.path, ext, origin)
                    {
                        let _ = store.upsert_fonts(&new_faces);
                    }
                    let _ = store.record_operation(&OperationEntry {
                        id: op.id,
                        created_at: op.created_at,
                        kind: op.kind,
                        scope: op.scope,
                        status: op.status,
                        path: op.path,
                        backup_path: op.backup_path,
                        message: op.message.clone(),
                    });
                    Ok(op.message)
                })
                .await;
                match res {
                    Ok(Ok(msg)) => (true, msg),
                    Ok(Err(err)) => (false, format!("恢复失败：{err:#}")),
                    Err(err) => (false, format!("恢复线程异常：{err}")),
                }
            },
            |(ok, message)| Message::AsyncCatalogOpFinished {
                ok,
                message,
                undo: None,
            },
        )
    }
}
