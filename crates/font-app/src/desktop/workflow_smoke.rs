//! Independent acceptance of the production native workflow and its rendered UI.
//! Installed fonts are read only. Execution results come from MemoryBatchBackend,
//! whose operation methods cannot reach FontManager, the registry, or a font file.
use super::*;
use crate::{
    batch,
    linkage::{JumpTarget, RelationState},
};
use sha2::{Digest, Sha256};
use std::{cell::RefCell, path::Path};

#[derive(serde::Serialize)]
struct WorkflowCheck {
    name: String,
    passed: bool,
    details: serde_json::Value,
}

struct SeedData {
    families: Vec<(String, Vec<FontFace>)>,
    evidence: Vec<LicenseEvidence>,
    errors: Vec<String>,
}

pub(super) struct WorkflowSmokeState {
    pub enabled: bool,
    pub finished: bool,
    pub(super) memory_confirmation: bool,
    stage: usize,
    label: String,
    advanced: Instant,
    run_id: String,
    checked_guard: bool,
    capture_ready: bool,
    captures: Vec<serde_json::Value>,
    checks: Vec<WorkflowCheck>,
    renders: RefCell<Vec<serde_json::Value>>,
    seed_rx: Option<Receiver<std::result::Result<SeedData, String>>>,
    seed_finished: bool,
    seed_errors: Vec<String>,
    local_id: Option<String>,
    group_id: Option<String>,
    catalog_id: Option<String>,
    extra_catalog_id: Option<String>,
    exact_catalog_id: Option<String>,
    duplicate_id: Option<String>,
    return_id: Option<String>,
    readonly: Vec<(PathBuf, String)>,
    real_plan: Option<serde_json::Value>,
    memory_confirmation_plan: Option<serde_json::Value>,
    memory_execution: Option<serde_json::Value>,
    sample_generation: u64,
}

impl Default for WorkflowSmokeState {
    fn default() -> Self {
        Self {
            enabled: std::env::args().any(|argument| argument == "--smoke-workflow"),
            finished: false,
            memory_confirmation: false,
            stage: 0,
            label: "startup".into(),
            advanced: Instant::now(),
            run_id: std::env::var("FONTMANAGER_WORKFLOW_RUN_ID").unwrap_or_default(),
            checked_guard: false,
            capture_ready: false,
            captures: Vec::new(),
            checks: Vec::new(),
            renders: RefCell::new(Vec::new()),
            seed_rx: None,
            seed_finished: false,
            seed_errors: Vec::new(),
            local_id: None,
            group_id: None,
            catalog_id: None,
            extra_catalog_id: None,
            exact_catalog_id: None,
            duplicate_id: None,
            return_id: None,
            readonly: Vec::new(),
            real_plan: None,
            memory_confirmation_plan: None,
            memory_execution: None,
            sample_generation: 0,
        }
    }
}

impl WorkflowSmokeState {
    /// Called by production render branches, never by the assertions below.
    pub(super) fn record_ui(&self, kind: &str, payload: serde_json::Value) {
        if !self.enabled {
            return;
        }
        let value = serde_json::json!({"stage_number":self.stage,"kind":kind,"payload":payload});
        let mut records = self.renders.borrow_mut();
        if !records.contains(&value) && records.len() < 4096 {
            records.push(value);
        }
    }
    fn rendered(&self, kind: &str, predicate: impl Fn(&serde_json::Value) -> bool) -> bool {
        self.renders.borrow().iter().any(|r| {
            r["stage_number"] == self.stage && r["kind"] == kind && predicate(&r["payload"])
        })
    }
    pub(super) fn check(&mut self, name: &str, passed: bool, details: serde_json::Value) {
        self.checks.push(WorkflowCheck {
            name: name.into(),
            passed,
            details,
        });
    }
}

/// Prevent a cache miss from silently turning acceptance into a remote download.
struct CacheOnlyTransport;
impl font_sources::OfficialFontTransport for CacheOnlyTransport {
    fn fetch(&self, _url: &str, _cancel: &AtomicBool, _maximum: u64) -> Result<Vec<u8>> {
        anyhow::bail!("workflow acceptance permits validated isolated cache only")
    }
}

fn validated_cache_seed(paths: AppPaths, catalog: &[CatalogFamily]) -> Result<SeedData> {
    let sources = Sources::with_transport(paths, Arc::new(CacheOnlyTransport))?;
    let cancel = AtomicBool::new(false);
    let mut seed = SeedData {
        families: vec![],
        evidence: vec![],
        errors: vec![],
    };
    for name in [
        "Zhi Mang Xing",
        "Fira Code",
        "Abel",
        "Roboto",
        "Roboto Condensed",
        "ZCOOL KuaiLe",
    ] {
        let Some(family) = catalog.iter().find(|f| f.name == name) else {
            continue;
        };
        let revision = family
            .commit
            .as_deref()
            .context("Official seed lacks a pinned revision")?;
        let mut faces = Vec::new();
        for file in &family.files {
            // Explicit download always fetches upstream. Candidate acquisition
            // revalidates cached font and complete license bytes; a miss is denied.
            match sources.acquire_candidate(&family.id, revision, &file.path, &cancel, |_| {}) {
                Ok(record) => {
                    let report = font_core::scan::scan_paths(
                        &[(record.file_path.clone(), FontOrigin::Downloaded)],
                        &cancel,
                    );
                    anyhow::ensure!(
                        report.completed && report.issues.is_empty(),
                        "Official seed could not be freshly scanned"
                    );
                    faces.extend(report.faces);
                    seed.evidence.push(record);
                }
                Err(error) => seed.errors.push(format!("{name}/{}: {error:#}", file.path)),
            }
        }
        // A real cached regular style remains usable when an italic style is absent.
        // Keep every absent file in errors instead of claiming a complete family.
        if !faces.is_empty() {
            seed.families.push((family.id.clone(), faces));
        }
    }
    Ok(seed)
}

fn is_installed(face: &FontFace) -> bool {
    matches!(
        face.origin,
        FontOrigin::SystemInstalled | FontOrigin::UserInstalled
    )
}
fn path_key(path: &Path) -> String {
    path.to_string_lossy()
        .trim_start_matches(r"\\?\")
        .replace('/', "\\")
        .to_lowercase()
}
fn write_json(path: &Path, value: &serde_json::Value) -> Result<()> {
    std::fs::write(path, serde_json::to_vec_pretty(value)?)?;
    Ok(())
}
fn digest_file(path: &Path) -> Result<String> {
    use std::io::Read;
    let mut input = std::fs::File::open(path)?;
    let mut digest = Sha256::new();
    let mut bytes = [0u8; 64 * 1024];
    loop {
        let count = input.read(&mut bytes)?;
        if count == 0 {
            break;
        }
        digest.update(&bytes[..count]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

impl FontApp {
    fn workflow_snapshot(&self, cx: &App) -> serde_json::Value {
        let state = &self.workflow_smoke;
        let active: Vec<_> = if self.page == Page::Discover {
            self.catalog_indices(cx)
                .into_iter()
                .map(|i| self.catalog[i].id.clone())
                .collect()
        } else {
            self.font_indices(cx)
                .into_iter()
                .map(|i| self.fonts[i].id.clone())
                .collect()
        };
        serde_json::json!({
            "mode":"independent-workflow", "run_id":state.run_id,
            "stage":state.label,"stage_number":state.stage,"ready":state.capture_ready,
            "page":format!("{:?}",self.page),"region":format!("{:?}",self.workflow.region),
            "active_ids":active,"selected_local":self.workflow.selected_local,
            "selected_catalog":self.workflow.selected_catalog,"expanded":self.workflow.expanded,
            "checks":state.checks,"renders":*state.renders.borrow(),
            "busy":self.busy,"progress":self.progress,"sample_generation":self.sample_generation,
            "local_id":state.local_id,"catalog_id":state.catalog_id,
            "exact_catalog_id":state.exact_catalog_id,"duplicate_id":state.duplicate_id,
            "fonts":self.fonts.len(),"audit":self.last_audit,
            "batch_execution":"memory-only; no native font mutation",
            "memory_confirmation":state.memory_confirmation,
            "memory_confirmation_plan":state.memory_confirmation_plan,
        })
    }
    fn workflow_publish(&self, cx: &App) -> Result<()> {
        let path = self
            .smoke
            .as_ref()
            .context("workflow smoke requires --smoke result path")?;
        let value = self.workflow_snapshot(cx);
        write_json(
            &path.with_extension(format!("{}.workflow.json", self.workflow_smoke.label)),
            &value,
        )?;
        write_json(&path.with_extension("stage.json"), &value)
    }
    fn workflow_stage(&mut self, label: &str, cx: &mut Context<Self>) {
        self.workflow_smoke.stage += 1;
        self.workflow_smoke.label = label.into();
        self.workflow_smoke.advanced = Instant::now();
        self.workflow_smoke.capture_ready = false;
        if let Err(error) = self.workflow_publish(cx) {
            self.workflow_smoke.check(
                "stage_report_written",
                false,
                serde_json::json!({"error":format!("{error:#}")}),
            );
            self.workflow_finish(cx);
        }
        cx.notify();
    }
    fn workflow_finish(&mut self, cx: &mut Context<Self>) {
        self.workflow_smoke.finished = true;
        self.smoke_tour.finished = true;
        self.cancel.store(true, Ordering::Relaxed);
        self.catalog_cancel.store(true, Ordering::Relaxed);
        self.workflow.source_cancel.store(true, Ordering::Relaxed);
        let readonly: Vec<_> = self.workflow_smoke.readonly.iter().map(|(path,before)| {
            let after = digest_file(path).ok();
            serde_json::json!({"path":path,"before":before,"after":after,"unchanged":after.as_ref()==Some(before)})
        }).collect();
        self.workflow_smoke.check(
            "target_font_files_unchanged",
            !readonly.is_empty() && readonly.iter().all(|r| r["unchanged"] == true),
            serde_json::json!(readonly),
        );
        let attempted = self
            .smoke_tour
            .ui_records()
            .iter()
            .any(|r| r["kind"] == "mutation_attempt");
        self.workflow_smoke.check(
            "no_native_mutation_attempt",
            !attempted,
            serde_json::json!({"attempted":attempted,"execution_backend":"MemoryBatchBackend"}),
        );
        let passed = self.workflow_smoke.checks.iter().all(|c| c.passed);
        let result = serde_json::json!({
            "application":"字集 FontManager","mode":"independent-workflow","run_id":self.workflow_smoke.run_id,
            "workflow_finished":true,"passed":passed,"checks":self.workflow_smoke.checks,
            "fonts":self.fonts.len(),"scan_complete":self.logs.iter().any(|s|s.starts_with("扫描完成")),
            "window_rendered":!self.smoke_tour.rendered.is_empty(),"pages_rendered":self.smoke_tour.rendered,
            "captures":self.workflow_smoke.captures,"renders":*self.workflow_smoke.renders.borrow(),
            "preview_renders":self.smoke_tour.preview_records(),"ui_renders":self.smoke_tour.ui_records(),
            "real_confirmation_plan":self.workflow_smoke.real_plan,"memory_confirmation_plan":self.workflow_smoke.memory_confirmation_plan,
            "memory_execution":self.workflow_smoke.memory_execution,
            "batch_execution":"memory-only; no native font mutation","native_mutation_attempted":attempted,
            "data_directory":self.paths.root,"database":self.paths.database,
            "seed_errors":self.workflow_smoke.seed_errors,"audit":self.last_audit,
            "elapsed_seconds":self.started.elapsed().as_secs_f64(),"logs":self.logs,
        });
        if let Some(path) = &self.smoke
            && let Err(error) = write_json(path, &result)
        {
            eprintln!("Workflow smoke result could not be written: {error:#}");
        }
        cx.quit();
    }
    fn workflow_ready(&self, cx: &App) -> bool {
        let state = &self.workflow_smoke;
        let chrome = state.rendered("chrome", |_| true);
        if !chrome {
            return false;
        }
        match state.stage {
            1 | 2 => {
                state.rendered("family_group", |p| {
                    p["id"].as_str() == state.group_id.as_deref()
                }) && self.smoke_tour.preview_records().iter().any(|r| {
                    r.page == "local"
                        && r.surface == "detail"
                        && r.ink_pixels > 0
                        && self
                            .selected_face()
                            .is_some_and(|f| r.key == self.preview_key(f, cx))
                })
            }
            3 | 5 => state.rendered("catalog_actions", |_| true),
            6 => {
                state.duplicate_id.is_none()
                    || state.rendered("local_actions", |p| {
                        p["face_id"].as_str() == state.duplicate_id.as_deref()
                    })
            }
            11 => !self.busy && self.confirm.is_none() && !self.experience.prepared.is_empty(),
            12 | 14 => {
                !self.busy
                    && self.confirm.is_some()
                    && state.rendered("batch_confirmation", |_| true)
            }
            16 => state.rendered("batch_bar", |p| p["results"].is_object()),
            17 => !self.busy,
            _ => true,
        }
    }
    fn workflow_capture_ack(&self) -> Option<serde_json::Value> {
        let path = self.smoke.as_ref()?.with_extension("capture.json");
        let bytes = std::fs::read(path).ok()?;
        if bytes.len() > 64 * 1024 {
            return None;
        }
        let ack: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
        (ack["run_id"] == self.workflow_smoke.run_id
            && ack["stage_number"] == self.workflow_smoke.stage
            && ack["stage"] == self.workflow_smoke.label
            && ack["nonblank"] == true)
            .then_some(ack)
    }
    fn workflow_begin_seed(&mut self) {
        let paths = self.paths.clone();
        let catalog = self.catalog.clone();
        let (tx, rx) = mpsc::channel();
        self.workflow_smoke.seed_rx = Some(rx);
        std::thread::spawn(move || {
            let result =
                validated_cache_seed(paths, &catalog).map_err(|error| format!("{error:#}"));
            let _ = tx.send(result);
        });
    }
    fn workflow_initialize(&mut self, cx: &mut Context<Self>) -> Result<()> {
        let seed = self
            .workflow_smoke
            .seed_rx
            .as_ref()
            .context("official seed worker missing")?
            .try_recv();
        let seed = match seed {
            Ok(result) => result.map_err(anyhow::Error::msg)?,
            Err(mpsc::TryRecvError::Empty) => return Ok(()),
            Err(mpsc::TryRecvError::Disconnected) => {
                anyhow::bail!("official seed worker disconnected")
            }
        };
        self.workflow_smoke.seed_rx = None;
        self.workflow_smoke.seed_finished = true;
        self.workflow_smoke.seed_errors = seed.errors;
        let mut loaded = Vec::new();
        for (id, faces) in seed.families {
            if let Some(first) = faces.first() {
                self.catalog_faces.insert(id.clone(), first.clone());
            }
            loaded.push(id);
            for face in faces {
                self.fresh_faces.insert(face.id.clone());
                if !self.fonts.iter().any(|f| f.id == face.id) {
                    self.fonts.push(face);
                }
            }
        }
        // Use the same isolated evidence store as CatalogPreview events. Otherwise
        // a later preview reload would discard these validated cache witnesses.
        for evidence in &seed.evidence {
            self.store.add_evidence(evidence)?;
        }
        self.evidence = self.store.load_evidence()?;
        self.reassess();
        let links = self
            .workflow
            .links
            .as_ref()
            .context("family linkage missing after scan")?;
        let group = links
            .groups
            .iter()
            .filter(|g| {
                g.face_ids.len() > 1 && g.faces.iter().any(|f| is_installed_origin(f.origin))
            })
            .max_by_key(|g| (g.name == "Fira Code", g.face_ids.len()))
            .context("No installed multi-style family available")?;
        let local = group
            .faces
            .iter()
            .find(|f| is_installed_origin(f.origin))
            .context("installed local family missing")?;
        let catalog_id = links
            .local(&local.face_id)
            .and_then(|l| {
                l.targets.iter().find_map(|t| match t {
                    JumpTarget::CatalogFamily { family_id } if loaded.contains(family_id) => {
                        Some(family_id.clone())
                    }
                    _ => None,
                })
            })
            .context("No actual official cached target for the installed family")?;
        self.workflow_smoke.local_id = Some(local.face_id.clone());
        self.workflow_smoke.group_id = Some(group.id.clone());
        self.workflow_smoke.catalog_id = Some(catalog_id);
        self.workflow_smoke.extra_catalog_id = self
            .catalog
            .iter()
            .find(|f| f.name == "Abel" && loaded.contains(&f.id))
            .map(|f| f.id.clone());
        self.workflow_smoke.exact_catalog_id = self
            .catalog
            .iter()
            .filter(|f| loaded.contains(&f.id))
            .find(|f| {
                links
                    .catalog(&f.id)
                    .is_some_and(|l| l.state == RelationState::ExactInstalled)
            })
            .map(|f| f.id.clone());
        if let Some(id) = &self.workflow_smoke.exact_catalog_id
            && let Some(installed) = links
                .catalog(id)
                .and_then(|l| l.exact_installed_face_ids.first())
                .and_then(|id| self.fonts.iter().find(|f| &f.id == id))
        {
            self.workflow_smoke.duplicate_id = self
                .fonts
                .iter()
                .find(|f| {
                    !is_installed(f)
                        && f.sha256.eq_ignore_ascii_case(&installed.sha256)
                        && f.face_index == installed.face_index
                })
                .map(|f| f.id.clone());
        }
        for face in self.fonts.iter().filter(|f| is_installed(f)) {
            // Read-only proof covers every physical file in the workflow's anchor family,
            // plus any exact installed counterpart to an official cached file.
            if (face.family == group.name
                || self
                    .workflow_smoke
                    .duplicate_id
                    .as_ref()
                    .and_then(|id| self.fonts.iter().find(|f| &f.id == id))
                    .is_some_and(|f| f.sha256 == face.sha256))
                && !self
                    .workflow_smoke
                    .readonly
                    .iter()
                    .any(|(p, _)| path_key(p) == path_key(&face.path))
            {
                self.workflow_smoke
                    .readonly
                    .push((face.path.clone(), face.sha256.clone()));
            }
        }
        self.workflow_smoke.check("real_scan_and_validated_official_seed",!loaded.is_empty()&&!self.fresh_faces.is_empty(),serde_json::json!({"loaded_families":loaded,"fonts":self.fonts.len(),"seed_errors":self.workflow_smoke.seed_errors}));
        self.workflow_check_experience(cx)?;
        let id = self.workflow_smoke.local_id.clone().unwrap();
        self.workflow.selected_local.insert(id.clone());
        self.workflow.theme = chrome::ThemeMode::Light;
        self.navigate_to(JumpTarget::LocalFace { face_id: id }, cx);
        self.sample
            .update(cx, |input, cx| input.set_text("字集 Font Aa 4567", cx));
        self.workflow_smoke.sample_generation = self.sample_generation;
        self.ensure_previews(cx);
        self.workflow_stage("localselected", cx);
        Ok(())
    }
    fn workflow_check_region(&mut self, name: &str, region: DistributionRegion, cx: &App) {
        let visible = self.font_indices(cx);
        let valid = self.workflow.region == Some(region)
            && self.coverage_filter == CoverageFilter::All
            && self.sample_generation == self.workflow_smoke.sample_generation
            && visible
                .iter()
                .all(|i| face_regions(&self.fonts[*i]).contains(&region));
        let rendered = self.workflow_smoke.rendered("family_group", |_| true);
        self.workflow_smoke.check(
            name,
            valid && (!visible.is_empty() && rendered),
            serde_json::json!({
                "region":format!("{region:?}"),"matching_faces":visible.len(),
                "character_coverage_filter":"All","sample_generation":self.sample_generation,
                "rendered":rendered,
            }),
        );
    }
    pub(super) fn advance_workflow_smoke(&mut self, cx: &mut Context<Self>) {
        if !self.workflow_smoke.enabled || self.workflow_smoke.finished {
            return;
        }
        if !self.workflow_smoke.checked_guard {
            self.workflow_smoke.checked_guard = true;
            let guard = (|| -> Result<()> {
                anyhow::ensure!(
                    std::env::args().any(|a| a == "--smoke-independent"),
                    "--smoke-workflow requires --smoke-independent"
                );
                let path = self
                    .smoke
                    .as_ref()
                    .context("--smoke result.json is required")?;
                let root = std::fs::canonicalize(&self.paths.root)?;
                let env_root = std::fs::canonicalize(PathBuf::from(
                    std::env::var_os("FONTMANAGER_DATA_DIR")
                        .context("explicit independent data directory required")?,
                ))?;
                let output = std::fs::canonicalize(
                    path.parent()
                        .context("smoke result needs a parent directory")?,
                )?;
                anyhow::ensure!(
                    root == env_root && root == output.join("data"),
                    "workflow data directory must be the output directory's data subdirectory"
                );
                anyhow::ensure!(
                    !self.workflow_smoke.run_id.is_empty(),
                    "screenshot runner must provide a run id"
                );
                Ok(())
            })();
            self.workflow_smoke.check("independent_data_and_mutation_guard",guard.is_ok(),serde_json::json!({"error":guard.err().map(|e|format!("{e:#}")),"data":self.paths.root}));
            if !self.workflow_smoke.checks.last().unwrap().passed {
                self.workflow_finish(cx);
                return;
            }
        }
        self.workflow.source_cancel.store(true, Ordering::Relaxed);
        if self.started.elapsed() > Duration::from_secs(420) {
            self.workflow_smoke.check(
                "workflow_deadline",
                false,
                serde_json::json!({"stage":self.workflow_smoke.label,"progress":self.progress}),
            );
            self.workflow_finish(cx);
            return;
        }
        if self.workflow_smoke.stage == 0 {
            // Stop only the optional audit after the real scan has completed.
            if self.started.elapsed() > Duration::from_secs(12)
                && self.progress.starts_with("自动核查")
            {
                self.cancel.store(true, Ordering::Relaxed);
                self.catalog_cancel.store(true, Ordering::Relaxed);
            }
            if self.busy || !self.logs.iter().any(|s| s.starts_with("扫描完成")) {
                return;
            }
            if self.workflow_smoke.seed_rx.is_none() && !self.workflow_smoke.seed_finished {
                self.workflow_begin_seed();
            }
            if let Err(error) = self.workflow_initialize(cx) {
                self.workflow_smoke.check(
                    "native_dataset_available",
                    false,
                    serde_json::json!({"error":format!("{error:#}")}),
                );
                self.workflow_finish(cx);
            }
            return;
        }
        if self.workflow_smoke.advanced.elapsed() < Duration::from_millis(900) {
            return;
        }
        if !self.workflow_smoke.capture_ready {
            let ready = self.workflow_ready(cx);
            if !ready && self.workflow_smoke.advanced.elapsed() < Duration::from_secs(70) {
                return;
            }
            self.workflow_smoke.check(&format!("{}_render_ready",self.workflow_smoke.label),ready,
                serde_json::json!({"stage_number":self.workflow_smoke.stage,"busy":self.busy,"progress":self.progress}));
            self.workflow_smoke.capture_ready = true;
            if let Err(error) = self.workflow_publish(cx) {
                self.workflow_smoke.check(
                    "stage_report_written",
                    false,
                    serde_json::json!({"error":format!("{error:#}")}),
                );
                self.workflow_finish(cx);
            }
            return;
        }
        let Some(ack) = self.workflow_capture_ack() else {
            if self.workflow_smoke.advanced.elapsed() > Duration::from_secs(110) {
                self.workflow_smoke.check(
                    "native_screenshot_acknowledged",
                    false,
                    serde_json::json!({"stage":self.workflow_smoke.label}),
                );
                self.workflow_finish(cx);
            }
            return;
        };
        self.workflow_smoke.captures.push(ack);
        self.workflow_advance_stage(cx);
    }
    fn workflow_advance_stage(&mut self, cx: &mut Context<Self>) {
        let stage = self.workflow_smoke.stage;
        match stage {
            1 => {
                let collapsed = self.workflow_smoke.rendered("family_group", |p| {
                    p["id"].as_str() == self.workflow_smoke.group_id.as_deref()
                        && p["expanded"] == false
                        && p["visible_count"] == 1
                });
                let selected = self
                    .workflow_smoke
                    .local_id
                    .as_ref()
                    .is_some_and(|id| self.workflow.selected_local.contains(id));
                self.workflow_smoke.check(
                    "family_collapsed_and_local_selected",
                    collapsed && selected,
                    serde_json::json!({"group":self.workflow_smoke.group_id}),
                );
                // InputChanged is dispatched after the initial update has returned.
                self.workflow_smoke.sample_generation = self.sample_generation;
                if let Some(id) = &self.workflow_smoke.group_id {
                    self.workflow.expanded.insert(id.clone());
                }
                self.ensure_previews(cx);
                self.workflow_stage("familyexpanded", cx);
            }
            2 => {
                let expanded = self.workflow_smoke.rendered("family_group", |p| {
                    p["id"].as_str() == self.workflow_smoke.group_id.as_deref()
                        && p["expanded"] == true
                        && p["visible_count"].as_u64().is_some_and(|n| n > 1)
                });
                self.workflow_smoke.check(
                    "family_expansion_renders_styles",
                    expanded,
                    serde_json::json!({"visible_local_faces":self.visible_local_indices(cx).len()}),
                );
                if let Some(id) = self.workflow_smoke.catalog_id.clone() {
                    self.workflow.selected_catalog.insert(id.clone());
                    self.navigate_to(JumpTarget::CatalogFamily { family_id: id }, cx);
                }
                self.workflow_stage("discoverselected", cx);
            }
            3 => {
                let preserved = self
                    .workflow_smoke
                    .local_id
                    .as_ref()
                    .is_some_and(|id| self.workflow.selected_local.contains(id))
                    && self
                        .workflow_smoke
                        .catalog_id
                        .as_ref()
                        .is_some_and(|id| self.workflow.selected_catalog.contains(id));
                let shown = self.workflow_smoke.rendered("batch_bar", |p| {
                    p["selected_local"]
                        .as_array()
                        .is_some_and(|a| !a.is_empty())
                        && p["selected_catalog"]
                            .as_array()
                            .is_some_and(|a| !a.is_empty())
                });
                let target = self
                    .workflow_smoke
                    .catalog_id
                    .as_ref()
                    .and_then(|id| self.workflow.links.as_ref()?.catalog(id))
                    .and_then(|l| {
                        l.targets
                            .iter()
                            .find(|t| matches!(t, JumpTarget::LocalFace { .. }))
                    })
                    .cloned();
                self.workflow_smoke.check("local_to_discover_preserves_shared_selection",self.page==Page::Discover&&preserved&&shown&&target.is_some(),serde_json::json!({"selected_catalog":self.selected_catalog,"rendered_batch_bar":shown}));
                if let Some(JumpTarget::LocalFace { face_id }) = target {
                    self.workflow_smoke.return_id = Some(face_id.clone());
                    self.navigate_to(JumpTarget::LocalFace { face_id }, cx);
                }
                self.workflow_stage("localreturn", cx);
            }
            4 => {
                let preserved = self.page == Page::Local
                    && self.selected == self.workflow_smoke.return_id
                    && self.workflow.selected_local.len() == 1
                    && self.workflow.selected_catalog.len() == 1;
                self.workflow_smoke.check("discover_to_local_preserves_shared_selection",preserved,serde_json::json!({"selected_local":self.selected,"expected":self.workflow_smoke.return_id}));
                if let Some(id) = self.workflow_smoke.exact_catalog_id.clone() {
                    self.navigate_to(JumpTarget::CatalogFamily { family_id: id }, cx);
                } else if let Some(id) = self.workflow_smoke.catalog_id.clone() {
                    self.navigate_to(JumpTarget::CatalogFamily { family_id: id }, cx);
                }
                self.workflow_stage("catalogexact", cx);
            }
            5 => {
                let exact = self
                    .workflow_smoke
                    .exact_catalog_id
                    .as_ref()
                    .is_some_and(|id| {
                        self.workflow_smoke.rendered("catalog_actions", |p| {
                            p["family_id"] == *id
                                && p["exact"] == true
                                && p["install_visible"] == false
                        })
                    });
                self.workflow_smoke.check(
                    "exact_installed_catalog_hides_install",
                    exact,
                    serde_json::json!({"catalog_id":self.workflow_smoke.exact_catalog_id}),
                );
                if let Some(id) = self.workflow_smoke.duplicate_id.clone() {
                    self.navigate_to(JumpTarget::LocalFace { face_id: id }, cx);
                } else {
                    self.switch_page(Page::Local, cx);
                }
                self.workflow_stage("localexact", cx);
            }
            6 => {
                let exact = self.workflow_smoke.duplicate_id.as_ref().is_some_and(|id| {
                    self.workflow_smoke.rendered("local_actions", |p| {
                        p["face_id"] == *id
                            && p["exact_installed"] == true
                            && p["install_visible"] == false
                    })
                });
                self.workflow_smoke.check(
                    "exact_installed_local_copy_hides_install",
                    exact,
                    serde_json::json!({"downloaded_face":self.workflow_smoke.duplicate_id}),
                );
                self.switch_page(Page::Local, cx);
                self.clear_browse_filters(cx);
                self.workflow.region = Some(DistributionRegion::SimplifiedChinese);
                self.ensure_previews(cx);
                self.workflow_stage("regionsimplified", cx);
            }
            7 => {
                self.workflow_check_region(
                    "simplified_region_is_separate_from_glyph_coverage",
                    DistributionRegion::SimplifiedChinese,
                    cx,
                );
                self.workflow.region = Some(DistributionRegion::TraditionalChineseTaiwan);
                self.ensure_previews(cx);
                self.workflow_stage("regiontaiwan", cx);
            }
            8 => {
                self.workflow_check_region(
                    "taiwan_region_is_separate_from_glyph_coverage",
                    DistributionRegion::TraditionalChineseTaiwan,
                    cx,
                );
                self.workflow.region = Some(DistributionRegion::TraditionalChineseHongKong);
                self.ensure_previews(cx);
                self.workflow_stage("regionhongkong", cx);
            }
            9 => {
                self.workflow_check_region(
                    "hongkong_region_is_separate_from_glyph_coverage",
                    DistributionRegion::TraditionalChineseHongKong,
                    cx,
                );
                self.workflow.region = Some(DistributionRegion::PanCjk);
                self.ensure_previews(cx);
                self.workflow_stage("regionpancjk", cx);
            }
            10 => {
                self.workflow_check_region(
                    "pancjk_region_is_separate_from_glyph_coverage",
                    DistributionRegion::PanCjk,
                    cx,
                );
                self.workflow.region = None;
                self.search.update(cx, |i, cx| i.set_text("", cx));
                if let Some(id) = &self.workflow_smoke.extra_catalog_id {
                    self.workflow.selected_catalog.insert(id.clone());
                }
                if let Some(face) = self.fonts.iter().find(|f| {
                    is_installed(f)
                        && f.path
                            .extension()
                            .is_some_and(|e| e.eq_ignore_ascii_case("ttc"))
                }) {
                    self.workflow.selected_local.insert(face.id.clone());
                }
                let selections = self.selected_batch(false);
                self.workflow_smoke.check(
                    "batch_combines_both_page_selections",
                    !self.workflow.selected_local.is_empty()
                        && !self.workflow.selected_catalog.is_empty()
                        && selections.len()
                            == self.workflow.selected_local.len()
                                + self.workflow.selected_catalog.len(),
                    serde_json::json!({"selections":selections}),
                );
                self.prepare_batch_selection(selections, cx);
                self.workflow_stage("batchprepare", cx);
            }
            11 => {
                self.workflow_smoke.check(
                    "prepared_plan_waits_without_interrupting",
                    self.confirm.is_none() && !self.experience.prepared.is_empty(),
                    serde_json::json!({"modal_open":self.confirm.is_some(),"pending":self.experience.prepared.len()}),
                );
                self.review_prepared(cx);
                self.workflow_smoke.real_plan = match &self.confirm {
                    Some(Confirm::Batch(plan)) => serde_json::to_value(plan).ok(),
                    _ => None,
                };
                self.workflow_stage("batchconfirm", cx);
            }
            12 => {
                let plan = match &self.confirm {
                    Some(Confirm::Batch(plan)) => Some(plan.as_ref()),
                    _ => None,
                };
                let intact = plan.is_some_and(|p| {
                    p.items.len() > 1
                        && !p.cancelled
                        && p.items.iter().all(|i| i.keep_backup && !i.faces.is_empty())
                        && p.items
                            .iter()
                            .map(|i| path_key(&i.path))
                            .collect::<HashSet<_>>()
                            .len()
                            == p.items.len()
                });
                let ttc = plan.is_some_and(|p| {
                    p.items.iter().any(|i| {
                        i.path
                            .extension()
                            .is_some_and(|e| e.eq_ignore_ascii_case("ttc"))
                            && i.faces.len() > 1
                    })
                });
                let blocked = plan.is_some_and(|p| {
                    p.ready_count() == 0
                        && !p.items.is_empty()
                        && p.items.iter().all(|item| {
                            item.disposition == batch::BatchDisposition::Blocked
                                && item.reasons.iter().any(|reason| {
                                    reason.to_ascii_lowercase().contains("mstmc.ttf")
                                        && reason.contains("无法")
                                        && reason.contains("核验")
                                })
                        })
                });
                let rendered = self.workflow_smoke.rendered("batch_confirmation", |p| {
                    p["plan"]["items"].as_array().is_some_and(|a| a.len() > 1)
                });
                let execute_control = self
                    .workflow_smoke
                    .rendered("batch_execute_control", |_| true);
                let details = serde_json::json!({"backend":"SystemBatchBackend","fixture_only":false,"ready":plan.map_or(0,|p|p.ready_count()),"all_blocked_by_unreadable_installed_file":blocked,"ttc_faces_expanded":ttc,"rendered":rendered,"execute_control_rendered":execute_control,"plan":self.workflow_smoke.real_plan});
                self.workflow_smoke.check(
                    "real_blocked_merged_batch_confirmation_rendered",
                    intact
                        && rendered
                        && blocked
                        && !execute_control
                        && !self.workflow_smoke.memory_confirmation,
                    details.clone(),
                );
                self.workflow_smoke.check(
                    "real_installed_inventory_failure_blocks_every_item",
                    blocked && !execute_control,
                    details,
                );
                self.workflow_smoke.check(
                    "complete_collection_faces_visible_in_plan",
                    ttc,
                    serde_json::json!({"complete_ttc_present":ttc}),
                );
                self.cancel_confirmation(cx);
                self.workflow_stage("batchcancelled", cx);
            }
            13 => {
                self.workflow_smoke.check("batch_confirmation_cancel_changes_no_fonts",self.confirm.is_none()&&!self.busy,serde_json::json!({"confirmation_present":self.confirm.is_some(),"busy":self.busy,"backend":"SystemBatchBackend"}));
                match memory_ready_plan(&self.fonts) {
                    Ok((plan, evidence)) => {
                        self.workflow_smoke.memory_confirmation_plan = Some(evidence);
                        self.workflow_smoke.memory_confirmation = true;
                        self.progress =
                            "内存验收：仅使用内存清单，不会装卸真实字体；现在只查看并取消".into();
                        self.confirm = Some(Confirm::Batch(Box::new(plan)));
                    }
                    Err(error) => {
                        self.workflow_smoke.check(
                            "memory_ready_plan_available",
                            false,
                            serde_json::json!({"error":format!("{error:#}"),"fixture_only":true}),
                        );
                        self.workflow_finish(cx);
                        return;
                    }
                }
                self.workflow_stage("batchmemoryready", cx);
            }
            14 => {
                let plan = match &self.confirm {
                    Some(Confirm::Batch(plan)) => Some(plan.as_ref()),
                    _ => None,
                };
                let ready = plan.map_or(0, |p| p.ready_count());
                let intact = plan.is_some_and(|p| {
                    p.items.len() >= 3
                        && !p.cancelled
                        && p.items.iter().all(|i| {
                            i.keep_backup
                                && !i.faces.is_empty()
                                && i.disposition == batch::BatchDisposition::Ready
                        })
                        && p.items
                            .iter()
                            .map(|i| path_key(&i.path))
                            .collect::<HashSet<_>>()
                            .len()
                            == p.items.len()
                });
                let rendered = self.workflow_smoke.rendered("batch_confirmation", |p| {
                    p["plan"]["items"].as_array().is_some_and(|a| a.len() >= 3)
                });
                let execute_control = self.workflow_smoke.rendered("batch_execute_control", |p| {
                    p["ready_count"].as_u64().is_some_and(|n| n >= 3) && p["fixture_only"] == true
                });
                self.workflow_smoke.check("memory_ready_merged_batch_confirmation_rendered",intact && ready >= 3 && rendered && execute_control && self.workflow_smoke.memory_confirmation,serde_json::json!({"fixture_only":true,"backend":"MemoryBatchBackend","inventory":"in-memory parsed installed faces","ready":ready,"rendered":rendered,"execute_control_rendered":execute_control,"native_operations":0}));
                self.cancel_confirmation(cx);
                self.workflow_smoke.memory_confirmation = false;
                self.workflow_stage("batchmemorycancelled", cx);
            }
            15 => {
                self.workflow_smoke.check("memory_ready_confirmation_cancel_changes_no_fonts",self.confirm.is_none()&&!self.busy&&!self.workflow_smoke.memory_confirmation,serde_json::json!({"fixture_only":true,"confirmation_present":self.confirm.is_some(),"busy":self.busy,"native_operations":0}));
                match memory_execution(&self.fonts) {
                    Ok((report, evidence)) => {
                        self.workflow.batch_report = Some(report);
                        self.workflow_smoke.memory_execution = Some(evidence);
                    }
                    Err(error) => self.workflow_smoke.check(
                        "memory_batch_fixture_available",
                        false,
                        serde_json::json!({"error":format!("{error:#}")}),
                    ),
                }
                self.workflow_stage("batchresultsfixture", cx);
            }
            16 => {
                let report = self.workflow.batch_report.as_ref();
                let statuses = [
                    batch::BatchResultStatus::Succeeded,
                    batch::BatchResultStatus::Skipped,
                    batch::BatchResultStatus::Failed,
                    batch::BatchResultStatus::Cancelled,
                ];
                let all = report.is_some_and(|r| {
                    r.cancelled
                        && statuses
                            .iter()
                            .all(|s| r.results.iter().any(|i| i.status == *s))
                        && r.results.iter().all(|i| i.message.contains("内存验收"))
                });
                let rendered = self.workflow_smoke.rendered("batch_bar", |p| {
                    p["results"]["results"]
                        .as_array()
                        .is_some_and(|a| a.len() == 4)
                });
                self.workflow_smoke.check(
                    "memory_batch_cancel_retains_completed_results",
                    all && rendered,
                    serde_json::json!({"fixture_only":true,"report":report,"rendered":rendered}),
                );
                // Drive the actual Done event after a completed item and cancellation.
                // The follow-up scan reads real files; the executor above remains memory-only.
                self.rescan_after_job = true;
                self.cancel.store(true, Ordering::Relaxed);
                let _ = self.tx.send(Event::Done);
                self.workflow.theme = chrome::ThemeMode::Light;
                if let Some(id) = self.workflow_smoke.local_id.clone() {
                    self.navigate_to(JumpTarget::LocalFace { face_id: id }, cx);
                }
                self.workflow_stage("themelight", cx);
            }
            17 => {
                self.workflow_smoke.check(
                    "cancelled_completed_job_refreshes_without_restarting_audit",
                    !self.busy && !self.rescan_after_job && !self.audit_after_scan && !self.audit_after_job,
                    serde_json::json!({"busy":self.busy,"scan_complete":!self.fresh_faces.is_empty(),"automatic_audit":self.audit_after_scan}),
                );
                let light = self.workflow_smoke.rendered("chrome", |p| {
                    p["dark"] == false && p["bg"] == 0xf6f7fa && p["panel"] == 0xffffff
                });
                self.workflow_smoke.check(
                    "light_theme_rendered_in_native_chrome",
                    light,
                    serde_json::json!({"theme":"Light"}),
                );
                self.workflow.theme = chrome::ThemeMode::Dark;
                self.workflow_stage("themedark", cx);
            }
            18 => {
                let dark = self.workflow_smoke.rendered("chrome", |p| {
                    p["dark"] == true && p["bg"] == 0x15171b && p["panel"] == 0x1d2026
                });
                self.workflow_smoke.check(
                    "dark_theme_rendered_in_native_chrome",
                    dark,
                    serde_json::json!({"theme":"Dark"}),
                );
                self.workflow_stage("workflowfinal", cx);
            }
            _ => self.workflow_finish(cx),
        }
    }
}

fn is_installed_origin(origin: FontOrigin) -> bool {
    matches!(
        origin,
        FontOrigin::UserInstalled | FontOrigin::SystemInstalled
    )
}

/// Only memory changes are possible in this backend. Scans remain actual file reads.
struct MemoryBatchBackend {
    installed: Vec<FontFace>,
    calls: usize,
}
impl batch::BatchBackend for MemoryBatchBackend {
    fn installed_faces(&mut self, _: &AtomicBool) -> Result<Vec<FontFace>> {
        Ok(self.installed.clone())
    }
    fn download_family(
        &mut self,
        _: &CatalogFamily,
        _: &AtomicBool,
        _: &mut dyn FnMut(font_sources::DownloadProgress),
    ) -> Result<Vec<LicenseEvidence>> {
        anyhow::bail!("内存验收不下载文件")
    }
    fn preflight_install(&mut self, _: &FontFace, _: InstallScope) -> Result<()> {
        Ok(())
    }
    fn preflight_uninstall(&mut self, face: &FontFace) -> Result<InstallScope> {
        Ok(if face.origin == FontOrigin::SystemInstalled {
            InstallScope::Global
        } else {
            InstallScope::User
        })
    }
    fn install(&mut self, _: &FontFace, _: InstallScope) -> Result<font_platform::OperationRecord> {
        anyhow::bail!("内存验收不应调用安装")
    }
    fn uninstall(&mut self, face: &FontFace, _: bool) -> Result<font_platform::OperationRecord> {
        self.calls += 1;
        if self.calls == 2 {
            anyhow::bail!("内存验收预设失败；未调用系统装卸")
        }
        self.installed
            .retain(|f| path_key(&f.path) != path_key(&face.path));
        Ok(font_platform::OperationRecord {
            id: "workflow-memory-only-success".into(),
            created_at: chrono::Utc::now().to_rfc3339(),
            kind: font_platform::OperationKind::Uninstall,
            scope: if face.origin == FontOrigin::SystemInstalled {
                InstallScope::Global
            } else {
                InstallScope::User
            },
            status: font_platform::OperationStatus::Completed,
            path: face.path.clone(),
            sha256: face.sha256.clone(),
            backup_path: None,
            registry_entries: vec![],
            replacement_sha256: None,
            replacement_registry_entries: vec![],
            quarantine_path: None,
            removed_resource_count: 0,
            related_record_id: None,
            message: "内存验收模拟成功；未装卸真实字体，未生成实际备份".into(),
        })
    }
}
fn memory_ready_plan(fonts: &[FontFace]) -> Result<(batch::BatchPlan, serde_json::Value)> {
    let mut selected = Vec::new();
    let collection = fonts
        .iter()
        .find(|f| {
            is_installed(f)
                && f.path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("ttc"))
        })
        .context("actual installed TTC required for memory-ready confirmation")?;
    selected.push(collection.clone());
    let mut paths = HashSet::from([path_key(&collection.path)]);
    selected.extend(
        fonts
            .iter()
            .filter(|f| {
                is_installed(f)
                    && f.path
                        .extension()
                        .is_some_and(|e| e.eq_ignore_ascii_case("ttf"))
                    && paths.insert(path_key(&f.path))
            })
            .take(3)
            .cloned(),
    );
    anyhow::ensure!(
        selected.len() == 4,
        "memory-ready confirmation needs three actual TTF files and an actual TTC"
    );
    // This is explicitly a supplied in-memory inventory of parsed witnesses. It
    // makes no claim that the real machine's unreadable inventory is complete.
    let mut backend = MemoryBatchBackend {
        installed: fonts.iter().filter(|f| is_installed(f)).cloned().collect(),
        calls: 0,
    };
    let selections: Vec<_> = selected
        .into_iter()
        .map(batch::BatchSelection::UninstallLocal)
        .collect();
    let cancel = AtomicBool::new(false);
    let plan = batch::prepare_batch(
        &mut backend,
        &selections,
        fonts,
        batch::BatchOptions::default(),
        &cancel,
        |_| {},
    )?;
    anyhow::ensure!(
        plan.ready_count() >= 3
            && plan
                .items
                .iter()
                .all(|i| i.disposition == batch::BatchDisposition::Ready)
            && backend.calls == 0,
        "memory-ready preparation failed without executing any operation"
    );
    let evidence = serde_json::json!({"fixture_only":true,"backend":"MemoryBatchBackend","inventory":"in-memory snapshot of actual parsed installed faces; not the complete machine inventory","native_operations":0,"memory_operation_calls":backend.calls,"ready_count":plan.ready_count(),"plan":plan});
    Ok((plan, evidence))
}

fn memory_execution(fonts: &[FontFace]) -> Result<(batch::BatchReport, serde_json::Value)> {
    let mut paths = HashSet::new();
    let faces: Vec<_> = fonts
        .iter()
        .filter(|f| {
            is_installed(f)
                && f.path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("ttf"))
                && paths.insert(path_key(&f.path))
        })
        .take(4)
        .cloned()
        .collect();
    anyhow::ensure!(
        faces.len() == 4,
        "Need four actual installed TTF files for memory-only execution"
    );
    let mut backend = MemoryBatchBackend {
        installed: fonts.iter().filter(|f| is_installed(f)).cloned().collect(),
        calls: 0,
    };
    let selections = vec![
        batch::BatchSelection::UninstallLocal(faces[0].clone()),
        batch::BatchSelection::UninstallLocal(faces[1].clone()),
        batch::BatchSelection::UninstallLocal(faces[2].clone()),
        batch::BatchSelection::InstallLocal(faces[3].clone()),
    ];
    let cancel = AtomicBool::new(false);
    let plan = batch::prepare_batch(
        &mut backend,
        &selections,
        fonts,
        batch::BatchOptions::default(),
        &cancel,
        |_| {},
    )?;
    let mut report = batch::execute_batch(&mut backend, &plan, &cancel, |row| {
        if row.status == batch::BatchResultStatus::Failed {
            cancel.store(true, Ordering::Relaxed);
        }
    });
    for row in &mut report.results {
        if !row.message.contains("内存验收") {
            row.message = format!("内存验收：{}；真实字体未改动", row.message);
        }
    }
    let preserved = report
        .results
        .first()
        .is_some_and(|r| r.status == batch::BatchResultStatus::Succeeded)
        && backend.calls == 2
        && !backend
            .installed
            .iter()
            .any(|f| path_key(&f.path) == path_key(&faces[0].path));
    anyhow::ensure!(
        preserved,
        "Memory cancellation did not retain the completed item"
    );
    let evidence = serde_json::json!({"fixture_only":true,"backend":"MemoryBatchBackend","native_operations":0,"memory_operation_calls":backend.calls,"completed_item_retained":preserved,"plan":plan,"report":report});
    Ok((report, evidence))
}

#[cfg(test)]
mod tests {
    use super::{CacheOnlyTransport, validated_cache_seed};
    use anyhow::{Context, Result};
    use font_core::model::AppPaths;
    use font_sources::Sources;
    use std::{
        path::{Path, PathBuf},
        sync::Arc,
    };

    #[test]
    #[ignore = "requires a copied independent official cache via FONTMANAGER_WORKFLOW_CACHE_TEST_ROOT"]
    fn reuses_validated_isolated_official_cache() -> Result<()> {
        let root = PathBuf::from(
            std::env::var_os("FONTMANAGER_WORKFLOW_CACHE_TEST_ROOT")
                .context("explicit isolated cache root required")?,
        );
        anyhow::ensure!(
            root.file_name().is_some_and(|s| s == "data")
                && root
                    .parent()
                    .and_then(Path::file_name)
                    .is_some_and(|s| s.to_string_lossy().starts_with("workflow-native-")),
            "cache regression must use an isolated workflow data directory"
        );
        let paths = AppPaths::new(root);
        let catalog =
            Sources::with_transport(paths.clone(), Arc::new(CacheOnlyTransport))?.load_catalog()?;
        let seed = validated_cache_seed(paths, &catalog)?;
        println!("seeded={} errors={:?}", seed.families.len(), seed.errors);
        for name in [
            "Zhi Mang Xing",
            "Fira Code",
            "Abel",
            "Roboto",
            "Roboto Condensed",
        ] {
            let family = catalog
                .iter()
                .find(|f| f.name == name)
                .context("bundled acceptance family missing")?;
            anyhow::ensure!(
                seed.families
                    .iter()
                    .any(|(id, faces)| id == &family.id && !faces.is_empty()),
                "existing official cache was not revalidated for {name}"
            );
        }
        Ok(())
    }
}
