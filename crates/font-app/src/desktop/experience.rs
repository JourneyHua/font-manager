//! Browsing belongs to its view; background work waits for an explicit review.
use super::*;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum BrowseKey {
    Local,
    Discover,
    Favorites,
    Group(String),
}
impl BrowseKey {
    fn for_view(page: Page, group: &str) -> Option<Self> {
        match page {
            Page::Local => Some(Self::Local),
            Page::Discover => Some(Self::Discover),
            Page::Favorites => Some(Self::Favorites),
            Page::Group => Some(Self::Group(group.to_string())),
            _ => None,
        }
    }
}

#[derive(Clone)]
struct BrowseState {
    query: String,
    filter: Filter,
    coverage: CoverageFilter,
    region: Option<DistributionRegion>,
    offset: usize,
    selected: Option<String>,
    selected_catalog: Option<String>,
}

enum MetadataUndo {
    Favorite(String),
    Group { group: String, id: String },
    Compare(String),
}

struct MetadataFeedback {
    message: String,
    undo: MetadataUndo,
}

#[derive(Default)]
pub(super) struct ExperienceState {
    metadata_feedback: Option<MetadataFeedback>,
    views: HashMap<BrowseKey, BrowseState>,
    pub search_text: String,
    pub prepared: VecDeque<Confirm>,
    pub group_memberships: HashMap<String, HashSet<String>>,
}

impl FontApp {
    pub(super) fn switch_view(
        &mut self,
        page: Page,
        group: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let next_group = group.as_deref().unwrap_or(&self.group);
        if self.page == page && (page != Page::Group || self.group == next_group) {
            if page == Page::History {
                self.reload_history();
            }
            cx.notify();
            return;
        }
        if let Some(key) = BrowseKey::for_view(self.page, &self.group) {
            self.experience.views.insert(
                key,
                BrowseState {
                    query: self.search.read(cx).text(),
                    filter: self.filter,
                    coverage: self.coverage_filter,
                    region: self.workflow.region,
                    offset: self.offset,
                    selected: self.selected.clone(),
                    selected_catalog: self.selected_catalog.clone(),
                },
            );
        }
        if let Some(group) = group {
            self.group = group;
            self.group_members = self.store.group_members(&self.group).unwrap_or_default();
        }
        self.page = page;
        if let Some(key) = BrowseKey::for_view(page, &self.group) {
            let saved = self.experience.views.get(&key).cloned();
            self.filter = saved.as_ref().map_or(Filter::All, |s| s.filter);
            self.coverage_filter = saved.as_ref().map_or(CoverageFilter::All, |s| s.coverage);
            self.workflow.region = saved.as_ref().and_then(|s| s.region);
            self.offset = saved.as_ref().map_or(0, |s| s.offset);
            self.selected = saved
                .as_ref()
                .and_then(|s| s.selected.clone())
                .or_else(|| self.fonts.first().map(|f| f.id.clone()));
            self.selected_catalog = saved
                .as_ref()
                .and_then(|s| s.selected_catalog.clone())
                .or_else(|| self.catalog.first().map(|f| f.id.clone()));
            let query = saved.map_or_else(String::new, |s| s.query);
            // Programmatic InputChanged must not reset the restored page offset.
            self.experience.search_text = query.clone();
            self.search
                .update(cx, |input, cx| input.set_text(&query, cx));
        }
        if page == Page::Discover && self.catalog_cancel.load(Ordering::Relaxed) {
            self.catalog_cancel = Arc::new(AtomicBool::new(false));
            self.catalog_errors.clear();
        }
        if page == Page::History {
            self.reload_history();
        }
        self.ensure_previews(cx);
        cx.notify();
    }

    pub(super) fn clear_browse_filters(&mut self, cx: &mut Context<Self>) {
        self.filter = Filter::All;
        self.coverage_filter = CoverageFilter::All;
        self.workflow.region = None;
        self.offset = 0;
        self.experience.search_text.clear();
        self.search.update(cx, |input, cx| input.set_text("", cx));
        self.ensure_previews(cx);
        cx.notify();
    }

    pub(super) fn has_browse_items(&self) -> bool {
        match self.page {
            Page::Local => !self.fonts.is_empty(),
            Page::Discover => !self.catalog.is_empty(),
            Page::Favorites => self.fonts.iter().any(|f| self.favorites.contains(&f.id)),
            Page::Group => self
                .fonts
                .iter()
                .any(|f| self.group_members.contains(&f.id)),
            Page::Compare => !self.compare.is_empty(),
            _ => false,
        }
    }

    pub(super) fn has_browse_filters(&self, cx: &App) -> bool {
        self.filter != Filter::All
            || self.coverage_filter != CoverageFilter::All
            || self.workflow.region.is_some()
            || !self.search.read(cx).text().trim().is_empty()
    }

    pub(super) fn remember_favorite_change(&mut self, id: String, member: bool) {
        self.experience.metadata_feedback = Some(MetadataFeedback {
            message: if member {
                "已收藏"
            } else {
                "已取消收藏"
            }
            .into(),
            undo: MetadataUndo::Favorite(id),
        });
    }

    pub(super) fn undo_metadata(&mut self, cx: &mut Context<Self>) {
        let Some(feedback) = self.experience.metadata_feedback.take() else {
            return;
        };
        let result = match &feedback.undo {
            MetadataUndo::Favorite(id) => self.store.toggle_favorite(id).map(|member| {
                if member {
                    self.favorites.insert(id.clone());
                } else {
                    self.favorites.remove(id);
                }
            }),
            MetadataUndo::Group { group, id } => {
                self.store.toggle_group_member(group, id).map(|member| {
                    let members = self
                        .experience
                        .group_memberships
                        .entry(group.clone())
                        .or_default();
                    if member {
                        members.insert(id.clone());
                    } else {
                        members.remove(id);
                    }
                    if self.group == *group {
                        if member {
                            self.group_members.insert(id.clone());
                        } else {
                            self.group_members.remove(id);
                        }
                    }
                })
            }
            MetadataUndo::Compare(id) => {
                if !self.compare.remove(id) {
                    self.compare.insert(id.clone());
                }
                Ok(())
            }
        };
        match result {
            Ok(()) => self.log("已撤回刚才的整理操作，字体文件未改动".into()),
            Err(error) => {
                self.experience.metadata_feedback = Some(feedback);
                self.log(format!("暂时无法撤回，请重试：{error}"));
            }
        }
        self.ensure_previews(cx);
        cx.notify();
    }

    pub(super) fn dismiss_metadata_feedback(&mut self, cx: &mut Context<Self>) {
        self.experience.metadata_feedback = None;
        cx.notify();
    }

    pub(super) fn render_metadata_feedback(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let Some(feedback) = &self.experience.metadata_feedback else {
            return div();
        };
        div()
            .mb_3()
            .p_3()
            .rounded_lg()
            .bg(rgb(p.subtle))
            .flex()
            .items_center()
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .text_sm()
                    .child(SharedString::from(feedback.message.clone())),
            )
            .child(
                button("undo-metadata", "撤回", false, p)
                    .on_click(cx.listener(|this, _, _, cx| this.undo_metadata(cx))),
            )
            .child(
                button("dismiss-metadata-feedback", "关闭", false, p)
                    .on_click(cx.listener(|this, _, _, cx| this.dismiss_metadata_feedback(cx))),
            )
    }

    pub(super) fn queue_confirmation(&mut self, action: Confirm) {
        self.experience.prepared.push_back(action);
        self.log("操作清单已准备好，点击“查看清单”后再决定；字体尚未改动".into());
    }

    pub(super) fn review_prepared(&mut self, cx: &mut Context<Self>) {
        if !self.busy && self.confirm.is_none() && !self.show_license {
            self.confirm = self.experience.prepared.pop_front();
        }
        cx.notify();
    }

    pub(super) fn render_queued_job_notice(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let Some(job) = &self.queued_job else {
            return div();
        };
        div()
            .mb_3()
            .p_3()
            .rounded_lg()
            .bg(rgb(p.accent_bg))
            .flex()
            .items_center()
            .gap_3()
            .child(div().flex_1().text_sm().child(SharedString::from(format!(
                "后台核查停止后继续：{}",
                job.label
            ))))
            .child(
                button("cancel-queued-job", "取消等待", false, p).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.queued_job = None;
                        this.log("已取消等待中的操作，已完成的核查仍保留".into());
                        cx.notify();
                    },
                )),
            )
    }

    pub(super) fn render_prepared_notice(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let count = self.experience.prepared.len();
        let mut notice = div();
        if count > 0 {
            self.smoke_tour.record_ui(
                "prepared_notice",
                serde_json::json!({
                    "count": count, "modal_open": self.confirm.is_some(), "busy": self.busy,
                }),
            );
            notice = notice
                .mb_4()
                .p_3()
                .rounded_lg()
                .bg(rgb(p.accent_bg))
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .child(div().flex_1().text_sm().child(SharedString::from(format!(
                    "{count} 份操作清单待查看 · 字体尚未改动"
                ))));
            if !self.busy {
                notice = notice.child(
                    button("review-prepared", "查看清单", true, p)
                        .on_click(cx.listener(|this, _, _, cx| this.review_prepared(cx))),
                );
            }
            notice = notice.child(button("discard-prepared", "取消准备", false, p).on_click(
                cx.listener(|this, _, _, cx| {
                    this.experience.prepared.clear();
                    this.log("已取消待办清单，字体未改动".into());
                    cx.notify();
                }),
            ));
        }
        notice
    }

    pub(super) fn render_coverage_selection_notice(
        &self,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        self.smoke_tour.record_ui(
            "coverage_selection_notice",
            serde_json::json!({"page": format!("{:?}", self.page)}),
        );
        div()
            .p_3()
            .rounded_lg()
            .bg(rgb(p.subtle))
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .child("所选字体不在当前试字筛选中，详情仍保留"),
            )
            .child(
                button("clear-coverage-selection", "显示全部试字结果", false, p).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.coverage_filter = CoverageFilter::All;
                        this.offset = 0;
                        this.ensure_previews(cx);
                        cx.notify();
                    }),
                ),
            )
    }

    pub(super) fn render_pagination(
        &self,
        total: usize,
        start: usize,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut previous = div().w(px(110.));
        if start > 0 {
            previous = previous.child(button("previous", "← 上一页", false, p).on_click(
                cx.listener(move |this, _, _, cx| {
                    this.offset = start.saturating_sub(PAGE_SIZE);
                    this.ensure_previews(cx);
                    cx.notify();
                }),
            ));
        }
        let mut next = div().w(px(110.));
        if start + PAGE_SIZE < total {
            next = next.child(button("next", "下一页 →", false, p).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.offset = start + PAGE_SIZE;
                    this.ensure_previews(cx);
                    cx.notify();
                },
            )));
        }
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(previous)
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(p.muted))
                    .child(SharedString::from(format!(
                        "{}–{} / {total}",
                        if total == 0 { 0 } else { start + 1 },
                        (start + PAGE_SIZE).min(total)
                    ))),
            )
            .child(next)
    }

    pub(super) fn toggle_compare(&mut self, id: String, cx: &mut Context<Self>) {
        let removed = self.compare.remove(&id);
        if removed {
            self.log("已移出对比，可点击撤回".into());
        } else if self.compare.len() < 4 {
            self.compare.insert(id.clone());
            self.log(format!("已加入对比 · {} / 4", self.compare.len()));
        } else {
            self.log("对比已满（4 份），请先在对比页移出一份".into());
            cx.notify();
            return;
        }
        self.experience.metadata_feedback = Some(MetadataFeedback {
            message: if removed {
                "已移出对比"
            } else {
                "已加入对比"
            }
            .into(),
            undo: MetadataUndo::Compare(id),
        });
        self.ensure_previews(cx);
        cx.notify();
    }

    pub(super) fn toggle_group_member(
        &mut self,
        group: String,
        id: String,
        cx: &mut Context<Self>,
    ) {
        match self.store.toggle_group_member(&group, &id) {
            Ok(member) => {
                let members = self
                    .experience
                    .group_memberships
                    .entry(group.clone())
                    .or_default();
                if member {
                    members.insert(id.clone());
                } else {
                    members.remove(&id);
                }
                if self.group == group {
                    if member {
                        self.group_members.insert(id.clone());
                    } else {
                        self.group_members.remove(&id);
                    }
                }
                let message = format!("{}“{group}”", if member { "已加入" } else { "已移出" });
                self.log(format!("{message}，可点击撤回"));
                self.experience.metadata_feedback = Some(MetadataFeedback {
                    message,
                    undo: MetadataUndo::Group { group, id },
                });
            }
            Err(error) => self.log(format!("修改分组失败，请重试：{error}")),
        }
        cx.notify();
    }
}
