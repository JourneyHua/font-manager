//! Shared local/discover workflow. All mutation paths pass through a reviewed plan.
use super::*;
use crate::{
    batch::{self, BatchDisposition, BatchOptions, BatchResultStatus, BatchSelection},
    linkage::{FamilyIndex, JumpTarget, RelationState},
};

#[derive(Default)]
pub(super) struct WorkflowState {
    pub links: Option<FamilyIndex>,
    pub selected_local: HashSet<String>,
    pub selected_catalog: HashSet<String>,
    pub expanded: HashSet<String>,
    pub region: Option<DistributionRegion>,
    pub batch_report: Option<batch::BatchReport>,
    pub source_report: Option<font_sources::SourceResearchReport>,
    pub source_running: bool,
    pub source_last_started: Option<Instant>,
    pub source_resume_after_cancel: bool,
    pub theme: super::chrome::ThemeMode,
    pub source_cancel: Arc<AtomicBool>,
}

impl FontApp {
    pub(super) fn local_family_groups(&self, cx: &App) -> Vec<(String, String, Vec<usize>)> {
        let indices = self.font_indices(cx);
        let mut groups: Vec<(String, String, Vec<usize>)> = Vec::new();
        let mut positions = HashMap::new();
        for index in indices {
            let face = &self.fonts[index];
            let (id, name) = self
                .workflow
                .links
                .as_ref()
                .and_then(|i| i.local(&face.id))
                .and_then(|l| {
                    self.workflow
                        .links
                        .as_ref()?
                        .groups
                        .iter()
                        .find(|g| g.id == l.group_id)
                })
                .map(|g| (g.id.clone(), g.name.clone()))
                .unwrap_or_else(|| (face.family.to_lowercase(), face.family.clone()));
            let position = *positions.entry(id.clone()).or_insert_with(|| {
                groups.push((id, name, Vec::new()));
                groups.len() - 1
            });
            groups[position].2.push(index);
        }
        groups
    }
    pub(super) fn visible_local_indices(&self, cx: &App) -> Vec<usize> {
        let groups = self.local_family_groups(cx);
        let start = self.offset.min(groups.len().saturating_sub(1)) / PAGE_SIZE * PAGE_SIZE;
        groups
            .into_iter()
            .skip(start)
            .take(PAGE_SIZE)
            .flat_map(|(id, _, indices)| {
                if self.workflow.expanded.contains(&id) {
                    indices
                } else {
                    indices.into_iter().take(1).collect()
                }
            })
            .collect()
    }
    pub(super) fn render_family_list(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let groups = self.local_family_groups(cx);
        let total = groups.len();
        let face_count: usize = groups.iter().map(|g| g.2.len()).sum();
        let start = self.offset.min(total.saturating_sub(1)) / PAGE_SIZE * PAGE_SIZE;
        let mut rows = div()
            .id("font-rows")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_3();
        for (id, name, indices) in groups.into_iter().skip(start).take(PAGE_SIZE) {
            let expanded = self.workflow.expanded.contains(&id);
            let toggle = id.clone();
            let selected_ids: Vec<_> = indices.iter().map(|i| self.fonts[*i].id.clone()).collect();
            let all = selected_ids
                .iter()
                .all(|id| self.workflow.selected_local.contains(id));
            let count = indices.len();
            if self.workflow_smoke.enabled {
                self.workflow_smoke.record_ui(
                    "family_group",
                    serde_json::json!({
                        "id": id, "name": name, "expanded": expanded,
                        "face_ids": indices.iter().map(|i| &self.fonts[*i].id).collect::<Vec<_>>(),
                        "visible_count": if expanded { count } else { 1 },
                    }),
                );
            }
            let mut group = div().flex().flex_col().gap_2().child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(SharedString::from(format!("{name} · {count} 个字体面"))),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                button(
                                    SharedString::from(format!("family-select-{id}")),
                                    if all {
                                        "☑ 已选匹配样式"
                                    } else {
                                        "☐ 选择匹配样式"
                                    },
                                    all,
                                    p,
                                )
                                .py_1()
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        for id in &selected_ids {
                                            if all {
                                                this.workflow.selected_local.remove(id);
                                            } else {
                                                this.workflow.selected_local.insert(id.clone());
                                            }
                                        }
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                button(
                                    SharedString::from(format!("family-expand-{id}")),
                                    if expanded {
                                        "收起样式 ↑"
                                    } else {
                                        "展开样式 ↓"
                                    },
                                    expanded,
                                    p,
                                )
                                .py_1()
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        if !this.workflow.expanded.remove(&toggle) {
                                            this.workflow.expanded.insert(toggle.clone());
                                        }
                                        this.ensure_previews(cx);
                                        cx.notify();
                                    },
                                )),
                            ),
                    ),
            );
            for index in indices
                .into_iter()
                .take(if expanded { usize::MAX } else { 1 })
            {
                group = group.child(self.render_font_row(index, p, cx));
            }
            rows = rows.child(group);
        }
        if total == 0 {
            let mut empty = div()
                .p_8()
                .flex()
                .flex_col()
                .items_start()
                .gap_3()
                .text_color(rgb(p.muted));
            if self.has_browse_filters(cx) {
                empty = empty.child("没有符合当前条件的字体").child(
                    button("local-clear-filters", "清除筛选，查看全部", true, p)
                        .on_click(cx.listener(|this, _, _, cx| this.clear_browse_filters(cx))),
                );
            } else {
                empty = empty.child(match self.page {
                    Page::Favorites => "还没有收藏。在字体旁点击“收藏”，就能在这里找到它。",
                    Page::Group => "这个分组还没有字体。在字体详情中点击分组名称即可加入。",
                    _ => "还没有本机字体。添加文件或文件夹，就能开始预览与整理。",
                });
                if matches!(self.page, Page::Favorites | Page::Group) {
                    empty = empty.child(
                        button("empty-browse-local", "浏览本机字体", true, p).on_click(
                            cx.listener(|this, _, _, cx| this.switch_page(Page::Local, cx)),
                        ),
                    );
                }
            }
            rows = rows.child(empty);
        }
        div().flex().flex_col().flex_1().min_w_0().min_h_0().gap_3().child(div().text_xs().text_color(rgb(p.muted)).child(SharedString::from(format!("{total} 个家族 · {face_count} 个字体面 · 展开可查看样式、版本、地区和安装范围")))).child(rows).child(self.render_pagination(total, start, p, cx))
    }
    pub(super) fn render_local_install_actions(
        &self,
        face: &FontFace,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let duplicates: Vec<_> = self
            .fonts
            .iter()
            .filter(|f| {
                self.fresh_faces.contains(&face.id)
                    && matches!(
                        f.origin,
                        FontOrigin::UserInstalled | FontOrigin::SystemInstalled
                    )
                    && f.sha256.eq_ignore_ascii_case(&face.sha256)
                    && f.face_index == face.face_index
                    && self.fresh_faces.contains(&f.id)
            })
            .collect();
        if self.workflow_smoke.enabled {
            self.workflow_smoke.record_ui(
                "local_actions",
                serde_json::json!({
                    "face_id": face.id, "exact_installed": !duplicates.is_empty(),
                    "install_visible": duplicates.is_empty(),
                }),
            );
        }
        if let Some(installed) = duplicates.first() {
            let target = JumpTarget::LocalFace {
                face_id: installed.id.clone(),
            };
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(tag("这份字体已确切安装", p.accent, p.accent_bg))
                .child(
                    button("locate-installed", "定位已装字体 →", false, p).on_click(
                        cx.listener(move |this, _, _, cx| this.navigate_to(target.clone(), cx)),
                    ),
                )
        } else {
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(self.scope_picker(p, cx))
                .child(
                    button("install-local", "检查并安装…", true, p)
                        .on_click(cx.listener(|this, _, _, cx| this.install_selected(cx))),
                )
        }
    }
    pub(super) fn rebuild_links(&mut self) {
        let candidates: Vec<_> = self
            .audit_results
            .values()
            .flat_map(|a| a.candidate_records.clone())
            .collect();
        let official: Vec<_> = self.catalog_faces.values().cloned().collect();
        let observed: Vec<_> = self
            .fonts
            .iter()
            .cloned()
            .map(|mut face| {
                if matches!(
                    face.origin,
                    FontOrigin::UserInstalled | FontOrigin::SystemInstalled
                ) && !self.fresh_faces.contains(&face.id)
                {
                    face.sha256.clear();
                }
                face
            })
            .collect();
        self.workflow.links = Some(FamilyIndex::build(
            &observed,
            &self.catalog,
            &self.evidence,
            &candidates,
            &official,
        ));
    }
    pub(super) fn start_source_research(&mut self) {
        if self.smoke_tour.independent || self.workflow.source_running || self.fonts.is_empty() {
            return;
        }
        self.workflow.source_running = true;
        self.workflow.source_last_started = Some(Instant::now());
        self.workflow.source_cancel = Arc::new(AtomicBool::new(false));
        let fonts = self.fonts.clone();
        let paths = self.paths.clone();
        let tx = self.tx.clone();
        let cancel = self.workflow.source_cancel.clone();
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<_> {
                let sources = Sources::new(paths)?;
                sources.run_source_research(&fonts, &cancel, |_| {})
            }))
            .map_err(|_| "来源补查意外中断，可重试".to_string())
            .and_then(|r| r.map_err(|e| format!("{e:#}")));
            let _ = tx.send(Event::ResearchFinished(result));
        });
    }
    pub(super) fn selected_batch(&self, uninstall: bool) -> Vec<BatchSelection> {
        let mut items = Vec::new();
        for face in &self.fonts {
            if self.workflow.selected_local.contains(&face.id) {
                items.push(if uninstall {
                    BatchSelection::UninstallLocal(face.clone())
                } else {
                    BatchSelection::InstallLocal(face.clone())
                });
            }
        }
        if uninstall {
            let mut seen = self.workflow.selected_local.clone();
            for family_id in &self.workflow.selected_catalog {
                if let Some(link) = self
                    .workflow
                    .links
                    .as_ref()
                    .and_then(|i| i.catalog(family_id))
                {
                    for id in &link.exact_installed_face_ids {
                        if seen.insert(id.clone())
                            && let Some(face) = self.fonts.iter().find(|f| &f.id == id)
                        {
                            items.push(BatchSelection::UninstallLocal(face.clone()));
                        }
                    }
                }
            }
        } else {
            for family in &self.catalog {
                if self.workflow.selected_catalog.contains(&family.id) {
                    items.push(BatchSelection::InstallCatalog(family.clone()));
                }
            }
        }
        items
    }
    pub(super) fn prepare_batch_selection(
        &mut self,
        selections: Vec<BatchSelection>,
        cx: &mut Context<Self>,
    ) {
        if selections.is_empty() {
            self.log("先勾选需要操作的字体；两页选择会一同保留".into());
            cx.notify();
            return;
        }
        let inventory = self.fonts.clone();
        let options = BatchOptions {
            install_scope: self.scope,
            keep_backup: true,
        };
        self.start_job(
            "正在合并清单与检查影响范围；确认前不会装卸字体…",
            cx,
            move |tx, cancel, paths| {
                let result = (|| -> Result<_> {
                    let sources = Sources::new(paths.clone())?;
                    let manager = FontManager::new(paths)?;
                    let mut backend = batch::SystemBatchBackend {
                        manager: &manager,
                        sources: &sources,
                    };
                    batch::prepare_batch(
                        &mut backend,
                        &selections,
                        &inventory,
                        options,
                        &cancel,
                        |p| {
                            let _ = tx.send(Event::Progress(format!(
                                "准备清单 {}/{} · {}",
                                p.completed, p.total, p.message
                            )));
                        },
                    )
                })();
                let _ = tx.send(match result {
                    Ok(plan) => Event::BatchPrepared(Box::new(plan)),
                    Err(e) => Event::Error(format!("无法准备操作清单：{e:#}")),
                });
            },
        );
    }
    pub(super) fn execute_batch_plan(&mut self, plan: batch::BatchPlan, cx: &mut Context<Self>) {
        self.workflow.batch_report = None;
        self.start_job(
            "正在逐项执行；取消将保留已完成项…",
            cx,
            move |tx, cancel, paths| {
                let result = (|| -> Result<_> {
                    let sources = Sources::new(paths.clone())?;
                    let manager = FontManager::new(paths)?;
                    let mut backend = batch::SystemBatchBackend {
                        manager: &manager,
                        sources: &sources,
                    };
                    Ok(batch::execute_batch(&mut backend, &plan, &cancel, |item| {
                        let _ = tx.send(Event::Progress(format!(
                            "第 {} 项 · {}",
                            item.index + 1,
                            item.message
                        )));
                    }))
                })();
                let _ = tx.send(match result {
                    Ok(report) => Event::BatchFinished(report),
                    Err(e) => Event::Error(format!("批量操作未完成：{e:#}")),
                });
            },
        );
    }
    pub(super) fn finish_batch(&mut self, report: batch::BatchReport) {
        let succeeded = report
            .results
            .iter()
            .filter(|r| r.status == BatchResultStatus::Succeeded)
            .count();
        let skipped = report
            .results
            .iter()
            .filter(|r| r.status == BatchResultStatus::Skipped)
            .count();
        let failed = report
            .results
            .iter()
            .filter(|r| r.status == BatchResultStatus::Failed)
            .count();
        self.log(format!(
            "{} · 成功 {succeeded} · 跳过 {skipped} · 失败 {failed}；逐项结果见下方与任务记录",
            if report.cancelled {
                "批量已取消，完成项已保留"
            } else {
                "批量执行完成"
            }
        ));
        for row in &report.results {
            self.logs.push(format!(
                "第 {} 项 · {:?} · {}",
                row.index + 1,
                row.status,
                row.message
            ));
        }
        self.workflow.batch_report = Some(report);
        self.rescan_after_job = succeeded > 0;
        self.reload_history();
    }
    pub(super) fn navigate_to(&mut self, target: JumpTarget, cx: &mut Context<Self>) {
        match target {
            JumpTarget::LocalFace { face_id } => {
                self.switch_page(Page::Local, cx);
                self.clear_browse_filters(cx);
                self.selected = Some(face_id.clone());
                if let Some(face) = self.fonts.iter().find(|f| f.id == face_id) {
                    let family = face.family.clone();
                    self.search.update(cx, |i, cx| i.set_text(&family, cx));
                }
            }
            JumpTarget::CatalogFamily { family_id } => {
                self.switch_page(Page::Discover, cx);
                self.clear_browse_filters(cx);
                self.selected_catalog = Some(family_id.clone());
                if let Some(family) = self.catalog.iter().find(|f| f.id == family_id) {
                    let name = family.name.clone();
                    self.search.update(cx, |i, cx| i.set_text(&name, cx));
                }
            }
        }
        self.ensure_previews(cx);
        cx.notify();
    }
    pub(super) fn render_batch_bar(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        if self.workflow_smoke.enabled {
            self.workflow_smoke.record_ui(
                "batch_bar",
                serde_json::json!({
                    "selected_local": self.workflow.selected_local,
                    "selected_catalog": self.workflow.selected_catalog,
                    "results": self.workflow.batch_report,
                }),
            );
        }
        let count = self.workflow.selected_local.len() + self.workflow.selected_catalog.len();
        let mut bar = div().flex().flex_col().gap_2();
        if count > 0 {
            bar = bar
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(tag(
                            SharedString::from(format!("跨页已选 {count}")),
                            p.accent,
                            p.accent_bg,
                        ))
                        .child(
                            button("batch-install", "安装所选…", true, p).on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.prepare_batch_selection(this.selected_batch(false), cx)
                                },
                            )),
                        )
                        .child(button("batch-uninstall", "卸载所选…", false, p).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.prepare_batch_selection(this.selected_batch(true), cx)
                            }),
                        ))
                        .child(
                            button("batch-clear", "清除选择", false, p).on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.workflow.selected_local.clear();
                                    this.workflow.selected_catalog.clear();
                                    cx.notify();
                                },
                            )),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(p.muted))
                        .child("两页选择会合并；先检查清单，按物理文件操作，默认备份。"),
                );
        }
        if let Some(report) = &self.workflow.batch_report {
            let mut results = div()
                .id("batch-results")
                .max_h(px(160.))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap_1();
            for item in &report.results {
                results = results.child(div().text_xs().child(SharedString::from(format!(
                    "{} · {} · {}",
                    item.index + 1,
                    match item.status {
                        batch::BatchResultStatus::Succeeded => "成功",
                        batch::BatchResultStatus::Skipped => "跳过",
                        batch::BatchResultStatus::Failed => "失败",
                        batch::BatchResultStatus::Cancelled => "已取消",
                    },
                    item.message
                ))));
            }
            bar = bar.child(results);
        }
        bar
    }
    pub(super) fn render_region_filter(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let mut row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(div().text_xs().text_color(rgb(p.muted)).child("发行地区"));
        for (value, label) in [
            (None, "全部"),
            (Some(DistributionRegion::SimplifiedChinese), "简体"),
            (
                Some(DistributionRegion::TraditionalChineseTaiwan),
                "台湾繁体",
            ),
            (
                Some(DistributionRegion::TraditionalChineseHongKong),
                "香港繁体",
            ),
            (Some(DistributionRegion::PanCjk), "泛中日韩"),
        ] {
            row = row.child(
                button(
                    SharedString::from(format!("region-{label}")),
                    label,
                    self.workflow.region == value,
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.workflow.region = value;
                    this.offset = 0;
                    this.ensure_previews(cx);
                    cx.notify();
                })),
            );
        }
        row
    }
    pub(super) fn catalog_description(&self, id: &str) -> String {
        self.workflow
            .links
            .as_ref()
            .and_then(|i| i.catalog(id))
            .map(|l| l.description.clone())
            .unwrap_or_else(|| "安装状态待扫描".into())
    }
    pub(super) fn render_catalog_actions(
        &self,
        family: &CatalogFamily,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let link = self
            .workflow
            .links
            .as_ref()
            .and_then(|i| i.catalog(&family.id));
        let exact = link.is_some_and(|l| l.state == RelationState::ExactInstalled);
        if self.workflow_smoke.enabled {
            self.workflow_smoke.record_ui(
                "catalog_actions",
                serde_json::json!({
                    "family_id": family.id, "exact": exact, "install_visible": !exact,
                    "targets": link.map_or(0, |l| l.targets.len()),
                }),
            );
        }
        let mut panel = div().flex().flex_col().gap_2().child(tag(
            SharedString::from(self.catalog_description(&family.id)),
            p.accent,
            p.accent_bg,
        ));
        if !exact {
            let selected = family.clone();
            panel = panel.child(self.scope_picker(p, cx)).child(
                button(
                    "download-install",
                    if link.is_some_and(|l| l.state == RelationState::PartialInstalled) {
                        "补装缺失文件…"
                    } else {
                        "检查并安装…"
                    },
                    true,
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.prepare_batch_selection(
                        vec![BatchSelection::InstallCatalog(selected.clone())],
                        cx,
                    )
                })),
            );
        }
        if let Some(link) = link {
            for (n, target) in link.targets.iter().enumerate().take(4) {
                let target = target.clone();
                panel = panel.child(
                    button(
                        SharedString::from(format!("catalog-jump-{n}")),
                        "定位本机字体 →",
                        false,
                        p,
                    )
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.navigate_to(target.clone(), cx)),
                    ),
                );
            }
        }
        panel
    }
    pub(super) fn render_local_links(
        &self,
        face: &FontFace,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut panel =
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(p.muted))
                        .child(SharedString::from(format!(
                            "发行地区：{} · {} · {}",
                            face_regions(face)
                                .iter()
                                .map(|r| r.label())
                                .collect::<Vec<_>>()
                                .join(" / "),
                            if face.is_variable { "可变" } else { "静态" },
                            face.version
                        ))),
                );
        if let Some(link) = self.workflow.links.as_ref().and_then(|i| i.local(&face.id)) {
            panel = panel.child(
                div()
                    .text_sm()
                    .text_color(rgb(p.accent))
                    .child(SharedString::from(link.description.clone())),
            );
            for relation in link
                .catalog_links
                .iter()
                .filter(|relation| relation.description != link.description)
            {
                panel = panel.child(
                    div()
                        .text_xs()
                        .text_color(rgb(p.muted))
                        .child(SharedString::from(relation.description.clone())),
                );
            }
            for (n, target) in link.targets.iter().enumerate().take(5) {
                let target = target.clone();
                panel = panel.child(
                    button(
                        SharedString::from(format!("local-jump-{n}")),
                        "定位对应官方家族 →",
                        false,
                        p,
                    )
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.navigate_to(target.clone(), cx)),
                    ),
                );
            }
        }
        panel
    }
    pub(super) fn render_source_research(&self, face: &FontFace, p: Palette) -> Div {
        let mut panel = div()
            .p_4()
            .rounded_xl()
            .bg(rgb(p.panel))
            .border_1()
            .border_color(rgb(p.border))
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("家族来源调查"),
            );
        if let Some(entry) = self.workflow.source_report.as_ref().and_then(|r| {
            r.entries
                .iter()
                .find(|e| e.family_name.eq_ignore_ascii_case(&face.family))
        }) {
            let record = &entry.record;
            let classification = match record.classification.as_str() {
                "PersonalEntitlementRequired" => "需核对适用授权范围或取得资格",
                "OfficialVersionMissing" => "已找到官方发行参考，当前版本仍待匹配",
                _ => "来源仍有待查缺口",
            };
            panel = panel.child(tag(classification, p.accent, p.accent_bg));
            if let Some(summary) = record.extra.get("summary").and_then(|v| v.as_str()) {
                panel = panel.child(
                    div()
                        .text_xs()
                        .child(SharedString::from(summary.to_owned())),
                );
            }
            if let Some(error) = &entry.last_error {
                panel = panel.child(
                    div()
                        .text_xs()
                        .text_color(rgb(0xc25862))
                        .child(SharedString::from(format!("最近补查未完成：{error}"))),
                );
            }
            fn lines(value: &serde_json::Value) -> Vec<String> {
                match value {
                    serde_json::Value::String(s) => vec![s.clone()],
                    serde_json::Value::Array(a) => a.iter().flat_map(lines).collect(),
                    _ => vec![],
                }
            }
            for (label, value) in [
                ("仍缺依据", &record.missing),
                ("后续动作", &record.next_action),
            ] {
                for line in lines(value) {
                    panel = panel.child(
                        div()
                            .text_xs()
                            .text_color(rgb(p.muted))
                            .child(SharedString::from(format!("{label}：{line}"))),
                    );
                }
            }
            if let Some(time) = &entry.checked_at {
                panel = panel.child(
                    div()
                        .text_xs()
                        .text_color(rgb(p.muted))
                        .child(SharedString::from(format!("查证时间：{time}"))),
                );
            }
            if let Some(sources) = record.primary_sources.as_array() {
                for (index, source) in sources.iter().enumerate() {
                    if let Some(url) = source
                        .get("url")
                        .and_then(|v| v.as_str())
                        .filter(|u| u.starts_with("https://") || u.starts_with("http://"))
                    {
                        let url = url.to_owned();
                        let label = source
                            .get("title")
                            .and_then(|v| v.as_str())
                            .unwrap_or("查看官方资料")
                            .to_owned();
                        panel = panel.child(
                            button(
                                SharedString::from(format!("research-source-{index}")),
                                SharedString::from(format!("{label} ↗")),
                                false,
                                p,
                            )
                            .on_click(move |_, _, _| {
                                let _ = open::that(&url);
                            }),
                        );
                    }
                }
            }
        } else {
            panel = panel.child(div().text_xs().text_color(rgb(p.muted)).child(
                if self.workflow.source_running {
                    "正在后台检查资料…"
                } else {
                    "该家族尚待来源研究，当前文件授权另行核查。"
                },
            ));
        }
        panel.child(
            div()
                .text_xs()
                .text_color(rgb(p.muted))
                .child("来源资料与当前字体文件的授权核查分别保存。"),
        )
    }
    pub(super) fn render_batch_confirmation(
        &self,
        plan: &batch::BatchPlan,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.workflow_smoke.enabled {
            self.workflow_smoke.record_ui(
                "batch_confirmation",
                serde_json::json!({
                    "plan": plan,
                    "fixture_only": self.workflow_smoke.memory_confirmation,
                    "execute_visible": plan.ready_count() > 0 && !plan.cancelled,
                    "cancelled": plan.cancelled,
                }),
            );
        }
        let mut rows = div()
            .id("batch-plan-rows")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_3();
        for item in &plan.items {
            let names = item
                .faces
                .iter()
                .map(|f| {
                    format!(
                        "{} · {} · {} · {} · {}",
                        f.family,
                        f.subfamily,
                        f.version,
                        if f.is_variable { "可变" } else { "静态" },
                        f.origin.label()
                    )
                })
                .collect::<Vec<_>>()
                .join(
                    "
",
                );
            rows = rows.child(
                div()
                    .p_3()
                    .rounded_lg()
                    .border_1()
                    .border_color(rgb(p.border))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(SharedString::from(item.selection_labels.join("；"))),
                    )
                    .child(div().text_sm().child(SharedString::from(format!(
                        "{} · {} · {} · {}",
                        match item.action {
                            batch::BatchAction::Install => "安装",
                            batch::BatchAction::Uninstall => "卸载",
                        },
                        match item.disposition {
                            BatchDisposition::Ready => "可执行",
                            BatchDisposition::Skip => "跳过",
                            BatchDisposition::Blocked => "需先处理冲突",
                        },
                        match item.scope {
                            InstallScope::User => "当前用户",
                            InstallScope::Global => "所有用户",
                        },
                        if item.keep_backup {
                            "保留备份"
                        } else {
                            "不保留备份"
                        }
                    ))))
                    .child(div().text_xs().child(SharedString::from(names)))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(p.muted))
                            .child(SharedString::from(item.path.display().to_string())),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(if item.disposition == BatchDisposition::Blocked {
                                0xc25862
                            } else {
                                p.muted
                            }))
                            .child(SharedString::from(item.reasons.join("；"))),
                    ),
            );
        }
        let ready = plan
            .items
            .iter()
            .any(|i| i.disposition == BatchDisposition::Ready);
        let mut controls = div().flex().justify_end().gap_3().child(
            button("cancel-confirm", "取消", false, p)
                .on_click(cx.listener(|this, _, _, cx| this.cancel_confirmation(cx))),
        );
        if ready && !plan.cancelled {
            if self.workflow_smoke.enabled {
                self.workflow_smoke.record_ui(
                    "batch_execute_control",
                    serde_json::json!({
                        "ready_count": plan.ready_count(),
                        "fixture_only": self.workflow_smoke.memory_confirmation,
                    }),
                );
            }
            let installs = plan
                .items
                .iter()
                .filter(|item| {
                    item.disposition == BatchDisposition::Ready
                        && item.action == batch::BatchAction::Install
                })
                .count();
            let uninstalls = plan.ready_count() - installs;
            let accept_label = match (installs, uninstalls) {
                (0, count)
                    if plan
                        .items
                        .iter()
                        .filter(|item| item.disposition == BatchDisposition::Ready)
                        .all(|item| item.keep_backup) =>
                {
                    format!("备份并卸载 {count} 份文件")
                }
                (0, count) => format!("卸载 {count} 份文件（含不备份）"),
                (count, 0) => format!("安装 {count} 份文件"),
                (install, uninstall) => format!("安装 {install} 份、卸载 {uninstall} 份文件"),
            };
            controls = controls.child(
                button("accept-confirm", SharedString::from(accept_label), true, p).on_click(
                    cx.listener(|this, _, _, cx| {
                        if let Some(action) = this.confirm.clone() {
                            this.perform(action, cx);
                        }
                    }),
                ),
            );
        }
        let mut dialog = div()
            .w(px(820.))
            .h(px(650.))
            .p_6()
            .rounded_xl()
            .bg(rgb(p.panel))
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .text_xl()
                    .font_weight(FontWeight::BOLD)
                    .child("确认合并操作清单"),
            );
        if self.workflow_smoke.enabled && self.workflow_smoke.memory_confirmation {
            dialog = dialog.child(
                div()
                    .p_3()
                    .rounded_lg()
                    .bg(rgb(p.accent_bg))
                    .text_color(rgb(p.accent))
                    .child("内存验收：仅使用内存清单，不会装卸真实字体"),
            );
        }
        dialog = dialog
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(p.muted))
                    .child("按整文件执行，集合中的所有字体面会同时受影响。卸载默认保留备份；逐项报告成功、跳过和失败，取消保留已完成项。全局变更需要管理员授权。"),
            )
            .child(rows)
            .child(controls);
        div()
            .absolute()
            .inset_0()
            .occlude()
            .bg(rgba(0x10142599))
            .flex()
            .items_center()
            .justify_center()
            .child(dialog)
            .into_any_element()
    }
}
