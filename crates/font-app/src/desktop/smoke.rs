//! Deterministic native UI tour. This never installs or removes a font.
use super::*;
use sha2::Digest;

#[derive(Clone, serde::Serialize)]
pub(super) struct PreviewRender {
    pub page: String,
    pub surface: String,
    pub key: String,
    pub width: u32,
    pub height: u32,
    pub missing: usize,
    pub ink_pixels: usize,
}

pub(super) struct SmokeTour {
    pub enabled: bool,
    pub finished: bool,
    pub rendered: HashSet<String>,
    pub checks: Vec<(String, bool)>,
    pub max_previews: usize,
    preview_renders: std::cell::RefCell<Vec<PreviewRender>>,
    pub independent: bool,
    pub ui_checks: Vec<(String, bool)>,
    ui_renders: std::cell::RefCell<Vec<serde_json::Value>>,
    ui_stage: usize,
    conclusion_snapshot: Option<(String, serde_json::Value)>,
    previous_generation: u64,
    catalog_baseline: HashSet<String>,
    fixture_id: Option<String>,
    fixture_path: Option<PathBuf>,
    readonly_hashes: Vec<(PathBuf, String)>,
    original_history: Option<Vec<font_platform::OperationRecord>>,
    stage: usize,
    advanced: Instant,
}
impl SmokeTour {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            finished: false,
            rendered: HashSet::new(),
            checks: vec![],
            max_previews: 0,
            preview_renders: std::cell::RefCell::new(vec![]),
            independent: std::env::args().any(|arg| arg == "--smoke-independent"),
            ui_checks: vec![],
            ui_renders: std::cell::RefCell::new(vec![]),
            ui_stage: 0,
            conclusion_snapshot: None,
            previous_generation: 0,
            catalog_baseline: HashSet::new(),
            fixture_id: None,
            fixture_path: None,
            readonly_hashes: vec![],
            original_history: None,
            stage: 0,
            advanced: Instant::now(),
        }
    }
    /// Called only where a completed preview image is inserted into the UI.
    #[allow(clippy::too_many_arguments)]
    pub fn record_preview(
        &self,
        page: Page,
        surface: &str,
        key: &str,
        width: u32,
        height: u32,
        missing: usize,
        ink_pixels: usize,
    ) {
        if !self.enabled {
            return;
        }
        let page = match page {
            Page::Local => "local",
            Page::Discover => "discover",
            Page::Favorites => "favorites",
            Page::Group => "group",
            Page::Compare => "compare",
            Page::History => "history",
            Page::Settings => "settings",
        };
        let record = PreviewRender {
            page: page.into(),
            surface: surface.into(),
            key: key.into(),
            width,
            height,
            missing,
            ink_pixels,
        };
        let mut renders = self.preview_renders.borrow_mut();
        if let Some(existing) = renders
            .iter_mut()
            .find(|entry| entry.page == page && entry.surface == surface && entry.key == key)
        {
            *existing = record;
        } else {
            // Bound evidence independently of the application's preview cache.
            if renders.len() == 512 {
                renders.remove(0);
            }
            renders.push(record);
        }
    }

    pub fn preview_records(&self) -> Vec<PreviewRender> {
        self.preview_renders.borrow().clone()
    }

    /// Only production render branches supply these records.
    pub fn record_ui(&self, kind: &str, payload: serde_json::Value) {
        if !self.enabled {
            return;
        }
        let value = serde_json::json!({"kind":kind,"payload":payload,"stage":self.ui_stage});
        let mut records = self.ui_renders.borrow_mut();
        if !records.contains(&value) {
            if records.len() >= 512 {
                records.remove(0);
            }
            records.push(value);
        }
    }
    pub fn ui_records(&self) -> Vec<serde_json::Value> {
        self.ui_renders.borrow().clone()
    }

    pub fn record_render(&mut self, page: Page, license: bool) {
        self.rendered.insert(
            match page {
                Page::Local => "local",
                Page::Discover => "discover",
                Page::Favorites => "favorites",
                Page::Group => "group",
                Page::Compare => "compare",
                Page::History => "history",
                Page::Settings => "settings",
            }
            .into(),
        );
        if license {
            self.rendered.insert("license".into());
        }
    }
}
impl FontApp {
    pub(super) fn advance_smoke(&mut self, cx: &mut Context<Self>) {
        self.smoke_tour.max_previews = self.smoke_tour.max_previews.max(self.previews.len());
        if self.smoke_tour.independent && self.smoke.is_some() && self.smoke_tour.enabled {
            if self.busy
                && self.smoke_tour.stage == 0
                && self.started.elapsed() > Duration::from_secs(12)
                && self.progress.starts_with("自动核查")
            {
                self.cancel.store(true, Ordering::Relaxed);
                self.catalog_cancel.store(true, Ordering::Relaxed);
            }
            if self.smoke_tour.ui_stage > 0 {
                self.advance_independent_smoke(cx);
                return;
            }
        }
        if self.smoke.is_none()
            || !self.smoke_tour.enabled
            || self.smoke_tour.finished
            || self.busy
            || self.fonts.is_empty()
            || self.previews.is_empty()
            || self.started.elapsed() < Duration::from_secs(12)
            || self.smoke_tour.advanced.elapsed() < Duration::from_secs(2)
        {
            return;
        }
        let records = self.smoke_tour.preview_records();
        let shown = |page: &str, surface: &str, key: &str| {
            records.iter().any(|record| {
                record.page == page
                    && record.surface == surface
                    && record.key == key
                    && record.width > 0
                    && record.height > 0
                    && record.ink_pixels > 0
            })
        };
        let local_key = self.selected_face().map(|face| self.preview_key(face, cx));
        let catalog_key = self
            .selected_catalog
            .as_ref()
            .and_then(|id| self.catalog_faces.get(id))
            .map(|face| self.preview_key(face, cx));
        let local_ready = local_key
            .as_ref()
            .is_some_and(|key| shown("local", "list", key) && shown("local", "detail", key));
        let discover_ready = catalog_key
            .as_ref()
            .is_some_and(|key| shown("discover", "list", key) && shown("discover", "detail", key));
        let compare_ready = self.compare.len() == 4
            && self
                .fonts
                .iter()
                .filter(|face| self.compare.contains(&face.id))
                .all(|face| shown("compare", "detail", &self.preview_key(face, cx)));
        // A missing/failed raster becomes an explicit failed check after a bounded wait.
        let ready = match self.smoke_tour.stage {
            1 | 5 => local_ready,
            2..=4 => discover_ready,
            8 => compare_ready,
            _ => true,
        };
        if !ready && self.smoke_tour.advanced.elapsed() < Duration::from_secs(35) {
            return;
        }
        let label = match self.smoke_tour.stage {
            0 => {
                let chosen = self
                    .fonts
                    .iter()
                    .find(|face| face.family == "Abel")
                    .or_else(|| {
                        self.fonts.iter().find(|face| {
                            self.assessments.get(&face.id).is_some_and(|assessment| {
                                assessment.status == LicenseStatus::VerifiedOpen
                            })
                        })
                    })
                    .unwrap_or(&self.fonts[0])
                    .id
                    .clone();
                self.selected = Some(chosen.clone());
                let query = self.selected_face().unwrap().family.clone();
                self.offset = 0;
                self.search
                    .update(cx, |input, cx| input.set_text(&query, cx));
                self.preview_size = 48.;
                self.sample
                    .update(cx, |input, cx| input.set_text("Font Aa 0123", cx));
                if !self.favorites.contains(&chosen) {
                    self.toggle_favorite(chosen.clone(), cx);
                }
                let favorite_saved = self
                    .store
                    .favorites()
                    .is_ok_and(|items| items.contains(&chosen));
                self.smoke_tour
                    .checks
                    .push(("favorite_persisted".into(), favorite_saved));
                let group = "界面烟测分组".to_string();
                let group_saved = self
                    .store
                    .create_group(&group)
                    .and_then(|_| self.store.add_to_group(&group, &chosen))
                    .is_ok();
                self.groups = self.store.groups().unwrap_or_default();
                self.group = group;
                self.group_members = self.store.group_members(&self.group).unwrap_or_default();
                self.smoke_tour.checks.push((
                    "group_persisted".into(),
                    group_saved && self.group_members.contains(&chosen),
                ));
                let mut unique_faces = HashSet::new();
                self.compare = self
                    .fonts
                    .iter()
                    .filter(|face| unique_faces.insert((face.sha256.clone(), face.face_index)))
                    .take(4)
                    .map(|face| face.id.clone())
                    .collect();
                let auto_audit = self.last_audit.as_ref().is_some_and(|report| {
                    !report.cancelled
                        && !report.offline
                        && !report.fonts.is_empty()
                        && report.fonts.len() == self.fonts.len()
                        && report.checked + report.reused > 0
                        && report.fonts.iter().all(|font| font.sha256.len() == 64)
                });
                self.smoke_tour
                    .checks
                    .push(("scan_auto_audit".into(), auto_audit));
                self.ensure_previews(cx);
                "local"
            }
            1 => {
                self.smoke_tour.checks.push((
                    "local_list_glyphs".into(),
                    local_key
                        .as_ref()
                        .is_some_and(|key| shown("local", "list", key)),
                ));
                self.smoke_tour.checks.push((
                    "local_detail_glyphs".into(),
                    local_key
                        .as_ref()
                        .is_some_and(|key| shown("local", "detail", key)),
                ));
                self.switch_page(Page::Discover, cx);
                self.selected_catalog = self
                    .catalog
                    .iter()
                    .find(|family| family.name == "Abel")
                    .map(|family| family.id.clone());
                self.search
                    .update(cx, |input, cx| input.set_text("Abel", cx));
                self.ensure_previews(cx);
                "discover"
            }
            2 => {
                self.smoke_tour.checks.push((
                    "discover_list_glyphs".into(),
                    catalog_key
                        .as_ref()
                        .is_some_and(|key| shown("discover", "list", key)),
                ));
                self.smoke_tour.checks.push((
                    "discover_detail_glyphs".into(),
                    catalog_key
                        .as_ref()
                        .is_some_and(|key| shown("discover", "detail", key)),
                ));
                self.sample.update(cx, |input, cx| {
                    input.set_text("字集 Font Aa 4567 \u{10ffff}", cx)
                });
                self.ensure_previews(cx);
                "discovertext"
            }
            3 => {
                let correct_text = self.sample.read(cx).text() == "字集 Font Aa 4567 \u{10ffff}";
                self.smoke_tour.checks.push((
                    "shared_sample_discover".into(),
                    correct_text && discover_ready,
                ));
                let missing = catalog_key.as_ref().is_some_and(|key| {
                    records.iter().any(|record| {
                        record.page == "discover"
                            && record.surface == "detail"
                            && &record.key == key
                            && record.missing > 0
                            && record.ink_pixels > 0
                    })
                });
                self.smoke_tour
                    .checks
                    .push(("missing_glyph_discover".into(), missing));
                self.preview_size = 72.;
                self.ensure_previews(cx);
                "discoversize"
            }
            4 => {
                let height_grew = catalog_key.as_ref().is_some_and(|key| {
                    let current = records.iter().find(|record| {
                        record.page == "discover"
                            && record.surface == "detail"
                            && &record.key == key
                    });
                    let smaller = records.iter().find(|record| {
                        record.page == "discover"
                            && record.surface == "detail"
                            && record.key.contains("字集 Font Aa 4567")
                            && record.key.ends_with(&format!(":48:{}", self.dark))
                    });
                    current
                        .zip(smaller)
                        .is_some_and(|(current, smaller)| current.height > smaller.height)
                });
                self.smoke_tour.checks.push((
                    "shared_size_discover".into(),
                    self.preview_size == 72. && discover_ready && height_grew,
                ));
                self.switch_page(Page::Local, cx);
                let query = self.selected_face().unwrap().family.clone();
                self.offset = 0;
                self.search
                    .update(cx, |input, cx| input.set_text(&query, cx));
                self.ensure_previews(cx);
                "localshared"
            }
            5 => {
                let correct_text = self.sample.read(cx).text() == "字集 Font Aa 4567 \u{10ffff}";
                self.smoke_tour
                    .checks
                    .push(("shared_sample_local".into(), correct_text && local_ready));
                self.smoke_tour.checks.push((
                    "shared_size_local".into(),
                    self.preview_size == 72. && local_ready,
                ));
                let missing = local_key.as_ref().is_some_and(|key| {
                    records.iter().any(|record| {
                        record.page == "local"
                            && record.surface == "detail"
                            && &record.key == key
                            && record.missing > 0
                            && record.ink_pixels > 0
                    })
                });
                self.smoke_tour
                    .checks
                    .push(("missing_glyph_local".into(), missing));
                self.switch_page(Page::Favorites, cx);
                "favorites"
            }
            6 => {
                self.smoke_tour
                    .checks
                    .push(("favorite_filter".into(), !self.font_indices(cx).is_empty()));
                self.switch_page(Page::Group, cx);
                "group"
            }
            7 => {
                self.smoke_tour
                    .checks
                    .push(("group_filter".into(), !self.font_indices(cx).is_empty()));
                self.switch_page(Page::Compare, cx);
                "compare"
            }
            8 => {
                self.smoke_tour
                    .checks
                    .push(("four_font_comparison".into(), compare_ready));
                self.switch_page(Page::History, cx);
                "history"
            }
            9 => {
                self.switch_page(Page::Settings, cx);
                "settings"
            }
            10 => {
                let local_catalog = !self.catalog.is_empty()
                    && self
                        .store
                        .setting("auto_update")
                        .is_ok_and(|value| value.as_deref() == Some("false"))
                    && !self.paths.root.join("catalog-cache.json").exists();
                self.smoke_tour
                    .checks
                    .push(("local_catalog_no_refresh".into(), local_catalog));
                self.switch_page(Page::Local, cx);
                self.show_license = true;
                "license"
            }
            11 => {
                self.show_license = false;
                let query = self.selected_face().unwrap().family.clone();
                self.search
                    .update(cx, |input, cx| input.set_text(&query, cx));
                self.smoke_tour
                    .checks
                    .push(("font_search".into(), !self.font_indices(cx).is_empty()));
                "search"
            }
            12 => {
                self.search.update(cx, |input, cx| input.set_text("", cx));
                self.filter = Filter::Verified;
                let indices = self.font_indices(cx);
                self.smoke_tour.checks.push((
                    "verified_filter_excludes_inferred".into(),
                    !indices.is_empty()
                        && indices.iter().all(|index| {
                            self.assessments
                                .get(&self.fonts[*index].id)
                                .is_some_and(|assessment| {
                                    assessment.status == LicenseStatus::VerifiedOpen
                                })
                        }),
                ));
                self.ensure_previews(cx);
                "verified"
            }
            _ => {
                self.filter = Filter::All;
                if self.smoke_tour.independent {
                    self.smoke_tour.ui_stage = 1;
                    "coverageinit"
                } else {
                    self.smoke_tour.finished = true;
                    "complete"
                }
            }
        };
        self.smoke_tour.stage += 1;
        self.smoke_tour.advanced = Instant::now();
        if let Some(path) = &self.smoke {
            let state = serde_json::json!({"stage":label,"number":self.smoke_tour.stage});
            if let Ok(bytes) = serde_json::to_vec(&state) {
                let _ = std::fs::write(path.with_extension("stage.json"), bytes);
            }
        }
        cx.notify();
    }
}

impl FontApp {
    fn smoke_ui_check(&mut self, name: &str, passed: bool) {
        self.smoke_tour.ui_checks.push((name.to_string(), passed));
    }

    fn smoke_ui_checkpoint(&mut self, label: &str, cx: &mut Context<Self>) {
        self.smoke_tour.ui_stage += 1;
        self.smoke_tour.advanced = Instant::now();
        if let Some(path) = &self.smoke {
            let active: Vec<_> = if self.page == Page::Discover {
                self.catalog_indices(cx)
                    .into_iter()
                    .map(|index| self.catalog[index].id.clone())
                    .collect()
            } else {
                self.font_indices(cx)
                    .into_iter()
                    .map(|index| self.fonts[index].id.clone())
                    .collect()
            };
            let snapshot = serde_json::json!({
                "mode":"independent", "stage":label, "number":self.smoke_tour.ui_stage,
                "finished":self.smoke_tour.finished, "checks":self.smoke_tour.ui_checks,
                "legacy_checks":self.smoke_tour.checks, "ui_renders":self.smoke_tour.ui_records(),
                "active_ids":active, "sample_generation":self.sample_generation,
                "coverage_conclusions":self.preview_conclusions,
                "catalog_faces":self.catalog_faces.len(), "catalog_pending":self.pending_catalogs,
                "audit":self.last_audit,
            });
            if let Ok(bytes) = serde_json::to_vec_pretty(&snapshot) {
                let _ = std::fs::write(path.with_extension(format!("{label}.ui.json")), &bytes);
                let _ = std::fs::write(path.with_extension("ui.json"), bytes);
            }
            let state = serde_json::json!({"stage":label,"number":self.smoke_tour.ui_stage,"mode":"independent"});
            if let Ok(bytes) = serde_json::to_vec(&state) {
                let _ = std::fs::write(path.with_extension("stage.json"), bytes);
            }
        }
        cx.notify();
    }

    fn smoke_abel(&self) -> Option<FontFace> {
        self.fonts
            .iter()
            .find(|face| face.family == "Abel")
            .cloned()
    }

    fn smoke_fira(&self) -> Option<FontFace> {
        self.fonts
            .iter()
            .find(|face| {
                face.path.file_name().is_some_and(|name| {
                    name.to_string_lossy()
                        .eq_ignore_ascii_case("FiraCode-Regular.ttf")
                }) && matches!(
                    face.origin,
                    FontOrigin::SystemInstalled | FontOrigin::UserInstalled
                )
            })
            .cloned()
    }

    fn smoke_select_local(
        &mut self,
        face: &FontFace,
        coverage: CoverageFilter,
        cx: &mut Context<Self>,
    ) {
        self.selected = Some(face.id.clone());
        self.offset = 0;
        self.coverage_filter = coverage;
        self.search
            .update(cx, |input, cx| input.set_text(&face.family, cx));
        self.ensure_previews(cx);
    }

    fn smoke_request_preview(&mut self, face: &FontFace, cx: &mut Context<Self>) {
        self.explicit_previews.insert(self.coverage_key(face, cx));
        self.ensure_previews(cx);
        cx.notify();
    }

    fn smoke_selected_conclusion(&self, cx: &App) -> Option<&PreviewConclusion> {
        self.selected_face()
            .and_then(|face| self.preview_conclusions.get(&self.coverage_key(face, cx)))
    }

    fn advance_independent_smoke(&mut self, cx: &mut Context<Self>) {
        if self.smoke_tour.finished
            || self.busy
            || self.smoke_tour.advanced.elapsed() < Duration::from_secs(2)
        {
            return;
        }
        let stage = self.smoke_tour.ui_stage;
        let records = self.smoke_tour.ui_records();
        let actual_ui = |kind: &str, predicate: &dyn Fn(&serde_json::Value) -> bool| {
            records.iter().any(|record| {
                record["kind"] == kind
                    && record["stage"].as_u64() == Some(stage as u64)
                    && predicate(&record["payload"])
            })
        };
        let selected_ready = matches!(
            self.smoke_selected_conclusion(cx),
            Some(PreviewConclusion::Ready(_))
        );
        let selected_detail_visible = self.selected_face().is_some_and(|face| {
            let key = self.preview_key(face, cx);
            self.smoke_tour.preview_records().iter().any(|record| {
                record.page == "local"
                    && record.surface == "detail"
                    && record.key == key
                    && record.ink_pixels > 0
            })
        });
        let selected_failed = matches!(
            self.smoke_selected_conclusion(cx),
            Some(PreviewConclusion::Failed(_))
        );
        let catalog_ready = self
            .selected_catalog
            .as_ref()
            .and_then(|id| self.catalog_faces.get(id))
            .is_some_and(|face| {
                matches!(
                    self.preview_conclusions.get(&self.coverage_key(face, cx)),
                    Some(PreviewConclusion::Ready(_))
                )
            });
        let ready = match stage {
            3 => selected_ready && selected_detail_visible,
            7 | 12 | 25 => selected_ready,
            14 => selected_failed,
            18 => {
                catalog_ready
                    && self
                        .selected_catalog
                        .as_ref()
                        .and_then(|id| self.catalog_faces.get(id))
                        .is_some_and(|face| {
                            let key = self.preview_key(face, cx);
                            self.smoke_tour.preview_records().iter().any(|record| {
                                record.page == "discover"
                                    && record.surface == "detail"
                                    && record.key == key
                                    && record.ink_pixels > 0
                            })
                        })
            }
            22 => self
                .experience
                .prepared
                .iter()
                .any(|a| matches!(a, Confirm::Replace(_))),
            _ => true,
        };
        if !ready && self.smoke_tour.advanced.elapsed() < Duration::from_secs(65) {
            return;
        }
        let label = match stage {
            1 => {
                let cancelled = self
                    .last_audit
                    .as_ref()
                    .is_some_and(|report| report.cancelled);
                let legacy_truth = self.smoke_tour.checks.len() == 19
                    && self.smoke_tour.checks.iter().all(|(name, passed)| {
                        if name == "scan_auto_audit" {
                            *passed != cancelled
                        } else {
                            *passed
                        }
                    });
                self.smoke_ui_check("independent_keeps_legacy_audit_truth", legacy_truth);
                for face in [self.smoke_abel(), self.smoke_fira()].into_iter().flatten() {
                    if let Ok(bytes) = std::fs::read(&face.path) {
                        self.smoke_tour
                            .readonly_hashes
                            .push((face.path, format!("{:x}", sha2::Sha256::digest(&bytes))));
                    }
                }
                self.switch_page(Page::Local, cx);
                if let Some(face) = self.smoke_abel() {
                    self.smoke_select_local(&face, CoverageFilter::Untested, cx);
                }
                self.smoke_tour.previous_generation = self.sample_generation;
                self.sample
                    .update(cx, |input, cx| input.set_text("Font Aa 0123", cx));
                "coverageuntested"
            }
            2 => {
                let selected = self.selected_face().map(|face| face.id.clone());
                let ids = self.font_indices(cx);
                let untested = selected
                    .as_ref()
                    .is_some_and(|id| ids.iter().any(|index| &self.fonts[*index].id == id));
                self.smoke_ui_check(
                    "coverage_sample_invalidates",
                    self.sample_generation > self.smoke_tour.previous_generation
                        && self.smoke_selected_conclusion(cx).is_none(),
                );
                self.smoke_ui_check(
                    "coverage_untested_is_separate",
                    untested
                        && self
                            .font_indices_for_coverage(cx, CoverageFilter::Complete)
                            .is_empty()
                        && self
                            .font_indices_for_coverage(cx, CoverageFilter::MissingChinese)
                            .is_empty(),
                );
                if let Some(face) = self.selected_face().cloned() {
                    self.smoke_request_preview(&face, cx);
                }
                "coverageexplicit"
            }
            3 => {
                let complete = matches!(self.smoke_selected_conclusion(cx), Some(PreviewConclusion::Ready(coverage)) if coverage.is_complete());
                let selected = self.selected_face().cloned();
                self.smoke_ui_check(
                    "coverage_complete_from_real_glyphs",
                    complete && selected_detail_visible,
                );
                self.smoke_ui_check(
                    "coverage_completed_selection_notice_rendered",
                    actual_ui("coverage_selection_notice", &|data| data["page"] == "Local"),
                );
                self.coverage_filter = CoverageFilter::Complete;
                if let Some(face) = selected {
                    let key = self.coverage_key(&face, cx);
                    if let Some(conclusion) = self.preview_conclusions.get(&key) {
                        self.smoke_tour.conclusion_snapshot =
                            Some((key, serde_json::to_value(conclusion).unwrap_or_default()));
                    }
                }
                "coveragecomplete"
            }
            4 => {
                self.smoke_ui_check(
                    "coverage_complete_rendered_count",
                    actual_ui("coverage", &|data| {
                        data["active"] == true
                            && data["filter"] == "完整"
                            && data["count"].as_u64().is_some_and(|count| count > 0)
                    }),
                );
                let mut retained = false;
                if let Some(face) = self.selected_face().cloned() {
                    let key = self.preview_key(&face, cx);
                    let had_bitmap = self.previews.remove(&key).is_some();
                    self.preview_order.retain(|entry| entry != &key);
                    let bitmap_absent = !self.previews.contains_key(&key);
                    self.switch_page(Page::History, cx);
                    retained = self.smoke_tour.conclusion_snapshot.as_ref().is_some_and(
                        |(key, expected)| {
                            self.preview_conclusions
                                .get(key)
                                .and_then(|entry| serde_json::to_value(entry).ok())
                                .as_ref()
                                == Some(expected)
                        },
                    );
                    self.switch_page(Page::Local, cx);
                    self.smoke_select_local(&face, CoverageFilter::Complete, cx);
                    retained &= had_bitmap
                        && bitmap_absent
                        && self
                            .font_indices(cx)
                            .iter()
                            .any(|index| self.fonts[*index].id == face.id);
                }
                self.smoke_ui_check("coverage_survives_bitmap_eviction_and_navigation", retained);
                "coveragecached"
            }
            5 => {
                self.smoke_tour.previous_generation = self.sample_generation;
                self.coverage_filter = CoverageFilter::Untested;
                self.sample
                    .update(cx, |input, cx| input.set_text("字集 A z \u{10ffff}", cx));
                "coveragechanged"
            }
            6 => {
                let absent = self
                    .smoke_tour
                    .conclusion_snapshot
                    .as_ref()
                    .is_some_and(|(key, _)| !self.preview_conclusions.contains_key(key));
                self.smoke_ui_check(
                    "coverage_old_sample_does_not_leak",
                    absent
                        && self.sample_generation > self.smoke_tour.previous_generation
                        && self.smoke_selected_conclusion(cx).is_none(),
                );
                if let Some(face) = self.selected_face().cloned() {
                    self.smoke_request_preview(&face, cx);
                }
                "coveragechinesepending"
            }
            7 => {
                let classified = matches!(self.smoke_selected_conclusion(cx), Some(PreviewConclusion::Ready(coverage)) if !coverage.missing_chinese.is_empty() && coverage.missing_english.is_empty() && !coverage.missing_other.is_empty());
                let id = self.selected.clone();
                let contains = |filter| {
                    id.as_ref().is_some_and(|id| {
                        self.font_indices_for_coverage(cx, filter)
                            .iter()
                            .any(|index| &self.fonts[*index].id == id)
                    })
                };
                let overlap = contains(CoverageFilter::MissingChinese)
                    && contains(CoverageFilter::MissingOther)
                    && !contains(CoverageFilter::MissingEnglish)
                    && !contains(CoverageFilter::Complete)
                    && !contains(CoverageFilter::Untested);
                self.smoke_ui_check(
                    "coverage_missing_chinese_and_other_overlap",
                    classified && overlap,
                );
                self.coverage_filter = CoverageFilter::MissingChinese;
                "coveragechinese"
            }
            8 => {
                self.smoke_ui_check(
                    "coverage_chinese_rendered_count",
                    actual_ui("coverage", &|data| {
                        data["active"] == true
                            && data["filter"] == "缺中文"
                            && data["count"].as_u64().is_some_and(|count| count > 0)
                    }),
                );
                self.coverage_filter = CoverageFilter::MissingOther;
                "coverageother"
            }
            9 => {
                self.smoke_ui_check(
                    "coverage_other_rendered_count",
                    actual_ui("coverage", &|data| {
                        data["active"] == true
                            && data["filter"] == "其他缺字"
                            && data["count"].as_u64().is_some_and(|count| count > 0)
                    }),
                );
                self.switch_page(Page::Favorites, cx);
                if let Some(face) = self.smoke_abel() {
                    self.smoke_select_local(&face, CoverageFilter::MissingChinese, cx);
                }
                self.filter = Filter::Verified;
                let indices = self.font_indices(cx);
                self.smoke_ui_check(
                    "coverage_combines_search_license_favorites",
                    !indices.is_empty()
                        && indices.iter().all(|index| {
                            let face = &self.fonts[*index];
                            face.family == "Abel"
                                && self.favorites.contains(&face.id)
                                && self
                                    .assessments
                                    .get(&face.id)
                                    .is_some_and(|a| a.status == LicenseStatus::VerifiedOpen)
                        }),
                );
                "coveragefavorites"
            }
            10 => {
                self.switch_page(Page::Group, cx);
                if let Some(face) = self.smoke_abel() {
                    self.smoke_select_local(&face, CoverageFilter::MissingChinese, cx);
                }
                self.filter = Filter::Verified;
                let indices = self.font_indices(cx);
                self.smoke_ui_check(
                    "coverage_combines_search_license_group",
                    !indices.is_empty()
                        && indices.iter().all(|index| {
                            let face = &self.fonts[*index];
                            face.family == "Abel"
                                && self.group_members.contains(&face.id)
                                && self
                                    .assessments
                                    .get(&face.id)
                                    .is_some_and(|a| a.status == LicenseStatus::VerifiedOpen)
                        }),
                );
                "coveragegroup"
            }
            11 => {
                self.switch_page(Page::Local, cx);
                let english_missing_face = self
                    .fonts
                    .iter()
                    .find(|face| face.family.to_ascii_lowercase().contains("20th"))
                    .or_else(|| {
                        self.fonts
                            .iter()
                            .find(|face| face.family.eq_ignore_ascii_case("Symbol"))
                    })
                    .cloned();
                if let Some(face) = english_missing_face {
                    self.smoke_select_local(&face, CoverageFilter::Untested, cx);
                    self.smoke_request_preview(&face, cx);
                }
                "coverageenglishpending"
            }
            12 => {
                let missing = matches!(self.smoke_selected_conclusion(cx), Some(PreviewConclusion::Ready(coverage)) if !coverage.missing_english.is_empty());
                self.coverage_filter = CoverageFilter::MissingEnglish;
                self.smoke_ui_check(
                    "coverage_missing_english_from_real_glyphs",
                    missing && !self.font_indices(cx).is_empty(),
                );
                "coverageenglish"
            }
            13 => {
                self.smoke_ui_check(
                    "coverage_english_rendered_count",
                    actual_ui("coverage", &|data| {
                        data["active"] == true
                            && data["filter"] == "缺英文"
                            && data["count"].as_u64().is_some_and(|count| count > 0)
                    }),
                );
                if let Some(mut face) = self.smoke_abel() {
                    let path = self.paths.root.join("smoke-invalid-preview.ttf");
                    let bytes = b"smoke fixture: invalid sfnt, never installed";
                    let made = std::fs::write(&path, bytes).is_ok();
                    face.path = path.clone();
                    face.sha256 = format!("{:x}", sha2::Sha256::digest(bytes));
                    face.id = "smoke-invalid-preview-fixture".into();
                    face.family = "Smoke invalid preview fixture".into();
                    face.origin = FontOrigin::Folder;
                    self.smoke_tour.fixture_id = Some(face.id.clone());
                    self.smoke_tour.fixture_path = Some(path);
                    self.fonts.push(face.clone());
                    self.smoke_select_local(&face, CoverageFilter::Untested, cx);
                    self.smoke_request_preview(&face, cx);
                    self.smoke_ui_check(
                        "coverage_invalid_fixture_is_isolated",
                        made && face.path.starts_with(&self.paths.root),
                    );
                }
                "coverageerrorpending"
            }
            14 => {
                let failed = matches!(self.smoke_selected_conclusion(cx), Some(PreviewConclusion::Failed(error)) if !error.is_empty());
                self.coverage_filter = CoverageFilter::Error;
                let id = self.smoke_tour.fixture_id.clone();
                let found = id.as_ref().is_some_and(|id| {
                    self.font_indices(cx)
                        .iter()
                        .any(|index| &self.fonts[*index].id == id)
                });
                let not_missing = id.as_ref().is_some_and(|id| {
                    [
                        CoverageFilter::Complete,
                        CoverageFilter::MissingChinese,
                        CoverageFilter::MissingEnglish,
                        CoverageFilter::MissingOther,
                    ]
                    .iter()
                    .all(|filter| {
                        self.font_indices_for_coverage(cx, *filter)
                            .iter()
                            .all(|index| &self.fonts[*index].id != id)
                    })
                });
                self.smoke_ui_check(
                    "coverage_error_is_not_missing_or_complete",
                    failed && found && not_missing,
                );
                "coverageerror"
            }
            15 => {
                self.smoke_ui_check(
                    "coverage_error_rendered_count",
                    actual_ui("coverage", &|data| {
                        data["active"] == true
                            && data["filter"] == "预览失败"
                            && data["count"].as_u64().is_some_and(|count| count > 0)
                    }),
                );
                if let Some(id) = &self.smoke_tour.fixture_id {
                    self.fonts.retain(|face| &face.id != id);
                }
                self.selected = self.smoke_abel().map(|face| face.id);
                self.switch_page(Page::Discover, cx);
                self.selected_catalog = self
                    .catalog
                    .iter()
                    .find(|family| family.name == "Abel")
                    .map(|family| family.id.clone());
                self.coverage_filter = CoverageFilter::MissingChinese;
                self.search
                    .update(cx, |input, cx| input.set_text("Abel", cx));
                self.filter = Filter::Unknown;
                let unknown_excludes = self.catalog_indices(cx).is_empty();
                self.filter = Filter::Verified;
                let verified_includes = self
                    .catalog_indices(cx)
                    .iter()
                    .any(|index| self.catalog[*index].name == "Abel");
                self.smoke_ui_check(
                    "coverage_catalog_combines_search_and_license",
                    unknown_excludes && verified_includes,
                );
                "coveragecatalog"
            }
            16 => {
                self.coverage_filter = CoverageFilter::Untested;
                self.filter = Filter::All;
                self.selected_catalog = self
                    .catalog
                    .iter()
                    .find(|family| family.name == "ZCOOL KuaiLe")
                    .map(|family| family.id.clone());
                self.search
                    .update(cx, |input, cx| input.set_text("ZCOOL KuaiLe", cx));
                self.smoke_tour.catalog_baseline = self
                    .catalog_faces
                    .keys()
                    .chain(self.pending_catalogs.iter())
                    .cloned()
                    .collect();
                self.sample
                    .update(cx, |input, cx| input.set_text("Font Aa 0123", cx));
                self.ensure_previews(cx);
                "coveragecataloguntested"
            }
            17 => {
                let no_implicit = self
                    .catalog_faces
                    .keys()
                    .chain(self.pending_catalogs.iter())
                    .all(|id| self.smoke_tour.catalog_baseline.contains(id));
                self.smoke_ui_check(
                    "coverage_filter_never_downloads_catalog_implicitly",
                    no_implicit && !self.catalog_indices(cx).is_empty(),
                );
                if let Some(id) = self.selected_catalog.clone() {
                    self.explicit_previews.insert(format!("catalog:{id}"));
                    if let Some(face) = self.catalog_faces.get(&id) {
                        self.explicit_previews.insert(self.coverage_key(face, cx));
                    }
                    self.ensure_previews(cx);
                }
                "coveragecatalogexplicit"
            }
            18 => {
                let shown = self
                    .selected_catalog
                    .as_ref()
                    .and_then(|id| self.catalog_faces.get(id))
                    .is_some_and(|face| {
                        let key = self.preview_key(face, cx);
                        self.smoke_tour.preview_records().iter().any(|record| {
                            record.page == "discover"
                                && record.surface == "detail"
                                && record.key == key
                                && record.ink_pixels > 0
                        })
                    });
                self.smoke_ui_check(
                    "coverage_catalog_explicit_test_uses_real_file",
                    catalog_ready && shown,
                );
                self.switch_page(Page::Local, cx);
                if let Some(face) = self.smoke_fira() {
                    self.smoke_select_local(&face, CoverageFilter::All, cx);
                    self.request_uninstall(face, cx);
                }
                "uninstallbackup"
            }
            19 => {
                self.smoke_ui_check(
                    "uninstall_backup_defaults_on",
                    actual_ui("confirmation", &|data| {
                        data["operation"]["kind"] == "uninstall"
                            && data["operation"]["backup"] == true
                    }),
                );
                self.toggle_uninstall_backup(cx);
                "uninstallnobackup"
            }
            20 => {
                self.smoke_ui_check(
                    "uninstall_no_backup_warning_rendered",
                    actual_ui("confirmation", &|data| {
                        data["operation"]["kind"] == "uninstall"
                            && data["operation"]["backup"] == false
                            && data["message"]
                                .as_str()
                                .is_some_and(|message| message.contains("无法从历史记录恢复"))
                    }),
                );
                self.cancel_confirmation(cx);
                if let Some(face) = self.smoke_fira() {
                    self.request_uninstall(face, cx);
                }
                "uninstallreset"
            }
            21 => {
                self.smoke_ui_check(
                    "uninstall_backup_resets_next_operation",
                    actual_ui("confirmation", &|data| {
                        data["operation"]["kind"] == "uninstall"
                            && data["operation"]["backup"] == true
                    }),
                );
                self.cancel_confirmation(cx);
                if let Some(face) = self
                    .fonts
                    .iter()
                    .find(|face| {
                        face.family == "Fira Code"
                            && face.subfamily == "Light"
                            && !face.is_variable
                            && matches!(
                                face.origin,
                                FontOrigin::UserInstalled | FontOrigin::SystemInstalled
                            )
                    })
                    .cloned()
                {
                    self.start_job(
                        "只读准备静态转可变独立升级确认验收…",
                        cx,
                        move |tx, cancel, paths| {
                            let result = (|| -> Result<ReplacementPlan> {
                                let sources = Sources::new(paths)?;
                                let verified = sources.verify_font(&face, &cancel, |_| {})?;
                                let candidate = verified
                                    .candidate_records
                                    .into_iter()
                                    .find(|candidate| candidate.family_name == face.family)
                                    .context(
                                        "smoke requires one actually compared Fira Code candidate",
                                    )?;
                                replacement::prepare_replacement_with_policy(
                                    &sources,
                                    &face,
                                    &candidate,
                                    replacement::ReplacementPolicy::StaticToVariable,
                                    &cancel,
                                    |_| {},
                                )
                            })();
                            let _ = tx.send(match result {
                                Ok(plan) => Event::ReplacementPrepared(Box::new(plan)),
                                Err(error) => {
                                    Event::Error(format!("只读替换确认验收准备失败：{error:#}"))
                                }
                            });
                        },
                    );
                }
                "replacementprepare"
            }
            22 => {
                self.smoke_ui_check(
                    "replacement_preparation_does_not_interrupt",
                    self.confirm.is_none(),
                );
                self.review_prepared(cx);
                let valid = if let Some(Confirm::Replace(plan)) = &self.confirm {
                    plan.installed.family == plan.replacement.family
                        && plan.installed.subfamily == plan.replacement.subfamily
                        && plan.policy == replacement::ReplacementPolicy::StaticToVariable
                        && plan.old_faces.len() == plan.new_faces.len()
                        && !plan.old_faces.is_empty()
                        && plan.evidence.sha256 == plan.replacement.sha256
                        && (plan.installed.version != plan.replacement.version
                            || plan.installed.is_variable != plan.replacement.is_variable)
                } else {
                    false
                };
                self.smoke_ui_check("replacement_plan_uses_real_official_candidate", valid);
                "replacementconfirm"
            }
            23 => {
                let details = actual_ui("confirmation", &|data| {
                    let operation = &data["operation"];
                    let message = data["message"].as_str().unwrap_or_default();
                    operation["kind"] == "replace"
                        && operation["backup"] == true
                        && operation["affected_faces"]
                            .as_u64()
                            .is_some_and(|count| count > 0)
                        && operation["revision"]
                            .as_str()
                            .is_some_and(|revision| revision.len() == 40)
                        && ["old", "new"].iter().all(|side| {
                            ["family", "version", "style", "format"]
                                .iter()
                                .all(|field| {
                                    operation[*side][*field].as_str().is_some_and(|value| {
                                        !value.is_empty() && message.contains(value)
                                    })
                                })
                        })
                        && message.contains("安装范围")
                });
                self.smoke_ui_check(
                    "replacement_confirmation_renders_versions_scope_and_faces",
                    details,
                );
                self.cancel_confirmation(cx);
                self.switch_page(Page::History, cx);
                self.smoke_tour.original_history = Some(self.history.clone());
                let path = self
                    .smoke_tour
                    .fixture_path
                    .clone()
                    .unwrap_or_else(|| self.paths.root.join("smoke-history-fixture.ttf"));
                let record = font_platform::OperationRecord {
                    id: "smoke-no-backup-history-fixture".into(),
                    created_at: chrono::Utc::now().to_rfc3339(),
                    kind: font_platform::OperationKind::Uninstall,
                    scope: InstallScope::User,
                    status: font_platform::OperationStatus::Completed,
                    path: path.clone(),
                    sha256: "0".repeat(64),
                    backup_path: None,
                    registry_entries: vec![],
                    replacement_sha256: None,
                    replacement_registry_entries: vec![],
                    quarantine_path: None,
                    removed_resource_count: 0,
                    related_record_id: None,
                    message: "验收展示夹具：未执行卸载；此记录仅存在内存。".into(),
                };
                let mut backed_up = record.clone();
                backed_up.id = "smoke-with-backup-history-fixture".into();
                backed_up.backup_path =
                    Some(self.paths.root.join("smoke-backup-display-fixture.ttf"));
                self.history = vec![record, backed_up];
                "historynobackup"
            }
            24 => {
                let no_restore = actual_ui("history", &|data| {
                    data["id"] == "smoke-no-backup-history-fixture"
                        && data["backup"] == false
                        && data["can_restore"] == false
                });
                let can_restore = actual_ui("history", &|data| {
                    data["id"] == "smoke-with-backup-history-fixture"
                        && data["backup"] == true
                        && data["can_restore"] == true
                });
                self.smoke_ui_check(
                    "history_no_backup_has_no_restore_action",
                    no_restore && can_restore,
                );
                if let Some(history) = self.smoke_tour.original_history.take() {
                    self.history = history;
                }
                let unchanged = self.smoke_tour.readonly_hashes.len() >= 2
                    && self
                        .smoke_tour
                        .readonly_hashes
                        .iter()
                        .all(|(path, expected)| {
                            std::fs::read(path).is_ok_and(|bytes| {
                                format!("{:x}", sha2::Sha256::digest(&bytes)) == *expected
                            })
                        });
                self.smoke_ui_check(
                    "confirmation_tour_does_not_modify_fonts",
                    unchanged
                        && !records
                            .iter()
                            .any(|record| record["kind"] == "mutation_attempt"),
                );
                if let Some(path) = self.smoke_tour.fixture_path.take() {
                    let _ = std::fs::remove_file(path);
                }
                self.switch_page(Page::Local, cx);
                if let Some(face) = self.smoke_abel() {
                    self.smoke_select_local(&face, CoverageFilter::All, cx);
                }
                self.sample
                    .update(cx, |input, cx| input.set_text("Font Aa 0123", cx));
                "coveragefinal"
            }
            _ => {
                self.smoke_ui_check(
                    "independent_tour_finished_with_real_preview",
                    selected_ready && !self.previews.is_empty(),
                );
                self.smoke_tour.finished = true;
                "complete"
            }
        };
        self.smoke_ui_checkpoint(label, cx);
    }
}
