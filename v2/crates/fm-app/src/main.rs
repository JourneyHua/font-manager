#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(windows)]
mod dwrite;
mod preview;
mod theme;

use anyhow::Result;
use chrono::Utc;
use fm_core::{
    AppPaths, AttestationKind, CachedVerifiedHash, CatalogIndex, Collection, FontFace, FontOrigin,
    InstallRelation, OperationEntry, Store, UserAttestation, VerificationResult, VerifyStatus,
    build_lookup_url, scan_paths,
};
use fm_platform::{InstallScope, PlatformOp};
use iced::{
    Alignment, Element, Length, Task, Theme,
    widget::{
        button, column, container, image, row, rule, scrollable, slider, text, text_input,
    },
};
use preview::{GlyphCoverage, PreviewBitmap, RenderBackend, VariationAxisInfo};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::atomic::AtomicBool,
};

const DEFAULT_SAMPLE: &str = "字里行间，皆有风景。The quick brown fox 0123456789";
const DEFAULT_SYNC_URL: &str =
    "https://raw.githubusercontent.com/JourneyHua/font-manager/main/v2/assets/catalog-v2.json.gz";
const APP_ICON_PNG: &[u8] = include_bytes!("../resources/app-icon.png");
const INITIAL_VISIBLE_LIMIT: usize = 36;
const MAX_THUMB_CACHE: usize = 256;
const MAX_DETAIL_CACHE: usize = 48;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();

    // Elevated UAC helper entry point
    if args.get(1).map(|s| s.as_str()) == Some("--elevated-op")
        && let Some(req_path) = args.get(2)
    {
        return fm_platform::run_elevated_helper(std::path::Path::new(req_path));
    }

    // Minimal CLI entry points for scripting & verification
    if let Some(cmd) = args.get(1).map(|s| s.as_str()) {
        match cmd {
            "scan" => {
                let paths = AppPaths::discover();
                let store = Store::open(&paths)?;
                let mut roots = fm_platform::standard_scan_roots();
                for folder in store.folders()? {
                    roots.push((folder, FontOrigin::Folder));
                }
                let report = scan_paths(&roots, &AtomicBool::new(false));
                store.upsert_fonts(&report.faces)?;
                println!(
                    "Scanned {} faces ({} issues)",
                    report.faces.len(),
                    report.issues.len()
                );
                return Ok(());
            }
            "verify" => {
                let paths = AppPaths::discover();
                let store = Store::open(&paths)?;
                let catalog = CatalogIndex::load(&paths)?;
                let verified_hashes = store.load_verified_hashes()?;
                let attestations = store.load_attestations()?;
                let faces = store.load_fonts()?;
                let (mut attested, mut verified, mut reference, mut open_hint, mut commercial, mut unknown) =
                    (0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
                for f in &faces {
                    match catalog
                        .verify_face_full(f, &verified_hashes, &attestations)
                        .status
                    {
                        VerifyStatus::UserAttested(_) => attested += 1,
                        VerifyStatus::VerifiedOfficial => verified += 1,
                        VerifyStatus::ReferenceMatch => reference += 1,
                        VerifyStatus::EmbeddedOpenHint => open_hint += 1,
                        VerifyStatus::CommercialSystem => commercial += 1,
                        VerifyStatus::Unknown => unknown += 1,
                    }
                }
                println!(
                    "4-Layer offline verify (total={}): attested={}, verified_sha256={}, reference={}, embedded_open_hint={}, commercial_system={}, unknown={}",
                    faces.len(),
                    attested,
                    verified,
                    reference,
                    open_hint,
                    commercial,
                    unknown
                );
                return Ok(());
            }
            "catalog-sync" => {
                let url = args
                    .get(2)
                    .ok_or_else(|| anyhow::anyhow!("用法: FontManager2 catalog-sync <https-url>"))?;
                let paths = AppPaths::discover();
                let index = CatalogIndex::sync_from_url(&paths, url)?;
                println!(
                    "Synced snapshot {} ({} families, {} sha256 fingerprints)",
                    index.snapshot.snapshot_id,
                    index.snapshot.families.len(),
                    index.verified_fingerprint_count()
                );
                return Ok(());
            }
            _ => {}
        }
    }

    let window_icon = iced::window::icon::from_file_data(APP_ICON_PNG, None).ok();
    iced::application(
        FontManagerApp::new,
        FontManagerApp::update,
        FontManagerApp::view,
    )
    .title("字集 FontManager 2.0")
    .default_font(iced::Font::with_name("Microsoft YaHei"))
    .theme(FontManagerApp::theme)
    .window(iced::window::Settings {
        size: iced::Size::new(1360.0, 860.0),
        icon: window_icon,
        ..Default::default()
    })
    .run()
    .map_err(|e| anyhow::anyhow!("GUI 启动失败: {e}"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NavTab {
    Local,
    Discover,
    Collections,
    Favorites,
    History,
    Settings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LicenseFilter {
    All,
    CommercialOk,
    VerifiedOnly,
    CommercialSystem,
    UnknownOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CoverageFilter {
    All,
    Complete,
    MissingCjk,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DiscoverInstallFilter {
    All,
    Installed,
    OtherVersion,
    NotInstalled,
}

#[derive(Clone, Debug)]
struct ScanOutput {
    faces: Vec<FontFace>,
    issues: usize,
    label: String,
}

#[derive(Clone, Debug)]
enum PendingDanger {
    Uninstall {
        font_id: String,
        font_name: String,
        scope: InstallScope,
    },
    BatchUninstall {
        count: usize,
    },
    Repair {
        font_id: String,
        font_name: String,
    },
}

#[derive(Clone, Debug)]
enum UndoAction {
    ToggleFavorite(String),
    ToggleActivate(String),
    ToggleCollectionMember(String, String),
    RestoreBackup {
        backup_source: PathBuf,
        original_target: PathBuf,
        scope: InstallScope,
    },
}

#[derive(Clone, Debug)]
struct Toast {
    message: String,
    undo_label: Option<String>,
    undo: Option<UndoAction>,
}

#[derive(Clone, Debug)]
enum Message {
    SwitchTab(NavTab),
    SearchChanged(String),
    SampleChanged(String),
    FontSizeChanged(f32),
    LicenseFilterChanged(LicenseFilter),
    CoverageFilterChanged(CoverageFilter),
    DiscoverInstallFilterChanged(DiscoverInstallFilter),
    ToggleDiscoverCjkOnly,
    ToggleSelectionMode,
    ToggleTechDetails,
    ToggleAttestationEditor,
    RequestDanger(PendingDanger),
    CancelDanger,
    ConfirmDanger,
    DismissToast,
    RunUndo(UndoAction),
    RestoreOperation {
        backup_source: PathBuf,
        original_target: PathBuf,
        scope: InstallScope,
    },
    ToggleCheckDiscover(String),
    SelectAllDiscoverVisible,
    ClearDiscoverSelection,
    BatchDiscoverInstall,
    BatchDiscoverRepair,
    LoadMoreDiscover,
    ToggleDark,
    Rescan,
    AddFolder,
    ScanFinished(ScanOutput),
    SelectFont(String),
    ToggleCheckFont(String),
    SelectAllVisible,
    ClearSelection,
    BatchActivate(bool),
    BatchInstallUser,
    DiscoverInstallFamily(String),
    DiscoverRepairFamily(String),
    AsyncCatalogOpFinished {
        ok: bool,
        message: String,
        undo: Option<(String, UndoAction)>,
    },
    LoadMoreFonts,
    AxisChanged([u8; 4], f32),
    ResetAxes,
    ThumbRendered {
        generation: u64,
        font_id: String,
        result: std::result::Result<(image::Handle, GlyphCoverage), String>,
    },
    DetailRendered {
        generation: u64,
        cache_key: String,
        font_id: String,
        result: std::result::Result<(image::Handle, GlyphCoverage), String>,
    },
    ToggleFavorite(String),
    ToggleActivateFont(String),
    InstallFont(String, InstallScope),
    NewCollectionNameChanged(String),
    CreateCollection,
    ToggleCollectionActive(String),
    ToggleFontInCollection(String, String),
    OpenUrl(String),
    VerifyOnDemand(String),
    OnDemandFinished {
        font_name: String,
        result: std::result::Result<Option<CachedVerifiedHash>, String>,
    },
    AttestationNoteChanged(String),
    SaveAttestation(String, AttestationKind),
    ClearAttestation(String),
    SyncUrlChanged(String),
    SyncCatalogSnapshot,
}

struct FontManagerApp {
    paths: AppPaths,
    store: Store,
    catalog: CatalogIndex,
    fonts: Vec<FontFace>,
    favorites: HashSet<String>,
    collections: Vec<Collection>,
    collection_members: HashMap<String, HashSet<String>>,
    operations: Vec<OperationEntry>,
    verified_hashes: HashMap<String, CachedVerifiedHash>,
    attestations: HashMap<String, UserAttestation>,
    verifying_on_demand: bool,
    attestation_note: String,
    show_tech_details: bool,
    show_attestation_editor: bool,
    pending_danger: Option<PendingDanger>,
    toast: Option<Toast>,

    tab: NavTab,
    search: String,
    sample: String,
    font_size: f32,
    visible_limit: usize,
    license_filter: LicenseFilter,
    coverage_filter: CoverageFilter,
    discover_install_filter: DiscoverInstallFilter,
    discover_cjk_only: bool,
    discover_visible_limit: usize,
    render_backend: RenderBackend,
    dark: bool,
    scanning: bool,
    busy_catalog_op: bool,
    selection_mode: bool,
    selected_font_id: Option<String>,
    checked_fonts: HashSet<String>,
    checked_discover: HashSet<String>,
    selected_axes: Vec<VariationAxisInfo>,
    axis_values: HashMap<[u8; 4], f32>,
    new_collection_name: String,
    sync_url: String,
    status_line: String,

    sample_gen: u64,
    thumb_cache: HashMap<String, (image::Handle, GlyphCoverage)>,
    thumb_order: VecDeque<String>,
    pending_thumbs: HashSet<String>,
    thumb_errors: HashMap<String, String>,

    detail_cache: HashMap<String, (image::Handle, GlyphCoverage)>,
    detail_order: VecDeque<String>,
    pending_details: HashSet<String>,
    coverage_by_font: HashMap<String, GlyphCoverage>,
}

impl FontManagerApp {
    fn new() -> (Self, Task<Message>) {
        let paths = AppPaths::discover();
        let store = Store::open(&paths).expect("open sqlite store");
        let catalog = CatalogIndex::load(&paths).expect("load catalog");
        let fonts = store.load_fonts().unwrap_or_default();
        let favorites = store.favorites().unwrap_or_default();
        let collections = store.collections().unwrap_or_default();
        let collection_members = store.all_collection_memberships().unwrap_or_default();
        let operations = store.recent_operations(50).unwrap_or_default();
        let verified_hashes = store.load_verified_hashes().unwrap_or_default();
        let attestations = store.load_attestations().unwrap_or_default();
        let selected_font_id = fonts.first().map(|f| f.id.clone());
        let needs_initial_scan = fonts.is_empty();

        let mut app = Self {
            paths,
            store,
            catalog,
            fonts,
            favorites,
            collections,
            collection_members,
            operations,
            verified_hashes,
            attestations,
            verifying_on_demand: false,
            attestation_note: String::new(),
            show_tech_details: false,
            show_attestation_editor: false,
            pending_danger: None,
            toast: None,
            tab: NavTab::Local,
            search: String::new(),
            sample: DEFAULT_SAMPLE.into(),
            font_size: 32.0,
            visible_limit: INITIAL_VISIBLE_LIMIT,
            license_filter: LicenseFilter::All,
            coverage_filter: CoverageFilter::All,
            discover_install_filter: DiscoverInstallFilter::All,
            discover_cjk_only: false,
            discover_visible_limit: 40,
            render_backend: if cfg!(windows) {
                RenderBackend::DirectWrite
            } else {
                RenderBackend::Software
            },
            dark: false,
            scanning: false,
            busy_catalog_op: false,
            selection_mode: false,
            selected_font_id,
            checked_fonts: HashSet::new(),
            checked_discover: HashSet::new(),
            selected_axes: Vec::new(),
            axis_values: HashMap::new(),
            new_collection_name: String::new(),
            sync_url: DEFAULT_SYNC_URL.into(),
            status_line: if needs_initial_scan {
                "正在首次扫描本机字体…".into()
            } else {
                "就绪".into()
            },
            sample_gen: 1,
            thumb_cache: HashMap::new(),
            thumb_order: VecDeque::new(),
            pending_thumbs: HashSet::new(),
            thumb_errors: HashMap::new(),
            detail_cache: HashMap::new(),
            detail_order: VecDeque::new(),
            pending_details: HashSet::new(),
            coverage_by_font: HashMap::new(),
        };

        let mut tasks = Vec::new();
        app.reload_selected_axes();
        if needs_initial_scan {
            tasks.push(app.spawn_full_scan("后台扫描完成"));
        } else {
            tasks.push(app.schedule_previews());
        }
        (app, Task::batch(tasks))
    }

    fn reload_selected_axes(&mut self) {
        self.selected_axes.clear();
        self.axis_values.clear();
        if let Some(id) = self.selected_font_id.as_deref()
            && let Some(face) = self.fonts.iter().find(|f| f.id == id)
            && face.is_variable
        {
            let axes = preview::inspect_variation_axes(&face.path, face.face_index);
            for a in &axes {
                self.axis_values.insert(a.tag, a.default);
            }
            self.selected_axes = axes;
        }
    }

    fn current_variations(&self) -> Vec<([u8; 4], f32)> {
        self.selected_axes
            .iter()
            .filter_map(|a| self.axis_values.get(&a.tag).map(|&v| (a.tag, v)))
            .collect()
    }

    fn theme(&self) -> Theme {
        if self.dark {
            Theme::Dark
        } else {
            Theme::Light
        }
    }

    fn spawn_full_scan(&mut self, label: &str) -> Task<Message> {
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

    fn spawn_folder_scan(&mut self, folder: PathBuf) -> Task<Message> {
        self.scanning = true;
        self.status_line = format!("正在后台扫描外部目录 {}…", folder.display());
        let label = format!("已添加外部目录 {}", folder.display());
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    let report = scan_paths(
                        &[(folder, FontOrigin::Folder)],
                        &AtomicBool::new(false),
                    );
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

    fn invalidate_previews(&mut self) {
        self.sample_gen = self.sample_gen.wrapping_add(1);
        self.thumb_cache.clear();
        self.thumb_order.clear();
        self.pending_thumbs.clear();
        self.thumb_errors.clear();
        self.detail_cache.clear();
        self.detail_order.clear();
        self.pending_details.clear();
        self.coverage_by_font.clear();
    }

    fn detail_cache_key(&self, font_id: &str) -> String {
        let var_sig: String = self
            .current_variations()
            .iter()
            .map(|(t, v)| format!("{:?}={:.1}", t, v))
            .collect::<Vec<_>>()
            .join(",");
        format!(
            "{}:{}:{}:{}:{:?}:{}",
            font_id,
            self.sample_gen,
            self.font_size as u32,
            self.dark,
            self.render_backend,
            var_sig
        )
    }

    fn schedule_previews(&mut self) -> Task<Message> {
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
                                &face,
                                &text_copy,
                                size,
                                640,
                                dark,
                                backend,
                                &vars_copy,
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

    fn refresh_from_store(&mut self) {
        self.fonts = self.store.load_fonts().unwrap_or_default();
        self.favorites = self.store.favorites().unwrap_or_default();
        self.collections = self.store.collections().unwrap_or_default();
        self.collection_members = self.store.all_collection_memberships().unwrap_or_default();
        self.operations = self.store.recent_operations(50).unwrap_or_default();
        self.verified_hashes = self.store.load_verified_hashes().unwrap_or_default();
        self.attestations = self.store.load_attestations().unwrap_or_default();
        let valid_ids: HashSet<&str> = self.fonts.iter().map(|f| f.id.as_str()).collect();
        self.checked_fonts.retain(|id| valid_ids.contains(id.as_str()));
        if self
            .selected_font_id
            .as_deref()
            .is_none_or(|id| !valid_ids.contains(id))
        {
            self.selected_font_id = self.fonts.first().map(|f| f.id.clone());
        }
    }

    fn set_toast(&mut self, message: impl Into<String>, undo: Option<(&str, UndoAction)>) {
        let msg = message.into();
        self.status_line = msg.clone();
        self.toast = Some(Toast {
            message: msg,
            undo_label: undo.as_ref().map(|(l, _)| (*l).to_string()),
            undo: undo.map(|(_, a)| a),
        });
    }

    fn verify_face(&self, face: &FontFace) -> VerificationResult {
        self.catalog
            .verify_face_full(face, &self.verified_hashes, &self.attestations)
    }

    fn update(&mut self, msg: Message) -> Task<Message> {
        match msg {
            Message::SwitchTab(tab) => {
                self.tab = tab;
                self.selection_mode = false;
                self.checked_fonts.clear();
                self.checked_discover.clear();
                return self.schedule_previews();
            }
            Message::SearchChanged(s) => {
                self.search = s;
                self.visible_limit = INITIAL_VISIBLE_LIMIT;
                self.discover_visible_limit = 40;
                return self.schedule_previews();
            }
            Message::SampleChanged(s) => {
                self.sample = s;
                self.invalidate_previews();
                return self.schedule_previews();
            }
            Message::FontSizeChanged(sz) => {
                self.font_size = sz;
                self.detail_cache.clear();
                self.detail_order.clear();
                self.pending_details.clear();
                return self.schedule_previews();
            }
            Message::LicenseFilterChanged(f) => {
                self.license_filter = f;
                return self.schedule_previews();
            }
            Message::CoverageFilterChanged(c) => {
                self.coverage_filter = c;
                return self.schedule_previews();
            }
            Message::DiscoverInstallFilterChanged(f) => {
                self.discover_install_filter = f;
                self.discover_visible_limit = 40;
            }
            Message::ToggleDiscoverCjkOnly => {
                self.discover_cjk_only = !self.discover_cjk_only;
                self.discover_visible_limit = 40;
            }
            Message::ToggleSelectionMode => {
                self.selection_mode = !self.selection_mode;
                self.pending_danger = None;
                if !self.selection_mode {
                    self.checked_fonts.clear();
                    self.checked_discover.clear();
                }
            }
            Message::ToggleTechDetails => {
                self.show_tech_details = !self.show_tech_details;
            }
            Message::ToggleAttestationEditor => {
                self.show_attestation_editor = !self.show_attestation_editor;
            }
            Message::RequestDanger(danger) => {
                self.pending_danger = Some(danger);
            }
            Message::CancelDanger => {
                self.pending_danger = None;
            }
            Message::DismissToast => {
                self.toast = None;
            }
            Message::ConfirmDanger => {
                let Some(danger) = self.pending_danger.take() else {
                    return Task::none();
                };
                match danger {
                    PendingDanger::Uninstall {
                        font_id,
                        font_name,
                        scope,
                    } => return self.spawn_uninstall_single(font_id, font_name, scope),
                    PendingDanger::BatchUninstall { .. } => return self.spawn_batch_uninstall(),
                    PendingDanger::Repair { font_id, .. } => return self.spawn_repair_face(font_id),
                }
            }
            Message::RunUndo(action) => {
                self.toast = None;
                match action {
                    UndoAction::ToggleFavorite(id) => return self.update(Message::ToggleFavorite(id)),
                    UndoAction::ToggleActivate(id) => {
                        return self.update(Message::ToggleActivateFont(id));
                    }
                    UndoAction::ToggleCollectionMember(col, fid) => {
                        return self.update(Message::ToggleFontInCollection(col, fid));
                    }
                    UndoAction::RestoreBackup {
                        backup_source,
                        original_target,
                        scope,
                    } => {
                        return self.spawn_restore_backup(backup_source, original_target, scope);
                    }
                }
            }
            Message::RestoreOperation {
                backup_source,
                original_target,
                scope,
            } => {
                return self.spawn_restore_backup(backup_source, original_target, scope);
            }
            Message::ToggleCheckDiscover(fid) => {
                if !self.checked_discover.remove(&fid) {
                    self.checked_discover.insert(fid);
                }
            }
            Message::SelectAllDiscoverVisible => {
                let ids: Vec<String> = self
                    .filtered_discover_families()
                    .into_iter()
                    .take(self.discover_visible_limit)
                    .map(|(fam, _)| fam.id.clone())
                    .collect();
                for id in ids {
                    self.checked_discover.insert(id);
                }
            }
            Message::ClearDiscoverSelection => {
                self.checked_discover.clear();
            }
            Message::LoadMoreDiscover => {
                self.discover_visible_limit += 40;
            }
            Message::BatchDiscoverInstall => {
                if self.busy_catalog_op || self.checked_discover.is_empty() {
                    return Task::none();
                }
                let family_ids: Vec<String> = self.checked_discover.iter().cloned().collect();
                self.busy_catalog_op = true;
                self.status_line = format!("正在批量下载并安装 {} 个官方家族…", family_ids.len());
                let paths = self.paths.clone();
                return Task::perform(
                    async move {
                        let res = tokio::task::spawn_blocking(move || -> Result<String> {
                            let idx = CatalogIndex::load(&paths)?;
                            let store = Store::open(&paths)?;
                            let (mut ok_files, mut skipped_fams) = (0usize, 0usize);
                            for fid in &family_ids {
                                match idx.download_family_files(&paths, fid, 6) {
                                    Ok((fam, files)) => {
                                        for (downloaded_path, sha256) in files {
                                            let _ = store.save_verified_hash(&CachedVerifiedHash {
                                                sha256,
                                                family_id: fam.id.clone(),
                                                family_name: fam.name.clone(),
                                                license_kind: fam.license_kind,
                                                source_url: fam.source_url.clone(),
                                                license_url: fam.license_url.clone(),
                                                verified_at: Utc::now().format("%Y-%m-%d").to_string(),
                                            });
                                            if let Ok(op) = fm_platform::execute_op(
                                                &paths,
                                                PlatformOp::Install {
                                                    source: downloaded_path,
                                                    scope: InstallScope::User,
                                                },
                                            ) {
                                                let _ = store.record_operation(&OperationEntry {
                                                    id: op.id,
                                                    created_at: op.created_at,
                                                    kind: op.kind,
                                                    scope: op.scope,
                                                    status: op.status,
                                                    path: op.path.clone(),
                                                    backup_path: op.backup_path,
                                                    message: op.message,
                                                });
                                                if let Some(ext) =
                                                    op.path.extension().and_then(|s| s.to_str())
                                                    && let Ok(new_faces) =
                                                        fm_core::scan::scan_single_file(
                                                            &op.path,
                                                            ext,
                                                            FontOrigin::UserInstalled,
                                                        )
                                                {
                                                    let _ = store.upsert_fonts(&new_faces);
                                                }
                                                ok_files += 1;
                                            }
                                        }
                                    }
                                    Err(_) => skipped_fams += 1,
                                }
                            }
                            Ok(format!(
                                "批量发现安装完成：成功安装 {ok_files} 个文件，跳过/无直链 {skipped_fams} 个家族"
                            ))
                        })
                        .await;
                        match res {
                            Ok(Ok(msg)) => (true, msg),
                            Ok(Err(err)) => (false, format!("批量发现安装失败：{err:#}")),
                            Err(err) => (false, format!("后台线程异常：{err}")),
                        }
                    },
                    |(ok, message)| Message::AsyncCatalogOpFinished {
                        ok,
                        message,
                        undo: None,
                    },
                );
            }
            Message::BatchDiscoverRepair => {
                if self.busy_catalog_op || self.checked_discover.is_empty() {
                    return Task::none();
                }
                let family_ids: Vec<String> = self.checked_discover.iter().cloned().collect();
                let local_fonts = self.fonts.clone();
                self.busy_catalog_op = true;
                self.status_line = format!("正在批量覆盖修复 {} 个家族的异版字体…", family_ids.len());
                let paths = self.paths.clone();
                return Task::perform(
                    async move {
                        let res = tokio::task::spawn_blocking(move || -> Result<String> {
                            let idx = CatalogIndex::load(&paths)?;
                            let store = Store::open(&paths)?;
                            let (mut repaired, mut skipped) = (0usize, 0usize);
                            for fid in &family_ids {
                                let Some(fam) =
                                    idx.snapshot.families.iter().find(|f| &f.id == fid)
                                else {
                                    skipped += 1;
                                    continue;
                                };
                                let names: Vec<String> = std::iter::once(fam.name.to_lowercase())
                                    .chain(fam.aliases.iter().map(|a| a.to_lowercase()))
                                    .collect();
                                let Some(face) = local_fonts.iter().find(|lf| {
                                    matches!(
                                        lf.origin,
                                        FontOrigin::UserInstalled | FontOrigin::SystemInstalled
                                    ) && names.contains(&lf.family.to_lowercase())
                                }) else {
                                    skipped += 1;
                                    continue;
                                };
                                let scope = if face.origin == FontOrigin::SystemInstalled {
                                    InstallScope::Global
                                } else {
                                    InstallScope::User
                                };
                                match idx.download_matching_official_file(&paths, face).and_then(
                                    |(fam, new_source, sha256)| {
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
                                            family_name: fam.name,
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
                                            message: op.message,
                                        });
                                        if let Some(ext) =
                                            op.path.extension().and_then(|s| s.to_str())
                                            && let Ok(new_faces) = fm_core::scan::scan_single_file(
                                                &op.path,
                                                ext,
                                                face.origin,
                                            )
                                        {
                                            let _ = store.upsert_fonts(&new_faces);
                                        }
                                        Ok(())
                                    },
                                ) {
                                    Ok(()) => repaired += 1,
                                    Err(_) => skipped += 1,
                                }
                            }
                            Ok(format!(
                                "批量覆盖修复完成（已自动备份）：成功 {repaired} 个，跳过/无直链 {skipped} 个"
                            ))
                        })
                        .await;
                        match res {
                            Ok(Ok(msg)) => (true, msg),
                            Ok(Err(err)) => (false, format!("批量覆盖修复失败：{err:#}")),
                            Err(err) => (false, format!("后台线程异常：{err}")),
                        }
                    },
                    |(ok, message)| Message::AsyncCatalogOpFinished {
                        ok,
                        message,
                        undo: None,
                    },
                );
            }
            Message::ToggleDark => {
                self.dark = !self.dark;
                self.invalidate_previews();
                return self.schedule_previews();
            }
            Message::AxisChanged(tag, val) => {
                self.axis_values.insert(tag, val);
                return self.schedule_previews();
            }
            Message::ResetAxes => {
                for a in &self.selected_axes {
                    self.axis_values.insert(a.tag, a.default);
                }
                return self.schedule_previews();
            }
            Message::Rescan => {
                return self.spawn_full_scan("重新扫描完成");
            }
            Message::AddFolder => {
                if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                    let _ = self.store.add_folder(&folder);
                    return self.spawn_folder_scan(folder);
                }
            }
            Message::ScanFinished(output) => {
                self.scanning = false;
                let _ = self.store.upsert_fonts(&output.faces);
                let _ = self.store.prune_missing_files();
                self.refresh_from_store();
                self.reload_selected_axes();
                self.status_line = format!(
                    "{}：{} 个字体面，{} 条异常（O(1) 离线核验已就绪）",
                    output.label,
                    output.faces.len(),
                    output.issues
                );
                return self.schedule_previews();
            }
            Message::SelectFont(id) => {
                self.selected_font_id = Some(id.clone());
                self.reload_selected_axes();
                self.attestation_note = self
                    .fonts
                    .iter()
                    .find(|f| f.id == id)
                    .and_then(|f| self.attestations.get(&f.sha256.to_ascii_lowercase()))
                    .map(|a| a.note.clone())
                    .unwrap_or_default();
                return self.schedule_previews();
            }
            Message::ToggleCheckFont(id) => {
                if !self.checked_fonts.remove(&id) {
                    self.checked_fonts.insert(id);
                }
            }
            Message::SelectAllVisible => {
                let ids: Vec<String> = self
                    .filtered_fonts()
                    .into_iter()
                    .take(self.visible_limit)
                    .map(|f| f.id.clone())
                    .collect();
                for id in ids {
                    self.checked_fonts.insert(id);
                }
            }
            Message::ClearSelection => {
                self.checked_fonts.clear();
            }
            Message::BatchActivate(enable) => {
                let selected: Vec<FontFace> = self
                    .fonts
                    .iter()
                    .filter(|f| self.checked_fonts.contains(&f.id))
                    .cloned()
                    .collect();
                let mut seen_paths = HashSet::new();
                let (mut ok_cnt, mut err_cnt) = (0usize, 0usize);
                for face in selected {
                    if !seen_paths.insert(face.path.clone()) {
                        continue;
                    }
                    let res = if enable {
                        fm_platform::activate_font(&face.path)
                    } else {
                        fm_platform::deactivate_font(&face.path).map(|_| ())
                    };
                    if res.is_ok() {
                        let _ = self.store.set_font_activated(&face.path, enable);
                        ok_cnt += 1;
                    } else {
                        err_cnt += 1;
                    }
                }
                self.refresh_from_store();
                self.status_line = format!(
                    "批量{}完成：成功 {ok_cnt} 个文件，失败 {err_cnt} 个",
                    if enable { "动态激活" } else { "动态停用" }
                );
            }
            Message::BatchInstallUser => {
                let selected: Vec<FontFace> = self
                    .fonts
                    .iter()
                    .filter(|f| {
                        self.checked_fonts.contains(&f.id)
                            && matches!(f.origin, FontOrigin::Folder | FontOrigin::Downloaded)
                    })
                    .cloned()
                    .collect();
                let mut seen_paths = HashSet::new();
                let (mut ok_cnt, mut err_cnt) = (0usize, 0usize);
                for face in selected {
                    if !seen_paths.insert(face.path.clone()) {
                        continue;
                    }
                    match fm_platform::execute_op(
                        &self.paths,
                        PlatformOp::Install {
                            source: face.path.clone(),
                            scope: InstallScope::User,
                        },
                    ) {
                        Ok(op) => {
                            let _ = self.store.record_operation(&OperationEntry {
                                id: op.id,
                                created_at: op.created_at,
                                kind: op.kind,
                                scope: op.scope,
                                status: op.status,
                                path: op.path.clone(),
                                backup_path: op.backup_path,
                                message: op.message,
                            });
                            if let Some(ext) = op.path.extension().and_then(|s| s.to_str())
                                && let Ok(new_faces) = fm_core::scan::scan_single_file(
                                    &op.path,
                                    ext,
                                    FontOrigin::UserInstalled,
                                )
                            {
                                let _ = self.store.upsert_fonts(&new_faces);
                            }
                            ok_cnt += 1;
                        }
                        Err(_) => err_cnt += 1,
                    }
                }
                self.checked_fonts.clear();
                self.refresh_from_store();
                self.set_toast(
                    format!("批量安装完成：成功 {ok_cnt} 个文件，跳过 {err_cnt} 个"),
                    None,
                );
                return self.schedule_previews();
            }
            Message::DiscoverInstallFamily(family_id) => {
                if self.busy_catalog_op {
                    return Task::none();
                }
                self.busy_catalog_op = true;
                self.status_line = format!("正在下载并安装官方字体家族 {family_id}…");
                let paths = self.paths.clone();
                return Task::perform(
                    async move {
                        let res = tokio::task::spawn_blocking(move || -> Result<String> {
                            let idx = CatalogIndex::load(&paths)?;
                            let store = Store::open(&paths)?;
                            let (fam, files) = idx.download_family_files(&paths, &family_id, 6)?;
                            let (mut installed, mut skipped) = (0usize, 0usize);
                            for (downloaded_path, sha256) in files {
                                let _ = store.save_verified_hash(&CachedVerifiedHash {
                                    sha256,
                                    family_id: fam.id.clone(),
                                    family_name: fam.name.clone(),
                                    license_kind: fam.license_kind,
                                    source_url: fam.source_url.clone(),
                                    license_url: fam.license_url.clone(),
                                    verified_at: Utc::now().format("%Y-%m-%d").to_string(),
                                });
                                match fm_platform::execute_op(
                                    &paths,
                                    PlatformOp::Install {
                                        source: downloaded_path.clone(),
                                        scope: InstallScope::User,
                                    },
                                ) {
                                    Ok(op) => {
                                        let _ = store.record_operation(&OperationEntry {
                                            id: op.id,
                                            created_at: op.created_at,
                                            kind: op.kind,
                                            scope: op.scope,
                                            status: op.status,
                                            path: op.path.clone(),
                                            backup_path: op.backup_path,
                                            message: op.message,
                                        });
                                        if let Some(ext) =
                                            op.path.extension().and_then(|s| s.to_str())
                                            && let Ok(new_faces) = fm_core::scan::scan_single_file(
                                                &op.path,
                                                ext,
                                                FontOrigin::UserInstalled,
                                            )
                                        {
                                            let _ = store.upsert_fonts(&new_faces);
                                        }
                                        installed += 1;
                                    }
                                    Err(_) => skipped += 1,
                                }
                            }
                            Ok(format!(
                                "已安装「{}」：成功 {} 个文件，跳过 {} 个",
                                fam.name, installed, skipped
                            ))
                        })
                        .await;
                        match res {
                            Ok(Ok(msg)) => (true, msg),
                            Ok(Err(err)) => (false, format!("下载/安装失败：{err:#}")),
                            Err(err) => (false, format!("后台安装线程异常：{err}")),
                        }
                    },
                    |(ok, message)| Message::AsyncCatalogOpFinished {
                        ok,
                        message,
                        undo: None,
                    },
                );
            }
            Message::DiscoverRepairFamily(family_id) => {
                if let Some(fam) = self
                    .catalog
                    .snapshot
                    .families
                    .iter()
                    .find(|f| f.id == family_id)
                {
                    let target_names: Vec<String> = std::iter::once(fam.name.to_lowercase())
                        .chain(fam.aliases.iter().map(|a| a.to_lowercase()))
                        .collect();
                    if let Some(local_face) = self.fonts.iter().find(|lf| {
                        matches!(
                            lf.origin,
                            FontOrigin::UserInstalled | FontOrigin::SystemInstalled
                        ) && target_names.contains(&lf.family.to_lowercase())
                    }) {
                        self.pending_danger = Some(PendingDanger::Repair {
                            font_id: local_face.id.clone(),
                            font_name: local_face.full_name.clone(),
                        });
                    } else {
                        self.set_toast(
                            "未找到该家族的已安装文件（若在外部目录，请直接下载安装）",
                            None,
                        );
                    }
                }
            }
            Message::AsyncCatalogOpFinished { ok, message, undo } => {
                self.busy_catalog_op = false;
                if ok {
                    self.checked_discover.clear();
                    self.checked_fonts.clear();
                    self.refresh_from_store();
                    self.reload_selected_axes();
                    self.invalidate_previews();
                    let undo_pair = undo.as_ref().map(|(l, a)| (l.as_str(), a.clone()));
                    self.set_toast(message, undo_pair);
                    return self.schedule_previews();
                } else {
                    self.set_toast(message, None);
                }
            }
            Message::LoadMoreFonts => {
                self.visible_limit += INITIAL_VISIBLE_LIMIT;
                return self.schedule_previews();
            }
            Message::ThumbRendered {
                generation,
                font_id,
                result,
            } => {
                self.pending_thumbs.remove(&font_id);
                if generation != self.sample_gen {
                    return Task::none();
                }
                match result {
                    Ok((handle, coverage)) => {
                        self.coverage_by_font
                            .insert(font_id.clone(), coverage.clone());
                        if self.thumb_cache.len() >= MAX_THUMB_CACHE
                            && let Some(evict) = self.thumb_order.pop_front()
                        {
                            self.thumb_cache.remove(&evict);
                        }
                        self.thumb_cache.insert(font_id.clone(), (handle, coverage));
                        self.thumb_order.push_back(font_id);
                    }
                    Err(err) => {
                        self.thumb_errors.insert(font_id, err);
                    }
                }
            }
            Message::DetailRendered {
                generation,
                cache_key,
                font_id,
                result,
            } => {
                self.pending_details.remove(&cache_key);
                if generation != self.sample_gen {
                    return Task::none();
                }
                if let Ok((handle, coverage)) = result {
                    self.coverage_by_font.insert(font_id, coverage.clone());
                    if self.detail_cache.len() >= MAX_DETAIL_CACHE
                        && let Some(evict) = self.detail_order.pop_front()
                    {
                        self.detail_cache.remove(&evict);
                    }
                    self.detail_cache
                        .insert(cache_key.clone(), (handle, coverage));
                    self.detail_order.push_back(cache_key);
                }
            }
            Message::ToggleFavorite(id) => {
                if let Ok(fav) = self.store.toggle_favorite(&id) {
                    let name = self
                        .fonts
                        .iter()
                        .find(|f| f.id == id)
                        .map(|f| f.full_name.clone())
                        .unwrap_or_default();
                    self.refresh_from_store();
                    self.set_toast(
                        if fav {
                            format!("已收藏「{name}」")
                        } else {
                            format!("已取消收藏「{name}」")
                        },
                        Some(("撤销", UndoAction::ToggleFavorite(id))),
                    );
                }
            }
            Message::ToggleActivateFont(id) => {
                if let Some(face) = self.fonts.iter().find(|f| f.id == id).cloned() {
                    let res = if face.activated {
                        fm_platform::deactivate_font(&face.path).map(|_| false)
                    } else {
                        fm_platform::activate_font(&face.path).map(|_| true)
                    };
                    match res {
                        Ok(now_active) => {
                            let _ = self.store.set_font_activated(&face.path, now_active);
                            self.refresh_from_store();
                            self.set_toast(
                                if now_active {
                                    format!("已临时激活「{}」（不装入系统）", face.full_name)
                                } else {
                                    format!("已停用「{}」", face.full_name)
                                },
                                Some(("撤销", UndoAction::ToggleActivate(id))),
                            );
                        }
                        Err(err) => self.set_toast(format!("激活/停用失败：{err:#}"), None),
                    }
                }
            }
            Message::InstallFont(id, scope) => {
                if self.busy_catalog_op {
                    return Task::none();
                }
                if let Some(face) = self.fonts.iter().find(|f| f.id == id).cloned() {
                    self.busy_catalog_op = true;
                    self.status_line = format!("正在安装「{}」…", face.full_name);
                    let paths = self.paths.clone();
                    return Task::perform(
                        async move {
                            let res = tokio::task::spawn_blocking(move || -> Result<String> {
                                let store = Store::open(&paths)?;
                                let op = fm_platform::execute_op(
                                    &paths,
                                    PlatformOp::Install {
                                        source: face.path.clone(),
                                        scope,
                                    },
                                )?;
                                let new_origin = match scope {
                                    InstallScope::User => FontOrigin::UserInstalled,
                                    InstallScope::Global => FontOrigin::SystemInstalled,
                                };
                                if let Some(ext) = op.path.extension().and_then(|s| s.to_str())
                                    && let Ok(new_faces) =
                                        fm_core::scan::scan_single_file(&op.path, ext, new_origin)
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
                                Ok(Err(err)) => (false, format!("安装失败：{err:#}")),
                                Err(err) => (false, format!("安装线程异常：{err}")),
                            }
                        },
                        |(ok, message)| Message::AsyncCatalogOpFinished {
                            ok,
                            message,
                            undo: None,
                        },
                    );
                }
            }
            Message::NewCollectionNameChanged(name) => self.new_collection_name = name,
            Message::CreateCollection => {
                let _ = self.store.create_collection(&self.new_collection_name);
                self.new_collection_name.clear();
                self.refresh_from_store();
            }
            Message::ToggleCollectionActive(name) => {
                if let Some(col) = self.collections.iter().find(|c| c.name == name).cloned() {
                    let target_active = !col.active;
                    if let Ok(members) = self.store.collection_members(&name) {
                        let mut count = 0usize;
                        for face in &self.fonts {
                            if members.contains(&face.id) {
                                let ok = if target_active {
                                    fm_platform::activate_font(&face.path).is_ok()
                                } else {
                                    fm_platform::deactivate_font(&face.path).is_ok()
                                };
                                if ok {
                                    let _ =
                                        self.store.set_font_activated(&face.path, target_active);
                                    count += 1;
                                }
                            }
                        }
                        let _ = self.store.set_collection_active(&name, target_active);
                        self.refresh_from_store();
                        self.status_line = format!(
                            "激活集「{name}」已{}（处理 {count} 个字体）",
                            if target_active {
                                "一键激活"
                            } else {
                                "一键停用"
                            }
                        );
                    }
                }
            }
            Message::ToggleFontInCollection(col_name, font_id) => {
                if let Ok(added) = self.store.toggle_collection_member(&col_name, &font_id) {
                    self.refresh_from_store();
                    self.set_toast(
                        if added {
                            format!("已加入激活集「{col_name}」")
                        } else {
                            format!("已从激活集「{col_name}」移出")
                        },
                        Some(("撤销", UndoAction::ToggleCollectionMember(col_name, font_id))),
                    );
                }
            }
            Message::OpenUrl(url) => {
                let _ = open::that(url);
            }
            Message::VerifyOnDemand(font_id) => {
                if self.verifying_on_demand {
                    return Task::none();
                }
                if let Some(face) = self.fonts.iter().find(|f| f.id == font_id).cloned() {
                    self.verifying_on_demand = true;
                    let font_name = face.full_name.clone();
                    self.status_line = format!("正在按需流式比对官方固定修订 SHA-256：{font_name}…");
                    let paths = self.paths.clone();
                    return Task::perform(
                        async move {
                            let res = tokio::task::spawn_blocking(move || {
                                let idx = CatalogIndex::load(&paths)?;
                                idx.verify_on_demand(&face)
                            })
                            .await
                            .map_err(|e| format!("核验线程异常: {e}"))
                            .and_then(|r| r.map_err(|e| format!("{e:#}")));
                            (font_name, res)
                        },
                        |(font_name, result)| Message::OnDemandFinished { font_name, result },
                    );
                }
            }
            Message::OnDemandFinished { font_name, result } => {
                self.verifying_on_demand = false;
                match result {
                    Ok(Some(rec)) => {
                        let _ = self.store.save_verified_hash(&rec);
                        self.refresh_from_store();
                        self.status_line = format!(
                            "按需核验通过！{font_name} SHA-256 与官方原件完全一致，已永久缓存至本地。"
                        );
                    }
                    Ok(None) => {
                        self.status_line = format!(
                            "按需核验未匹配：{font_name} 与当前固定修订的官方字节不同（可能为旧版或修改版）。"
                        );
                    }
                    Err(err) => {
                        self.status_line = format!("按需核验失败：{err}");
                    }
                }
            }
            Message::AttestationNoteChanged(note) => self.attestation_note = note,
            Message::SaveAttestation(sha256, kind) => {
                let att = UserAttestation {
                    sha256: sha256.to_ascii_lowercase(),
                    kind,
                    note: self.attestation_note.trim().to_string(),
                    updated_at: Utc::now().format("%Y-%m-%d").to_string(),
                };
                if let Err(err) = self.store.save_attestation(&att) {
                    self.set_toast(format!("保存授权登记失败：{err:#}"), None);
                } else {
                    self.show_attestation_editor = false;
                    self.refresh_from_store();
                    self.set_toast(format!("已登记授权状态：{}", kind.label()), None);
                }
            }
            Message::ClearAttestation(sha256) => {
                if let Err(err) = self.store.delete_attestation(&sha256) {
                    self.set_toast(format!("清除授权登记失败：{err:#}"), None);
                } else {
                    self.attestation_note.clear();
                    self.show_attestation_editor = false;
                    self.refresh_from_store();
                    self.set_toast("已清除人工登记，恢复自动识别", None);
                }
            }
            Message::SyncUrlChanged(url) => self.sync_url = url,
            Message::SyncCatalogSnapshot => {
                if self.busy_catalog_op {
                    return Task::none();
                }
                self.busy_catalog_op = true;
                self.status_line = "正在后台同步最新字体目录…".into();
                let paths = self.paths.clone();
                let url = self.sync_url.clone();
                return Task::perform(
                    async move {
                        let res = tokio::task::spawn_blocking(move || -> Result<String> {
                            let idx = CatalogIndex::sync_from_url(&paths, &url)?;
                            Ok(format!(
                                "目录同步成功：共 {} 个家族（含 {} 条离线指纹）",
                                idx.snapshot.families.len(),
                                idx.verified_fingerprint_count()
                            ))
                        })
                        .await;
                        match res {
                            Ok(Ok(msg)) => (true, msg),
                            Ok(Err(err)) => (false, format!("目录同步失败：{err:#}")),
                            Err(err) => (false, format!("同步线程异常：{err}")),
                        }
                    },
                    |(ok, message)| Message::AsyncCatalogOpFinished {
                        ok,
                        message,
                        undo: None,
                    },
                );
            }
        }
        Task::none()
    }

    fn spawn_uninstall_single(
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

    fn spawn_batch_uninstall(&mut self) -> Task<Message> {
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

    fn spawn_repair_face(&mut self, font_id: String) -> Task<Message> {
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
                    Ok(format!("已替换为官方原版「{}」（旧版已自动备份）", fam.name))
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

    fn spawn_restore_backup(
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

    fn filtered_fonts(&self) -> Vec<&FontFace> {
        let q = self.search.trim().to_lowercase();
        self.fonts
            .iter()
            .filter(|f| {
                if self.tab == NavTab::Favorites && !self.favorites.contains(&f.id) {
                    return false;
                }
                if !q.is_empty()
                    && !f.family.to_lowercase().contains(&q)
                    && !f.full_name.to_lowercase().contains(&q)
                    && !f.manufacturer.to_lowercase().contains(&q)
                {
                    return false;
                }
                let v = self.verify_face(f);
                let lic_ok = match self.license_filter {
                    LicenseFilter::All => true,
                    LicenseFilter::CommercialOk => matches!(
                        v.status,
                        VerifyStatus::VerifiedOfficial | VerifyStatus::ReferenceMatch
                    ) || matches!(
                        v.status,
                        VerifyStatus::UserAttested(k) if k.is_commercial_ok()
                    ),
                    LicenseFilter::VerifiedOnly => matches!(
                        v.status,
                        VerifyStatus::VerifiedOfficial | VerifyStatus::UserAttested(_)
                    ),
                    LicenseFilter::CommercialSystem => v.status == VerifyStatus::CommercialSystem,
                    LicenseFilter::UnknownOnly => matches!(
                        v.status,
                        VerifyStatus::Unknown | VerifyStatus::EmbeddedOpenHint
                    ),
                };
                if !lic_ok {
                    return false;
                }
                match self.coverage_filter {
                    CoverageFilter::All => true,
                    CoverageFilter::Complete => self
                        .coverage_by_font
                        .get(&f.id)
                        .is_some_and(GlyphCoverage::is_complete),
                    CoverageFilter::MissingCjk => self
                        .coverage_by_font
                        .get(&f.id)
                        .is_some_and(|c| !c.missing_cjk.is_empty()),
                }
            })
            .collect()
    }

    fn filtered_discover_families(&self) -> Vec<(&fm_core::CatalogFamily, InstallRelation)> {
        let q = self.search.trim().to_lowercase();
        self.catalog
            .snapshot
            .families
            .iter()
            .filter_map(|fam| {
                if self.discover_cjk_only && !fam.is_cjk {
                    return None;
                }
                if !q.is_empty()
                    && !fam.name.to_lowercase().contains(&q)
                    && !fam.provider.to_lowercase().contains(&q)
                    && !fam.aliases.iter().any(|a| a.to_lowercase().contains(&q))
                {
                    return None;
                }
                let rel = self.catalog.install_relation(fam, &self.fonts);
                let rel_ok = match self.discover_install_filter {
                    DiscoverInstallFilter::All => true,
                    DiscoverInstallFilter::Installed => matches!(
                        rel,
                        InstallRelation::ExactInstalled | InstallRelation::OtherVersionInstalled
                    ),
                    DiscoverInstallFilter::OtherVersion => {
                        rel == InstallRelation::OtherVersionInstalled
                    }
                    DiscoverInstallFilter::NotInstalled => rel == InstallRelation::NotInstalled,
                };
                rel_ok.then_some((fam, rel))
            })
            .collect()
    }

    fn view(&self) -> Element<'_, Message> {
        let dark = self.dark;
        let p = theme::palette(dark);

        let rescan_btn = if self.scanning {
            button(text("扫描中…").size(13))
                .padding([8, 12])
                .width(Length::Fill)
                .style(theme::secondary_button_style(dark))
        } else {
            button(text("重新扫描").size(13))
                .on_press(Message::Rescan)
                .padding([8, 12])
                .width(Length::Fill)
                .style(theme::secondary_button_style(dark))
        };

        let sidebar = container(
            column![
                row![
                    text("字集").size(22).color(p.text),
                    theme::pill("v2.0", theme::BadgeTone::Accent, dark),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
                text("原生字体工作空间").size(12).color(p.muted),
                rule::horizontal(1),
                nav_btn(
                    "本机字体",
                    Some(self.fonts.len()),
                    NavTab::Local,
                    self.tab,
                    dark
                ),
                nav_btn(
                    "发现字库",
                    Some(self.catalog.snapshot.families.len()),
                    NavTab::Discover,
                    self.tab,
                    dark
                ),
                nav_btn(
                    "激活集",
                    Some(self.collections.len()),
                    NavTab::Collections,
                    self.tab,
                    dark
                ),
                nav_btn(
                    "我的收藏",
                    Some(self.favorites.len()),
                    NavTab::Favorites,
                    self.tab,
                    dark
                ),
                nav_btn("操作记录", None, NavTab::History, self.tab, dark),
                nav_btn("设置与同步", None, NavTab::Settings, self.tab, dark),
                container(text("")).height(Length::Fill),
                rule::horizontal(1),
                button(text("+ 添加外部目录").size(13))
                    .on_press(Message::AddFolder)
                    .padding([8, 12])
                    .width(Length::Fill)
                    .style(theme::primary_button_style(dark)),
                rescan_btn,
                button(if dark { "切换浅色主题" } else { "切换深色主题" })
                    .on_press(Message::ToggleDark)
                    .padding([8, 12])
                    .width(Length::Fill)
                    .style(theme::secondary_button_style(dark)),
            ]
            .spacing(8)
            .padding(14),
        )
        .width(216)
        .height(Length::Fill)
        .style(theme::sidebar_style(dark));

        let mut main_col = column![].width(Length::Fill).height(Length::Fill);

        // Context-aware top bar: only show controls relevant to the active tab
        match self.tab {
            NavTab::Local | NavTab::Favorites => {
                let top_bar = container(
                    row![
                        text_input("搜索字体家族、样式或厂商…", &self.search)
                            .on_input(Message::SearchChanged)
                            .padding([8, 12])
                            .width(Length::FillPortion(2))
                            .style(theme::input_style(dark)),
                        text_input("输入实时试字文案…", &self.sample)
                            .on_input(Message::SampleChanged)
                            .padding([8, 12])
                            .width(Length::FillPortion(3))
                            .style(theme::input_style(dark)),
                        row![
                            text(format!("{}px", self.font_size as u32))
                                .size(12)
                                .color(p.muted)
                                .width(36),
                            slider(16.0..=72.0, self.font_size, Message::FontSizeChanged)
                                .width(110),
                        ]
                        .spacing(6)
                        .align_y(Alignment::Center),
                    ]
                    .spacing(12)
                    .align_y(Alignment::Center)
                    .padding([10, 16]),
                )
                .width(Length::Fill)
                .style(theme::topbar_style(dark));
                main_col = main_col.push(top_bar);
            }
            NavTab::Discover => {
                let top_bar = container(
                    row![
                        text_input("搜索发现字库（支持中英文名或厂商）…", &self.search)
                            .on_input(Message::SearchChanged)
                            .padding([8, 12])
                            .width(Length::Fill)
                            .style(theme::input_style(dark)),
                    ]
                    .align_y(Alignment::Center)
                    .padding([10, 16]),
                )
                .width(Length::Fill)
                .style(theme::topbar_style(dark));
                main_col = main_col.push(top_bar);
            }
            NavTab::Collections | NavTab::History | NavTab::Settings => {}
        }

        // Non-blocking inline confirmation banner for destructive / overwrite actions
        if let Some(danger) = &self.pending_danger {
            let (prompt, confirm_label) = match danger {
                PendingDanger::Uninstall { font_name, .. } => (
                    format!("确认卸载「{font_name}」？系统将自动备份，可随时一键恢复。"),
                    "确认卸载",
                ),
                PendingDanger::BatchUninstall { count } => (
                    format!("确认批量卸载已选的 {count} 个字体？均会自动备份，可在操作记录中恢复。"),
                    "确认批量卸载",
                ),
                PendingDanger::Repair { font_name, .. } => (
                    format!("确认用官方原版替换「{font_name}」？旧版文件将自动备份。"),
                    "确认替换",
                ),
            };
            let confirm_bar = container(
                row![
                    text(prompt).size(13).color(p.danger).width(Length::Fill),
                    button(text(confirm_label).size(12))
                        .padding([6, 12])
                        .style(theme::danger_button_style(dark))
                        .on_press(Message::ConfirmDanger),
                    button(text("取消").size(12))
                        .padding([6, 12])
                        .style(theme::secondary_button_style(dark))
                        .on_press(Message::CancelDanger),
                ]
                .spacing(8)
                .align_y(Alignment::Center)
                .padding([8, 16]),
            )
            .width(Length::Fill)
            .style(theme::recessed_style(dark));
            main_col = main_col.push(confirm_bar);
        }

        // Non-blocking feedback toast with one-click Undo / Restore
        if let Some(toast) = &self.toast {
            let mut toast_row = row![text(&toast.message).size(12).color(p.text).width(Length::Fill)]
                .spacing(8)
                .align_y(Alignment::Center)
                .padding([7, 16]);
            if let (Some(label), Some(action)) = (&toast.undo_label, &toast.undo) {
                toast_row = toast_row.push(
                    button(text(label.clone()).size(12))
                        .padding([4, 10])
                        .style(theme::primary_button_style(dark))
                        .on_press(Message::RunUndo(action.clone())),
                );
            }
            toast_row = toast_row.push(
                button(text("×").size(12))
                    .padding([3, 8])
                    .style(theme::secondary_button_style(dark))
                    .on_press(Message::DismissToast),
            );
            main_col = main_col.push(
                container(toast_row)
                    .width(Length::Fill)
                    .style(theme::recessed_style(dark)),
            );
        }

        let body: Element<'_, Message> = match self.tab {
            NavTab::Local | NavTab::Favorites => self.view_local_workspace(),
            NavTab::Discover => self.view_discover(),
            NavTab::Collections => self.view_collections(),
            NavTab::History => self.view_history(),
            NavTab::Settings => self.view_settings(),
        };

        let status_bar = container(
            row![
                text(&self.status_line).size(12).color(p.text),
                container(text("")).width(Length::Fill),
                text(format!("共 {} 款字体", self.fonts.len()))
                    .size(11)
                    .color(p.muted),
            ]
            .spacing(10)
            .align_y(Alignment::Center)
            .padding([6, 16]),
        )
        .width(Length::Fill)
        .style(theme::topbar_style(dark));

        main_col = main_col.push(body).push(status_bar);

        container(row![sidebar, main_col])
            .width(Length::Fill)
            .height(Length::Fill)
            .style(theme::canvas_style(dark))
            .into()
    }

    fn view_local_workspace(&self) -> Element<'_, Message> {
        let dark = self.dark;
        let p = theme::palette(dark);

        let license_row = row![
            filter_btn("全部", LicenseFilter::All, self.license_filter, dark),
            filter_btn(
                "免费商用/已授权",
                LicenseFilter::CommercialOk,
                self.license_filter,
                dark
            ),
            filter_btn(
                "已核实/人工",
                LicenseFilter::VerifiedOnly,
                self.license_filter,
                dark
            ),
            filter_btn(
                "系统/商业",
                LicenseFilter::CommercialSystem,
                self.license_filter,
                dark
            ),
            filter_btn(
                "待核实",
                LicenseFilter::UnknownOnly,
                self.license_filter,
                dark
            ),
        ]
        .spacing(6)
        .wrap();

        let coverage_row = row![
            cov_btn("全部字形", CoverageFilter::All, self.coverage_filter, dark),
            cov_btn(
                "试字完整",
                CoverageFilter::Complete,
                self.coverage_filter,
                dark
            ),
            cov_btn(
                "缺汉字",
                CoverageFilter::MissingCjk,
                self.coverage_filter,
                dark
            ),
            button(text(if self.selection_mode { "退出多选" } else { "多选" }).size(11))
                .padding([4, 10])
                .style(theme::chip_button_style(self.selection_mode, dark))
                .on_press(Message::ToggleSelectionMode),
        ]
        .spacing(6)
        .wrap();

        let mut header_col = column![license_row, coverage_row].spacing(6);

        if self.selection_mode {
            let n = self.checked_fonts.len();
            let mut batch_row = row![
                theme::pill(format!("已选 {n} 项"), theme::BadgeTone::Accent, dark),
                button(text("全选当前").size(11))
                    .padding([4, 9])
                    .style(theme::secondary_button_style(dark))
                    .on_press(Message::SelectAllVisible),
            ]
            .spacing(6);
            if n > 0 {
                batch_row = batch_row
                    .push(
                        button(text("批量激活").size(11))
                            .padding([4, 9])
                            .style(theme::primary_button_style(dark))
                            .on_press(Message::BatchActivate(true)),
                    )
                    .push(
                        button(text("批量停用").size(11))
                            .padding([4, 9])
                            .style(theme::secondary_button_style(dark))
                            .on_press(Message::BatchActivate(false)),
                    )
                    .push(
                        button(text("批量用户安装").size(11))
                            .padding([4, 9])
                            .style(theme::secondary_button_style(dark))
                            .on_press(Message::BatchInstallUser),
                    )
                    .push(
                        button(text("批量卸载").size(11))
                            .padding([4, 9])
                            .style(theme::danger_button_style(dark))
                            .on_press(Message::RequestDanger(PendingDanger::BatchUninstall {
                                count: n,
                            })),
                    )
                    .push(
                        button(text("清空").size(11))
                            .padding([4, 9])
                            .style(theme::secondary_button_style(dark))
                            .on_press(Message::ClearSelection),
                    );
            }
            let batch_bar = container(batch_row.wrap())
                .padding(8)
                .width(Length::Fill)
                .style(theme::recessed_style(dark));
            header_col = header_col.push(batch_bar);
        }

        let filters = container(header_col).padding([10, 14]);

        let filtered = self.filtered_fonts();
        let total_filtered = filtered.len();
        let mut list_col = column![].spacing(10).padding([4, 14]);

        if self.scanning && self.fonts.is_empty() {
            list_col = list_col.push(
                container(
                    column![
                        text("正在首次扫描本机字体…").size(15).color(p.text),
                        text("后台线程正在读取系统与用户字体并计算 SHA-256，完成后自动展示列表。")
                            .size(12)
                            .color(p.muted),
                    ]
                    .spacing(6),
                )
                .width(Length::Fill)
                .padding(16)
                .style(theme::card_style(dark)),
            );
        }

        for face in filtered.into_iter().take(self.visible_limit) {
            let v = self.verify_face(face);
            let is_sel = self.selected_font_id.as_deref() == Some(face.id.as_str());
            let is_checked = self.checked_fonts.contains(&face.id);

            let mut badges = row![theme::pill(
                face.origin.label(),
                theme::BadgeTone::Neutral,
                dark
            )]
            .spacing(5)
            .align_y(Alignment::Center);

            if face.activated {
                badges = badges.push(theme::pill("已激活", theme::BadgeTone::Success, dark));
            }
            if face.is_variable {
                badges = badges.push(theme::pill("可变", theme::BadgeTone::Accent, dark));
            }
            let lic_tone = status_badge_tone(v.status);
            badges = badges.push(theme::pill(v.status.label(), lic_tone, dark));

            let mut header = row![].spacing(6).align_y(Alignment::Center);
            if self.selection_mode {
                header = header.push(
                    button(text(if is_checked { "☑" } else { "☐" }).size(14))
                        .padding([2, 6])
                        .style(theme::chip_button_style(is_checked, dark))
                        .on_press(Message::ToggleCheckFont(face.id.clone())),
                );
            }
            header = header
                .push(text(&face.family).size(15).color(p.text))
                .push(text(&face.subfamily).size(12).color(p.muted))
                .push(container(text("")).width(Length::Fill))
                .push(text(&face.format).size(11).color(p.muted));

            let mut card_col = column![header, badges.wrap()].spacing(6);

            if let Some((handle, coverage)) = self.thumb_cache.get(&face.id) {
                let thumb_frame = container(image(handle.clone()).width(Length::Fill))
                    .padding(4)
                    .style(theme::recessed_style(dark));
                card_col = card_col.push(thumb_frame);
                let cov_badge = if coverage.is_complete() {
                    theme::pill("试字完整 ✓", theme::BadgeTone::Success, dark)
                } else {
                    theme::pill(coverage.summary(), theme::BadgeTone::Warning, dark)
                };
                card_col = card_col.push(
                    row![
                        cov_badge,
                        container(text("")).width(Length::Fill),
                        text(format!("{} 字形", face.glyph_count))
                            .size(11)
                            .color(p.muted),
                    ]
                    .align_y(Alignment::Center),
                );
            } else if let Some(err) = self.thumb_errors.get(&face.id) {
                card_col = card_col.push(text(format!("预览不可用：{err}")).size(11).color(p.danger));
            } else {
                card_col = card_col.push(
                    text("正在后台渲染真实字形缩略图…")
                        .size(11)
                        .color(p.muted),
                );
            }

            let item = button(card_col)
                .width(Length::Fill)
                .padding(12)
                .style(theme::font_card_style(is_sel, dark))
                .on_press(Message::SelectFont(face.id.clone()));
            list_col = list_col.push(item);
        }

        if total_filtered > self.visible_limit {
            list_col = list_col.push(
                button(
                    text(format!(
                        "加载更多字体（已显示 {}/{}）",
                        self.visible_limit, total_filtered
                    ))
                    .size(12),
                )
                .width(Length::Fill)
                .padding([10, 14])
                .style(theme::secondary_button_style(dark))
                .on_press(Message::LoadMoreFonts),
            );
        }

        let list_pane = column![filters, scrollable(list_col).height(Length::Fill)]
            .width(Length::FillPortion(5));

        let detail_pane = container(self.view_detail_inspector())
            .width(Length::FillPortion(6))
            .height(Length::Fill)
            .padding([12, 16]);

        row![list_pane, detail_pane]
            .height(Length::Fill)
            .width(Length::Fill)
            .into()
    }

    fn view_detail_inspector(&self) -> Element<'_, Message> {
        let dark = self.dark;
        let p = theme::palette(dark);

        let Some(id) = self.selected_font_id.as_deref() else {
            let msg = if self.scanning {
                "正在首次扫描本机字体，完成后自动加载详情与实时预览…"
            } else {
                "请在左侧选择一款字体查看实时预览与授权依据"
            };
            return container(
                container(text(msg).size(14).color(p.muted))
                    .padding(24)
                    .style(theme::card_style(dark)),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .center_y(Length::Fill)
            .into();
        };
        let Some(face) = self.fonts.iter().find(|f| f.id == id) else {
            return text("未找到选中字体").color(p.muted).into();
        };
        let v = self.verify_face(face);
        let cache_key = self.detail_cache_key(&face.id);

        // 1. Hero header & primary action bar card
        let mut meta_pills = row![
            theme::pill(face.origin.label(), theme::BadgeTone::Neutral, dark),
            theme::pill(&face.format, theme::BadgeTone::Neutral, dark),
            theme::pill(format!("{} 字形", face.glyph_count), theme::BadgeTone::Neutral, dark),
        ]
        .spacing(6);
        if face.is_variable {
            meta_pills = meta_pills.push(theme::pill("可变字体", theme::BadgeTone::Accent, dark));
        }
        if face.activated {
            meta_pills = meta_pills.push(theme::pill("临时激活中", theme::BadgeTone::Success, dark));
        }

        let activate_btn = if face.activated {
            button(text("停用临时激活").size(13))
                .padding([8, 14])
                .style(theme::danger_button_style(dark))
                .on_press(Message::ToggleActivateFont(face.id.clone()))
        } else {
            button(text("临时激活（免安装）").size(13))
                .padding([8, 14])
                .style(theme::primary_button_style(dark))
                .on_press(Message::ToggleActivateFont(face.id.clone()))
        };

        let mut action_row = row![
            activate_btn,
            button(
                text(if self.favorites.contains(&face.id) {
                    "★ 已收藏"
                } else {
                    "☆ 收藏"
                })
                .size(13)
            )
            .padding([8, 14])
            .style(theme::secondary_button_style(dark))
            .on_press(Message::ToggleFavorite(face.id.clone())),
        ]
        .spacing(8);

        if matches!(face.origin, FontOrigin::Folder | FontOrigin::Downloaded) {
            action_row = action_row
                .push(
                    button(text("安装到当前用户").size(13))
                        .padding([8, 14])
                        .style(theme::secondary_button_style(dark))
                        .on_press(Message::InstallFont(face.id.clone(), InstallScope::User)),
                )
                .push(
                    button(text("全局安装 (UAC)").size(13))
                        .padding([8, 14])
                        .style(theme::secondary_button_style(dark))
                        .on_press(Message::InstallFont(face.id.clone(), InstallScope::Global)),
                );
        } else if face.origin == FontOrigin::UserInstalled {
            if v.can_on_demand_verify {
                action_row = action_row.push(
                    button(text("官方原版覆盖修复").size(13))
                        .padding([8, 14])
                        .style(theme::primary_button_style(dark))
                        .on_press(Message::RequestDanger(PendingDanger::Repair {
                            font_id: face.id.clone(),
                            font_name: face.full_name.clone(),
                        })),
                );
            }
            action_row = action_row.push(
                button(text("卸载（自动备份）").size(13))
                    .padding([8, 14])
                    .style(theme::danger_button_style(dark))
                    .on_press(Message::RequestDanger(PendingDanger::Uninstall {
                        font_id: face.id.clone(),
                        font_name: face.full_name.clone(),
                        scope: InstallScope::User,
                    })),
            );
        } else if face.origin == FontOrigin::SystemInstalled {
            if v.can_on_demand_verify {
                action_row = action_row.push(
                    button(text("官方原版覆盖修复").size(13))
                        .padding([8, 14])
                        .style(theme::primary_button_style(dark))
                        .on_press(Message::RequestDanger(PendingDanger::Repair {
                            font_id: face.id.clone(),
                            font_name: face.full_name.clone(),
                        })),
                );
            }
            action_row = action_row.push(
                button(text("全局卸载 (需管理员)").size(13))
                    .padding([8, 14])
                    .style(theme::danger_button_style(dark))
                    .on_press(Message::RequestDanger(PendingDanger::Uninstall {
                        font_id: face.id.clone(),
                        font_name: face.full_name.clone(),
                        scope: InstallScope::Global,
                    })),
            );
        }

        let hero_card = container(
            column![
                text(&face.full_name).size(24).color(p.text),
                text(format!("家族: {} · 样式: {}", face.family, face.subfamily))
                    .size(13)
                    .color(p.muted),
                meta_pills.wrap(),
                action_row.wrap(),
            ]
            .spacing(10),
        )
        .width(Length::Fill)
        .padding(16)
        .style(theme::card_style(dark));

        // 2. Specimen preview & variable font axes card
        let mut specimen_col = column![
            row![
                text("字形预览").size(14).color(p.text),
                container(text("")).width(Length::Fill),
            ]
            .align_y(Alignment::Center),
        ]
        .spacing(10);

        if let Some((handle, coverage)) = self.detail_cache.get(&cache_key) {
            specimen_col = specimen_col
                .push(
                    container(image(handle.clone()).width(Length::Fill))
                        .padding(6)
                        .style(theme::recessed_style(dark)),
                )
                .push(
                    row![
                        if coverage.is_complete() {
                            theme::pill(coverage.summary(), theme::BadgeTone::Success, dark)
                        } else {
                            theme::pill(coverage.summary(), theme::BadgeTone::Warning, dark)
                        },
                    ]
                    .spacing(6),
                );
        } else {
            specimen_col = specimen_col.push(
                container(text("正在后台线程渲染真实文件预览…").size(13).color(p.muted))
                    .padding(24)
                    .width(Length::Fill)
                    .style(theme::recessed_style(dark)),
            );
        }

        if !self.selected_axes.is_empty() {
            let mut axes_col = column![
                row![
                    text("可变字体轴实时调节").size(13).color(p.text),
                    container(text("")).width(Length::Fill),
                    button(text("重置默认").size(11))
                        .padding([4, 10])
                        .style(theme::secondary_button_style(dark))
                        .on_press(Message::ResetAxes),
                ]
                .align_y(Alignment::Center),
            ]
            .spacing(8);
            for axis in &self.selected_axes {
                let current = self
                    .axis_values
                    .get(&axis.tag)
                    .copied()
                    .unwrap_or(axis.default);
                let tag = axis.tag;
                axes_col = axes_col.push(
                    row![
                        text(format!("{}: {:.0}", axis.label, current))
                            .size(12)
                            .color(p.muted)
                            .width(136),
                        slider(axis.min..=axis.max, current, move |v| {
                            Message::AxisChanged(tag, v)
                        })
                        .width(Length::Fill),
                    ]
                    .spacing(10)
                    .align_y(Alignment::Center),
                );
            }
            specimen_col = specimen_col.push(
                container(axes_col)
                    .padding(12)
                    .width(Length::Fill)
                    .style(theme::recessed_style(dark)),
            );
        }

        let specimen_card = container(specimen_col)
            .width(Length::Fill)
            .padding(16)
            .style(theme::card_style(dark));

        // 3. License & 4-Layer Provenance / Attestation card (progressive disclosure)
        let lic_tone = status_badge_tone(v.status);
        let mut license_col = column![
            row![
                text("授权状态").size(14).color(p.text),
                container(text("")).width(Length::Fill),
                theme::pill(v.status.label(), lic_tone, dark),
                theme::pill(v.license_kind.label(), theme::BadgeTone::Neutral, dark),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
            text(v.summary).size(13).color(p.text),
        ]
        .spacing(8);

        // Layer 3 & Layer 4 follow-up verification action bar
        let mut verify_actions = row![].spacing(8).align_y(Alignment::Center);
        if v.can_on_demand_verify {
            let btn = if self.verifying_on_demand {
                button(text("正在核验官方原件…").size(12))
                    .padding([7, 12])
                    .style(theme::secondary_button_style(dark))
            } else {
                button(text("联网核验原版").size(12))
                    .padding([7, 12])
                    .style(theme::primary_button_style(dark))
                    .on_press(Message::VerifyOnDemand(face.id.clone()))
            };
            verify_actions = verify_actions.push(btn);
        }
        if let Some(url) = v.source_url {
            verify_actions = verify_actions.push(
                button(text("官方来源 ↗").size(12))
                    .padding([7, 12])
                    .style(theme::secondary_button_style(dark))
                    .on_press(Message::OpenUrl(url)),
            );
        }
        if let Some(lurl) = v.license_url
            && lurl.starts_with("http")
        {
            verify_actions = verify_actions.push(
                button(text("许可协议 ↗").size(12))
                    .padding([7, 12])
                    .style(theme::secondary_button_style(dark))
                    .on_press(Message::OpenUrl(lurl)),
            );
        }
        if matches!(
            v.status,
            VerifyStatus::Unknown | VerifyStatus::CommercialSystem | VerifyStatus::EmbeddedOpenHint
        ) {
            verify_actions = verify_actions.push(
                button(text("搜索官方授权 ↗").size(12))
                    .padding([7, 12])
                    .style(theme::secondary_button_style(dark))
                    .on_press(Message::OpenUrl(build_lookup_url(face))),
            );
        }
        verify_actions = verify_actions
            .push(
                button(
                    text(if self.show_attestation_editor {
                        "收起授权登记"
                    } else {
                        "登记我的授权"
                    })
                    .size(12),
                )
                .padding([7, 12])
                .style(theme::secondary_button_style(dark))
                .on_press(Message::ToggleAttestationEditor),
            )
            .push(
                button(
                    text(if self.show_tech_details {
                        "收起文件详情"
                    } else {
                        "文件详情"
                    })
                    .size(12),
                )
                .padding([7, 12])
                .style(theme::secondary_button_style(dark))
                .on_press(Message::ToggleTechDetails),
            );
        license_col = license_col.push(verify_actions.wrap());

        // Show manual attestation panel only when user opens it
        if self.show_attestation_editor {
            let sha_key = face.sha256.clone();
            let has_attestation = self
                .attestations
                .contains_key(&sha_key.to_ascii_lowercase());
            let mut att_buttons = row![
                button(text("已购商用").size(11))
                    .padding([5, 10])
                    .style(theme::chip_button_style(false, dark))
                    .on_press(Message::SaveAttestation(
                        sha_key.clone(),
                        AttestationKind::PurchasedCommercial
                    )),
                button(text("客户授权").size(11))
                    .padding([5, 10])
                    .style(theme::chip_button_style(false, dark))
                    .on_press(Message::SaveAttestation(
                        sha_key.clone(),
                        AttestationKind::ClientAuthorized
                    )),
                button(text("免费商用").size(11))
                    .padding([5, 10])
                    .style(theme::chip_button_style(false, dark))
                    .on_press(Message::SaveAttestation(
                        sha_key.clone(),
                        AttestationKind::ManualFreeCommercial
                    )),
                button(text("仅个人学习").size(11))
                    .padding([5, 10])
                    .style(theme::chip_button_style(false, dark))
                    .on_press(Message::SaveAttestation(
                        sha_key.clone(),
                        AttestationKind::PersonalOnly
                    )),
            ]
            .spacing(6);
            if has_attestation {
                att_buttons = att_buttons.push(
                    button(text("清除登记").size(11))
                        .padding([5, 10])
                        .style(theme::danger_button_style(dark))
                        .on_press(Message::ClearAttestation(sha_key)),
                );
            }
            let att_panel = container(
                column![
                    text("登记我的授权记录（绑定当前文件，文件改动后自动失效）")
                        .size(12)
                        .color(p.muted),
                    text_input(
                        "备注（订单号 / 客户授权说明 / 官网核对日期）…",
                        &self.attestation_note
                    )
                    .on_input(Message::AttestationNoteChanged)
                    .padding([6, 10])
                    .style(theme::input_style(dark)),
                    att_buttons.wrap(),
                ]
                .spacing(8),
            )
            .padding(12)
            .width(Length::Fill)
            .style(theme::recessed_style(dark));
            license_col = license_col.push(att_panel);
        }

        // Progressive disclosure for file path, SHA-256, and raw embedded copyright/license text
        if self.show_tech_details {
            let mut tech_col = column![
                text(format!("路径：{}", face.path.display()))
                    .size(11)
                    .color(p.muted),
                text(format!("文件指纹 (SHA-256)：{}", face.sha256))
                    .size(11)
                    .color(p.muted),
            ]
            .spacing(4);
            if !face.copyright.is_empty() {
                tech_col = tech_col.push(text(format!("内嵌版权：{}", face.copyright)).size(11).color(p.text));
            }
            if !face.license_text.is_empty() {
                let preview_lic: String = face.license_text.chars().take(240).collect();
                tech_col = tech_col.push(text(format!("内嵌许可：{preview_lic}")).size(11).color(p.text));
            }
            license_col = license_col.push(
                container(tech_col)
                    .padding(10)
                    .width(Length::Fill)
                    .style(theme::recessed_style(dark)),
            );
        }

        if !self.collections.is_empty() {
            let mut col_row = row![text("激活集:").size(12).color(p.muted)]
                .spacing(6)
                .align_y(Alignment::Center);
            for c in &self.collections {
                let is_member = self
                    .collection_members
                    .get(&c.name)
                    .is_some_and(|set| set.contains(&face.id));
                let label = if is_member {
                    format!("✓ {}", c.name)
                } else {
                    c.name.clone()
                };
                col_row = col_row.push(
                    button(text(label).size(12))
                        .padding([4, 10])
                        .style(theme::chip_button_style(is_member, dark))
                        .on_press(Message::ToggleFontInCollection(c.name.clone(), face.id.clone())),
                );
            }
            license_col = license_col.push(rule::horizontal(1)).push(col_row.wrap());
        }

        let license_card = container(license_col)
            .width(Length::Fill)
            .padding(16)
            .style(theme::card_style(dark));

        scrollable(column![hero_card, specimen_card, license_card].spacing(12)).into()
    }

    fn view_discover(&self) -> Element<'_, Message> {
        let dark = self.dark;
        let p = theme::palette(dark);
        let matches = self.filtered_discover_families();
        let total_matches = matches.len();

        let filter_bar = row![
            discover_filter_btn(
                "全部",
                DiscoverInstallFilter::All,
                self.discover_install_filter,
                dark
            ),
            discover_filter_btn(
                "已安装",
                DiscoverInstallFilter::Installed,
                self.discover_install_filter,
                dark
            ),
            discover_filter_btn(
                "异版可覆盖修复",
                DiscoverInstallFilter::OtherVersion,
                self.discover_install_filter,
                dark
            ),
            discover_filter_btn(
                "未安装",
                DiscoverInstallFilter::NotInstalled,
                self.discover_install_filter,
                dark
            ),
            text("·").size(14).color(p.muted),
            button(text("仅中文字体").size(12))
                .padding([5, 11])
                .style(theme::chip_button_style(self.discover_cjk_only, dark))
                .on_press(Message::ToggleDiscoverCjkOnly),
            button(text(if self.selection_mode { "退出多选" } else { "多选" }).size(12))
                .padding([5, 11])
                .style(theme::chip_button_style(self.selection_mode, dark))
                .on_press(Message::ToggleSelectionMode),
        ]
        .spacing(6)
        .wrap();

        let mut col = column![
            row![
                text("发现字库").size(22).color(p.text),
                theme::pill(
                    format!("共匹配 {total_matches} 个家族"),
                    theme::BadgeTone::Neutral,
                    dark
                ),
            ]
            .spacing(10)
            .align_y(Alignment::Center),
            text("覆盖 2,154 个官方开源与中文免费商用字体家族 · 支持直接下载安装、异版覆盖修复与批量操作")
                .size(13)
                .color(p.muted),
            filter_bar,
        ]
        .spacing(10)
        .padding(16);

        if self.selection_mode {
            let n = self.checked_discover.len();
            let mut batch_row = row![
                theme::pill(format!("已选 {n} 个家族"), theme::BadgeTone::Accent, dark),
                button(text("全选当前").size(11))
                    .padding([5, 10])
                    .style(theme::secondary_button_style(dark))
                    .on_press(Message::SelectAllDiscoverVisible),
            ]
            .spacing(8);
            if n > 0 {
                let any_not_installed = matches.iter().any(|(fam, rel)| {
                    self.checked_discover.contains(&fam.id) && *rel == InstallRelation::NotInstalled
                });
                let any_other_ver = matches.iter().any(|(fam, rel)| {
                    self.checked_discover.contains(&fam.id)
                        && *rel == InstallRelation::OtherVersionInstalled
                });
                if any_not_installed {
                    batch_row = batch_row.push(
                        button(text("批量下载并安装").size(11))
                            .padding([5, 10])
                            .style(theme::primary_button_style(dark))
                            .on_press(Message::BatchDiscoverInstall),
                    );
                }
                if any_other_ver {
                    batch_row = batch_row.push(
                        button(text("批量覆盖修复异版").size(11))
                            .padding([5, 10])
                            .style(theme::secondary_button_style(dark))
                            .on_press(Message::BatchDiscoverRepair),
                    );
                }
                batch_row = batch_row.push(
                    button(text("清空").size(11))
                        .padding([5, 10])
                        .style(theme::secondary_button_style(dark))
                        .on_press(Message::ClearDiscoverSelection),
                );
            }
            col = col.push(
                container(batch_row.wrap())
                    .padding(10)
                    .width(Length::Fill)
                    .style(theme::recessed_style(dark)),
            );
        }

        for (fam, rel) in matches.into_iter().take(self.discover_visible_limit) {
            let rel_tone = match rel {
                InstallRelation::ExactInstalled => theme::BadgeTone::Success,
                InstallRelation::OtherVersionInstalled => theme::BadgeTone::Warning,
                InstallRelation::NotInstalled => theme::BadgeTone::Neutral,
            };
            let has_direct_files = fam.license_kind != fm_core::LicenseKind::Unknown
                && fam
                    .files
                    .iter()
                    .any(|f| f.download_url.starts_with("https://raw.githubusercontent.com/"));

            let mut right_actions = row![].spacing(8).align_y(Alignment::Center);
            if has_direct_files {
                match rel {
                    InstallRelation::NotInstalled => {
                        let btn = if self.busy_catalog_op {
                            button(text("处理中…").size(12))
                                .padding([7, 12])
                                .style(theme::secondary_button_style(dark))
                        } else {
                            button(text("下载并安装").size(12))
                                .padding([7, 12])
                                .style(theme::primary_button_style(dark))
                                .on_press(Message::DiscoverInstallFamily(fam.id.clone()))
                        };
                        right_actions = right_actions.push(btn);
                    }
                    InstallRelation::OtherVersionInstalled => {
                        let btn = if self.busy_catalog_op {
                            button(text("处理中…").size(12))
                                .padding([7, 12])
                                .style(theme::secondary_button_style(dark))
                        } else {
                            button(text("官方原版覆盖修复").size(12))
                                .padding([7, 12])
                                .style(theme::primary_button_style(dark))
                                .on_press(Message::DiscoverRepairFamily(fam.id.clone()))
                        };
                        right_actions = right_actions.push(btn);
                    }
                    InstallRelation::ExactInstalled => {
                        right_actions = right_actions.push(theme::pill(
                            "官方原版已装 ✓",
                            theme::BadgeTone::Success,
                            dark,
                        ));
                    }
                }
            } else if rel == InstallRelation::OtherVersionInstalled {
                right_actions = right_actions.push(theme::pill(
                    "无直链 · 请官网更新",
                    theme::BadgeTone::Info,
                    dark,
                ));
            }
            right_actions = right_actions.push(
                button(text("官方页面 ↗").size(12))
                    .padding([7, 12])
                    .style(theme::secondary_button_style(dark))
                    .on_press(Message::OpenUrl(fam.source_url.clone())),
            );

            let is_checked = self.checked_discover.contains(&fam.id);
            let mut title_row = row![].spacing(8).align_y(Alignment::Center);
            if self.selection_mode {
                title_row = title_row.push(
                    button(text(if is_checked { "☑" } else { "☐" }).size(14))
                        .padding([2, 6])
                        .style(theme::chip_button_style(is_checked, dark))
                        .on_press(Message::ToggleCheckDiscover(fam.id.clone())),
                );
            }
            title_row = title_row
                .push(text(&fam.name).size(15).color(p.text))
                .push(text(&fam.provider).size(12).color(p.muted))
                .push(theme::pill(
                    fam.license_kind.label(),
                    theme::BadgeTone::Accent,
                    dark,
                ))
                .push(theme::pill(rel.label(), rel_tone, dark));
            if fam.is_cjk {
                title_row = title_row.push(theme::pill("中文/CJK", theme::BadgeTone::Info, dark));
            }

            let card = container(
                row![
                    column![
                        title_row.wrap(),
                        text(&fam.license_summary).size(12).color(p.muted),
                    ]
                    .spacing(6)
                    .width(Length::Fill),
                    right_actions,
                ]
                .spacing(12)
                .align_y(Alignment::Center),
            )
            .width(Length::Fill)
            .padding(14)
            .style(theme::card_style(dark));
            col = col.push(card);
        }

        if total_matches > self.discover_visible_limit {
            col = col.push(
                button(
                    text(format!(
                        "加载更多家族（已显示 {}/{}）",
                        self.discover_visible_limit, total_matches
                    ))
                    .size(12),
                )
                .width(Length::Fill)
                .padding([10, 14])
                .style(theme::secondary_button_style(dark))
                .on_press(Message::LoadMoreDiscover),
            );
        }

        scrollable(col).height(Length::Fill).into()
    }

    fn view_collections(&self) -> Element<'_, Message> {
        let dark = self.dark;
        let p = theme::palette(dark);
        let mut col = column![
            text("激活集").size(22).color(p.text),
            text("按项目组织外部字体，一键动态激活给设计软件使用，用完即停、零系统目录污染。")
                .size(13)
                .color(p.muted),
            container(
                row![
                    text_input("输入新项目/激活集名称…", &self.new_collection_name)
                        .on_input(Message::NewCollectionNameChanged)
                        .padding([8, 12])
                        .width(300)
                        .style(theme::input_style(dark)),
                    button(text("新建激活集").size(13))
                        .padding([8, 14])
                        .style(theme::primary_button_style(dark))
                        .on_press(Message::CreateCollection),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
            )
            .width(Length::Fill)
            .padding(14)
            .style(theme::card_style(dark)),
        ]
        .spacing(12)
        .padding(16);

        for c in &self.collections {
            let toggle_btn = if c.active {
                button(text("一键停用").size(13))
                    .padding([8, 14])
                    .style(theme::danger_button_style(dark))
                    .on_press(Message::ToggleCollectionActive(c.name.clone()))
            } else {
                button(text("一键激活").size(13))
                    .padding([8, 14])
                    .style(theme::primary_button_style(dark))
                    .on_press(Message::ToggleCollectionActive(c.name.clone()))
            };
            let card = container(
                row![
                    column![
                        row![
                            text(&c.name).size(15).color(p.text),
                            theme::pill(
                                if c.active { "已激活" } else { "未激活" },
                                if c.active {
                                    theme::BadgeTone::Success
                                } else {
                                    theme::BadgeTone::Neutral
                                },
                                dark
                            ),
                        ]
                        .spacing(8)
                        .align_y(Alignment::Center),
                        text(format!("包含 {} 个字体面", c.member_count))
                            .size(12)
                            .color(p.muted),
                    ]
                    .spacing(4)
                    .width(Length::Fill),
                    toggle_btn,
                ]
                .spacing(12)
                .align_y(Alignment::Center),
            )
            .width(Length::Fill)
            .padding(14)
            .style(theme::card_style(dark));
            col = col.push(card);
        }
        scrollable(col).height(Length::Fill).into()
    }

    fn view_history(&self) -> Element<'_, Message> {
        let dark = self.dark;
        let p = theme::palette(dark);
        let mut col = column![
            text("操作记录").size(22).color(p.text),
            text("记录系统安装、卸载与原子替换事务（动态激活/停用不修改系统目录）。")
                .size(13)
                .color(p.muted),
        ]
        .spacing(10)
        .padding(16);

        if self.operations.is_empty() {
            col = col.push(
                container(text("暂无系统变更记录").size(13).color(p.muted))
                    .width(Length::Fill)
                    .padding(20)
                    .style(theme::card_style(dark)),
            );
        } else {
            for op in &self.operations {
                let can_restore = matches!(op.kind.as_str(), "uninstall" | "replace")
                    && op.backup_path.as_ref().is_some_and(|bp| bp.is_file())
                    && !op.path.is_file();
                let scope = if op.scope == "global" {
                    InstallScope::Global
                } else {
                    InstallScope::User
                };
                let mut top_row = row![
                    theme::pill(op.kind.clone(), theme::BadgeTone::Accent, dark),
                    theme::pill(op.scope.clone(), theme::BadgeTone::Neutral, dark),
                    theme::pill(op.status.clone(), theme::BadgeTone::Success, dark),
                    container(text("")).width(Length::Fill),
                    text(&op.created_at).size(11).color(p.muted),
                ]
                .spacing(6)
                .align_y(Alignment::Center);

                if can_restore && let Some(bp) = op.backup_path.clone() {
                    top_row = top_row.push(
                        button(text("从备份恢复").size(11))
                            .padding([4, 10])
                            .style(theme::primary_button_style(dark))
                            .on_press(Message::RestoreOperation {
                                backup_source: bp,
                                original_target: op.path.clone(),
                                scope,
                            }),
                    );
                }

                col = col.push(
                    container(column![top_row, text(&op.message).size(13).color(p.text)].spacing(6))
                        .width(Length::Fill)
                        .padding(12)
                        .style(theme::card_style(dark)),
                );
            }
        }
        scrollable(col).height(Length::Fill).into()
    }

    fn view_settings(&self) -> Element<'_, Message> {
        let dark = self.dark;
        let p = theme::palette(dark);
        column![
            text("设置与静态索引快照同步").size(22).color(p.text),
            container(
                column![
                    text("本机数据与当前快照").size(15).color(p.text),
                    text(format!("数据目录：{}", self.paths.root.display()))
                        .size(13)
                        .color(p.muted),
                    text(format!(
                        "快照版本：{}（{} 个官方与精选家族 · {} 条预计算 SHA-256 指纹）",
                        self.catalog.snapshot.snapshot_id,
                        self.catalog.snapshot.families.len(),
                        self.catalog.verified_fingerprint_count()
                    ))
                    .size(13)
                    .color(p.muted),
                ]
                .spacing(8),
            )
            .width(Length::Fill)
            .padding(16)
            .style(theme::card_style(dark)),
            container(
                column![
                    text("在线同步最新静态快照").size(15).color(p.text),
                    text("支持直接拉取 HTTPS 托管的 .json 或 .json.gz 索引快照，无需升级客户端。")
                        .size(12)
                        .color(p.muted),
                    row![
                        text_input("https://.../catalog-v2.json.gz", &self.sync_url)
                            .on_input(Message::SyncUrlChanged)
                            .padding([8, 12])
                            .width(420)
                            .style(theme::input_style(dark)),
                        button(text("同步最新快照").size(13))
                            .padding([8, 14])
                            .style(theme::primary_button_style(dark))
                            .on_press(Message::SyncCatalogSnapshot),
                    ]
                    .spacing(10)
                    .align_y(Alignment::Center),
                ]
                .spacing(10),
            )
            .width(Length::Fill)
            .padding(16)
            .style(theme::card_style(dark)),
        ]
        .spacing(14)
        .padding(16)
        .into()
    }
}

fn status_badge_tone(status: VerifyStatus) -> theme::BadgeTone {
    match status {
        VerifyStatus::VerifiedOfficial => theme::BadgeTone::Success,
        VerifyStatus::UserAttested(k) if k.is_commercial_ok() => theme::BadgeTone::Success,
        VerifyStatus::UserAttested(_) => theme::BadgeTone::Warning,
        VerifyStatus::ReferenceMatch | VerifyStatus::EmbeddedOpenHint => theme::BadgeTone::Info,
        VerifyStatus::CommercialSystem => theme::BadgeTone::Warning,
        VerifyStatus::Unknown => theme::BadgeTone::Neutral,
    }
}

fn nav_btn<'a>(
    label: &'a str,
    count: Option<usize>,
    target: NavTab,
    current: NavTab,
    dark: bool,
) -> Element<'a, Message> {
    let active = target == current;
    let p = theme::palette(dark);
    let mut content = row![text(label).size(13)].align_y(Alignment::Center);
    if let Some(n) = count {
        content = content
            .push(container(text("")).width(Length::Fill))
            .push(text(n.to_string()).size(11).color(if active {
                p.accent
            } else {
                p.muted
            }));
    }
    button(content)
        .padding([8, 12])
        .style(theme::nav_button_style(active, dark))
        .on_press(Message::SwitchTab(target))
        .width(Length::Fill)
        .into()
}

fn filter_btn<'a>(
    label: &'a str,
    target: LicenseFilter,
    current: LicenseFilter,
    dark: bool,
) -> Element<'a, Message> {
    button(text(label).size(12))
        .padding([5, 11])
        .style(theme::chip_button_style(target == current, dark))
        .on_press(Message::LicenseFilterChanged(target))
        .into()
}

fn cov_btn<'a>(
    label: &'a str,
    target: CoverageFilter,
    current: CoverageFilter,
    dark: bool,
) -> Element<'a, Message> {
    button(text(label).size(12))
        .padding([5, 11])
        .style(theme::chip_button_style(target == current, dark))
        .on_press(Message::CoverageFilterChanged(target))
        .into()
}

fn discover_filter_btn<'a>(
    label: &'a str,
    target: DiscoverInstallFilter,
    current: DiscoverInstallFilter,
    dark: bool,
) -> Element<'a, Message> {
    button(text(label).size(12))
        .padding([5, 11])
        .style(theme::chip_button_style(target == current, dark))
        .on_press(Message::DiscoverInstallFilterChanged(target))
        .into()
}
