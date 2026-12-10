#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(windows)]
mod dwrite;
mod ops;
mod preview;
mod theme;
mod views;

use anyhow::Result;
use chrono::Utc;
use fm_core::{
    AppPaths, AttestationKind, CachedVerifiedHash, CatalogIndex, Collection, FontFace, FontOrigin,
    InstallRelation, InstalledLookup, OperationEntry, Store, UserAttestation, VerificationResult,
    VerifyStatus, scan_paths,
};
use fm_platform::{InstallScope, PlatformOp};
use iced::{Task, Theme, widget::image};
use preview::{GlyphCoverage, RenderBackend, VariationAxisInfo};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::atomic::AtomicBool,
};

const DEFAULT_SAMPLE: &str = "字里行间，皆有风景。The quick brown fox 0123456789";
const DEFAULT_SYNC_URL: &str =
    "https://raw.githubusercontent.com/JourneyHua/font-manager/main/assets/catalog-v2.json.gz";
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
                let (
                    mut attested,
                    mut verified,
                    mut reference,
                    mut open_hint,
                    mut commercial,
                    mut unknown,
                ) = (0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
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
                    .ok_or_else(|| anyhow::anyhow!("用法: FontManager catalog-sync <https-url>"))?;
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
    installed_lookup: InstalledLookup,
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
        let installed_lookup = InstalledLookup::from_faces(&fonts);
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
            installed_lookup,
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
        if self.dark { Theme::Dark } else { Theme::Light }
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

    fn refresh_from_store(&mut self) {
        self.fonts = self.store.load_fonts().unwrap_or_default();
        self.installed_lookup = InstalledLookup::from_faces(&self.fonts);
        self.favorites = self.store.favorites().unwrap_or_default();
        self.collections = self.store.collections().unwrap_or_default();
        self.collection_members = self.store.all_collection_memberships().unwrap_or_default();
        self.operations = self.store.recent_operations(50).unwrap_or_default();
        self.verified_hashes = self.store.load_verified_hashes().unwrap_or_default();
        self.attestations = self.store.load_attestations().unwrap_or_default();
        let valid_ids: HashSet<&str> = self.fonts.iter().map(|f| f.id.as_str()).collect();
        self.checked_fonts
            .retain(|id| valid_ids.contains(id.as_str()));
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
                    PendingDanger::Repair { font_id, .. } => {
                        return self.spawn_repair_face(font_id);
                    }
                }
            }
            Message::RunUndo(action) => {
                self.toast = None;
                match action {
                    UndoAction::ToggleFavorite(id) => {
                        return self.update(Message::ToggleFavorite(id));
                    }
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
                self.status_line =
                    format!("正在批量覆盖修复 {} 个家族的异版字体…", family_ids.len());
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
                    if enable {
                        "动态激活"
                    } else {
                        "动态停用"
                    }
                );
            }
            Message::BatchInstallUser => {
                if self.busy_catalog_op {
                    return Task::none();
                }
                let selected: Vec<FontFace> = self
                    .fonts
                    .iter()
                    .filter(|f| {
                        self.checked_fonts.contains(&f.id)
                            && matches!(f.origin, FontOrigin::Folder | FontOrigin::Downloaded)
                    })
                    .cloned()
                    .collect();
                if selected.is_empty() {
                    self.set_toast("已选项中没有可安装的外部字体", None);
                    return Task::none();
                }
                self.busy_catalog_op = true;
                self.status_line = format!("正在后台批量安装 {} 个字体到当前用户…", selected.len());
                let paths = self.paths.clone();
                return Task::perform(
                    async move {
                        let res = tokio::task::spawn_blocking(move || -> Result<String> {
                            let store = Store::open(&paths)?;
                            let mut seen_paths = HashSet::new();
                            let (mut ok_cnt, mut err_cnt) = (0usize, 0usize);
                            for face in selected {
                                if !seen_paths.insert(face.path.clone()) {
                                    continue;
                                }
                                match fm_platform::execute_op(
                                    &paths,
                                    PlatformOp::Install {
                                        source: face.path.clone(),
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
                                        ok_cnt += 1;
                                    }
                                    Err(_) => err_cnt += 1,
                                }
                            }
                            Ok(format!(
                                "批量安装完成：成功 {ok_cnt} 个文件，跳过 {err_cnt} 个"
                            ))
                        })
                        .await;
                        match res {
                            Ok(Ok(msg)) => (true, msg),
                            Ok(Err(err)) => (false, format!("批量安装失败：{err:#}")),
                            Err(err) => (false, format!("批量安装线程异常：{err}")),
                        }
                    },
                    |(ok, message)| Message::AsyncCatalogOpFinished {
                        ok,
                        message,
                        undo: None,
                    },
                );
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
                    if let Ok(reloaded) = CatalogIndex::load(&self.paths) {
                        self.catalog = reloaded;
                    }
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
                        let mut seen_paths = HashSet::new();
                        let mut count = 0usize;
                        for face in &self.fonts {
                            if members.contains(&face.id) && seen_paths.insert(face.path.clone()) {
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
                        self.set_toast(
                            format!(
                                "激活集「{name}」已{}（处理 {count} 个字体文件）",
                                if target_active {
                                    "一键激活"
                                } else {
                                    "一键停用"
                                }
                            ),
                            None,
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
                        Some((
                            "撤销",
                            UndoAction::ToggleCollectionMember(col_name, font_id),
                        )),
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
                    self.status_line =
                        format!("正在按需流式比对官方固定修订 SHA-256：{font_name}…");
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
                    LicenseFilter::CommercialOk => {
                        matches!(
                            v.status,
                            VerifyStatus::VerifiedOfficial | VerifyStatus::ReferenceMatch
                        ) || matches!(
                            v.status,
                            VerifyStatus::UserAttested(k) if k.is_commercial_ok()
                        )
                    }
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
                let rel = self
                    .catalog
                    .install_relation_fast(fam, &self.installed_lookup);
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
}
