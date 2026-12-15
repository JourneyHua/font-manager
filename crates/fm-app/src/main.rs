#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod bench;
mod dwrite;
mod manage;
mod ops;
mod panels;
mod preview;
mod theme;
mod tray;
mod views;
mod workspace;

use anyhow::{Context, Result};
use fm_core::{
    AppPaths, AttestationKind, CatalogIndex, Instance, Library, Project, Store, Workspace,
    evidence::{Evidence, Grant, Scope},
    project::{self, Typeset},
};
use iced::{
    Subscription, Task, keyboard,
    widget::{operation, text_editor},
    window,
};
use ops::{Event, Picture};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64},
        mpsc,
    },
    time::{Duration, Instant},
};
use workspace::{Coverage, Page, Row, Ui, View};
const ICON: &[u8] = include_bytes!("../resources/app-icon.png");

fn main() -> Result<()> {
    if let Some(cmd) = std::env::args().nth(1) {
        if cmd == "--global-font-change" {
            let args: Vec<_> = std::env::args().skip(2).collect();
            anyhow::ensure!(args.len() == 2, "装卸参数无效");
            let result = fm_platform::install::elevated(&args[0], std::path::Path::new(&args[1]));
            if let Err(e) = &result {
                rfd::MessageDialog::new()
                    .set_title("字集 · 所有用户字体操作")
                    .set_description(format!("{e:#}"))
                    .set_level(rfd::MessageLevel::Error)
                    .show();
            }
            return result;
        }
        if cmd != "benchmark-ui" {
            return bench::cli(&cmd);
        }
        anyhow::ensure!(
            std::env::var_os("FONTMANAGER_DATA_DIR").is_some(),
            "窗口基准要求设置隔离数据目录"
        );
    }
    let _ = bench::START.set(Instant::now());
    if std::env::var_os("WGPU_BACKEND").is_none() {
        // SAFETY: Windows-only process, before starting the GUI or any worker.
        unsafe { std::env::set_var("WGPU_BACKEND", "dx12") };
    }
    // Initialize iced's shared font database while the window compositor starts.
    std::thread::spawn(|| {
        iced::advanced::graphics::text::font_system();
    });
    let icon = image::load_from_memory(ICON)?.into_rgba8();
    let (width, height) = icon.dimensions();
    iced::application(App::boot, App::update, App::view)
        .title("字集  FontManager 3.0")
        .subscription(App::subscriptions)
        .theme(App::theme)
        .default_font(iced::Font::with_name("Microsoft YaHei UI"))
        .window(window::Settings {
            size: iced::Size::new(1380., 900.),
            min_size: Some(iced::Size::new(700., 520.)),
            exit_on_close_request: false,
            icon: window::icon::from_rgba(icon.into_raw(), width, height).ok(),
            ..Default::default()
        })
        .run()
        .map_err(|e| anyhow::anyhow!("启动失败 {e}"))
}

#[derive(Debug, Clone, Copy)]
enum Field {
    Name,
    Rename,
    Version,
    Client,
    Purpose,
    Note,
    Expires,
    GrantUse,
    Template,
    Ink,
    Paper,
    Url,
}
#[derive(Debug, Clone, Copy)]
enum Param {
    Size,
    Leading,
    Tracking,
    Left,
    Right,
}
#[derive(Debug, Clone)]
enum Drag {
    Font(String),
    Candidate(usize),
}
#[derive(Clone, Debug)]
enum Confirm {
    Changes(String),
    ClearBackup(usize),
    Delete(String),
    ClearCache,
    Prune,
    Freeze(String),
    RemoveGrant(usize),
}
#[derive(Debug, Clone)]
enum Msg {
    Tick,
    Frame(Instant),
    Window(window::Id, window::Event),
    System(iced::theme::Mode),
    Key(keyboard::Key, bool),
    Release,
    UndoText(bool),
    Go(Page),
    ToggleNav,
    ToggleInspector,
    ToggleDetails,
    ToggleLayout,
    Theme(u8),
    Mode(View),
    Search(String),
    Coverage(u8),
    Evidence(u8),
    Sort,
    Scroll(f32, f32),
    CompareScroll(f32),
    Select(String),
    Expand(String),
    Favorite(String),
    Compare(String),
    RemoveCompare(usize),
    CompareOrder,
    EditInstance(usize),
    ApplyInstance(usize),
    Drag(Drag),
    DropCompare(usize),
    DropProject(String),
    Undo,
    Full,
    Set(Param, f32),
    Text(text_editor::Action),
    Align(u8),
    Preset(String),
    SaveTemplate,
    Pair(u8),
    Axis([u8; 4], f32),
    Reset,
    Edit(Field, String),
    ProjectInstance(Instance),
    RemoveInstance(usize),
    ResetColors,
    Folder(bool),
    Forget(PathBuf),
    Scan(bool),
    CancelScan,
    Open(PathBuf),
    Link(String),
    Manage(manage::Action),
    SourceUpdate,
    ExportSources,
    ShowSource(usize),
    Create,
    Current(Option<String>),
    ToggleProject(String, String),
    CopyProject(String),
    Rename,
    Archive(String),
    Snapshot,
    Restore(usize),
    Activate(String),
    StopAll,
    EnableProject(String),
    RestoreSession,
    AutoRestore,
    Quit,
    Recheck,
    GrantKind(AttestationKind),
    GrantScope(u8),
    SaveGrant,
    Attach,
    GrantPanel,
    Import,
    CheckBackup(usize, bool),
    Confirm(Confirm),
    Accept,
    Cancel,
    Sync,
    Cjk,
    Family(usize),
    Download(usize, usize, bool),
    More,
    CloseNotice,
}

#[derive(Default)]
struct Form {
    name: String,
    rename: String,
    version: String,
    template: String,
    grant: Grant,
    scope: u8,
    url: String,
}
struct App {
    manage: manage::State,
    paths: AppPaths,
    store: Store,
    catalog: Arc<CatalogIndex>,
    w: Workspace,
    ui: Ui,
    lib: Arc<Library>,
    rows: Vec<Row>,
    verified: HashSet<String>,
    registered: std::collections::BTreeSet<String>,
    evidence: HashMap<String, Evidence>,
    width: f32,
    height: f32,
    viewport: f32,
    compare_pos: f32,
    pinned: bool,
    full: bool,
    system_dark: bool,
    editor: text_editor::Content,
    form: Form,
    axes: Vec<preview::VariationAxisInfo>,
    layout_panel: bool,
    grant_panel: bool,
    drag: Option<Drag>,
    confirm: Option<Confirm>,
    coverage: HashMap<String, Coverage>,
    generation: Arc<AtomicU64>,
    due: Option<Instant>,
    checking: bool,
    cache: HashMap<String, Picture>,
    pending: HashSet<String>,
    queue: VecDeque<String>,
    cache_bytes: usize,
    paint_gen: u64,
    workers: usize,
    dirty: bool,
    save_at: Instant,
    undo: VecDeque<(Workspace, Ui)>,
    past: VecDeque<String>,
    future: Vec<String>,
    bench: Option<bench::UiBench>,
    tx: mpsc::Sender<Event>,
    rx: mpsc::Receiver<Event>,
    last_scan: Instant,
    scanning: bool,
    scan_again: bool,
    force_again: bool,
    checked_at: Option<chrono::NaiveDate>,
    cancel: Arc<AtomicBool>,
    initial: bool,
    session: Arc<Mutex<fm_platform::Session<fm_platform::Windows>>>,
    active: fm_platform::Status,
    changing: bool,
    quitting: bool,
    reconcile_again: bool,
    tray: Option<tray::Tray>,
    window: Option<window::Id>,
    hidden: bool,
    restored: bool,
    status: String,
    notice: String,
    busy: bool,
    usage: [u64; 3],
    online_family: Option<usize>,
    online_preview: Option<String>,
    limit: usize,
}
impl App {
    fn boot() -> (Self, Task<Msg>) {
        let mut app = Self::new(AppPaths::discover()).unwrap_or_else(|err| {
            rfd::MessageDialog::new()
                .set_title("字集 · 无法打开资料")
                .set_description(format!("{err:#}"))
                .set_level(rfd::MessageLevel::Error)
                .show();
            std::process::exit(1)
        });
        app.scan(false);
        app.inspect_current();
        app.restore_catalog();
        if !app.lib.faces.is_empty() {
            app.schedule_text(false);
        }
        let y = app.ui.filters.offset;
        (
            app,
            Task::batch([
                iced::system::theme().map(Msg::System),
                operation::scroll_to("library", operation::AbsoluteOffset { x: 0., y }),
            ]),
        )
    }
    fn new(paths: AppPaths) -> Result<Self> {
        let store = Store::open(&paths)?;
        let w = store.workspace()?;
        let ui: Ui = if w.ui.is_null() {
            Ui::default()
        } else {
            serde_json::from_value(w.ui.clone())?
        };
        let editor = text_editor::Content::with_text(&w.layout.text);
        let catalog = Arc::new(CatalogIndex::load(&paths)?);
        let lib = Arc::new(Library::from_records(&store.records()?));
        let initial = lib.faces.is_empty();
        let (tx, rx) = mpsc::channel();
        let mut app = Self {
            manage: manage::State::default(),
            paths,
            store,
            w,
            ui,
            lib,
            catalog,
            initial,
            editor,
            tx,
            rx,
            rows: vec![],
            verified: HashSet::new(),
            registered: Default::default(),
            evidence: HashMap::new(),
            width: 1380.,
            height: 900.,
            viewport: 720.,
            compare_pos: 0.,
            pinned: false,
            full: false,
            system_dark: false,
            form: Form::default(),
            axes: vec![],
            layout_panel: false,
            grant_panel: false,
            drag: None,
            confirm: None,
            coverage: HashMap::new(),
            generation: Arc::new(AtomicU64::new(0)),
            due: None,
            checking: false,
            cache: HashMap::new(),
            pending: HashSet::new(),
            queue: VecDeque::new(),
            cache_bytes: 0,
            paint_gen: 0,
            workers: 0,
            dirty: false,
            save_at: Instant::now(),
            undo: VecDeque::new(),
            past: VecDeque::new(),
            future: vec![],
            bench: (std::env::args().nth(1).as_deref() == Some("benchmark-ui"))
                .then(bench::UiBench::default),
            last_scan: Instant::now(),
            scanning: false,
            scan_again: false,
            force_again: false,
            checked_at: None,
            cancel: Arc::new(AtomicBool::new(false)),
            session: Arc::new(Mutex::new(fm_platform::Session::new(fm_platform::Windows))),
            active: Default::default(),
            changing: false,
            quitting: false,
            reconcile_again: false,
            tray: None,
            window: None,
            hidden: false,
            restored: false,
            status: "就绪".into(),
            notice: String::new(),
            busy: false,
            usage: [0; 3],
            online_family: None,
            online_preview: None,
            limit: 60,
        };
        if app.bench.is_some() {
            app.w.auto_restore = false;
            app.ui = Ui::default();
        }
        if app.ui.page == Page::History {
            match fm_platform::install::history(&app.paths) {
                Ok(rows) => app.manage.history = rows,
                Err(e) => app.notice = format!("装卸历史读取失败 · {e}"),
            }
        }
        app.pinned = app.ui.filters.offset > 0.;
        app.form.rename = app.w.project().map(|p| p.name.clone()).unwrap_or_default();
        app.evidence();
        app.regroup();
        Ok(app)
    }
    fn subscriptions(&self) -> Subscription<Msg> {
        Subscription::batch([
            if self.bench.is_some() {
                window::frames().map(Msg::Frame)
            } else {
                Subscription::none()
            },
            iced::time::every(Duration::from_millis(if self.hidden {
                200
            } else if self.checking || self.scanning || self.workers > 0 || self.due.is_some() {
                24
            } else {
                100
            }))
            .map(|_| Msg::Tick),
            iced::system::theme_changes().map(Msg::System),
            iced::event::listen_with(|event, status, id| match event {
                iced::Event::Window(
                    e @ (window::Event::Opened { .. }
                    | window::Event::CloseRequested
                    | window::Event::FileDropped(_)
                    | window::Event::Resized(_)),
                ) => Some(Msg::Window(id, e)),
                iced::Event::Mouse(iced::mouse::Event::ButtonReleased(_)) => Some(Msg::Release),
                iced::Event::Keyboard(keyboard::Event::KeyPressed {
                    key,
                    modifiers,
                    repeat,
                    ..
                }) if matches!(status, iced::event::Status::Ignored)
                    && (!repeat
                        || matches!(
                            key,
                            keyboard::Key::Named(
                                keyboard::key::Named::ArrowUp | keyboard::key::Named::ArrowDown
                            )
                        )) =>
                {
                    Some(Msg::Key(key, modifiers.control()))
                }
                _ => None,
            }),
        ])
    }
    fn checkpoint(&mut self) {
        if self.undo.len() >= 20 {
            self.undo.pop_front();
        }
        self.undo.push_back((self.w.clone(), self.ui.clone()));
        self.dirty = true;
    }
    fn save(&mut self) -> Result<()> {
        self.w.update_draft();
        self.w.ui = serde_json::to_value(&self.ui)?;
        self.store.save(&self.w)?;
        self.dirty = false;
        self.save_at = Instant::now();
        Ok(())
    }
    fn reset_editor(&mut self) {
        self.past.clear();
        self.future.clear();
        self.editor = text_editor::Content::with_text(&self.w.layout.text);
        self.schedule_text(false);
    }
    fn update(&mut self, msg: Msg) -> Task<Msg> {
        match self.handle(msg) {
            Ok(t) => t,
            Err(e) => {
                self.notice = format!("{e:#}");
                Task::none()
            }
        }
    }
    fn handle(&mut self, msg: Msg) -> Result<Task<Msg>> {
        if !matches!(
            msg,
            Msg::Tick | Msg::Release | Msg::Drag(_) | Msg::Key(..) | Msg::Window(..)
        ) {
            self.dirty = true;
        }
        match msg {
            Msg::Tick => return self.tick(),
            Msg::Frame(at) => return self.bench_frame(at),
            Msg::System(mode) => {
                self.system_dark = mode == iced::theme::Mode::Dark;
                self.invalidate();
            }
            Msg::Window(id, e) => {
                self.window = Some(id);
                match e {
                    window::Event::CloseRequested => {
                        if !self.active.loaded.is_empty() || self.changing {
                            if self.tray.is_none() {
                                self.tray = Some(tray::Tray::create()?);
                            }
                            self.hidden = true;
                            self.save()?;
                            return Ok(window::set_mode(id, window::Mode::Hidden));
                        }
                        return self.handle(Msg::Quit);
                    }
                    window::Event::Opened { size, .. } | window::Event::Resized(size) => {
                        self.width = size.width;
                        self.height = size.height;
                        self.viewport = size.height;
                        self.invalidate();
                    }
                    window::Event::FileDropped(path) => self.add_folder(path),
                    _ => {}
                }
            }
            Msg::Quit => {
                self.save()?;
                if self.changing || self.manage.running {
                    self.quitting = true;
                    self.reconcile_again = false;
                    return Ok(Task::none());
                }
                self.stop()?;
                return Ok(iced::exit());
            }
            Msg::Key(key, ctrl) => return self.key(key, ctrl),
            Msg::Go(page) => {
                if page == Page::History {
                    self.manage.history = fm_platform::install::history(&self.paths)?;
                }
                if page == Page::Settings {
                    self.storage();
                }
                return Ok(self.navigate(page));
            }
            Msg::ToggleNav => {
                self.ui.nav = !self.ui.nav;
                self.invalidate();
            }
            Msg::ToggleInspector => {
                self.ui.inspect = !self.ui.inspect;
                self.invalidate();
                self.inspect_current();
            }
            Msg::ToggleDetails => self.ui.advanced = !self.ui.advanced,
            Msg::ToggleLayout => self.layout_panel = !self.layout_panel,
            Msg::ProjectInstance(item) => {
                self.ui.axes.insert(item.id.clone(), item.axes);
                self.schedule_text(false);
                if self.ui.page == Page::Settings
                    && let Some(pid) = self.w.current.clone()
                {
                    let _ = self.navigate(Page::Project(pid));
                }
                return self.handle(Msg::Select(item.id));
            }
            Msg::RemoveInstance(i) => {
                self.checkpoint();
                let p = self.current_project_mut()?;
                if i < p.draft.fonts.len() {
                    p.draft.fonts.remove(i);
                }
                self.regroup();
                self.reconcile();
            }
            Msg::ResetColors => {
                self.w.layout.ink.clear();
                self.w.layout.paper.clear();
                self.invalidate();
            }
            Msg::Theme(i) => {
                self.ui.theme = i;
                self.invalidate();
            }
            Msg::Mode(m) => {
                self.ui.mode = m;
                self.invalidate();
                return Ok(self.scroll(0.));
            }
            Msg::Search(q) => {
                self.ui.filters.query = q;
                self.limit = 60;
                self.online_family = None;
                self.pinned = false;
                self.regroup();
                return Ok(self.scroll(0.));
            }
            Msg::Coverage(i) => {
                self.ui.filters.coverage = i;
                self.pinned = false;
                self.regroup();
                return Ok(self.scroll(0.));
            }
            Msg::Evidence(i) => {
                self.ui.filters.evidence = i;
                self.pinned = false;
                self.regroup();
                return Ok(self.scroll(0.));
            }
            Msg::Sort => {
                self.pinned = false;
                self.regroup();
                return Ok(self.scroll(0.));
            }
            Msg::Scroll(y, h) => {
                if (y - self.ui.filters.offset).abs() > 0.5 {
                    self.pinned = true;
                }
                self.ui.filters.offset = y;
                self.viewport = h;
                self.schedule_paint();
            }
            Msg::CompareScroll(y) => {
                self.compare_pos = y;
                self.schedule_paint();
            }
            Msg::Select(id) => {
                if let Some(f) = self.lib.faces.get(&id) {
                    self.ui.chosen.insert(f.family.to_lowercase(), id.clone());
                }
                self.pinned = true;
                self.ui.filters.selection = Some(id);
                self.grant_panel = false;
                self.form.grant = Grant::default();
                self.inspect_current();
                if let Some(pic) = self.cache.remove("detail") {
                    self.cache_bytes -= pic.bytes;
                    self.queue.retain(|key| key != "detail");
                }
                self.regroup();
            }
            Msg::Expand(name) => {
                self.ui.expanded = if self.ui.expanded.as_ref() == Some(&name) {
                    None
                } else {
                    Some(name)
                };
                self.regroup();
            }
            Msg::Favorite(id) => {
                self.checkpoint();
                if !self.w.favorites.remove(&id) {
                    self.w.favorites.insert(id);
                }
                self.regroup();
            }
            Msg::Compare(id) => {
                if let Some(item) = self.instance(&id) {
                    self.checkpoint();
                    if let Some(i) = self.w.compare.iter().position(|s| s.same(&item)) {
                        self.w.compare.remove(i);
                    } else {
                        self.w.compare.push(item);
                    }
                    self.invalidate();
                }
            }
            Msg::RemoveCompare(i) => {
                if i < self.w.compare.len() {
                    self.checkpoint();
                    self.w.compare.remove(i);
                    self.invalidate();
                }
            }
            Msg::CompareOrder => {
                self.ui.vertical = !self.ui.vertical;
                self.invalidate();
            }
            Msg::EditInstance(i) => {
                let item = self.w.compare.get(i).context("未找到候选")?.clone();
                self.ui.inspect = true;
                self.ui.axes.insert(item.id.clone(), item.axes);
                self.schedule_text(false);
                return self.handle(Msg::Select(item.id));
            }
            Msg::ApplyInstance(i) => {
                let id = self.w.compare.get(i).context("未找到候选")?.id.clone();
                let s = self.instance(&id).context("字体缺失")?;
                self.checkpoint();
                self.w.compare[i] = s;
                self.invalidate();
            }
            Msg::Drag(item) => self.drag = Some(item),
            Msg::Release => self.drag = None,
            Msg::DropCompare(i) => {
                if let Some(Drag::Candidate(from)) = self.drag.take()
                    && from != i
                    && from < self.w.compare.len()
                    && i < self.w.compare.len()
                {
                    self.checkpoint();
                    let s = self.w.compare.remove(from);
                    self.w.compare.insert(i, s);
                    self.invalidate();
                }
            }
            Msg::DropProject(id) => {
                if let Some(drag) = self.drag.take() {
                    let item = match drag {
                        Drag::Font(fid) => self.instance(&fid),
                        Drag::Candidate(i) => self.w.compare.get(i).cloned(),
                    };
                    if let Some(item) = item {
                        self.add_to_project(id, item, false)?;
                    }
                }
            }
            Msg::Undo => {
                if let Some((w, ui)) = self.undo.pop_back() {
                    let folders_changed = self.w.folders != w.folders;
                    self.w = w;
                    self.ui = ui;
                    self.form.rename = self.w.project().map(|p| p.name.clone()).unwrap_or_default();
                    if folders_changed {
                        self.scan(false);
                    }
                    self.reset_editor();
                    self.evidence();
                    self.regroup();
                    self.inspect_current();
                    self.reconcile();
                    self.notice = "已撤销上次整理操作".into();
                }
            }
            Msg::Full => {
                if let Some(id) = self.window {
                    self.full = !self.full;
                    self.invalidate();
                    return Ok(window::set_mode(
                        id,
                        if self.full {
                            window::Mode::Fullscreen
                        } else {
                            window::Mode::Windowed
                        },
                    ));
                }
            }
            Msg::Set(p, v) => {
                match p {
                    Param::Size => self.w.layout.size = v,
                    Param::Tracking => self.w.layout.tracking = v,
                    Param::Leading => self.w.layout.leading = v,
                    Param::Left => self.ui.left = v,
                    Param::Right => self.ui.right = v,
                };
                self.invalidate();
            }
            Msg::Text(action) => {
                let edit = action.is_edit();
                self.editor.perform(action);
                if edit {
                    let text = self.editor.text();
                    if text != self.w.layout.text {
                        if self.past.len() >= 100 {
                            self.past.pop_front();
                        }
                        self.past
                            .push_back(std::mem::replace(&mut self.w.layout.text, text));
                        self.future.clear();
                        self.schedule_text(true);
                    }
                }
            }
            Msg::UndoText(redo) => {
                let value = if redo {
                    self.future.pop()
                } else {
                    self.past.pop_back()
                };
                if let Some(s) = value {
                    let last = std::mem::replace(&mut self.w.layout.text, s);
                    if redo {
                        self.past.push_back(last);
                    } else {
                        self.future.push(last);
                    }
                    self.editor = text_editor::Content::with_text(&self.w.layout.text);
                    self.schedule_text(true);
                }
            }
            Msg::Align(i) => {
                self.w.layout.align = i;
                self.invalidate();
            }
            Msg::Preset(s) => {
                self.checkpoint();
                self.w.layout = if let Some(layout) = self.w.templates.get(&s) {
                    layout.clone()
                } else {
                    Typeset {
                        text: s,
                        ..self.w.layout.clone()
                    }
                };
                self.reset_editor();
            }
            Msg::SaveTemplate => {
                let name = self.form.template.trim().to_string();
                anyhow::ensure!(!name.is_empty(), "请先填写模板名");
                self.checkpoint();
                self.w.templates.insert(name, self.w.layout.clone());
                self.form.template.clear();
            }
            Msg::Pair(i) => {
                let selected = self.current().and_then(|f| self.instance(&f.id));
                self.checkpoint();
                let p = &mut self.w.layout.pairing;
                match i {
                    0 => p.enabled = !p.enabled,
                    1 => p.latin = selected,
                    2 => p.digits = selected,
                    3 => {
                        p.digits = None;
                        p.digits_follow_primary = !p.digits_follow_primary;
                    }
                    4 => p.punctuation_follows_primary = !p.punctuation_follows_primary,
                    _ => *p = Default::default(),
                };
                self.invalidate();
                self.w.update_draft();
                self.reconcile();
            }
            Msg::Axis(tag, v) => {
                if let Some(id) = &self.ui.filters.selection {
                    self.ui
                        .axes
                        .entry(id.clone())
                        .or_default()
                        .insert(String::from_utf8_lossy(&tag).into_owned(), v);
                    self.schedule_text(true);
                }
            }
            Msg::Reset => {
                if let Some(id) = &self.ui.filters.selection {
                    self.ui.axes.remove(id);
                    self.schedule_text(false);
                }
            }
            Msg::Edit(field, s) => match field {
                Field::Name => self.form.name = s,
                Field::Rename => self.form.rename = s,
                Field::Version => self.form.version = s,
                Field::Template => self.form.template = s,
                Field::Note => self.form.grant.note = s,
                Field::Expires => self.form.grant.expires = s,
                Field::GrantUse => self.form.grant.purpose = s,
                Field::Url => self.form.url = s,
                Field::Ink => {
                    self.w.layout.ink = s;
                    self.invalidate();
                }
                Field::Paper => {
                    self.w.layout.paper = s;
                    self.invalidate();
                }
                Field::Client | Field::Purpose => {
                    let p = self.current_project_mut()?;
                    if matches!(field, Field::Client) {
                        p.draft.client = s;
                    } else {
                        p.draft.purpose = s;
                    }
                    self.evidence();
                    self.regroup();
                }
            },
            Msg::Folder(file) => {
                let dialog = rfd::FileDialog::new();
                let path = if file {
                    dialog
                        .add_filter("字体", &["ttf", "ttc", "otc", "otf"])
                        .pick_file()
                } else {
                    dialog.pick_folder()
                };
                if let Some(p) = path {
                    self.add_folder(p);
                }
            }
            Msg::Forget(p) => {
                self.checkpoint();
                self.w.folders.retain(|f| f != &p);
                self.scan(false);
                return Ok(self.navigate(Page::Library));
            }
            Msg::Scan(force) => self.scan(force),
            Msg::CancelScan => self
                .cancel
                .store(true, std::sync::atomic::Ordering::Relaxed),
            Msg::Open(p) => {
                open::that(p)?;
            }
            Msg::Link(url) => {
                anyhow::ensure!(fm_core::catalog::https(&url), "仅打开 HTTPS 来源");
                open::that(url)?;
            }
            Msg::Manage(action) => self.manage_action(action)?,
            Msg::SourceUpdate => {
                let paths = self.paths.clone();
                self.job(move || fm_core::catalog::update(&paths));
            }
            Msg::ExportSources => {
                if let Some(dest) = rfd::FileDialog::new()
                    .set_file_name("本机字体来源.json")
                    .save_file()
                {
                    let paths = self.paths.clone();
                    let roots = Library::roots(&paths, &self.w, fm_platform::standard_scan_roots());
                    self.job(move || {
                        let report = fm_core::provenance::audit(&paths, roots)?;
                        project::write_new(&dest, &serde_json::to_vec_pretty(&report)?)?;
                        Ok(format!("已导出本机来源档案 · {}", dest.display()))
                    });
                }
            }
            Msg::ShowSource(i) => {
                let task = self.navigate(Page::Discover);
                self.ui.filters.query.clear();
                self.online_family = Some(i);
                self.online_preview = None;
                return Ok(task);
            }
            Msg::Create => {
                let name = self.form.name.trim().to_owned();
                anyhow::ensure!(!name.is_empty(), "请输入项目名");
                self.checkpoint();
                let mut p = Project::new(name);
                p.draft.layout = self.w.layout.clone();
                p.draft.fonts = self.w.compare.clone();
                let id = p.id.clone();
                self.w.projects.push(p);
                self.form.name.clear();
                return self.handle(Msg::Current(Some(id)));
            }
            Msg::Current(id) => {
                self.w.select(id.clone());
                if let Some(p) = self.w.project() {
                    let mut bound = HashSet::new();
                    for item in &p.draft.fonts {
                        if bound.insert(&item.id) {
                            self.ui.axes.insert(item.id.clone(), item.axes.clone());
                        }
                    }
                }
                self.reset_editor();
                self.evidence();
                self.form.rename = self.w.project().map(|p| p.name.clone()).unwrap_or_default();
                return Ok(self.navigate(id.map(Page::Project).unwrap_or(Page::Library)));
            }
            Msg::ToggleProject(pid, id) => {
                let item = self.instance(&id).context("原件缺失")?;
                self.add_to_project(pid, item, true)?;
            }
            Msg::CopyProject(id) => {
                self.w.update_draft();
                let mut p = self
                    .w
                    .projects
                    .iter()
                    .find(|p| p.id == id)
                    .context("未找到项目")?
                    .clone();
                self.checkpoint();
                let copy = Project::new(format!("{} 副本", p.name));
                p.id = copy.id.clone();
                p.name = copy.name;
                p.created = copy.created;
                p.archived = false;
                self.w.projects.push(p);
                return self.handle(Msg::Current(Some(copy.id)));
            }
            Msg::Rename => {
                let s = self.form.rename.trim().to_string();
                anyhow::ensure!(!s.is_empty(), "名称不能为空");
                self.checkpoint();
                self.current_project_mut()?.name = s;
            }
            Msg::Archive(id) => {
                self.checkpoint();
                let p = self
                    .w
                    .projects
                    .iter_mut()
                    .find(|p| p.id == id)
                    .context("项目不存在")?;
                p.archived = !p.archived;
                self.w.active.remove(&id);
                self.reconcile();
            }
            Msg::Snapshot => {
                self.w.update_draft();
                self.checkpoint();
                let name = std::mem::take(&mut self.form.version);
                self.current_project_mut()?
                    .snapshot(if name.trim().is_empty() {
                        project::now()
                    } else {
                        name
                    });
                self.save()?;
                self.notice = "已保存命名版本".into();
            }
            Msg::Restore(i) => {
                self.w.update_draft();
                self.checkpoint();
                self.current_project_mut()?.restore(i)?;
                let current = self.w.current.clone();
                self.w.current = None;
                self.reconcile();
                return self.handle(Msg::Current(current));
            }
            Msg::Activate(id) => {
                if let Some(f) = self.lib.faces.get(&id)
                    && self.lib.installed(&f.sha256)
                {
                    self.notice = "已在 Windows 字体目录中，无需临时启用".into();
                    return Ok(Task::none());
                }
                self.begin_session();
                self.checkpoint();
                if !self.w.manual.remove(&id) {
                    self.w.manual.insert(id);
                }
                self.reconcile();
            }
            Msg::EnableProject(id) => {
                self.begin_session();
                self.checkpoint();
                if !self.w.active.remove(&id) {
                    self.w.active.insert(id);
                }
                self.reconcile();
            }
            Msg::RestoreSession => {
                self.restored = true;
                self.reconcile();
            }
            Msg::StopAll => {
                self.w.manual.clear();
                self.w.active.clear();
                self.restored = true;
                self.reconcile();
            }
            Msg::AutoRestore => self.w.auto_restore = !self.w.auto_restore,
            Msg::Recheck => {
                self.verified.clear();
                self.evidence();
                self.regroup();
                self.restore_catalog();
                self.recheck_all();
            }
            Msg::GrantKind(kind) => self.form.grant.kind = kind,
            Msg::GrantScope(i) => self.form.scope = i,
            Msg::GrantPanel => self.grant_panel = !self.grant_panel,
            Msg::Attach => {
                if let Some(p) = rfd::FileDialog::new()
                    .add_filter("授权凭据", &["pdf", "jpg", "jpeg", "png", "webp", "txt"])
                    .pick_file()
                {
                    self.form.grant.attachment = Some(project::attach(&self.paths, &p)?);
                }
            }
            Msg::SaveGrant => {
                let f = self.current().context("没有选中字体")?.clone();
                fm_core::scan::checked_bytes(&f)?;
                let mut grant = self.form.grant.clone();
                grant.hash = f.sha256.clone();
                grant.created = project::now();
                let p = self.w.project();
                grant.scope = match self.form.scope {
                    1 => Scope::Client(
                        p.filter(|p| !p.draft.client.trim().is_empty())
                            .context("请先填写当前项目的客户名")?
                            .draft
                            .client
                            .clone(),
                    ),
                    2 => Scope::Project(p.context("请先选择项目")?.id.clone()),
                    _ => Scope::Global,
                };
                anyhow::ensure!(
                    grant.kind != AttestationKind::ClientAuthorized || self.form.scope != 0,
                    "客户授权请指定客户或项目"
                );
                anyhow::ensure!(
                    grant.expires.is_empty()
                        || chrono::NaiveDate::parse_from_str(&grant.expires, "%Y-%m-%d").is_ok(),
                    "日期格式为 YYYY-MM-DD"
                );
                self.checkpoint();
                self.verified.insert(f.sha256);
                self.w.grants.push(grant);
                self.form.grant = Grant::default();
                self.grant_panel = false;
                self.evidence();
                self.regroup();
                self.save()?;
            }
            Msg::Import => {
                if let Some(path) = rfd::FileDialog::new()
                    .add_filter("0.1.1 数据库", &["sqlite3"])
                    .pick_file()
                {
                    self.save()?;
                    if self.store.import_v1(&path)? {
                        self.w = self.store.workspace()?;
                        self.undo.clear();
                        self.evidence();
                        self.scan(false);
                        self.notice = "已导入旧版资料，历史证据待核对".into();
                    } else {
                        self.notice = "这个数据库已导入过".into();
                    }
                }
            }
            Msg::CheckBackup(i, export) => self.backup(i, export)?,
            Msg::Confirm(c) => self.confirm = Some(c),
            Msg::Accept => {
                if let Some(c) = self.confirm.take() {
                    self.confirmed(c)?;
                }
            }
            Msg::Cancel => {
                self.confirm = None;
                self.manage.pending.clear();
            }
            Msg::Sync => {
                let url = self.form.url.clone();
                let p = self.paths.clone();
                self.job(move || {
                    let n = fm_core::catalog::sync_references(&p, &url)?;
                    Ok(format!("已导入 {n} 条自定义参考"))
                });
            }
            Msg::Cjk => {
                self.ui.cjk = !self.ui.cjk;
                self.limit = 60;
            }
            Msg::Family(i) => {
                self.online_family = Some(i);
                self.online_preview = None;
                self.limit = self.limit.max(60);
            }
            Msg::Download(i, j, show) => self.download(i, j, show),
            Msg::More => self.limit += 60,
            Msg::CloseNotice => self.notice.clear(),
        }
        Ok(Task::none())
    }
    fn current_project_mut(&mut self) -> Result<&mut Project> {
        self.w
            .projects
            .iter_mut()
            .find(|p| Some(&p.id) == self.w.current.as_ref())
            .context("请先选择项目")
    }
    fn begin_session(&mut self) {
        if !self.restored {
            self.w.active.clear();
            self.w.manual.clear();
            self.restored = true;
            self.undo.clear();
        }
    }
    fn add_to_project(&mut self, id: String, item: Instance, toggle: bool) -> Result<()> {
        self.checkpoint();
        let p = self
            .w
            .projects
            .iter_mut()
            .find(|p| p.id == id)
            .context("项目缺失")?;
        if toggle || !p.draft.fonts.iter().any(|s| s.same(&item)) {
            p.draft.toggle(item);
        }
        self.notice = format!("{} · {} 个字面实例", p.name, p.draft.fonts.len());
        self.regroup();
        if self.w.active.contains(&id) {
            self.reconcile();
        }
        Ok(())
    }
    fn key(&mut self, key: keyboard::Key, ctrl: bool) -> Result<Task<Msg>> {
        use keyboard::{Key, key::Named};
        let id = self.ui.filters.selection.clone();
        let action = match (ctrl, key.as_ref()) {
            (true, Key::Character("f")) => return Ok(operation::focus("search")),
            (true, Key::Character("l")) => return Ok(operation::focus("sample")),
            (true, Key::Character("d")) => id.map(Msg::Favorite),
            (true, Key::Character("s")) => {
                if self.w.current.is_some() {
                    Some(Msg::Snapshot)
                } else {
                    self.save()?;
                    self.notice = "现场已保存".into();
                    None
                }
            }
            (true, Key::Character("z")) => Some(Msg::Undo),
            (true, Key::Named(Named::Enter)) => id.map(Msg::Activate),
            (false, Key::Named(Named::Space)) => id.map(Msg::Compare),
            (_, Key::Named(Named::Escape)) => {
                if self.confirm.is_some() {
                    Some(Msg::Cancel)
                } else if self.full {
                    Some(Msg::Full)
                } else if self.grant_panel {
                    Some(Msg::GrantPanel)
                } else if self.layout_panel {
                    Some(Msg::ToggleLayout)
                } else {
                    Some(Msg::Go(Page::Library))
                }
            }
            (_, Key::Named(k @ (Named::ArrowDown | Named::ArrowUp)))
                if self.ui.page.browse() && !self.rows.is_empty() =>
            {
                let i = self
                    .rows
                    .iter()
                    .position(|r| Some(&r.id) == id.as_ref())
                    .unwrap_or_default();
                let next = if k == Named::ArrowDown {
                    (i + 1).min(self.rows.len() - 1)
                } else {
                    i.saturating_sub(1)
                };
                let _ = self.handle(Msg::Select(self.rows[next].id.clone()))?;
                let y = (next / self.cols()) as f32 * self.ui.mode.height();
                if y < self.ui.filters.offset
                    || y + self.ui.mode.height() > self.ui.filters.offset + self.viewport
                {
                    return Ok(self.scroll(y));
                }
                None
            }
            _ => None,
        };
        if let Some(m) = action {
            return self.handle(m);
        }
        Ok(Task::none())
    }
}
