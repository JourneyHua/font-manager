use crate::{
    input::{self, InputChanged, TextInput},
    preview::{self, GlyphCoverage, PreviewImage},
    replacement::{self, ReplacementPlan},
    verification::{self, AuditOptions, AuditReport, FontAudit},
};
use anyhow::{Context as _, Result};
use font_core::{store::Store, *};
use font_platform::{FontManager, InstallScope};
use font_sources::{FontVerificationCandidate, Sources};
use gpui::{div, prelude::*, px, rgb, size, *};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    time::{Duration, Instant},
};

/// A cached digest proves a historical file, never the current bytes at its path.
fn current_file_assessment(
    mut result: LicenseAssessment,
    freshly_hashed: bool,
) -> LicenseAssessment {
    if result.status == LicenseStatus::VerifiedOpen && !freshly_hashed {
        result.status = LicenseStatus::Unknown;
        for reason in &mut result.reasons {
            *reason = format!("历史资料：{reason}");
        }
        result.reasons.insert(0, "这份文件的缓存指纹尚未重新核验；完成本轮读取后才能确认当前文件的许可。以下依据只对应历史记录。".into());
        for condition in &mut result.conditions {
            *condition = format!("历史许可条件（当前文件待核验）：{condition}");
        }
    }
    result
}

mod chrome;
mod experience;
mod experience_smoke;
mod smoke;
mod workflow;
mod workflow_smoke;

const PAGE_SIZE: usize = 12;
const MAX_PREVIEWS: usize = 32;
const MAX_PREVIEW_BYTES: u64 = 96 * 1024 * 1024;
const SAMPLE: &str = "字里行间，皆有风景。
The quick brown fox 0123456789";
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    Local,
    Discover,
    Favorites,
    Group,
    Compare,
    History,
    Settings,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Verified,
    Inferred,
    Unknown,
    Chinese,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum CoverageFilter {
    All,
    Complete,
    MissingChinese,
    MissingEnglish,
    MissingOther,
    Untested,
    Error,
}
impl CoverageFilter {
    const OPTIONS: [(Self, &'static str); 7] = [
        (Self::All, "全部"),
        (Self::Complete, "完整"),
        (Self::MissingChinese, "缺中文"),
        (Self::MissingEnglish, "缺英文"),
        (Self::MissingOther, "其他缺字"),
        (Self::Untested, "未测试"),
        (Self::Error, "预览失败"),
    ];
}
#[derive(Clone, serde::Serialize)]
enum PreviewConclusion {
    Ready(GlyphCoverage),
    Failed(String),
}
#[derive(Clone, Copy)]
struct Palette {
    bg: u32,
    panel: u32,
    subtle: u32,
    text: u32,
    muted: u32,
    border: u32,
    accent: u32,
    accent_bg: u32,
}
fn palette(dark: bool) -> Palette {
    if dark {
        Palette {
            bg: 0x15171b,
            panel: 0x1d2026,
            subtle: 0x252932,
            text: 0xf0f1f4,
            muted: 0x9ca5b5,
            border: 0x303640,
            accent: 0xb1a2ff,
            accent_bg: 0x35304c,
        }
    } else {
        Palette {
            bg: 0xf6f7fa,
            panel: 0xffffff,
            subtle: 0xf0f2f6,
            text: 0x202333,
            muted: 0x7c8496,
            border: 0xe4e7ee,
            accent: 0x6b50d7,
            accent_bg: 0xeee9fc,
        }
    }
}
fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    active: bool,
    p: Palette,
) -> Stateful<Div> {
    let label: SharedString = label.into();
    let icon = chrome::action_icon(&label);
    let text = if icon.is_some() {
        label
            .trim_start_matches(['☑', '☐', '★', '☆', '＋', '+', '↓', '↻', '←', '→', ' '])
            .trim_end_matches(['←', '→', ' '])
            .to_string()
    } else {
        label.to_string()
    };
    let mut control = div()
        .id(id)
        .px_3()
        .py_2()
        .rounded_lg()
        .cursor_pointer()
        .text_sm()
        .font_weight(FontWeight::MEDIUM)
        .bg(rgb(if active { p.accent_bg } else { p.subtle }))
        .text_color(rgb(if active { p.accent } else { p.text }))
        .hover(move |s| s.bg(rgb(p.accent_bg)).text_color(rgb(p.accent)))
        .flex()
        .items_center()
        .justify_center()
        .gap_2();
    if let Some(icon) = icon {
        control = control.child(icon.text_color(rgb(if active { p.accent } else { p.text })));
    }
    control.child(SharedString::from(text))
}
fn tag(text: impl Into<SharedString>, color: u32, bg: u32) -> Div {
    div()
        .px_2()
        .py_1()
        .rounded_md()
        .text_xs()
        .text_color(rgb(color))
        .bg(rgb(bg))
        .child(text.into())
}
fn status_color(status: LicenseStatus, p: Palette) -> (u32, u32) {
    match status {
        LicenseStatus::VerifiedOpen => {
            (0x269076, if p.bg == 0x15171b { 0x183f36 } else { 0xe4f5ed })
        }
        LicenseStatus::InferredOpen => {
            (0xb17c28, if p.bg == 0x15171b { 0x443720 } else { 0xfff4d9 })
        }
        LicenseStatus::Conflict => (0xc25862, if p.bg == 0x15171b { 0x44252b } else { 0xffebed }),
        _ => (p.muted, p.subtle),
    }
}

enum Event {
    ScanBatch(Vec<FontFace>, usize),
    Fonts(font_core::scan::ScanReport),
    Catalog(Vec<CatalogFamily>),
    Evidence(Vec<LicenseEvidence>),
    Progress(String),
    Error(String),
    Cancelled(String),
    Done,
    Folder(PathBuf),
    Imported(Vec<PathBuf>),
    Operation(String),
    Audit(AuditReport),
    CatalogPreview(
        String,
        Box<std::result::Result<(FontFace, LicenseEvidence), String>>,
    ),
    ReplacementPrepared(Box<ReplacementPlan>),
    BatchPrepared(Box<crate::batch::BatchPlan>),
    BatchFinished(crate::batch::BatchReport),
    ResearchFinished(std::result::Result<font_sources::SourceResearchReport, String>),
    Preview(
        String,
        String,
        u64,
        std::result::Result<PreviewImage, String>,
    ),
}
struct PreviewCard {
    image: Arc<RenderImage>,
    width: u32,
    height: u32,
    missing: usize,
    ink_pixels: usize,
}
#[derive(Clone)]
enum Confirm {
    Uninstall {
        face: Box<FontFace>,
        keep_backup: bool,
    },
    Replace(Box<ReplacementPlan>),
    Restore(Box<font_platform::OperationRecord>),
    Batch(Box<crate::batch::BatchPlan>),
}

type JobWork = Box<dyn FnOnce(Sender<Event>, Arc<AtomicBool>, AppPaths) + Send>;
struct QueuedJob {
    label: String,
    work: JobWork,
}

pub struct FontApp {
    paths: AppPaths,
    store: Store,
    workflow: workflow::WorkflowState,
    experience: experience::ExperienceState,
    workflow_smoke: workflow_smoke::WorkflowSmokeState,
    fonts: Vec<FontFace>,
    catalog: Vec<CatalogFamily>,
    evidence: Vec<LicenseEvidence>,
    assessments: HashMap<String, LicenseAssessment>,
    fresh_faces: HashSet<String>,
    audit_results: HashMap<String, FontAudit>,
    last_audit: Option<AuditReport>,
    audit_after_job: bool,
    audit_after_scan: bool,
    auto_source_research: bool,
    catalog_faces: HashMap<String, FontFace>,
    pending_catalogs: HashSet<String>,
    catalog_errors: HashMap<String, String>,
    catalog_cancel: Arc<AtomicBool>,
    favorites: HashSet<String>,
    groups: Vec<String>,
    group_members: HashSet<String>,
    group: String,
    page: Page,
    filter: Filter,
    coverage_filter: CoverageFilter,
    preview_conclusions: HashMap<String, PreviewConclusion>,
    sample_generation: u64,
    explicit_previews: HashSet<String>,
    selected: Option<String>,
    selected_catalog: Option<String>,
    offset: usize,
    compare: HashSet<String>,
    search: Entity<TextInput>,
    sample: Entity<TextInput>,
    group_input: Entity<TextInput>,
    _subscriptions: Vec<Subscription>,
    tx: Sender<Event>,
    rx: Receiver<Event>,
    cancel: Arc<AtomicBool>,
    busy: bool,
    background_audit: bool,
    queued_job: Option<QueuedJob>,
    progress: String,
    logs: Vec<String>,
    dark: bool,
    preview_size: f32,
    previews: HashMap<String, PreviewCard>,
    preview_order: VecDeque<String>,
    wanted_previews: HashSet<String>,
    pending_previews: HashSet<String>,
    preview_errors: HashMap<String, String>,
    confirm: Option<Confirm>,
    show_license: bool,
    history: Vec<font_platform::OperationRecord>,
    rescan_after_job: bool,
    scope: InstallScope,
    smoke: Option<PathBuf>,
    smoke_tour: smoke::SmokeTour,
    started: Instant,
    focus: FocusHandle,
}
impl FontApp {
    fn new(paths: AppPaths, cx: &mut Context<Self>) -> Result<Self> {
        let store = Store::open(&paths)?;
        let fonts = store
            .load_fonts()?
            .into_iter()
            .filter(|f| f.path.is_file())
            .collect();
        let evidence = store.load_evidence()?;
        let catalog = Sources::new(paths.clone())?.load_catalog()?;
        let favorites = store.favorites()?;
        let groups = store.groups()?;
        // This release uses the bundled/local catalog, even for older saved settings.
        store.set_setting("auto_update", "false")?;
        let auto_source_research = store
            .setting("auto_source_research")?
            .is_some_and(|value| value == "true");
        let search = cx.new(|cx| TextInput::new("搜索字体名称、厂商、风格…", "", cx));
        let sample = cx.new(|cx| TextInput::new("输入你的预览文字", SAMPLE, cx));
        let group_input = cx.new(|cx| TextInput::new("新分组名称", "", cx));
        let (tx, rx) = mpsc::channel();
        let subscriptions = vec![
            cx.subscribe(&search, |this, _, _: &InputChanged, cx| {
                let query = this.search.read(cx).text();
                if query != this.experience.search_text {
                    this.offset = 0;
                    this.experience.search_text = query;
                }
                this.ensure_previews(cx);
                cx.notify();
            }),
            cx.subscribe(&sample, |this, _, _: &InputChanged, cx| {
                this.previews.clear();
                this.preview_order.clear();
                this.preview_errors.clear();
                this.preview_conclusions.clear();
                this.explicit_previews.clear();
                this.sample_generation = this.sample_generation.wrapping_add(1);
                this.offset = 0;
                this.ensure_previews(cx);
                cx.notify();
            }),
        ];
        let args: Vec<String> = std::env::args().collect();
        let smoke = args
            .iter()
            .position(|a| a == "--smoke")
            .and_then(|i| args.get(i + 1))
            .map(PathBuf::from);
        let mut this = Self {
            paths,
            store,
            workflow: workflow::WorkflowState::default(),
            experience: experience::ExperienceState::default(),
            workflow_smoke: workflow_smoke::WorkflowSmokeState::default(),
            fonts,
            catalog,
            evidence,
            assessments: HashMap::new(),
            fresh_faces: HashSet::new(),
            audit_results: HashMap::new(),
            last_audit: None,
            audit_after_job: false,
            audit_after_scan: true,
            auto_source_research,
            catalog_faces: HashMap::new(),
            pending_catalogs: HashSet::new(),
            catalog_errors: HashMap::new(),
            catalog_cancel: Arc::new(AtomicBool::new(false)),
            favorites,
            groups,
            group_members: HashSet::new(),
            group: String::new(),
            page: Page::Local,
            filter: Filter::All,
            coverage_filter: CoverageFilter::All,
            preview_conclusions: HashMap::new(),
            sample_generation: 0,
            explicit_previews: HashSet::new(),
            selected: None,
            selected_catalog: None,
            offset: 0,
            compare: HashSet::new(),
            search,
            sample,
            group_input,
            _subscriptions: subscriptions,
            tx,
            rx,
            cancel: Arc::new(AtomicBool::new(false)),
            busy: false,
            background_audit: false,
            queued_job: None,
            progress: "准备就绪".into(),
            logs: vec![],
            dark: false,
            preview_size: 48.,
            previews: HashMap::new(),
            preview_order: VecDeque::new(),
            wanted_previews: HashSet::new(),
            pending_previews: HashSet::new(),
            preview_errors: HashMap::new(),
            confirm: None,
            show_license: false,
            history: vec![],
            rescan_after_job: false,
            scope: InstallScope::User,
            smoke,
            smoke_tour: smoke::SmokeTour::new(
                args.iter()
                    .any(|arg| arg == "--smoke-tour" || arg == "--smoke-workflow"),
            ),
            started: Instant::now(),
            focus: cx.focus_handle(),
        };
        this.workflow.theme = match this.store.setting("theme_mode").ok().flatten().as_deref() {
            Some("light") => chrome::ThemeMode::Light,
            Some("dark") => chrome::ThemeMode::Dark,
            _ => chrome::ThemeMode::System,
        };
        for group in &this.groups {
            this.experience
                .group_memberships
                .insert(group.clone(), this.store.group_members(group)?);
        }
        this.reassess();
        this.start_scan(cx);
        cx.spawn(async move |weak, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                if weak
                    .update(cx, |this, cx| {
                        this.poll(cx);
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        Ok(this)
    }
    fn assessment(&self, face: &FontFace) -> LicenseAssessment {
        current_file_assessment(
            font_core::license::assess(face, &self.evidence, &self.catalog),
            self.fresh_faces.contains(&face.id),
        )
    }
    fn reassess(&mut self) {
        self.assessments = self
            .fonts
            .iter()
            .map(|f| (f.id.clone(), self.assessment(f)))
            .collect();
        if self
            .selected
            .as_ref()
            .is_none_or(|id| !self.fonts.iter().any(|f| &f.id == id))
        {
            self.selected = self.fonts.first().map(|f| f.id.clone());
        }
        self.rebuild_links();
    }
    fn log(&mut self, text: String) {
        self.progress = text.clone();
        self.logs.push(text);
        if self.logs.len() > 100 {
            self.logs.remove(0);
        }
    }
    fn start_job(
        &mut self,
        label: &str,
        cx: &mut Context<Self>,
        work: impl FnOnce(Sender<Event>, Arc<AtomicBool>, AppPaths) + Send + 'static,
    ) {
        if self.busy {
            if self.background_audit && self.queued_job.is_none() {
                self.queued_job = Some(QueuedJob {
                    label: label.into(),
                    work: Box::new(work),
                });
                self.cancel.store(true, Ordering::Relaxed);
                self.audit_after_job = false;
                self.log(format!("正在暂停后台核查，随后自动继续：{label}"));
            } else {
                self.log("已有操作正在进行，可先取消或等待完成后重试".into());
            }
            cx.notify();
            return;
        }
        self.busy = true;
        self.background_audit = false;
        self.cancel = Arc::new(AtomicBool::new(false));
        self.log(label.into());
        let tx = self.tx.clone();
        let cancel = self.cancel.clone();
        let paths = self.paths.clone();
        std::thread::spawn(move || {
            let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                work(tx.clone(), cancel, paths)
            }));
            if out.is_err() {
                let _ = tx.send(Event::Error("后台任务异常终止，已保留现有数据".into()));
            }
            let _ = tx.send(Event::Done);
        });
        cx.notify();
    }
    fn start_scan(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            self.log("已有任务正在进行，可先取消或等待完成".into());
            cx.notify();
            return;
        }
        self.audit_after_scan = true;
        self.fresh_faces.clear();
        self.audit_results.clear();
        self.reassess();
        let mut roots = font_platform::installed_roots();
        if let Ok(folders) = self.store.folders() {
            roots.extend(folders.into_iter().map(|p| (p, FontOrigin::Folder)));
        }
        roots.push((self.paths.downloads.clone(), FontOrigin::Downloaded));
        self.start_job(
            "正在扫描字体，界面仍可继续浏览…",
            cx,
            move |tx, cancel, _| {
                let mut pending = Vec::new();
                let mut count = 0usize;
                let mut last = Instant::now();
                let report = font_core::scan::scan_paths_with_progress(&roots, &cancel, |faces| {
                    count += faces.len();
                    pending.extend_from_slice(faces);
                    if pending.len() >= 16 || last.elapsed() > Duration::from_millis(200) {
                        let _ = tx.send(Event::ScanBatch(std::mem::take(&mut pending), count));
                        last = Instant::now();
                    }
                });
                if !pending.is_empty() {
                    let _ = tx.send(Event::ScanBatch(pending, count));
                }
                let _ = tx.send(Event::Fonts(report));
            },
        );
    }
    fn start_refresh(&mut self, cx: &mut Context<Self>) {
        self.start_job(
            "正在读取本地官方目录…",
            cx,
            |tx, _, paths| match Sources::new(paths).and_then(|s| s.load_catalog()) {
                Ok(c) => {
                    let _ = tx.send(Event::Catalog(c));
                }
                Err(e) => {
                    let _ = tx.send(Event::Error(format!("读取本地目录失败：{e:#}")));
                }
            },
        );
    }
    fn start_download(&mut self, family: CatalogFamily, install: bool, cx: &mut Context<Self>) {
        if install {
            self.prepare_batch_selection(
                vec![crate::batch::BatchSelection::InstallCatalog(family)],
                cx,
            );
            return;
        }
        self.start_job(
            "正在从官方来源下载字体…",
            cx,
            move |tx, cancel, paths| {
                let result = (|| -> Result<()> {
                    let source = Sources::new(paths.clone())?;
                    let updates = tx.clone();
                    let evidence = source.download(&family, &cancel, move |p| {
                        let total = p
                            .total
                            .map(|n| format!(" / {:.1} MB", n as f64 / 1048576.))
                            .unwrap_or_default();
                        let _ = updates.send(Event::Progress(format!(
                            "{} · {:.1} MB{}",
                            p.message,
                            p.received as f64 / 1048576.,
                            total
                        )));
                    })?;
                    let _ = tx.send(Event::Evidence(evidence.clone()));
                    let _ = tx.send(Event::Operation(
                        "字体下载完成，已保留许可证和文件指纹".into(),
                    ));
                    Ok(())
                })();
                if let Err(e) = result {
                    let _ = tx.send(Event::Error(format!("下载/安装未完成：{e:#}")));
                }
            },
        );
    }
    fn start_audit(&mut self, fonts: Vec<FontFace>, force: bool, cx: &mut Context<Self>) {
        if fonts.is_empty() {
            return;
        }
        let was_idle = !self.busy;
        self.start_job(
            "正在核查本机文件与官方发行物，不上传字体…",
            cx,
            move |tx, cancel, paths| {
                let result = (|| -> Result<AuditReport> {
                    let store = Store::open(&paths)?;
                    let sources = Sources::new(paths)?;
                    let updates = tx.clone();
                    verification::run_audit(
                        &store,
                        &sources,
                        &fonts,
                        AuditOptions {
                            force,
                            offline: false,
                        },
                        &cancel,
                        move |p| {
                            let _ = updates.send(Event::Progress(format!(
                                "自动核查 {}/{} · {}",
                                p.completed, p.total, p.message
                            )));
                        },
                    )
                })();
                let _ = tx.send(match result {
                    Ok(report) => Event::Audit(report),
                    Err(e) => Event::Error(format!("核查未完成，可稍后重试：{e:#}")),
                });
            },
        );
        if was_idle {
            self.background_audit = !force;
        }
    }
    fn start_catalog_preview(&mut self, family: CatalogFamily) {
        if self.pending_catalogs.len() >= 2 || self.catalog_cancel.load(Ordering::Relaxed) {
            return;
        }
        let id = family.id.clone();
        self.pending_catalogs.insert(id.clone());
        let tx = self.tx.clone();
        let paths = self.paths.clone();
        let cancel = self.catalog_cancel.clone();
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || -> Result<(FontFace, LicenseEvidence)> {
                    let evidence = Sources::new(paths)?.preview_font(&family, &cancel, |_| {})?;
                    let report = font_core::scan::scan_paths(
                        &[(evidence.file_path.clone(), FontOrigin::Downloaded)],
                        &cancel,
                    );
                    let face = report
                        .faces
                        .into_iter()
                        .find(|face| face.sha256 == evidence.sha256)
                        .context("官方字体文件无法解析为准确字形，未使用系统替代字体")?;
                    Ok((face, evidence))
                },
            ))
            .map_err(|_| "预览读取异常终止，可重试".to_string())
            .and_then(|result| result.map_err(|e| format!("{e:#}")));
            let _ = tx.send(Event::CatalogPreview(id, Box::new(result)));
        });
    }
    fn pick_folder(&mut self, cx: &mut Context<Self>) {
        self.start_job(
            "选择要加入字体库的文件夹…",
            cx,
            |tx, cancel, _| match rfd::FileDialog::new()
                .set_title("添加字体文件夹（保留原文件位置）")
                .pick_folder()
            {
                Some(path) if !cancel.load(Ordering::Relaxed) => {
                    let _ = tx.send(Event::Folder(path));
                }
                _ => {
                    let _ = tx.send(Event::Cancelled("已取消添加文件夹，字体库未改动".into()));
                }
            },
        );
    }
    fn import_files(&mut self, cx: &mut Context<Self>) {
        self.start_job(
            "选择字体文件…",
            cx,
            |tx, cancel, _| match rfd::FileDialog::new()
                .add_filter("字体文件", &["ttf", "otf", "ttc", "otc"])
                .pick_files()
            {
                Some(paths) if !cancel.load(Ordering::Relaxed) => {
                    let _ = tx.send(Event::Imported(paths));
                }
                _ => {
                    let _ = tx.send(Event::Cancelled("已取消添加字体，字体库未改动".into()));
                }
            },
        );
    }
    fn prepare_official_replacement(
        &mut self,
        installed: FontFace,
        candidate: FontVerificationCandidate,
        cx: &mut Context<Self>,
    ) {
        self.prepare_official_replacement_policy(
            installed,
            candidate,
            replacement::ReplacementPolicy::PreserveStyle,
            cx,
        );
    }
    fn prepare_official_replacement_policy(
        &mut self,
        installed: FontFace,
        candidate: FontVerificationCandidate,
        policy: replacement::ReplacementPolicy,
        cx: &mut Context<Self>,
    ) {
        self.start_job(
            "正在核对官方替换文件与完整许可，原文件尚未改动…",
            cx,
            move |tx, cancel, paths| {
                let result = (|| -> Result<ReplacementPlan> {
                    let sources = Sources::new(paths.clone())?;
                    let progress = |progress: font_sources::DownloadProgress| {
                        let _ = tx.send(Event::Progress(format!(
                            "准备官方重装 · {}",
                            progress.message
                        )));
                    };
                    let plan = match policy {
                        replacement::ReplacementPolicy::PreserveStyle => {
                            replacement::prepare_replacement(
                                &sources, &installed, &candidate, &cancel, progress,
                            )?
                        }
                        replacement::ReplacementPolicy::StaticToVariable => {
                            replacement::prepare_replacement_with_policy(
                                &sources, &installed, &candidate, policy, &cancel, progress,
                            )?
                        }
                    };
                    Store::open(&paths)?.add_evidence(&plan.evidence)?;
                    Ok(plan)
                })();
                let _ = tx.send(match result {
                    Ok(plan) => Event::ReplacementPrepared(Box::new(plan)),
                    Err(_error) if cancel.load(Ordering::Relaxed) => {
                        Event::Progress("已取消官方重装准备，原文件未改动".into())
                    }
                    Err(error) => {
                        Event::Error(format!("不能准备官方重装：{error:#}；原文件未改动"))
                    }
                });
            },
        );
    }
    fn install_selected(&mut self, cx: &mut Context<Self>) {
        let Some(face) = self.selected_face().cloned() else {
            return;
        };
        self.prepare_batch_selection(vec![crate::batch::BatchSelection::InstallLocal(face)], cx);
    }
    fn request_uninstall(&mut self, face: FontFace, cx: &mut Context<Self>) {
        if !matches!(
            face.origin,
            FontOrigin::UserInstalled | FontOrigin::SystemInstalled
        ) {
            self.log("请先选择一份已安装的字体".into());
        } else {
            match FontManager::new(self.paths.clone()).and_then(|m| m.protection(&face)) {
                Ok(None) => {
                    self.confirm = Some(Confirm::Uninstall {
                        face: Box::new(face),
                        keep_backup: true,
                    });
                }
                Ok(Some(reason)) => self.log(format!("只读保护：{reason}")),
                Err(error) => self.log(format!("无法验证字体保护状态，暂不修改：{error:#}")),
            }
        }
        cx.notify();
    }
    fn toggle_uninstall_backup(&mut self, cx: &mut Context<Self>) {
        if let Some(Confirm::Uninstall { keep_backup, .. }) = self.confirm.as_mut() {
            *keep_backup = !*keep_backup;
        }
        cx.notify();
    }
    fn cancel_confirmation(&mut self, cx: &mut Context<Self>) {
        self.confirm = None;
        cx.notify();
    }
    fn perform(&mut self, action: Confirm, cx: &mut Context<Self>) {
        if std::env::args().any(|arg| arg == "--smoke-independent") {
            self.smoke_tour
                .record_ui("mutation_attempt", serde_json::json!({"blocked": true}));
            self.log("验收模式仅展示确认，不执行字体变更".into());
            cx.notify();
            return;
        }
        if self.busy && !(self.background_audit && self.queued_job.is_none()) {
            self.log("任务仍在进行，清单已保留；完成后可继续".into());
            cx.notify();
            return;
        }
        self.confirm = None;
        if let Confirm::Batch(plan) = action {
            self.execute_batch_plan(*plan, cx);
            return;
        }
        self.start_job(
            "正在执行字体操作，变更前会保存恢复信息…",
            cx,
            move |tx, _, paths| {
                let result = (|| -> Result<String> {
                    let m = FontManager::new(paths)?;
                    let record = match action {
                        Confirm::Uninstall { face, keep_backup } => {
                            m.uninstall_with_backup(&face, keep_backup)?
                        }
                        Confirm::Replace(plan) => m.replace(&plan.installed, &plan.replacement)?,
                        Confirm::Restore(record) => m.restore_confirmed(&record)?,
                        Confirm::Batch(_) => unreachable!("batch executes through its item runner"),
                    };
                    Ok(record.message)
                })();
                let _ = tx.send(match result {
                    Ok(message) => Event::Operation(message),
                    Err(e) => Event::Error(format!("未完成字体操作：{e:#}")),
                });
            },
        );
    }
    fn selected_face(&self) -> Option<&FontFace> {
        self.selected
            .as_ref()
            .and_then(|id| self.fonts.iter().find(|f| &f.id == id))
    }
    fn preview_key(&self, face: &FontFace, cx: &App) -> String {
        format!(
            "{}:{}:{}:{}:{}",
            face.sha256,
            face.face_index,
            self.sample.read(cx).text(),
            self.preview_size,
            self.dark
        )
    }
    fn coverage_key(&self, face: &FontFace, cx: &App) -> String {
        format!(
            "{}:{}:{}",
            face.sha256,
            face.face_index,
            self.sample.read(cx).text()
        )
    }
    fn matches_coverage(
        &self,
        filter: CoverageFilter,
        face: Option<&FontFace>,
        catalog_error: bool,
        cx: &App,
    ) -> bool {
        let conclusion =
            face.and_then(|face| self.preview_conclusions.get(&self.coverage_key(face, cx)));
        match filter {
            CoverageFilter::All => true,
            CoverageFilter::Complete => {
                matches!(conclusion, Some(PreviewConclusion::Ready(c)) if c.is_complete())
            }
            CoverageFilter::MissingChinese => {
                matches!(conclusion, Some(PreviewConclusion::Ready(c)) if !c.missing_chinese.is_empty())
            }
            CoverageFilter::MissingEnglish => {
                matches!(conclusion, Some(PreviewConclusion::Ready(c)) if !c.missing_english.is_empty())
            }
            CoverageFilter::MissingOther => {
                matches!(conclusion, Some(PreviewConclusion::Ready(c)) if !c.missing_other.is_empty())
            }
            CoverageFilter::Untested => conclusion.is_none() && !catalog_error,
            CoverageFilter::Error => {
                catalog_error || matches!(conclusion, Some(PreviewConclusion::Failed(_)))
            }
        }
    }
    fn preview_faces(&self, cx: &App) -> Vec<FontFace> {
        if self.page == Page::Compare {
            return self
                .fonts
                .iter()
                .filter(|f| self.compare.contains(&f.id))
                .take(4)
                .cloned()
                .collect();
        }
        let mut faces = Vec::new();
        if self.page == Page::Discover {
            let indices = self.catalog_indices(cx);
            let start = self.offset.min(indices.len().saturating_sub(1)) / PAGE_SIZE * PAGE_SIZE;
            let selected = self
                .selected_catalog
                .as_ref()
                .or_else(|| indices.first().map(|index| &self.catalog[*index].id));
            if let Some(face) = selected.and_then(|id| self.catalog_faces.get(id)) {
                faces.push(face.clone());
            }
            faces.extend(
                indices
                    .into_iter()
                    .skip(start)
                    .take(PAGE_SIZE)
                    .filter_map(|index| self.catalog_faces.get(&self.catalog[index].id).cloned()),
            );
        } else if matches!(self.page, Page::Local | Page::Favorites | Page::Group) {
            faces.extend(self.selected_face().cloned());
            faces.extend(
                self.visible_local_indices(cx)
                    .into_iter()
                    .map(|index| self.fonts[index].clone()),
            );
        }
        faces
    }
    fn ensure_previews(&mut self, cx: &mut Context<Self>) {
        if self.page == Page::Discover && !self.catalog_cancel.load(Ordering::Relaxed) {
            let indices = self.catalog_indices(cx);
            let start = self.offset.min(indices.len().saturating_sub(1)) / PAGE_SIZE * PAGE_SIZE;
            let mut ids: Vec<String> = self.selected_catalog.clone().into_iter().collect();
            ids.extend(
                indices
                    .into_iter()
                    .skip(start)
                    .take(PAGE_SIZE)
                    .map(|index| self.catalog[index].id.clone()),
            );
            for id in ids {
                if self.coverage_filter != CoverageFilter::All
                    && !self.explicit_previews.contains(&format!("catalog:{id}"))
                {
                    continue;
                }
                if self.pending_catalogs.len() >= 2 {
                    break;
                }
                if self.catalog_faces.contains_key(&id)
                    || self.pending_catalogs.contains(&id)
                    || self.catalog_errors.contains_key(&id)
                {
                    continue;
                }
                if let Some(family) = self.catalog.iter().find(|f| f.id == id).cloned() {
                    self.start_catalog_preview(family);
                }
            }
        }
        let faces = self.preview_faces(cx);
        self.wanted_previews = faces
            .iter()
            .map(|face| self.preview_key(face, cx))
            .collect();
        for face in faces {
            if self.pending_previews.len() >= 4 {
                break;
            }
            let key = self.preview_key(&face, cx);
            if self.coverage_filter != CoverageFilter::All
                && !self
                    .preview_conclusions
                    .contains_key(&self.coverage_key(&face, cx))
                && !self
                    .explicit_previews
                    .contains(&self.coverage_key(&face, cx))
            {
                continue;
            }
            if self.previews.contains_key(&key)
                || self.pending_previews.contains(&key)
                || self.preview_errors.contains_key(&key)
            {
                continue;
            }
            self.pending_previews.insert(key.clone());
            let text = self.sample.read(cx).text();
            let coverage_key = self.coverage_key(&face, cx);
            let generation = self.sample_generation;
            let size = self.preview_size;
            let dark = self.dark;
            let tx = self.tx.clone();
            std::thread::spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    preview::render_preview(&face, &text, size, dark)
                }))
                .map_err(|_| "字形预览异常终止，可重新选择后重试".to_string())
                .and_then(|result| result.map_err(|e| format!("{e:#}")));
                let _ = tx.send(Event::Preview(key, coverage_key, generation, result));
            });
        }
    }
    fn poll(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        while let Ok(event) = self.rx.try_recv() {
            changed = true;
            match event {
                Event::ScanBatch(faces, count) => {
                    for face in faces {
                        self.fresh_faces.insert(face.id.clone());
                        let assessment = self.assessment(&face);
                        self.assessments.insert(face.id.clone(), assessment);
                        if let Some(existing) = self.fonts.iter_mut().find(|f| f.id == face.id) {
                            *existing = face;
                        } else {
                            self.fonts.push(face);
                        }
                    }
                    if self.selected.is_none() {
                        self.selected = self.fonts.first().map(|f| f.id.clone());
                    }
                    self.progress = format!("正在扫描 · 已读取 {count} 个字体面 · 可继续浏览");
                    self.ensure_previews(cx);
                }
                Event::Fonts(report) => {
                    if self.cancel.load(Ordering::Relaxed) {
                        let _ = self.store.save_fonts(&report.faces);
                        self.log("扫描已取消，已发现的字体和原有资料均已保留".into());
                    } else {
                        self.audit_after_job = self.audit_after_scan;
                        let origins: Vec<_> = [
                            FontOrigin::UserInstalled,
                            FontOrigin::SystemInstalled,
                            FontOrigin::Folder,
                            FontOrigin::Downloaded,
                        ]
                        .into_iter()
                        .filter(|origin| report.can_replace_origin(*origin))
                        .collect();
                        let complete_faces: Vec<_> = report
                            .faces
                            .iter()
                            .filter(|face| origins.contains(&face.origin))
                            .cloned()
                            .collect();
                        let result = self
                            .store
                            .replace_scan_origins(&origins, &complete_faces)
                            .and_then(|_| self.store.save_fonts(&report.faces));
                        if let Err(e) = result {
                            self.log(format!("保存扫描结果失败，保留现有资料：{e}"));
                        }
                        self.fonts = self.store.load_fonts().unwrap_or(report.faces);
                        self.reassess();
                        self.log(format!(
                            "扫描完成 · {} 个字体面 · {} 项扫描提示",
                            self.fonts.len(),
                            report.issues.len()
                        ));
                        for s in report.issues.into_iter().take(8) {
                            self.logs.push(s);
                        }
                        if self.auto_source_research {
                            self.start_source_research();
                        }
                        self.ensure_previews(cx);
                    }
                }
                Event::Catalog(c) => {
                    self.catalog = c;
                    self.reassess();
                    self.catalog_faces.clear();
                    self.catalog_errors.clear();
                    self.log(format!(
                        "本地官方目录已读取 · {} 个条目（未联网更新）",
                        self.catalog.len()
                    ));
                }
                Event::Evidence(items) => {
                    for evidence in items {
                        if let Err(e) = self.store.add_evidence(&evidence) {
                            self.log(format!("保存授权证据失败：{e}"));
                        } else {
                            self.evidence.push(evidence);
                        }
                    }
                    self.evidence = self
                        .store
                        .load_evidence()
                        .unwrap_or_else(|_| self.evidence.clone());
                    self.reassess();
                    self.rescan_after_job = true;
                }
                Event::Progress(s) => self.progress = s,
                Event::Error(s) => {
                    self.log(s);
                    self.reload_history();
                }
                Event::Cancelled(message) => {
                    self.cancel.store(true, Ordering::Relaxed);
                    self.rescan_after_job = false;
                    self.audit_after_job = false;
                    self.log(message);
                }
                Event::Folder(p) => {
                    if self.cancel.load(Ordering::Relaxed) {
                        self.log("已取消添加文件夹，字体库未改动".into());
                    } else if let Err(e) = self.store.add_folder(&p) {
                        self.log(format!("添加目录失败：{e}"));
                    } else {
                        self.rescan_after_job = true;
                    }
                }
                Event::Imported(paths) => {
                    if self.cancel.load(Ordering::Relaxed) {
                        self.log("已取消添加字体，字体库未改动".into());
                    } else {
                        let mut added = 0;
                        let mut failures = Vec::new();
                        for path in paths {
                            match self.store.add_folder(&path) {
                                Ok(()) => added += 1,
                                Err(error) => failures.push(format!("{}：{error}", path.display())),
                            }
                        }
                        self.rescan_after_job = added > 0;
                        if !failures.is_empty() {
                            self.log(format!(
                                "已添加 {added} 份字体，部分添加失败：{}",
                                failures.join("；")
                            ));
                        }
                    }
                }
                Event::Operation(s) => {
                    self.log(s);
                    self.rescan_after_job = true;
                    self.reload_history();
                }
                Event::Audit(report) => {
                    self.evidence = self
                        .store
                        .load_evidence()
                        .unwrap_or_else(|_| self.evidence.clone());
                    for font in &report.fonts {
                        if font.error.is_none()
                            && self.fonts.iter().any(|face| {
                                face.id == font.font_id
                                    && face.sha256.eq_ignore_ascii_case(&font.sha256)
                            })
                        {
                            self.fresh_faces.insert(font.font_id.clone());
                        } else if font.error.is_some() {
                            self.fresh_faces.remove(&font.font_id);
                        }
                        self.audit_results
                            .insert(font.font_id.clone(), font.clone());
                    }
                    self.reassess();
                    self.log(format!(
                        "{}核查 · 新查 {} · 复用 {} · 已核实 {} · 可重试 {}{}",
                        if report.cancelled {
                            "已暂停"
                        } else {
                            "完成"
                        },
                        report.checked,
                        report.reused,
                        report.verified,
                        report.errors,
                        if report.cancelled {
                            "；已完成结果已保存"
                        } else {
                            "；未匹配项保持待核实"
                        }
                    ));
                    self.last_audit = Some(report);
                }
                Event::CatalogPreview(id, result) => {
                    self.pending_catalogs.remove(&id);
                    match *result {
                        Ok((face, evidence)) => {
                            if let Err(e) = self.store.add_evidence(&evidence) {
                                self.catalog_errors
                                    .insert(id, format!("保存预览许可失败：{e}"));
                            } else {
                                self.evidence = self
                                    .store
                                    .load_evidence()
                                    .unwrap_or_else(|_| self.evidence.clone());
                                if self.explicit_previews.remove(&format!("catalog:{id}")) {
                                    self.explicit_previews.insert(self.coverage_key(&face, cx));
                                }
                                self.catalog_faces.insert(id, face);
                                self.reassess();
                            }
                        }
                        Err(error) => {
                            self.catalog_errors.insert(id, error);
                        }
                    }
                }
                Event::BatchPrepared(plan) => {
                    if !self.cancel.load(Ordering::Relaxed) {
                        self.queue_confirmation(Confirm::Batch(plan));
                    }
                }
                Event::BatchFinished(report) => {
                    self.finish_batch(report);
                }
                Event::ResearchFinished(result) => {
                    self.workflow.source_running = false;
                    let was_cancelled = self.workflow.source_cancel.load(Ordering::Relaxed);
                    let resume_after_cancel = self.workflow.source_resume_after_cancel;
                    self.workflow.source_resume_after_cancel = false;
                    self.workflow.source_cancel.store(false, Ordering::Relaxed);
                    if was_cancelled && resume_after_cancel && self.auto_source_research {
                        // An explicit off-then-on while this worker stopped means
                        // resume the opted-in background research after completion.
                        self.workflow.source_last_started = None;
                    }
                    match result {
                        Ok(report) => self.workflow.source_report = Some(report),
                        Err(error) => self.log(format!("来源补查暂未完成：{error}")),
                    }
                }
                Event::ReplacementPrepared(plan) => {
                    if self.cancel.load(Ordering::Relaxed) {
                        self.log("已取消官方重装准备，原文件未改动".into());
                    } else {
                        self.queue_confirmation(Confirm::Replace(plan));
                    }
                }
                Event::Preview(key, coverage_key, generation, result) => {
                    self.pending_previews.remove(&key);
                    if generation != self.sample_generation {
                        continue;
                    }
                    self.explicit_previews.remove(&coverage_key);
                    self.preview_conclusions.insert(
                        coverage_key,
                        match &result {
                            Ok(image) => PreviewConclusion::Ready(image.coverage.clone()),
                            Err(error) => PreviewConclusion::Failed(error.clone()),
                        },
                    );
                    if !self.wanted_previews.contains(&key) {
                        continue;
                    }
                    match result {
                        Ok(data) => {
                            let bytes = u64::from(data.width) * u64::from(data.height) * 4;
                            while self.previews.len() >= MAX_PREVIEWS
                                || self
                                    .previews
                                    .values()
                                    .map(|card| u64::from(card.width) * u64::from(card.height) * 4)
                                    .sum::<u64>()
                                    + bytes
                                    > MAX_PREVIEW_BYTES
                            {
                                let Some(index) = self
                                    .preview_order
                                    .iter()
                                    .position(|old| !self.wanted_previews.contains(old))
                                else {
                                    break;
                                };
                                if let Some(old) = self.preview_order.remove(index) {
                                    self.previews.remove(&old);
                                }
                            }
                            let used: u64 = self
                                .previews
                                .values()
                                .map(|card| u64::from(card.width) * u64::from(card.height) * 4)
                                .sum();
                            if self.previews.len() >= MAX_PREVIEWS
                                || used + bytes > MAX_PREVIEW_BYTES
                            {
                                self.preview_errors.insert(
                                    key,
                                    "试字内容较长，当前预览内存已满；请缩短试字文字后重试".into(),
                                );
                                continue;
                            }
                            let background = data.bgra.get(..4).unwrap_or_default().to_vec();
                            let ink_pixels = data
                                .bgra
                                .as_chunks::<4>()
                                .0
                                .iter()
                                .filter(|pixel| pixel.as_slice() != background.as_slice())
                                .count();
                            if let Some(buffer) =
                                image::RgbaImage::from_raw(data.width, data.height, data.bgra)
                            {
                                let image =
                                    Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]));
                                self.preview_order.push_back(key.clone());
                                self.previews.insert(
                                    key,
                                    PreviewCard {
                                        image,
                                        width: data.width,
                                        height: data.height,
                                        missing: data.missing_glyphs,
                                        ink_pixels,
                                    },
                                );
                            }
                        }
                        Err(error) => {
                            self.preview_errors.insert(key, error);
                        }
                    }
                }
                Event::Done => {
                    self.busy = false;
                    self.background_audit = false;
                    if let Some(job) = self.queued_job.take() {
                        self.audit_after_job = false;
                        self.start_job(&job.label, cx, job.work);
                        continue;
                    }
                    let cancelled = self.cancel.load(Ordering::Relaxed);
                    if cancelled {
                        self.audit_after_job = false;
                    }
                    if self.rescan_after_job {
                        // A completed transaction remains real even if later work was cancelled.
                        self.rescan_after_job = false;
                        self.start_scan(cx);
                        self.audit_after_scan = !cancelled;
                    } else if self.audit_after_job {
                        self.audit_after_job = false;
                        if !self.cancel.load(Ordering::Relaxed) {
                            let fonts = self
                                .fonts
                                .iter()
                                .filter(|face| self.fresh_faces.contains(&face.id))
                                .cloned()
                                .collect();
                            self.start_audit(fonts, false, cx);
                        }
                    }
                }
            }
        }
        if changed {
            self.ensure_previews(cx);
        }
        if self.auto_source_research
            && !self.busy
            && !self.workflow.source_running
            && !self.workflow.source_cancel.load(Ordering::Relaxed)
            && self
                .workflow
                .source_last_started
                .is_none_or(|time| time.elapsed() >= Duration::from_secs(60))
        {
            self.start_source_research();
        }
        if self.workflow_smoke.enabled {
            self.advance_workflow_smoke(cx);
            if changed {
                cx.notify();
            }
            return;
        }
        self.advance_smoke(cx);
        if self.smoke.is_some()
            && ((!self.busy
                && (!self.smoke_tour.enabled || self.smoke_tour.finished)
                && !self.previews.is_empty()
                && self.started.elapsed() > Duration::from_secs(12))
                || self.started.elapsed() > Duration::from_secs(600))
        {
            let path = self.smoke.take().unwrap();
            let value = serde_json::json!({"application":"字集 FontManager","fonts":self.fonts.len(),"catalog":self.catalog.len(),"previews":self.previews.len(),"preview_errors":self.preview_errors,"evidence":self.evidence.len(),"window_rendered":!self.smoke_tour.rendered.is_empty(),"pages_rendered":self.smoke_tour.rendered,"tour_finished":self.smoke_tour.finished,"tour_checks":self.smoke_tour.checks,"max_previews":self.smoke_tour.max_previews,"preview_renders":self.smoke_tour.preview_records(),"ui_renders":self.smoke_tour.ui_records(),"ui_checks":self.smoke_tour.ui_checks,"coverage_conclusions":self.preview_conclusions,"audit":self.last_audit,"audit_results":self.audit_results,"catalog_faces":self.catalog_faces.len(),"scan_complete":!self.busy,"elapsed_seconds":self.started.elapsed().as_secs_f64(),"logs":self.logs});
            let _ = std::fs::write(path, serde_json::to_vec_pretty(&value).unwrap_or_default());
            cx.quit();
        }
        if changed {
            cx.notify();
        }
    }
    fn reload_history(&mut self) {
        if let Ok(m) = FontManager::new(self.paths.clone()) {
            self.history = m.history().unwrap_or_default();
        }
    }
    fn switch_page(&mut self, page: Page, cx: &mut Context<Self>) {
        self.switch_view(page, None, cx);
    }
    fn toggle_favorite(&mut self, id: String, cx: &mut Context<Self>) {
        match self.store.toggle_favorite(&id) {
            Ok(true) => {
                self.remember_favorite_change(id.clone(), true);
                self.favorites.insert(id);
                self.log("已收藏，再次点击可取消收藏".into());
            }
            Ok(false) => {
                self.remember_favorite_change(id.clone(), false);
                self.favorites.remove(&id);
                self.log("已取消收藏，再次点击可重新收藏".into());
            }
            Err(e) => self.log(format!("保存收藏失败：{e}")),
        }
        cx.notify();
    }
    fn font_indices(&self, cx: &App) -> Vec<usize> {
        self.font_indices_for_coverage(cx, self.coverage_filter)
    }
    fn font_indices_for_coverage(&self, cx: &App, coverage: CoverageFilter) -> Vec<usize> {
        let q = self.search.read(cx).text().trim().to_lowercase();
        self.fonts
            .iter()
            .enumerate()
            .filter(|(_, f)| {
                if self.page == Page::Favorites && !self.favorites.contains(&f.id) {
                    return false;
                }
                if self.page == Page::Group && !self.group_members.contains(&f.id) {
                    return false;
                }
                let status = self
                    .assessments
                    .get(&f.id)
                    .map(|a| a.status)
                    .unwrap_or(LicenseStatus::Unknown);
                let filter = match self.filter {
                    Filter::All => true,
                    Filter::Verified => status == LicenseStatus::VerifiedOpen,
                    Filter::Inferred => status == LicenseStatus::InferredOpen,
                    Filter::Unknown => matches!(
                        status,
                        LicenseStatus::Unknown
                            | LicenseStatus::Conflict
                            | LicenseStatus::NeedsEntitlement
                    ),
                    Filter::Chinese => f.glyph_count > 3000,
                };
                filter
                    && self
                        .workflow
                        .region
                        .is_none_or(|region| face_regions(f).contains(&region))
                    && self.matches_coverage(coverage, Some(f), false, cx)
                    && (q.is_empty()
                        || format!(
                            "{} {} {} {}",
                            f.family, f.subfamily, f.manufacturer, f.full_name
                        )
                        .to_lowercase()
                        .contains(&q))
            })
            .map(|(i, _)| i)
            .collect()
    }
    fn catalog_indices(&self, cx: &App) -> Vec<usize> {
        self.catalog_indices_for_coverage(cx, self.coverage_filter)
    }
    fn catalog_indices_for_coverage(&self, cx: &App, coverage: CoverageFilter) -> Vec<usize> {
        let q = self.search.read(cx).text().trim().to_lowercase();
        let mut matches: Vec<_> = self
            .catalog
            .iter()
            .enumerate()
            .filter(|(_, f)| {
                let filter = match self.filter {
                    Filter::All => true,
                    Filter::Chinese => f.is_chinese(),
                    _ => {
                        let status = self.catalog_faces.get(&f.id).map_or_else(
                            || match f.license_kind {
                                LicenseKind::OfL | LicenseKind::Apache2 | LicenseKind::Ufl => {
                                    LicenseStatus::InferredOpen
                                }
                                _ => LicenseStatus::Unknown,
                            },
                            |face| {
                                font_core::license::assess(face, &self.evidence, &self.catalog)
                                    .status
                            },
                        );
                        match self.filter {
                            Filter::Verified => status == LicenseStatus::VerifiedOpen,
                            Filter::Inferred => status == LicenseStatus::InferredOpen,
                            Filter::Unknown => matches!(
                                status,
                                LicenseStatus::Unknown
                                    | LicenseStatus::Conflict
                                    | LicenseStatus::NeedsEntitlement
                            ),
                            _ => true,
                        }
                    }
                };
                filter
                    && self
                        .workflow
                        .region
                        .is_none_or(|region| catalog_regions(f).contains(&region))
                    && self.matches_coverage(
                        coverage,
                        self.catalog_faces.get(&f.id),
                        self.catalog_errors.contains_key(&f.id),
                        cx,
                    )
                    && (q.is_empty()
                        || format!("{} {} {}", f.name, f.designer, f.category)
                            .to_lowercase()
                            .contains(&q))
            })
            .map(|(i, _)| i)
            .collect();
        matches.sort_by_key(|i| !self.catalog[*i].is_chinese());
        matches
    }
    fn render_sidebar(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let mut nav = div().flex().flex_col().gap_2();
        for (page, label, count) in [
            (Page::Local, "本机字体", self.fonts.len()),
            (Page::Discover, "发现字体", self.catalog.len()),
            (
                Page::Favorites,
                "我的收藏",
                self.fonts
                    .iter()
                    .filter(|f| self.favorites.contains(&f.id))
                    .count(),
            ),
            (
                Page::Compare,
                "字体对比",
                self.fonts
                    .iter()
                    .filter(|f| self.compare.contains(&f.id))
                    .count(),
            ),
            (Page::History, "备份与恢复", self.history.len()),
        ] {
            nav = nav.child(
                button(
                    SharedString::from(format!("nav-{label}")),
                    SharedString::from(format!("{label}     {count}")),
                    self.page == page,
                    p,
                )
                .w_full()
                .on_click(cx.listener(move |this, _, _, cx| this.switch_page(page, cx))),
            );
        }
        let mut groups = div().flex().flex_col().gap_1();
        for name in &self.groups {
            let group = name.clone();
            let label = name.clone();
            groups = groups.child(
                button(
                    SharedString::from(format!("group-{name}")),
                    SharedString::from(format!("#  {label}")),
                    self.page == Page::Group && self.group == *name,
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.switch_view(Page::Group, Some(group.clone()), cx);
                })),
            )
        }
        div()
            .w(px(202.))
            .h_full()
            .flex_shrink_0()
            .bg(rgb(p.panel))
            .border_r_1()
            .border_color(rgb(p.border))
            .p_5()
            .flex()
            .flex_col()
            .gap_6()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(chrome::app_icon(40.))
                    .child(
                        div()
                            .child(div().text_xl().font_weight(FontWeight::BOLD).child("字集"))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(p.muted))
                                    .child("FontManager"),
                            ),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(p.muted))
                    .child("字体工作空间"),
            )
            .child(nav)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(div().text_xs().text_color(rgb(p.muted)).child("我的分组"))
                    .child(groups)
                    .child(self.group_input.clone())
                    .child(
                        button("create-group", "＋ 创建分组", false, p).on_click(cx.listener(
                            |this, _, _, cx| {
                                let name = this.group_input.read(cx).text().trim().to_string();
                                if name.is_empty() {
                                    return;
                                }
                                match this.store.create_group(&name) {
                                    Ok(()) => {
                                        this.groups = this.store.groups().unwrap_or_default();
                                        this.log(format!(
                                            "分组“{name}”已就绪，在字体详情中点击分组即可加入"
                                        ));
                                        this.group_input.update(cx, |i, cx| i.set_text("", cx));
                                    }
                                    Err(e) => this.log(format!("创建分组失败：{e}")),
                                }
                                cx.notify();
                            },
                        )),
                    ),
            )
            .child(div().flex_1())
            .child(
                button("settings", "设置与任务记录", self.page == Page::Settings, p)
                    .on_click(cx.listener(|this, _, _, cx| this.switch_page(Page::Settings, cx))),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(p.muted))
                    .child("本地优先 · 无需账号")
                    .child(div().mt_1().child("v0.1.0")),
            )
    }
    fn render_header(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let (title, subtitle) = match self.page {
            Page::Local => ("本机字体".to_string(), "发现、预览与整理电脑上的每一份字体"),
            Page::Discover => (
                "发现字体".into(),
                "来自官方源的开放字体，保留完整许可与版本依据",
            ),
            Page::Favorites => ("我的收藏".into(), "把喜欢的字体，留给下一次灵感"),
            Page::Group => (self.group.clone(), "按项目与用途整理字体，不移动原始文件"),
            Page::Compare => ("字体对比".into(), "同一段文字，并排感受不同字体的表达"),
            Page::History => (
                "备份与恢复".into(),
                "重要变更先备份，恢复时检查文件与注册信息",
            ),
            Page::Settings => ("设置与任务记录".into(), "资料更新、数据位置与最近操作"),
        };
        let mut actions = div().flex().flex_wrap().gap_2();
        if self.page == Page::Local {
            actions = actions
                .child(
                    button("import-files", "＋ 添加字体", false, p)
                        .on_click(cx.listener(|this, _, _, cx| this.import_files(cx))),
                )
                .child(
                    button("add-folder", "添加文件夹", false, p)
                        .on_click(cx.listener(|this, _, _, cx| this.pick_folder(cx))),
                );
            if !self.busy {
                actions = actions.child(
                    button("refresh", "重新扫描", false, p)
                        .on_click(cx.listener(|this, _, _, cx| this.start_scan(cx))),
                );
            }
        } else if self.page == Page::Discover {
            actions = actions.child(tag("官方开放字体 · 中文在前", p.muted, p.subtle));
        }
        self.smoke_tour.record_ui(
            "header_actions",
            serde_json::json!({
                "page": format!("{:?}", self.page),
                "add_visible": self.page == Page::Local,
                "scan_visible": self.page == Page::Local && !self.busy,
            }),
        );
        div()
            .flex()
            .justify_between()
            .items_center()
            .gap_4()
            .pb_5()
            .child(
                div()
                    .child(
                        div()
                            .text_2xl()
                            .font_weight(FontWeight::BOLD)
                            .child(SharedString::from(title)),
                    )
                    .child(
                        div()
                            .mt_2()
                            .text_sm()
                            .text_color(rgb(p.muted))
                            .child(subtitle),
                    ),
            )
            .child(actions)
    }
    fn render_toolbar(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let mut filters = div().flex().gap_2();
        let available = if self.page == Page::Discover {
            vec![
                (Filter::All, "全部"),
                (Filter::Verified, "已核实"),
                (Filter::Inferred, "疑似"),
                (Filter::Unknown, "待核查"),
                (Filter::Chinese, "仅中文"),
            ]
        } else {
            vec![
                (Filter::All, "全部"),
                (Filter::Verified, "已核实"),
                (Filter::Inferred, "疑似"),
                (Filter::Unknown, "待核查"),
            ]
        };
        for (filter, label) in available {
            filters = filters.child(
                button(
                    SharedString::from(format!("filter-{label}")),
                    label,
                    self.filter == filter,
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.filter = filter;
                    this.offset = 0;
                    this.ensure_previews(cx);
                    cx.notify();
                })),
            );
        }
        let mut coverage = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(div().text_xs().text_color(rgb(p.muted)).child("当前试字"));
        for (filter, label) in CoverageFilter::OPTIONS {
            let count = if self.page == Page::Discover {
                self.catalog_indices_for_coverage(cx, filter).len()
            } else {
                self.font_indices_for_coverage(cx, filter).len()
            };
            self.smoke_tour.record_ui(
                "coverage",
                serde_json::json!({
                    "page": format!("{:?}", self.page),
                    "filter": label,
                    "count": count,
                    "active": self.coverage_filter == filter
                }),
            );
            coverage = coverage.child(
                button(
                    SharedString::from(format!("coverage-{label}")),
                    SharedString::from(format!("{label} {count}")),
                    self.coverage_filter == filter,
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.coverage_filter = filter;
                    this.offset = 0;
                    this.ensure_previews(cx);
                    cx.notify();
                })),
            );
        }
        if self.has_browse_filters(cx) {
            filters = filters.child(
                button("clear-filters", "清除筛选", false, p)
                    .on_click(cx.listener(|this, _, _, cx| this.clear_browse_filters(cx))),
            );
        }
        let mut toolbar = div()
            .flex()
            .flex_col()
            .gap_3()
            .mb_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_4()
                    .child(div().flex_1().child(self.search.clone()))
                    .child(filters),
            )
            .child(self.render_region_filter(p, cx))
            .child(coverage)
            .child(self.render_batch_bar(p, cx));
        if self.coverage_filter != CoverageFilter::All {
            toolbar = toolbar.child(
                div()
                    .text_xs()
                    .text_color(rgb(p.muted))
                    .child("按当前试字筛选；未测试不代表缺字，筛选不会自动下载字体。"),
            );
        }
        toolbar
    }
    fn render_font_row(&self, index: usize, p: Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let face = &self.fonts[index];
        let id = face.id.clone();
        let favorite_id = id.clone();
        let batch_id = id.clone();
        let selected = self.selected.as_ref() == Some(&id);
        let status = self
            .assessments
            .get(&id)
            .map(|a| a.status)
            .unwrap_or(LicenseStatus::Unknown);
        let (color, bg) = status_color(status, p);
        let starred = self.favorites.contains(&id);
        div()
            .id(SharedString::from(format!("font-{id}")))
            .w_full()
            .p_4()
            .rounded_xl()
            .border_1()
            .border_color(rgb(if selected { p.accent } else { p.border }))
            .bg(rgb(if selected { p.accent_bg } else { p.panel }))
            .cursor_pointer()
            .hover(move |s| s.border_color(rgb(p.accent)))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.selected = Some(id.clone());
                if let Some(face) = this.selected_face() {
                    this.explicit_previews.insert(this.coverage_key(face, cx));
                }
                this.ensure_previews(cx);
                cx.notify();
            }))
            .child(
                button(
                    SharedString::from(format!("select-local-{batch_id}")),
                    if self.workflow.selected_local.contains(&batch_id) {
                        "☑ 已加入选择"
                    } else {
                        "☐ 选择"
                    },
                    self.workflow.selected_local.contains(&batch_id),
                    p,
                )
                .py_1()
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.workflow.selected_local.remove(&batch_id) {
                        this.workflow.selected_local.insert(batch_id.clone());
                    }
                    cx.notify();
                })),
            )
            .child(
                div()
                    .flex()
                    .justify_between()
                    .items_start()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_lg()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(SharedString::from(face.family.clone())),
                            )
                            .child(div().mt_1().text_xs().text_color(rgb(p.muted)).child(
                                SharedString::from(format!(
                                    "{} · {} · {} · {} · {}",
                                    face.subfamily,
                                    face.format,
                                    face.origin.label(),
                                    if face.is_variable { "可变" } else { "静态" },
                                    face.version
                                )),
                            )),
                    )
                    .child(
                        button(
                            SharedString::from(format!("favorite-{}", face.id)),
                            if starred { "已收藏" } else { "收藏" },
                            starred,
                            p,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_favorite(favorite_id.clone(), cx)
                        })),
                    ),
            )
            .child(
                div()
                    .mt_3()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(tag(status.label(), color, bg))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(p.muted))
                            .child(SharedString::from(format!(
                                "{} 字形{}",
                                face.glyph_count,
                                if face.is_variable {
                                    " · 可变字体"
                                } else {
                                    ""
                                }
                            ))),
                    ),
            )
            .child(
                div()
                    .mt_3()
                    .child(self.render_preview_for(face, p, cx, "list")),
            )
    }
    fn render_catalog_row(
        &self,
        index: usize,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let family = &self.catalog[index];
        let id = family.id.clone();
        let batch_id = id.clone();
        let selected = self.selected_catalog.as_ref() == Some(&id);
        div()
            .id(SharedString::from(format!("catalog-{id}")))
            .w_full()
            .p_4()
            .rounded_xl()
            .border_1()
            .border_color(rgb(if selected { p.accent } else { p.border }))
            .bg(rgb(if selected { p.accent_bg } else { p.panel }))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| {
                this.selected_catalog = Some(id.clone());
                this.explicit_previews.insert(format!("catalog:{id}"));
                if let Some(face) = this.catalog_faces.get(&id) {
                    this.explicit_previews.insert(this.coverage_key(face, cx));
                }
                this.ensure_previews(cx);
                cx.notify();
            }))
            .child(
                button(
                    SharedString::from(format!("select-catalog-{batch_id}")),
                    if self.workflow.selected_catalog.contains(&batch_id) {
                        "☑ 已加入选择"
                    } else {
                        "☐ 选择"
                    },
                    self.workflow.selected_catalog.contains(&batch_id),
                    p,
                )
                .py_1()
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.workflow.selected_catalog.remove(&batch_id) {
                        this.workflow.selected_catalog.insert(batch_id.clone());
                    }
                    cx.notify();
                })),
            )
            .child(tag(
                SharedString::from(self.catalog_description(&family.id)),
                p.accent,
                p.accent_bg,
            ))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(p.muted))
                    .child(SharedString::from(format!(
                        "发行地区：{}",
                        catalog_regions(family)
                            .iter()
                            .map(|r| r.label())
                            .collect::<Vec<_>>()
                            .join(" / ")
                    ))),
            )
            .child(
                div()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(SharedString::from(family.name.clone())),
            )
            .child(
                div()
                    .mt_2()
                    .text_xs()
                    .text_color(rgb(p.muted))
                    .child(SharedString::from(format!(
                        "{} · {}",
                        family.category,
                        if family.designer.is_empty() {
                            "官方字体项目"
                        } else {
                            &family.designer
                        }
                    ))),
            )
            .child(
                div()
                    .mt_3()
                    .flex()
                    .gap_2()
                    .child(tag(family.license_kind.label(), p.accent, p.accent_bg))
                    .child(tag(
                        if family.is_chinese() {
                            "含中文"
                        } else {
                            "开放字体"
                        },
                        p.muted,
                        p.subtle,
                    ))
                    .child(tag("官方字形预览", p.muted, p.subtle)),
            )
            .child(
                div()
                    .mt_3()
                    .child(self.render_catalog_preview(family, p, cx, "list")),
            )
    }
    fn render_list(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        if self.page != Page::Discover {
            return self.render_family_list(p, cx);
        }
        let indices = if self.page == Page::Discover {
            self.catalog_indices(cx)
        } else {
            self.font_indices(cx)
        };
        let total = indices.len();
        let start = self.offset.min(total.saturating_sub(1)) / PAGE_SIZE * PAGE_SIZE;
        let mut rows = div()
            .id("font-rows")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_3();
        for index in indices.into_iter().skip(start).take(PAGE_SIZE) {
            rows = rows.child(if self.page == Page::Discover {
                self.render_catalog_row(index, p, cx)
            } else {
                self.render_font_row(index, p, cx)
            });
        }
        if total == 0 {
            let mut empty = div()
                .p_8()
                .text_sm()
                .text_color(rgb(p.muted))
                .child("没有符合当前条件的官方字体");
            if self.has_browse_filters(cx) {
                empty = empty.child(
                    button("discover-clear-filters", "清除筛选，查看全部", true, p)
                        .mt_3()
                        .on_click(cx.listener(|this, _, _, cx| this.clear_browse_filters(cx))),
                );
            }
            rows = rows.child(empty);
        }
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .gap_3()
            .child(
                div()
                    .flex()
                    .justify_between()
                    .text_xs()
                    .text_color(rgb(p.muted))
                    .child(SharedString::from(format!(
                        "{} 个{}",
                        total,
                        if self.page == Page::Discover {
                            "目录条目"
                        } else {
                            "字体面"
                        }
                    )))
                    .child("授权依据随版本保留"),
            )
            .child(rows)
            .child(self.render_pagination(total, start, p, cx))
    }
    fn audit_summary(&self, face: &FontFace) -> String {
        self.audit_results
            .get(&face.id)
            .map(|result| {
                let time = result
                    .checked_at
                    .as_ref()
                    .and_then(|time| chrono::DateTime::parse_from_rfc3339(time).ok())
                    .map(|time| {
                        time.with_timezone(&chrono::Local)
                            .format("%m-%d %H:%M")
                            .to_string()
                    })
                    .unwrap_or_default();
                format!(
                    "{}{} · {}",
                    if result.reused {
                        "复用核查 "
                    } else {
                        "本次核查 "
                    },
                    time,
                    result.message
                )
            })
            .unwrap_or_else(|| {
                if self.busy {
                    "扫描与核查在后台继续，结果将自动更新".into()
                } else {
                    "尚无本次核查记录，可重新核查此文件".into()
                }
            })
    }
    fn render_size_controls(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                button("preview-size-minus", "A−", false, p).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.preview_size = (this.preview_size - 8.).max(16.);
                        this.ensure_previews(cx);
                        cx.notify();
                    },
                )),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(p.muted))
                    .child(SharedString::from(format!(
                        "{} px",
                        self.preview_size as u32
                    ))),
            )
            .child(
                button("preview-size-plus", "A＋", false, p).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.preview_size = (this.preview_size + 8.).min(96.);
                        this.ensure_previews(cx);
                        cx.notify();
                    },
                )),
            )
    }
    fn render_catalog_preview(
        &self,
        family: &CatalogFamily,
        p: Palette,
        cx: &mut Context<Self>,
        surface: &str,
    ) -> Div {
        if let Some(face) = self.catalog_faces.get(&family.id) {
            return self.render_preview_for(face, p, cx, surface);
        }
        let paused = self.catalog_cancel.load(Ordering::Relaxed);
        let error = self.catalog_errors.get(&family.id);
        let message = error.cloned().unwrap_or_else(|| {
            if paused {
                "预览已暂停，可重试。已取得的字体文件可离线使用。".into()
            } else if self.pending_catalogs.contains(&family.id) {
                "正在获取官方字体字形与完整许可…首次需要联网".into()
            } else if self.coverage_filter != CoverageFilter::All {
                "当前试字尚未测试此字体。可只测试这一份，不会安装。".into()
            } else {
                "预览排队中…将按需读取官方字体，不会安装".into()
            }
        });
        let mut panel = div()
            .w_full()
            .min_h(px(132.))
            .p_4()
            .rounded_xl()
            .bg(rgb(p.panel))
            .border_1()
            .border_color(rgb(p.border))
            .text_xs()
            .text_color(rgb(p.muted))
            .child(SharedString::from(message));
        if error.is_some() || paused || self.coverage_filter != CoverageFilter::All {
            let id = family.id.clone();
            panel = panel.child(
                button(
                    SharedString::from(format!("retry-{surface}-{id}")),
                    if error.is_some() || paused {
                        "重试预览"
                    } else {
                        "测试这份字体"
                    },
                    false,
                    p,
                )
                .mt_3()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.catalog_errors.remove(&id);
                    this.explicit_previews.insert(format!("catalog:{id}"));
                    if this.catalog_cancel.load(Ordering::Relaxed) {
                        this.catalog_cancel = Arc::new(AtomicBool::new(false));
                    }
                    this.ensure_previews(cx);
                    cx.notify();
                })),
            );
        }
        panel
    }
    fn render_preview(&self, face: &FontFace, p: Palette, cx: &mut Context<Self>) -> Div {
        self.render_preview_for(face, p, cx, "detail")
    }
    fn render_preview_for(
        &self,
        face: &FontFace,
        p: Palette,
        cx: &mut Context<Self>,
        surface: &str,
    ) -> Div {
        let key = self.preview_key(face, cx);
        let mut panel = div()
            .w_full()
            .min_h(px(132.))
            .rounded_xl()
            .bg(rgb(p.panel))
            .border_1()
            .border_color(rgb(p.border))
            .overflow_hidden();
        if let Some(card) = self.previews.get(&key) {
            self.smoke_tour.record_preview(
                self.page,
                surface,
                &key,
                card.width,
                card.height,
                card.missing,
                card.ink_pixels,
            );
            panel = panel.child(
                img(card.image.clone())
                    .w_full()
                    .h(px((card.height as f32 / card.width as f32 * 450.).max(90.)))
                    .object_fit(ObjectFit::Contain),
            );
            if card.missing > 0 {
                panel = panel.child(
                    div()
                        .px_3()
                        .pb_3()
                        .text_xs()
                        .text_color(rgb(0xb17c28))
                        .child(SharedString::from(format!(
                            "此字体不包含 {} 个字符，已用缺字框表示",
                            card.missing
                        ))),
                );
            }
        } else if let Some(error) = self.preview_errors.get(&key) {
            panel = panel.child(
                div()
                    .p_4()
                    .text_sm()
                    .text_color(rgb(0xc25862))
                    .child(SharedString::from(format!("无法准确预览此文件：{error}"))),
            );
        } else {
            panel = panel.child(div().p_5().text_sm().text_color(rgb(p.muted)).child(
                if self.coverage_filter != CoverageFilter::All {
                    "当前试字尚未测试此字体，点击下方按钮测试。"
                } else {
                    "正在读取所选字体文件的字形…"
                },
            ));
        }
        if let Some(PreviewConclusion::Ready(coverage)) =
            self.preview_conclusions.get(&self.coverage_key(face, cx))
        {
            let summary = if coverage.is_complete() {
                "当前试字完整".to_string()
            } else {
                format!(
                    "缺中文 {} · 缺英文 {} · 其他缺字 {}",
                    coverage.missing_chinese.len(),
                    coverage.missing_english.len(),
                    coverage.missing_other.len()
                )
            };
            panel = panel.child(
                div()
                    .mt_2()
                    .text_xs()
                    .text_color(rgb(p.muted))
                    .child(SharedString::from(summary)),
            );
        }
        if !self.previews.contains_key(&key)
            && (self.coverage_filter != CoverageFilter::All
                || self.preview_errors.contains_key(&key))
            && !self.pending_previews.contains(&key)
        {
            let face = face.clone();
            let error_key = key.clone();
            panel = panel.child(
                button(
                    SharedString::from(format!("test-{surface}-{}", face.id)),
                    if self.preview_errors.contains_key(&key) {
                        "重试这份字体"
                    } else {
                        "测试这份字体"
                    },
                    false,
                    p,
                )
                .mt_2()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.preview_errors.remove(&error_key);
                    let coverage_key = this.coverage_key(&face, cx);
                    this.preview_conclusions.remove(&coverage_key);
                    this.explicit_previews.insert(coverage_key);
                    this.ensure_previews(cx);
                    cx.notify();
                })),
            );
        }
        panel
    }
    fn render_detail(&self, p: Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let mut panel = div()
            .id("detail-panel")
            .w(px(450.))
            .min_w(px(350.))
            .flex_shrink_0()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_4();
        if self.page == Page::Discover {
            let visible = self.catalog_indices(cx);
            let matching_query = self.catalog_indices_for_coverage(cx, CoverageFilter::All);
            let selected = self
                .selected_catalog
                .as_ref()
                .and_then(|id| {
                    matching_query
                        .iter()
                        .map(|i| &self.catalog[*i])
                        .find(|f| &f.id == id)
                })
                .or_else(|| visible.first().map(|i| &self.catalog[*i]));
            if let Some(family) = selected {
                if !visible.iter().any(|i| self.catalog[*i].id == family.id) {
                    panel = panel.child(self.render_coverage_selection_notice(p, cx));
                }
                let family = family.clone();
                let download_only = family.clone();
                let source = family.source_url.clone();
                panel=panel.child(div().text_xs().text_color(rgb(p.muted)).child("官方字体 · 发行版本可追溯")).child(div().text_3xl().font_weight(FontWeight::BOLD).child(SharedString::from(family.name.clone()))).child(div().text_sm().text_color(rgb(p.muted)).child("直接显示官方文件字形。预览会按需取得一个代表字体与完整许可，不会安装。"))
 .child(self.render_catalog_preview(&family,p,cx,"detail"))
 .child(div().flex().gap_2().child(tag(family.license_kind.label(),p.accent,p.accent_bg)).child(tag(SharedString::from(format!("{} 个文件",family.files.len())),p.muted,p.subtle)))
 .child(div().p_5().rounded_xl().bg(rgb(p.panel)).border_1().border_color(rgb(p.border)).text_sm().child("目录候选 ≠ 本地文件已核实").child(div().mt_3().text_color(rgb(p.muted)).child("下载时取得该发行版本的完整许可证、核对官方来源并计算文件指纹。推测不会进入“已核实”结果。")))
 .child(self.render_catalog_actions(&family,p,cx)).child(button("download-only","仅下载",false,p).on_click(cx.listener(move|this,_,_,cx|this.start_download(download_only.clone(),false,cx))))
 .child(button("official-link","查看官方来源 ↗",false,p).on_click(cx.listener(move|this,_,_,cx|{if let Err(e)=open::that(&source){this.log(format!("打开来源失败：{e}"));cx.notify();}})))
 .child(div().text_xs().text_color(rgb(p.muted)).child(SharedString::from(format!("目录修订：{}",family.commit.as_deref().unwrap_or("下载时确认")))))
 .child(div().text_xs().text_color(rgb(p.muted)).child("仅接入官方来源。不转换格式，不裁字，不修改原始字体。"));
            }
            return panel;
        }
        let visible = self.font_indices(cx);
        let matching_query = self.font_indices_for_coverage(cx, CoverageFilter::All);
        if matching_query.is_empty() {
            return panel;
        }
        let Some(face) = self
            .selected_face()
            .filter(|face| matching_query.iter().any(|i| self.fonts[*i].id == face.id))
        else {
            return panel.child(
                div()
                    .p_6()
                    .text_color(rgb(p.muted))
                    .child("选择一份字体，查看预览与授权依据"),
            );
        };
        if !visible.iter().any(|i| self.fonts[*i].id == face.id) {
            panel = panel.child(self.render_coverage_selection_notice(p, cx));
        }
        let face = face.clone();
        let a = self
            .assessments
            .get(&face.id)
            .cloned()
            .unwrap_or(LicenseAssessment {
                status: LicenseStatus::Unknown,
                kind: LicenseKind::Unknown,
                reasons: vec![],
                source_url: None,
                conditions: vec![],
            });
        let (color, bg) = status_color(a.status, p);
        let favorite_id = face.id.clone();
        let compare_id = face.id.clone();
        let audit_face = face.clone();
        let uninstall_face = face.clone();
        let selected_compare = self.compare.contains(&face.id);
        let installed = matches!(
            face.origin,
            FontOrigin::UserInstalled | FontOrigin::SystemInstalled
        );
        let protection = FontManager::new(self.paths.clone())
            .and_then(|m| m.protection(&face))
            .unwrap_or(Some("无法验证字体保护状态，暂不修改".into()));
        let mut reasons = div().flex().flex_col().gap_2();
        for reason in a.reasons {
            reasons = reasons.child(
                div()
                    .text_xs()
                    .text_color(rgb(p.muted))
                    .child(SharedString::from(reason)),
            );
        }
        let mut conditions = div().flex().flex_col().gap_2();
        for condition in a.conditions {
            conditions = conditions.child(
                div()
                    .text_xs()
                    .text_color(rgb(p.muted))
                    .child(SharedString::from(condition)),
            );
        }
        panel = panel
            .child(
                div()
                    .flex()
                    .justify_between()
                    .items_start()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .child(
                                div()
                                    .text_2xl()
                                    .font_weight(FontWeight::BOLD)
                                    .child(SharedString::from(face.family.clone())),
                            )
                            .child(div().mt_2().text_sm().text_color(rgb(p.muted)).child(
                                SharedString::from(format!("{} · {}", face.subfamily, face.format)),
                            )),
                    )
                    .child(
                        button(
                            "favorite-detail",
                            if self.favorites.contains(&face.id) {
                                "★ 已收藏"
                            } else {
                                "☆ 收藏"
                            },
                            false,
                            p,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_favorite(favorite_id.clone(), cx)
                        })),
                    ),
            )
            .child(self.render_preview(&face, p, cx))
            .child(self.render_local_links(&face, p, cx))
            .child(self.render_source_research(&face, p))
            .child(
                div()
                    .flex()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(p.muted))
                            .child("实际文件预览 · 不替换缺失字形"),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(button("size-minus", "A−", false, p).on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.preview_size = (this.preview_size - 8.).max(16.);
                                    this.ensure_previews(cx);
                                    cx.notify();
                                },
                            )))
                            .child(button("size-plus", "A＋", false, p).on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.preview_size = (this.preview_size + 8.).min(96.);
                                    this.ensure_previews(cx);
                                    cx.notify();
                                },
                            ))),
                    ),
            )
            .child(
                div()
                    .p_4()
                    .rounded_xl()
                    .bg(rgb(p.panel))
                    .border_1()
                    .border_color(rgb(p.border))
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .items_center()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("授权与使用依据"),
                            )
                            .child(tag(a.status.label(), color, bg)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(p.muted))
                            .child(SharedString::from(self.audit_summary(&face))),
                    )
                    .child(reasons)
                    .child(conditions)
                    .child(
                        button("license-full", "查看完整许可与文件信息", false, p).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.show_license = true;
                                cx.notify();
                            }),
                        ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        button(
                            "compare-add",
                            if selected_compare {
                                "移出对比"
                            } else {
                                "＋ 加入对比"
                            },
                            selected_compare,
                            p,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_compare(compare_id.clone(), cx);
                        })),
                    )
                    .child(
                        button("lookup", "重新核查此文件", false, p).on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.start_audit(vec![audit_face.clone()], true, cx)
                            },
                        )),
                    ),
            );
        if let Some(audit) = self
            .audit_results
            .get(&face.id)
            .filter(|audit| audit.sha256 == face.sha256 && audit.error.is_none())
        {
            if !audit.source_references.is_empty() {
                let mut references = div()
                    .p_4()
                    .rounded_xl()
                    .bg(rgb(p.panel))
                    .border_1()
                    .border_color(rgb(p.border))
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("权利人资料 · 当前文件未因此核实"),
                    );
                for reference in &audit.source_references {
                    references =
                        references
                            .child(
                                div()
                                    .text_sm()
                                    .child(SharedString::from(reference.label.clone())),
                            )
                            .child(div().text_xs().text_color(rgb(p.muted)).child(
                                SharedString::from(format!(
                                    "{} · 查证 {}",
                                    reference.kind, reference.checked_at
                                )),
                            ))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(p.muted))
                                    .child(SharedString::from(reference.summary.clone())),
                            );
                    for condition in &reference.conditions {
                        references = references.child(
                            div()
                                .text_xs()
                                .text_color(rgb(p.muted))
                                .child(SharedString::from(condition.clone())),
                        );
                    }
                    for (index, url) in reference
                        .source_urls
                        .iter()
                        .chain(&reference.license_urls)
                        .enumerate()
                    {
                        let link = url.clone();
                        references = references.child(
                            button(
                                SharedString::from(format!("reference-{}-{index}", reference.id)),
                                SharedString::from(format!(
                                    "查看官方{} {} ↗",
                                    if index < reference.source_urls.len() {
                                        "资料"
                                    } else {
                                        "许可"
                                    },
                                    index + 1
                                )),
                                false,
                                p,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    if let Err(error) = open::that(&link) {
                                        this.log(format!("打开官方资料失败：{error}"));
                                        cx.notify();
                                    }
                                },
                            )),
                        );
                    }
                }
                panel = panel.child(references);
            }
            if installed
                && audit
                    .candidate_records
                    .iter()
                    .any(|candidate| !candidate.matched)
            {
                let mut candidates = div().p_4().rounded_xl().bg(rgb(p.panel)).border_1().border_color(rgb(p.border)).flex().flex_col().gap_3()
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child("可比较的官方版本"))
                    .child(div().text_xs().text_color(rgb(p.muted)).child("同家族可准备版本重装，默认保持原样式和静态／可变类型。近似家族只能独立比较或安装；静态转可变请单独选择升级。"));
                for (index, candidate) in audit
                    .candidate_records
                    .iter()
                    .filter(|candidate| !candidate.matched)
                    .enumerate()
                {
                    candidates = candidates.child(div().text_xs().text_color(rgb(p.muted)).child(
                        SharedString::from(format!(
                            "{} · {}",
                            candidate.family_name, candidate.official_file_path
                        )),
                    ));
                    if candidate
                        .family_name
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .to_lowercase()
                        != face
                            .family
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ")
                            .to_lowercase()
                    {
                        candidates = candidates.child(
                            div()
                                .text_xs()
                                .text_color(rgb(p.muted))
                                .child("完整家族身份不同：此候选仅可比较或独立安装，不适用替换。"),
                        );
                    } else if let Some(reason) = &protection {
                        candidates = candidates.child(
                            div()
                                .text_xs()
                                .text_color(rgb(p.muted))
                                .child(SharedString::from(format!("无法重装：{reason}"))),
                        );
                    } else {
                        let installed = face.clone();
                        let upgrade_installed = face.clone();
                        let upgrade_candidate = candidate.clone();
                        let candidate = candidate.clone();
                        if !face.is_variable {
                            candidates = candidates.child(
                                button(
                                    SharedString::from(format!("prepare-variable-upgrade-{index}")),
                                    "单独检查静态 → 可变升级…",
                                    false,
                                    p,
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.prepare_official_replacement_policy(
                                            upgrade_installed.clone(),
                                            upgrade_candidate.clone(),
                                            replacement::ReplacementPolicy::StaticToVariable,
                                            cx,
                                        )
                                    },
                                )),
                            );
                        }
                        candidates = candidates.child(
                            button(
                                SharedString::from(format!("prepare-replacement-{index}")),
                                "保持样式 · 准备官方重装…",
                                true,
                                p,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.prepare_official_replacement(
                                        installed.clone(),
                                        candidate.clone(),
                                        cx,
                                    )
                                },
                            )),
                        );
                    }
                }
                panel = panel.child(candidates);
            }
        }
        if !installed {
            panel = panel.child(self.render_local_install_actions(&face, p, cx));
        } else if let Some(reason) = protection {
            panel = panel.child(
                div()
                    .text_xs()
                    .text_color(rgb(p.muted))
                    .child(SharedString::from(format!("只读保护：{reason}"))),
            );
        } else {
            panel = panel.child(
                button("uninstall", "卸载此字体…", false, p)
                    .text_color(rgb(0xc25862))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.request_uninstall(uninstall_face.clone(), cx);
                    })),
            );
        }
        if !self.groups.is_empty() {
            let mut groups = div().flex().flex_wrap().gap_2();
            for group in &self.groups {
                let name = group.clone();
                let id = face.id.clone();
                let member = self
                    .experience
                    .group_memberships
                    .get(group)
                    .is_some_and(|members| members.contains(&id));
                groups = groups.child(
                    button(
                        SharedString::from(format!("add-to-{name}")),
                        SharedString::from(format!("{} {name}", if member { "✓" } else { "＋" })),
                        member,
                        p,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_group_member(name.clone(), id.clone(), cx);
                    })),
                );
            }
            panel = panel
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(p.muted))
                        .child("分组 · 再次点击可移出"),
                )
                .child(groups);
        }
        panel.child(
            div()
                .text_xs()
                .text_color(rgb(p.muted))
                .child(SharedString::from(format!(
                    "{} · face {} · {} 字形",
                    face.origin.label(),
                    face.face_index,
                    face.glyph_count
                ))),
        )
    }
    fn scope_picker(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(div().text_xs().text_color(rgb(p.muted)).child("安装范围"))
            .child(
                button(
                    "scope-user",
                    "当前用户",
                    self.scope == InstallScope::User,
                    p,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.scope = InstallScope::User;
                    cx.notify();
                })),
            )
            .child(
                button(
                    "scope-global",
                    "全局 · 需管理员",
                    self.scope == InstallScope::Global,
                    p,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.scope = InstallScope::Global;
                    cx.notify();
                })),
            )
    }
    fn render_compare(&self, p: Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let mut cards = div()
            .id("compare-cards")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .grid()
            .grid_cols(if self.compare.len() <= 1 { 1 } else { 2 })
            .gap_4();
        for face in self.fonts.iter().filter(|f| self.compare.contains(&f.id)) {
            let id = face.id.clone();
            cards = cards.child(
                div()
                    .min_w_0()
                    .p_5()
                    .rounded_xl()
                    .bg(rgb(p.panel))
                    .border_1()
                    .border_color(rgb(p.border))
                    .child(div().mb_3().text_lg().child(SharedString::from(format!(
                        "{} · {}",
                        face.family, face.subfamily
                    ))))
                    .child(self.render_preview(face, p, cx))
                    .child(
                        button(
                            SharedString::from(format!("compare-remove-{id}")),
                            "移出对比",
                            false,
                            p,
                        )
                        .mt_3()
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.toggle_compare(id.clone(), cx)),
                        ),
                    ),
            );
        }
        if self.compare.is_empty() {
            cards = cards.child(
                div()
                    .p_8()
                    .text_color(rgb(p.muted))
                    .child("先在本机字体中选择“加入对比”，最多可同时对比 4 份字体。")
                    .child(
                        button("compare-browse", "选择本机字体", true, p)
                            .mt_3()
                            .on_click(
                                cx.listener(|this, _, _, cx| this.switch_page(Page::Local, cx)),
                            ),
                    ),
            );
        }
        cards
    }
    fn render_history(&self, p: Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        use font_platform::{OperationKind, OperationStatus};
        let mut rows = div()
            .id("history-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_3();
        for record in self.history.iter().rev() {
            let id = record.id.clone();
            let kind = match record.kind {
                OperationKind::Install => "安装字体",
                OperationKind::Uninstall => "卸载字体",
                OperationKind::Replace => "官方替换",
                OperationKind::Restore => "恢复字体",
            };
            let (state, color) = match record.status {
                OperationStatus::Completed => ("已完成", 0x269076),
                OperationStatus::Prepared => ("操作未完成", 0xb17c28),
                OperationStatus::Failed => ("未完成", 0xc25862),
                OperationStatus::RecoveryRequired => ("需要恢复", 0xc25862),
            };
            let filename = record
                .path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "字体文件".into());
            let time = chrono::DateTime::parse_from_rfc3339(&record.created_at)
                .map(|t| {
                    t.with_timezone(&chrono::Local)
                        .format("%Y-%m-%d %H:%M")
                        .to_string()
                })
                .unwrap_or_else(|_| record.created_at.clone());
            let scope = if record.scope == InstallScope::User {
                "当前用户"
            } else {
                "全局安装"
            };
            let mut card = div()
                .p_5()
                .rounded_xl()
                .bg(rgb(p.panel))
                .border_1()
                .border_color(rgb(p.border))
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .items_center()
                        .gap_3()
                        .child(
                            div()
                                .text_lg()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(SharedString::from(format!("{kind} · {filename}"))),
                        )
                        .child(tag(state, color, p.subtle)),
                )
                .child(
                    div()
                        .mt_2()
                        .text_xs()
                        .text_color(rgb(p.muted))
                        .child(SharedString::from(format!("{time} · {scope}"))),
                )
                .child(
                    div()
                        .mt_3()
                        .text_sm()
                        .child(SharedString::from(record.message.clone())),
                );
            if record.backup_path.is_some() {
                card = card.child(
                    div()
                        .mt_2()
                        .text_xs()
                        .text_color(rgb(p.muted))
                        .child("原文件备份与恢复信息已保存在本机"),
                );
            }
            let can_restore = matches!(
                record.status,
                OperationStatus::Prepared
                    | OperationStatus::Completed
                    | OperationStatus::RecoveryRequired
            ) && match record.kind {
                OperationKind::Install => true,
                OperationKind::Uninstall => {
                    record.backup_path.is_some()
                        || (record.status != OperationStatus::Completed
                            && record.quarantine_path.is_some())
                }
                OperationKind::Replace => record.backup_path.is_some(),
                OperationKind::Restore => false,
            };
            self.smoke_tour.record_ui(
                "history",
                serde_json::json!({
                    "id": record.id,
                    "kind": record.kind,
                    "status": record.status,
                    "can_restore": can_restore,
                    "backup": record.backup_path.is_some(),
                    "message": record.message
                }),
            );
            if can_restore {
                let approved_record = record.clone();
                card = card.child(
                    button(
                        SharedString::from(format!("restore-{id}")),
                        "恢复这次变更",
                        true,
                        p,
                    )
                    .mt_3()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.confirm = Some(Confirm::Restore(Box::new(approved_record.clone())));
                        cx.notify();
                    })),
                );
            }
            if record.kind == font_platform::OperationKind::Uninstall
                && record.backup_path.is_none()
                && record.status == OperationStatus::Completed
            {
                card = card.child(
                    div()
                        .mt_2()
                        .text_xs()
                        .text_color(rgb(p.muted))
                        .child("本次卸载未保留备份，无法从历史记录恢复。"),
                );
            }
            rows = rows.child(card);
        }
        if self.history.is_empty() {
            rows = rows.child(
                div()
                    .p_8()
                    .text_color(rgb(p.muted))
                    .child("还没有字体变更记录。安装或卸载前会先保存恢复信息。"),
            );
        }
        rows
    }
    fn render_settings(&self, p: Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let mut logs = div().flex().flex_col().gap_2();
        for line in self.logs.iter().rev().take(30) {
            logs = logs.child(
                div()
                    .text_xs()
                    .text_color(rgb(p.muted))
                    .child(SharedString::from(line.clone())),
            );
        }
        let path = self.paths.root.clone();
        let audit_summary = self
            .last_audit
            .as_ref()
            .map(|report| {
                format!(
                    "最近核查：新查 {} · 复用 {} · 已核实 {} · 可重试 {}{}",
                    report.checked,
                    report.reused,
                    report.verified,
                    report.errors,
                    if report.cancelled {
                        " · 已暂停"
                    } else {
                        ""
                    }
                )
            })
            .unwrap_or_else(|| "扫描完成后自动核查；已完成结果保存在本机".into());
        let mut themes = div().flex().gap_2();
        for (mode, key, label) in [
            (chrome::ThemeMode::System, "system", "跟随系统"),
            (chrome::ThemeMode::Light, "light", "浅色"),
            (chrome::ThemeMode::Dark, "dark", "深色"),
        ] {
            themes = themes.child(
                button(
                    SharedString::from(format!("theme-{key}")),
                    label,
                    self.workflow.theme == mode,
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.workflow.theme = mode;
                    let _ = this.store.set_setting("theme_mode", key);
                    cx.notify();
                })),
            );
        }
        div().id("settings-scroll").flex_1().min_h_0().overflow_y_scroll().flex().flex_col().gap_5()
            .child(div().p_5().rounded_xl().bg(rgb(p.panel)).flex().flex_col().gap_3().child(div().text_lg().child("外观")).child(themes))
            .child(
                div()
                    .p_5()
                    .rounded_xl()
                    .bg(rgb(p.panel))
                    .child(div().text_lg().child("家族来源调查"))
                    .child(
                        div()
                            .mt_3()
                            .text_sm()
                            .text_color(rgb(p.muted))
                            .child("保存官方来源、适用版本、资料缺口和后续动作；这项调查不能确认当前文件许可。自动后台补查默认关闭。启用后扫描完成及到期时会调查。请求会附带 User-Agent：FontManager/0.1 (official source research; reading only)。来源服务可能看到 IP、请求 URL 和时间，发现规则可能在查询参数中包含家族名。不会上传字体文件、本机路径或私人授权资料。"),
                    )
                    .child(
                        button(
                            "auto-source-research",
                            if self.auto_source_research {
                                "自动后台补查：已开启"
                            } else {
                                "自动后台补查：已关闭"
                            },
                            self.auto_source_research,
                            p,
                        )
                        .mt_3()
                        .on_click(cx.listener(|this, _, _, cx| {
                            let enabled = !this.auto_source_research;
                            match this.store.set_setting(
                                "auto_source_research",
                                if enabled { "true" } else { "false" },
                            ) {
                                Ok(()) => {
                                    this.auto_source_research = enabled;
                                    if enabled {
                                        if this.workflow.source_running
                                            && this.workflow.source_cancel.load(Ordering::Relaxed)
                                        {
                                            this.workflow.source_resume_after_cancel = true;
                                        } else if !this.busy {
                                            this.start_source_research();
                                        }
                                    } else if this.workflow.source_running {
                                        this.workflow.source_resume_after_cancel = false;
                                        this.workflow.source_cancel.store(true, Ordering::Relaxed);
                                        this.log("已关闭自动来源补查，正在停止当前调查".into());
                                    }
                                }
                                Err(error) => {
                                    this.log(format!("保存自动来源补查设置失败：{error}"));
                                }
                            }
                            cx.notify();
                        })),
                    )
                    .child(
                        button("research-retry", "仅此一次继续来源补查", false, p)
                            .mt_3()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.start_source_research();
                                cx.notify();
                            })),
                    ),
            )
            .child(div().p_5().rounded_xl().bg(rgb(p.panel))
                .child(div().text_lg().child("本机字体核查"))
                .child(div().mt_3().text_sm().text_color(rgb(p.muted)).child("扫描后自动核查新字体、已变化和过期的记录。使用本地官方目录匹配候选，按需取得官方文件与完整许可，比对实际文件指纹；没有充分证据时保持待核实。"))
                .child(div().mt_3().text_xs().text_color(rgb(p.muted)).child(SharedString::from(audit_summary)))
                .child(button("verify-all", "重新核查全部文件", false, p).mt_4().on_click(cx.listener(|this, _, _, cx| this.start_audit(this.fonts.clone(), true, cx)))))
            .child(div().p_5().rounded_xl().bg(rgb(p.panel))
                .child(div().text_lg().child("本地官方目录"))
                .child(div().mt_3().text_sm().text_color(rgb(p.muted)).child("当前使用随应用保存的固定目录，不自动联网更新目录。发现页预览和本机核查只按需读取目录指定的官方文件与许可；首次需要联网，已取得内容可离线复用。"))
                .child(button("manual-update", "重新读取本地目录", false, p).mt_4().on_click(cx.listener(|this, _, _, cx| this.start_refresh(cx)))))
            .child(div().p_5().rounded_xl().bg(rgb(p.panel))
                .child(div().text_lg().child("资料与隐私"))
                .child(div().mt_3().text_sm().text_color(rgb(p.muted)).child("扫描、指纹、核查结果、收藏与分组保存在本机。官方目录、预览和文件核查请求附带 User-Agent：FontManager/0.1 (official catalog; MIT)；家族来源调查附带 FontManager/0.1 (official source research; reading only)。相应服务可能看到客户端 IP、请求 URL 和时间；URL 可能包含家族名或公开文件路径／文件名。不会上传本地字体二进制、本机路径或私人授权资料；自动核查和预览不会安装、替换或修改字体。")))
            .child(div().p_5().rounded_xl().bg(rgb(p.panel)).child(div().text_lg().child("本地数据"))
                .child(div().mt_3().text_xs().text_color(rgb(p.muted)).child(SharedString::from(path.display().to_string())))
                .child(button("open-data", "打开数据文件夹 ↗", false, p).mt_3().on_click(cx.listener(move |this, _, _, cx| {
                    if let Err(e) = open::that(&path) { this.log(format!("打开目录失败：{e}")); cx.notify(); }
                }))))
            .child(div().p_5().rounded_xl().bg(rgb(p.panel)).child(div().mb_4().text_lg().child("最近任务")).child(logs))
            .child(div().text_xs().text_color(rgb(p.muted)).child("字集 FontManager · 应用代码 MIT · GPUI Apache-2.0 · 字体遵循各自的完整许可证"))
    }
    fn render_modal(&self, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        if self.show_license {
            let Some(face) = self.selected_face() else {
                return div().into_any_element();
            };
            let evidence = self.evidence.iter().find(|e| e.sha256 == face.sha256);
            let text = evidence
                .map(|e| e.license_text.clone())
                .or_else(|| face.license_text.clone())
                .unwrap_or_else(|| {
                    "没有完整许可正文。不能据此确认商用权利，请核查官方条款。".into()
                });
            let info = format!(
                "文件：{}
字体面：{}
SHA-256：{}
版本：{}
厂商：{}
文件声明的嵌入字段：{:?}
官方来源：{}
发行修订：{}

{}",
                face.path.display(),
                face.face_index,
                face.sha256,
                face.version,
                face.manufacturer,
                face.embedding_flags,
                evidence
                    .map(|e| e.source_url.as_str())
                    .unwrap_or("未精确匹配官方发行物"),
                evidence.map(|e| e.revision.as_str()).unwrap_or("未核实"),
                text
            );
            return div()
                .absolute()
                .inset_0()
                .occlude()
                .bg(rgba(0x10142599))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .w(px(780.))
                        .h(px(620.))
                        .p_6()
                        .rounded_xl()
                        .bg(rgb(p.panel))
                        .flex()
                        .flex_col()
                        .gap_4()
                        .child(
                            div()
                                .flex()
                                .justify_between()
                                .items_center()
                                .child(div().text_xl().child("许可正文与文件证据"))
                                .child(button("close-license", "关闭", false, p).on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.show_license = false;
                                        cx.notify();
                                    }),
                                )),
                        )
                        .child(
                            div()
                                .id("license-scroll")
                                .flex_1()
                                .min_h_0()
                                .overflow_y_scroll()
                                .text_sm()
                                .child(SharedString::from(info)),
                        ),
                )
                .into_any_element();
        }
        if let Some(action) = &self.confirm {
            let action = action.clone();
            let mut operation_options = div();
            if let Confirm::Uninstall { keep_backup, .. } = &action {
                operation_options = div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        button(
                            "keep-uninstall-backup",
                            if *keep_backup {
                                "☑ 保留备份，可恢复（推荐）"
                            } else {
                                "☐ 本次不保留备份"
                            },
                            *keep_backup,
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.toggle_uninstall_backup(cx);
                        })),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(p.muted))
                            .child("仅对这一次卸载生效。下次仍默认保留备份。"),
                    );
            }
            if let Confirm::Batch(plan) = &action {
                return self.render_batch_confirmation(plan, p, cx);
            }
            let (title, message) = match &action {
                Confirm::Uninstall { face, keep_backup } => (
                    "确认卸载这份字体？",
                    format!(
                        "{} · {}\n这会移除同一物理文件中的全部字体面。{}\n使用它的程序可能需要重启。全局字体会请求管理员授权；受保护字体只读。",
                        face.family,
                        face.subfamily,
                        if *keep_backup {
                            "将保留原文件与恢复信息，可在历史记录撤销。"
                        } else {
                            "本次不保留备份，完成后无法从历史记录恢复。"
                        }
                    ),
                ),
                Confirm::Replace(plan) => {
                    let old = &plan.installed;
                    let new = &plan.replacement;
                    let affected = plan
                        .old_faces
                        .iter()
                        .map(|f| format!("{} · {}", f.family, f.subfamily))
                        .collect::<Vec<_>>()
                        .join("；");
                    (
                        if plan.policy == replacement::ReplacementPolicy::StaticToVariable {
                            "确认静态 → 可变升级？"
                        } else {
                            "确认以同样式官方版本重装？"
                        },
                        format!(
                            "原版：{} · {} · {} · {}{}\n官方：{} · {} · {} · {}{}\n影响 {} 个字体面：{}\n来源修订：{}\n安装范围：{}\n将保留旧文件与原安装范围；失败自动恢复，成功后可在历史记录撤销。",
                            old.family,
                            old.version,
                            old.subfamily,
                            old.format,
                            if old.is_variable { " · 可变" } else { "" },
                            new.family,
                            new.version,
                            new.subfamily,
                            new.format,
                            if new.is_variable { " · 可变" } else { "" },
                            plan.old_faces.len(),
                            affected,
                            plan.candidate.revision,
                            if old.origin == FontOrigin::SystemInstalled {
                                "所有用户（需要管理员授权）"
                            } else {
                                "当前用户"
                            }
                        ),
                    )
                }
                Confirm::Batch(_) => unreachable!("batch has its own confirmation"),
                Confirm::Restore(_) => (
                    "确认恢复这次字体变更？",
                    "恢复前核对文件摘要与现有安装，遇到冲突会停止，不覆盖当前文件。".into(),
                ),
            };
            let accept_label = match &action {
                Confirm::Uninstall {
                    keep_backup: true, ..
                } => "备份并卸载",
                Confirm::Uninstall {
                    keep_backup: false, ..
                } => "不备份并卸载",
                Confirm::Replace(plan)
                    if plan.policy == replacement::ReplacementPolicy::StaticToVariable =>
                {
                    "备份并升级为可变字体"
                }
                Confirm::Replace(_) => "备份并重装",
                Confirm::Restore(_) => "恢复这次变更",
                Confirm::Batch(_) => unreachable!(),
            };
            let operation_data = match &action {
                Confirm::Uninstall { face, keep_backup } => serde_json::json!({
                    "kind": "uninstall", "backup": keep_backup, "path": face.path
                }),
                Confirm::Replace(plan) => serde_json::json!({
                    "kind": "replace", "backup": true,
                    "old": {"family": plan.installed.family, "version": plan.installed.version, "style": plan.installed.subfamily, "format": plan.installed.format, "variable": plan.installed.is_variable},
                    "new": {"family": plan.replacement.family, "version": plan.replacement.version, "style": plan.replacement.subfamily, "format": plan.replacement.format, "variable": plan.replacement.is_variable},
                    "policy": plan.policy,
                    "affected_faces": plan.old_faces.len(),
                    "revision": plan.candidate.revision
                }),
                Confirm::Restore(_) => serde_json::json!({"kind": "restore"}),
                Confirm::Batch(_) => unreachable!(),
            };
            self.smoke_tour.record_ui(
                "confirmation",
                serde_json::json!({
                    "title": title, "message": message, "operation": operation_data, "accept_label": accept_label
                }),
            );
            return div()
                .absolute()
                .inset_0()
                .occlude()
                .bg(rgba(0x10142599))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .w(px(520.))
                        .p_6()
                        .rounded_xl()
                        .bg(rgb(p.panel))
                        .flex()
                        .flex_col()
                        .gap_5()
                        .child(div().text_xl().font_weight(FontWeight::BOLD).child(title))
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(p.muted))
                                .child(SharedString::from(message)),
                        )
                        .child(operation_options)
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap_3()
                                .child(button("cancel-confirm", "取消", false, p).on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.cancel_confirmation(cx);
                                    }),
                                ))
                                .child(button("accept-confirm", accept_label, true, p).on_click(
                                    cx.listener(move |this, _, _, cx| {
                                        if let Some(action) = this.confirm.clone() {
                                            this.perform(action, cx);
                                        }
                                    }),
                                )),
                        ),
                )
                .into_any_element();
        }
        div().into_any_element()
    }
}
impl Focusable for FontApp {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}
impl Render for FontApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.smoke_tour.record_render(self.page, self.show_license);
        let dark = match self.workflow.theme {
            chrome::ThemeMode::Light => false,
            chrome::ThemeMode::Dark => true,
            chrome::ThemeMode::System => matches!(
                cx.window_appearance(),
                WindowAppearance::Dark | WindowAppearance::VibrantDark
            ),
        };
        if dark != self.dark {
            self.dark = dark;
            self.previews.clear();
            self.ensure_previews(cx);
        }
        let p = palette(self.dark);
        if self.workflow_smoke.enabled {
            self.workflow_smoke.record_ui(
                "chrome",
                serde_json::json!({
                    "dark": self.dark,
                    "theme": match self.workflow.theme {
                        chrome::ThemeMode::System => "system",
                        chrome::ThemeMode::Light => "light",
                        chrome::ThemeMode::Dark => "dark",
                    },
                    "bg": p.bg, "panel": p.panel,
                }),
            );
        }
        let sidebar = self.render_sidebar(p, cx);
        let header = self.render_header(p, cx);
        let toolbar = if matches!(
            self.page,
            Page::Local | Page::Discover | Page::Favorites | Page::Group
        ) && (self.has_browse_items()
            || !self.workflow.selected_local.is_empty()
            || !self.workflow.selected_catalog.is_empty()
            || self.workflow.batch_report.is_some())
        {
            Some(self.render_toolbar(p, cx))
        } else {
            None
        };
        let content = match self.page {
            Page::Compare => self.render_compare(p, cx),
            Page::History => self.render_history(p, cx),
            Page::Settings => self.render_settings(p, cx),
            _ => div()
                .id("workspace-content")
                .flex()
                .flex_1()
                .min_h_0()
                .gap_6()
                .child(self.render_list(p, cx))
                .child(self.render_detail(p, cx)),
        };
        let show_sample = self.has_browse_items();
        let mut body = div()
            .p_6()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .child(header)
            .child(self.render_prepared_notice(p, cx))
            .child(self.render_queued_job_notice(p, cx))
            .child(self.render_metadata_feedback(p, cx));
        if let Some(toolbar) = toolbar {
            body = body.child(toolbar);
        }
        if show_sample {
            body = body.child(
                div()
                    .mb_4()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(div().text_xs().text_color(rgb(p.muted)).child("预览文字"))
                    .child(div().flex_1().child(self.sample.clone()))
                    .child(self.render_size_controls(p, cx)),
            );
        }
        body = body.child(content);
        let mut status = div()
            .h(px(40.))
            .px_5()
            .bg(rgb(p.panel))
            .border_t_1()
            .border_color(rgb(p.border))
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .text_xs()
            .text_color(rgb(p.muted))
            .child(SharedString::from(self.progress.clone()));
        if self.busy || !self.pending_catalogs.is_empty() || self.workflow.source_running {
            let stopping = (!self.busy || self.cancel.load(Ordering::Relaxed))
                && (self.pending_catalogs.is_empty()
                    || self.catalog_cancel.load(Ordering::Relaxed))
                && (!self.workflow.source_running
                    || self.workflow.source_cancel.load(Ordering::Relaxed));
            if stopping {
                status = status.child("正在停止…");
            } else {
                status = status.child(button("cancel-job", "取消任务", false, p).py_1().on_click(
                    cx.listener(|this, _, _, cx| {
                        this.queued_job = None;
                        this.cancel.store(true, Ordering::Relaxed);
                        this.catalog_cancel.store(true, Ordering::Relaxed);
                        this.workflow.source_cancel.store(true, Ordering::Relaxed);
                        this.log("正在取消，已完成的核查、预览下载和备份会保留".into());
                        cx.notify();
                    }),
                ));
            }
        } else {
            let verified = self
                .assessments
                .values()
                .filter(|a| a.status == LicenseStatus::VerifiedOpen)
                .count();
            status = status.child(SharedString::from(format!(
                "{} 份已核实 · {} 份本机字体",
                verified,
                self.fonts.len()
            )));
        }
        let modal = self.render_modal(p, cx);
        div()
            .id("font-workspace")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    if this.show_license {
                        this.show_license = false;
                    } else if this.confirm.is_some() {
                        this.cancel_confirmation(cx);
                    } else {
                        return;
                    }
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                let mut added = 0;
                for path in paths.paths() {
                    match this.store.add_folder(path) {
                        Ok(()) => added += 1,
                        Err(e) => this.log(format!("添加文件失败：{e}")),
                    }
                }
                if added > 0 {
                    this.log(format!("已添加 {added} 个位置，保留原始文件"));
                    if this.busy {
                        this.rescan_after_job = true;
                    } else {
                        this.start_scan(cx);
                    }
                }
                cx.notify();
            }))
            .relative()
            .size_full()
            .bg(rgb(p.bg))
            .text_color(rgb(p.text))
            .font_family("Microsoft YaHei UI")
            .text_sm()
            .flex()
            .flex_col()
            .border_1()
            .border_color(rgb(p.border))
            .child(self.render_titlebar(p, cx))
            .child(div().flex().flex_1().min_h_0().child(sidebar).child(body))
            .child(status)
            .child(modal)
    }
}

pub fn run() -> Result<()> {
    let paths = AppPaths::discover();
    paths.ensure()?;
    gpui_platform::application().run(move |cx: &mut App| {
        input::bind_keys(cx);
        let bounds = Bounds::centered(None, size(px(1420.), px(940.)), cx);
        let result = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(1100.), px(720.))),
                titlebar: Some(TitlebarOptions {
                    title: Some("字集 FontManager".into()),
                    appears_transparent: true,
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |_window, cx| {
                cx.new(|cx| FontApp::new(paths.clone(), cx).expect("打开字体资料库"))
            },
        );
        cx.spawn(async move |cx| {
            if let Err(e) = result.await {
                eprintln!("创建窗口失败：{e:#}");
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
        cx.activate(true);
    });
    Ok(())
}

#[cfg(test)]
mod freshness_tests {
    use super::{LicenseAssessment, LicenseKind, LicenseStatus, current_file_assessment};
    fn verified() -> LicenseAssessment {
        LicenseAssessment {
            status: LicenseStatus::VerifiedOpen,
            kind: LicenseKind::OfL,
            reasons: vec!["文件指纹与官方记录一致".into()],
            source_url: None,
            conditions: vec!["保留版权和许可".into()],
        }
    }
    #[test]
    fn cached_digest_cannot_verify_current_file() {
        let result = current_file_assessment(verified(), false);
        assert_eq!(result.status, LicenseStatus::Unknown);
        assert!(result.reasons[0].contains("尚未重新核验"));
        assert!(result.reasons[1].starts_with("历史资料："));
        assert!(result.conditions[0].contains("当前文件待核验"));
    }
    #[test]
    fn freshly_hashed_file_can_retain_verified_evidence() {
        let result = current_file_assessment(verified(), true);
        assert_eq!(result.status, LicenseStatus::VerifiedOpen);
        assert_eq!(result.reasons, vec!["文件指纹与官方记录一致"]);
    }
    #[test]
    fn freshness_never_upgrades_unknown_or_conflicting_evidence() {
        for status in [
            LicenseStatus::Unknown,
            LicenseStatus::InferredOpen,
            LicenseStatus::Conflict,
            LicenseStatus::NeedsEntitlement,
        ] {
            let mut input = verified();
            input.status = status;
            assert_eq!(current_file_assessment(input.clone(), true).status, status);
            assert_eq!(current_file_assessment(input, false).status, status);
        }
    }
}
