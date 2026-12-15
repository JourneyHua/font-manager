use crate::{
    App, Confirm, Msg, Page,
    preview::{self, Spec},
    tray,
    workspace::Coverage,
};
use anyhow::{Context, Result, ensure};
use fm_core::{
    CatalogIndex, FontFace, Library, Store, Workspace, catalog::Download, library, project, scan,
};
use iced::{Task, widget::image, window};
use std::{
    collections::{BTreeSet, HashSet},
    fs,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

pub const CACHE_BUDGET: usize = 96 * 1024 * 1024;
pub struct Picture {
    pub spec: Spec,
    pub bytes: usize,
    pub image: Result<image::Handle, String>,
    pub note: String,
}
impl Picture {
    fn matches(&self, s: &Spec) -> bool {
        self.spec.width == s.width
            && self.spec.height == s.height
            && self.spec.item.same(&s.item)
            && self.spec.layout == s.layout
            && self.spec.dark == s.dark
    }
}
type Indexed = (Library, HashSet<String>, BTreeSet<String>, bool);
pub enum Event {
    Batch(Vec<FontFace>),
    Scan(Result<Option<Indexed>, String>),
    Checked(u64, Vec<(String, Coverage)>, bool),
    Painted(u64, String, Box<Picture>),
    Inspected(
        Arc<Library>,
        String,
        String,
        Result<Vec<preview::VariationAxisInfo>, String>,
    ),
    Verified(Arc<Library>, HashSet<String>, HashSet<String>),
    Activated(fm_platform::Status),
    Job(Result<String, String>),
    Storage([u64; 3]),
    Catalog(Result<(Arc<CatalogIndex>, usize), String>),
    Download(usize, usize, bool, Result<Download, String>),
}
impl App {
    pub fn add_folder(&mut self, path: PathBuf) {
        if !self.w.folders.contains(&path) {
            self.w.folders.push(path);
            self.dirty = true;
        }
        self.scan(false);
    }
    pub fn scan(&mut self, force: bool) {
        if self.scanning {
            self.scan_again = true;
            self.force_again |= force;
            return;
        }
        self.scanning = true;
        self.cancel = Arc::new(AtomicBool::new(false));
        let cancel = self.cancel.clone();
        let tx = self.tx.clone();
        let paths = self.paths.clone();
        let w = self.w.clone();
        let initial = self.initial;
        thread::spawn(move || {
            let result = (|| -> Result<_> {
                let mut store = Store::open(&paths)?;
                let old = store.records()?;
                let roots = Library::roots(&paths, &w, fm_platform::standard_scan_roots());
                let mut first = Instant::now() - Duration::from_secs(1);
                let mut batch = vec![];
                let refresh = library::refresh(&roots, old, force, &cancel, |items| {
                    if initial {
                        batch.extend(items);
                        if first.elapsed() >= Duration::from_millis(350) {
                            let _ = tx.send(Event::Batch(std::mem::take(&mut batch)));
                            first = Instant::now();
                        }
                    }
                });
                let Some(r) = refresh else { return Ok(None) };
                if r.changed {
                    store.save_records(&r.records)?;
                }
                Ok(Some((
                    r.library,
                    r.hashed,
                    fm_platform::registered_paths(),
                    r.changed,
                )))
            })();
            let _ = tx.send(Event::Scan(result.map_err(|e| format!("{e:#}"))));
        });
    }
    pub fn schedule_text(&mut self, debounce: bool) {
        self.generation.fetch_add(1, Ordering::Relaxed);
        self.checking = false;
        self.coverage.clear();
        self.invalidate();
        self.due = Some(Instant::now() + Duration::from_millis(if debounce { 145 } else { 0 }));
        self.regroup();
    }
    fn check_text(&mut self) {
        self.due = None;
        if self.w.layout.text.trim().is_empty() || self.lib.faces.is_empty() {
            return;
        }
        self.checking = true;
        let lib = self.lib.clone();
        let sample = self.w.layout.text.clone();
        let axes = self.ui.axes.clone();
        let tx = self.tx.clone();
        let generation = self.generation.clone();
        let id = generation.load(Ordering::Relaxed);
        thread::spawn(move || {
            let mut batch = vec![];
            let mut last = Instant::now();
            let mut first = true;
            for key in lib.groups.values().flatten() {
                if generation.load(Ordering::Relaxed) != id {
                    return;
                }
                let f = &lib.faces[key];
                let vars = axes
                    .get(key)
                    .map(|a| {
                        a.iter()
                            .filter_map(|(k, v)| Some((k.as_bytes().try_into().ok()?, *v)))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                batch.push((
                    key.clone(),
                    preview::check(f, &sample, &vars).map_err(|e| e.to_string()),
                ));
                if (first && batch.len() >= 32) || last.elapsed() >= Duration::from_millis(65) {
                    first = false;
                    last = Instant::now();
                    if tx
                        .send(Event::Checked(id, std::mem::take(&mut batch), false))
                        .is_err()
                    {
                        return;
                    }
                }
            }
            let _ = tx.send(Event::Checked(id, batch, true));
        });
    }
    pub fn inspect_current(&mut self) {
        self.axes.clear();
        let Some(face) = self.current().cloned() else {
            return;
        };
        let tx = self.tx.clone();
        if !face.is_variable
            && self.verified.contains(&face.sha256)
            && !self.w.grants.iter().any(|g| g.hash == face.sha256)
            && self.catalog.matches(&face.sha256).is_empty()
        {
            return;
        }
        let lib = self.lib.clone();
        thread::spawn(move || {
            let result = scan::checked_bytes(&face)
                .map(|_| {
                    if face.is_variable {
                        preview::inspect_variation_axes(&face.path, face.face_index)
                    } else {
                        vec![]
                    }
                })
                .map_err(|e| e.to_string());
            let _ = tx.send(Event::Inspected(lib, face.id, face.sha256, result));
        });
    }
    pub fn recheck_all(&mut self) {
        let tx = self.tx.clone();
        let lib = self.lib.clone();
        let checked = self.verified.clone();
        let cancel = self.cancel.clone();
        thread::spawn(move || {
            let (valid, failed) = lib.verify_contents(&checked, &cancel);
            let _ = tx.send(Event::Verified(lib, valid, failed));
        });
    }
    pub fn invalidate(&mut self) {
        self.paint_gen = self.paint_gen.wrapping_add(1);
        self.pending.clear();
        self.cache.clear();
        self.cache_bytes = 0;
        self.queue.clear();
    }
    pub fn schedule_paint(&mut self) {
        if self.hidden || self.due.is_some() || self.workers >= 4 {
            return;
        }
        for (key, spec) in self.preview_requests() {
            if self.workers >= 4 {
                break;
            }
            if self.cache.get(&key).is_some_and(|p| p.matches(&spec))
                || !self.pending.insert(key.clone())
            {
                continue;
            }
            self.workers += 1;
            let generation = self.paint_gen;
            let tx = self.tx.clone();
            let lib = self.lib.clone();
            thread::spawn(move || {
                let (result, bytes, note) = match preview::render(&spec, &lib) {
                    Ok((b, c)) => {
                        let bytes = b.rgba.len();
                        let mut note = if b.software {
                            "软件回退".into()
                        } else {
                            String::new()
                        };
                        if let Some(c) = c {
                            note.push_str(&format!(" 搭配 · {}", c.summary()));
                        }
                        (
                            Ok(image::Handle::from_rgba(b.width, b.height, b.rgba)),
                            bytes,
                            note,
                        )
                    }
                    Err(e) => (Err(format!("{e:#}")), 0, String::new()),
                };
                let _ = tx.send(Event::Painted(
                    generation,
                    key,
                    Box::new(Picture {
                        spec,
                        bytes,
                        image: result,
                        note,
                    }),
                ));
            });
        }
    }
    fn cache_picture(&mut self, key: String, pic: Picture) {
        if let Some(old) = self.cache.remove(&key) {
            self.cache_bytes -= old.bytes;
            self.queue.retain(|k| k != &key);
        }
        while (self.cache_bytes + pic.bytes > CACHE_BUDGET || self.cache.len() >= 128)
            && let Some(id) = self.queue.pop_front()
        {
            if let Some(old) = self.cache.remove(&id) {
                self.cache_bytes -= old.bytes;
            }
        }
        self.cache_bytes += pic.bytes;
        self.queue.push_back(key.clone());
        self.cache.insert(key, pic);
    }
    pub fn reconcile(&mut self) {
        if !self.restored {
            return;
        }
        if self.changing || self.manage.running {
            self.reconcile_again = true;
            return;
        }
        self.w.update_draft();
        self.changing = true;
        let lib = self.lib.clone();
        let w = self.w.clone();
        let session = self.session.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let mut s = session.lock().unwrap_or_else(|e| e.into_inner());
            let _ = tx.send(Event::Activated(s.reconcile(&lib, &w)));
        });
    }
    pub fn stop(&mut self) -> Result<()> {
        self.cancel.store(true, Ordering::Relaxed);
        self.generation.fetch_add(1, Ordering::Relaxed);
        self.active = self
            .session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .reconcile(&self.lib, &Workspace::default());
        ensure!(
            self.active.loaded.is_empty(),
            "{}",
            self.active.errors.join(" · ")
        );
        Ok(())
    }
    pub fn storage(&self) {
        let tx = self.tx.clone();
        let p = self.paths.clone();
        thread::spawn(move || {
            let _ = tx.send(Event::Storage([
                project::usage(&p.archive),
                project::usage(&p.attachments),
                project::usage(&p.downloads),
            ]));
        });
    }
    pub fn restore_catalog(&self) {
        let tx = self.tx.clone();
        let p = self.paths.clone();
        thread::spawn(move || {
            let result = CatalogIndex::load(&p).and_then(|mut c| {
                let invalid = c.restore_downloads(&p)?;
                Ok((Arc::new(c), invalid))
            });
            let _ = tx.send(Event::Catalog(result.map_err(|e| format!("{e:#}"))));
        });
    }
    pub fn job(&mut self, job: impl FnOnce() -> Result<String> + Send + 'static) {
        if self.busy {
            self.notice = "已有文件任务正在执行".into();
            return;
        }
        self.busy = true;
        let tx = self.tx.clone();
        thread::spawn(move || {
            let _ = tx.send(Event::Job(job().map_err(|e| format!("{e:#}"))));
        });
    }
    pub fn download(&mut self, i: usize, j: usize, preview: bool) {
        if self.busy {
            self.notice = "正在获取其他文件，请稍后选择".into();
            return;
        }
        self.busy = true;
        let tx = self.tx.clone();
        let catalog = self.catalog.clone();
        let paths = self.paths.clone();
        thread::spawn(move || {
            let result = catalog.download(&paths, i, j).map_err(|e| format!("{e:#}"));
            let _ = tx.send(Event::Download(i, j, preview, result));
        });
    }
    pub fn backup(&mut self, i: usize, export: bool) -> Result<()> {
        let op = self.w.history.get(i).context("找不到备份")?.clone();
        self.backup_file(op, export)
    }
    pub fn backup_file(&mut self, op: fm_core::OperationEntry, export: bool) -> Result<()> {
        let dest = if export {
            let Some(p) = rfd::FileDialog::new()
                .set_file_name(op.path.file_name().unwrap_or_default().to_string_lossy())
                .save_file()
            else {
                return Ok(());
            };
            Some(p)
        } else {
            None
        };
        self.job(move || {
            let b = project::backup_bytes(&op)?;
            if let Some(p) = dest {
                project::write_new(&p, &b)?;
            }
            Ok(format!(
                "{} · {}",
                if op.sha256.is_empty() {
                    "旧记录无摘要，本次 SHA-256"
                } else {
                    "备份摘要一致"
                },
                scan::digest(&b)
            ))
        });
        Ok(())
    }
    pub fn confirmed(&mut self, c: Confirm) -> Result<()> {
        match c {
            Confirm::Changes(_) => self.commit_changes()?,
            Confirm::ClearBackup(i) => {
                let record = self.manage.history.get(i).context("找不到备份")?.clone();
                let paths = self.paths.clone();
                self.job(move || {
                    fm_platform::install::clear_backup(&paths, &record)?;
                    Ok("已清理备份，操作记录仍保留".into())
                });
            }
            Confirm::Delete(id) => {
                self.checkpoint();
                self.w.projects.retain(|p| p.id != id);
                self.w.active.remove(&id);
                if self.w.current.as_ref() == Some(&id) {
                    self.w.current = None;
                    self.ui.page = Page::Library;
                    self.evidence();
                    self.regroup();
                }
                self.reconcile();
            }
            Confirm::RemoveGrant(i) => {
                if i < self.w.grants.len() {
                    self.checkpoint();
                    self.w.grants.remove(i);
                    self.evidence();
                    self.regroup();
                }
            }
            Confirm::Freeze(id) => {
                self.w.update_draft();
                let p = self
                    .w
                    .projects
                    .iter()
                    .find(|p| p.id == id)
                    .context("项目不存在")?;
                let wanted: Vec<_> = p.draft.instances().map(|s| s.id.clone()).collect();
                let lib = self.lib.clone();
                let paths = self.paths.clone();
                self.job(move || {
                    let mut done = HashSet::new();
                    for id in wanted {
                        let f = lib.faces.get(&id).context("原件已缺失，无法完成冻结")?;
                        if done.insert(f.sha256.clone()) {
                            project::freeze(&paths, f)?;
                        }
                    }
                    Ok(format!("已归档 {} 份原件", done.len()))
                });
            }
            Confirm::Prune => {
                self.w.update_draft();
                self.undo.clear();
                self.save()?;
                let paths = self.paths.clone();
                let w = self.w.clone();
                self.job(move || {
                    Ok(format!(
                        "已清理 {} 份无引用资料",
                        project::prune(&paths, &w)?
                    ))
                });
            }
            Confirm::ClearCache => {
                self.w.update_draft();
                let paths = self.paths.clone();
                let protected = self.w.protected_hashes();
                let catalog = self.catalog.clone();
                self.job(move || {
                    let mut n = 0;
                    for item in catalog.cached.values() {
                        if protected.contains(&item.receipt.sha256) {
                            continue;
                        }
                        let dir = paths
                            .downloads
                            .join(scan::digest(item.receipt.url.as_bytes()));
                        if dir.is_dir() {
                            for name in (0..item.receipt.documents.len())
                                .map(|n| format!("license-{n}.txt"))
                                .chain(["receipt.json".to_string()])
                            {
                                let file = dir.join(name);
                                if file.is_file() {
                                    fs::remove_file(file)?;
                                }
                            }
                            if item.path.is_file() {
                                fs::remove_file(&item.path)?;
                            }
                            let _ = fs::remove_dir(dir);
                            n += 1;
                        }
                    }
                    Ok(format!("清除 {n} 份未引用下载"))
                });
            }
        }
        Ok(())
    }
    fn receive(&mut self, e: Event) -> Result<()> {
        match e {
            Event::Batch(items) => {
                if self.initial {
                    let lib = Arc::make_mut(&mut self.lib);
                    lib.extend(items);
                    self.evidence();
                    self.regroup();
                    if !self.checking && self.due.is_none() {
                        self.schedule_text(false);
                    }
                }
            }
            Event::Scan(result) => {
                self.scanning = false;
                self.last_scan = Instant::now();
                if let Some((lib, hashed, registered, changed)) =
                    result.map_err(anyhow::Error::msg)?
                {
                    if changed || self.initial {
                        self.verified = hashed;
                        self.lib = Arc::new(lib);
                        self.evidence();
                        self.schedule_text(false);
                        self.inspect_current();
                        self.recheck_all();
                    } else {
                        if self.lib.offline != lib.offline || self.lib.issues != lib.issues {
                            let library = Arc::make_mut(&mut self.lib);
                            library.offline = lib.offline;
                            library.issues = lib.issues;
                        }
                        if self.checked_at.is_none() {
                            self.recheck_all();
                        }
                    }
                    self.checked_at = Some(chrono::Local::now().date_naive());
                    self.registered = registered;
                    self.initial = false;
                    self.status = format!(
                        "{} 个家族 · {} 个字面 · 离线 {} · 异常 {}",
                        self.lib.groups.len(),
                        self.lib.faces.len(),
                        self.lib.offline.len(),
                        self.lib.issues.len()
                    );
                    if self.w.auto_restore && !self.restored {
                        self.restored = true;
                        self.reconcile();
                    } else if (changed || self.reconcile_again)
                        && self.restored
                        && !self.manage.running
                    {
                        self.reconcile_again = false;
                        self.reconcile();
                    }
                } else {
                    self.status = "扫描已取消，保留上次完整索引".into();
                    self.initial = false;
                    self.lib = Arc::new(Library::from_records(&self.store.records()?));
                    self.evidence();
                    self.schedule_text(false);
                }
                if self.scan_again {
                    self.scan_again = false;
                    let force = std::mem::take(&mut self.force_again);
                    self.scan(force);
                }
            }
            Event::Checked(g, items, done) => {
                if self.generation.load(Ordering::Relaxed) == g {
                    self.coverage.extend(items);
                    self.checking = !done;
                    self.regroup();
                }
            }
            Event::Painted(g, key, pic) => {
                self.workers = self.workers.saturating_sub(1);
                if g == self.paint_gen {
                    self.pending.remove(&key);
                    if self
                        .preview_requests()
                        .iter()
                        .any(|(k, s)| *k == key && pic.matches(s))
                    {
                        self.cache_picture(key, *pic);
                    }
                }
            }
            Event::Inspected(lib, id, hash, r) => {
                if !Arc::ptr_eq(&lib, &self.lib) {
                    return Ok(());
                }
                let current = self.ui.filters.selection.as_ref() == Some(&id);
                let changed = match r {
                    Ok(axes) => {
                        if current {
                            self.axes = axes;
                        }
                        self.verified.insert(hash)
                    }
                    Err(e) => {
                        if current {
                            self.notice = e;
                        }
                        self.verified.remove(&hash)
                    }
                };
                if changed {
                    self.evidence();
                    self.regroup();
                }
            }
            Event::Verified(lib, valid, failed) => {
                if Arc::ptr_eq(&lib, &self.lib) {
                    let n = failed.len();
                    self.verified.retain(|hash| !failed.contains(hash));
                    self.verified.extend(valid);
                    self.evidence();
                    self.regroup();
                    if n > 0 {
                        self.notice = format!("{n} 个文件与索引不一致，请完整重扫");
                    }
                }
            }
            Event::Activated(s) => {
                self.active = s;
                self.changing = false;
                self.notice = if self.active.errors.is_empty() {
                    format!(
                        "本次会话已加载 {} 份文件，目标软件可能需要刷新字体菜单",
                        self.active.loaded.len()
                    )
                } else {
                    self.active.errors.join(" · ")
                };
                if self.reconcile_again && !self.quitting {
                    self.reconcile_again = false;
                    self.reconcile();
                }
            }
            Event::Job(r) => {
                self.busy = false;
                self.manage.running = false;
                self.notice = r.unwrap_or_else(|e| e);
                self.storage();
                self.restore_catalog();
                self.scan(false);
                self.manage.history = fm_platform::install::history(&self.paths)?;
            }
            Event::Storage(u) => self.usage = u,
            Event::Catalog(r) => {
                let (catalog, invalid) = r.map_err(anyhow::Error::msg)?;
                if catalog.snapshot.provenance.revision < self.catalog.snapshot.provenance.revision
                {
                    return Ok(());
                }
                if self.catalog.snapshot.snapshot_id != catalog.snapshot.snapshot_id
                    || self
                        .online_family
                        .is_some_and(|i| !self.catalog.is_official(i))
                {
                    self.online_family = None;
                    self.online_preview = None;
                }
                self.catalog = catalog;
                self.evidence();
                self.regroup();
                if invalid > 0 {
                    self.notice = format!("{invalid} 份下载或许可已改变，未采用这些缓存证据");
                }
            }
            Event::Download(i, _j, show, r) => {
                self.busy = false;
                let item = r.map_err(anyhow::Error::msg)?;
                self.notice = if item.reused {
                    "已复核并复用本地原件和许可".into()
                } else {
                    "已保存固定修订的文件和许可".into()
                };
                let faces = scan::scan_single_file(
                    &item.path,
                    &scan::font_extension(&item.path).context("格式不支持")?,
                    fm_core::FontOrigin::Downloaded,
                )?;
                if show && self.online_family == Some(i) {
                    self.online_preview = faces.first().map(|f| f.id.clone());
                }
                let lib = Arc::make_mut(&mut self.lib);
                lib.extend(faces);
                self.verified.insert(item.receipt.sha256);
                self.restore_catalog();
                self.scan(false);
                self.invalidate();
            }
        }
        Ok(())
    }
    pub fn tick(&mut self) -> Result<Task<Msg>> {
        if let Some(cmd) = self.tray.as_ref().and_then(tray::Tray::command) {
            match cmd {
                tray::Command::Show => {
                    self.hidden = false;
                    self.tray = None;
                    if let Some(id) = self.window {
                        return Ok(window::set_mode(id, window::Mode::Windowed)
                            .chain(window::gain_focus(id)));
                    }
                }
                tray::Command::Exit => return self.handle(Msg::Quit),
            }
        }
        while let Ok(e) = self.rx.try_recv() {
            if let Err(err) = self.receive(e) {
                self.notice = err.to_string();
            }
        }
        if self.quitting && !self.changing && !self.manage.running {
            self.quitting = false;
            return self.handle(Msg::Quit);
        }
        if self.due.is_some_and(|t| t <= Instant::now()) {
            self.check_text();
        }
        if !self.scanning
            && !self.manage.running
            && self.last_scan.elapsed() >= Duration::from_secs(15)
        {
            if self
                .checked_at
                .is_some_and(|d| d != chrono::Local::now().date_naive())
            {
                self.evidence();
                self.regroup();
            }
            self.scan(false);
        }
        if self.bench.is_none()
            && self.dirty
            && self.save_at.elapsed() >= Duration::from_millis(650)
        {
            self.save()?;
        }
        self.schedule_paint();
        Ok(Task::none())
    }
}
