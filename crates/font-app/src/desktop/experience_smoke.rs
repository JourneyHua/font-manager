//! Read-only native regression exercises for browsing and reversible metadata.
use super::*;

impl FontApp {
    pub(super) fn workflow_check_experience(&mut self, cx: &mut Context<Self>) -> Result<()> {
        self.switch_page(Page::Local, cx);
        self.clear_browse_filters(cx);
        let selected = self.fonts.first().map(|f| f.id.clone());
        self.selected = selected.clone();
        self.filter = Filter::Verified;
        self.workflow.region = Some(DistributionRegion::SimplifiedChinese);
        self.search.update(cx, |i, cx| i.set_text("Fira Code", cx));
        self.switch_page(Page::Favorites, cx);
        self.workflow_smoke.check(
            "new_view_does_not_inherit_other_view_filters",
            self.filter == Filter::All
                && self.workflow.region.is_none()
                && self.search.read(cx).text().is_empty(),
            serde_json::json!({"page":"favorites","query":self.search.read(cx).text()}),
        );
        self.switch_page(Page::Local, cx);
        let restored = self.filter == Filter::Verified
            && self.workflow.region == Some(DistributionRegion::SimplifiedChinese)
            && self.search.read(cx).text() == "Fira Code"
            && self.selected == selected;
        self.workflow_smoke.check(
            "return_to_view_restores_query_filters_and_selection",
            restored,
            serde_json::json!({"query":self.search.read(cx).text(),"selected":self.selected}),
        );
        self.switch_page(Page::Local, cx);
        self.workflow_smoke.check(
            "reclicking_view_keeps_current_work",
            self.search.read(cx).text() == "Fira Code" && self.filter == Filter::Verified,
            serde_json::json!({}),
        );
        self.clear_browse_filters(cx);
        self.workflow_smoke.check(
            "clear_filters_restores_all_browse_dimensions",
            self.filter == Filter::All
                && self.coverage_filter == CoverageFilter::All
                && self.workflow.region.is_none()
                && self.offset == 0
                && self.search.read(cx).text().is_empty(),
            serde_json::json!({}),
        );
        self.offset = PAGE_SIZE;
        self.switch_page(Page::Settings, cx);
        self.switch_page(Page::Local, cx);
        self.workflow_smoke.check(
            "return_from_settings_preserves_page_position",
            self.offset == PAGE_SIZE,
            serde_json::json!({"offset":self.offset}),
        );
        self.offset = 0;
        if let Some(id) = selected {
            let original_compare = self.compare.clone();
            self.compare.clear();
            self.toggle_compare(id.clone(), cx);
            let added = self.compare.contains(&id);
            self.toggle_compare(id.clone(), cx);
            self.workflow_smoke.check(
                "compare_add_remove_is_reversible",
                added && self.compare.is_empty(),
                serde_json::json!({}),
            );
            self.undo_metadata(cx);
            self.workflow_smoke.check(
                "compare_removal_can_be_undone_from_feedback",
                self.compare.contains(&id),
                serde_json::json!({}),
            );
            self.compare = original_compare;
            let group = "交互回归分组".to_string();
            self.store.create_group(&group)?;
            self.groups = self.store.groups()?;
            self.toggle_group_member(group.clone(), id.clone(), cx);
            let added = self.store.group_members(&group)?.contains(&id);
            self.toggle_group_member(group.clone(), id.clone(), cx);
            self.workflow_smoke.check(
                "group_add_remove_is_reversible_without_font_changes",
                added
                    && !self.store.group_members(&group)?.contains(&id)
                    && !self
                        .experience
                        .group_memberships
                        .get(&group)
                        .is_some_and(|m| m.contains(&id)),
                serde_json::json!({"group":group}),
            );
            self.switch_view(Page::Group, Some(group.clone()), cx);
            self.undo_metadata(cx);
            self.workflow_smoke.check(
                "removed_group_member_can_be_restored_from_empty_view",
                self.has_browse_items() && self.store.group_members(&group)?.contains(&id),
                serde_json::json!({"group":group}),
            );
            self.toggle_group_member(group, id, cx);
            self.dismiss_metadata_feedback(cx);
            self.switch_page(Page::Local, cx);
        }
        if let Some(face) = self.fonts.first().cloned() {
            self.filter = Filter::Verified;
            self.coverage_filter = CoverageFilter::Error;
            self.workflow.region = Some(DistributionRegion::PanCjk);
            self.navigate_to(
                crate::linkage::JumpTarget::LocalFace {
                    face_id: face.id.clone(),
                },
                cx,
            );
            self.workflow_smoke.check(
                "direct_local_navigation_clears_blocking_filters",
                self.filter == Filter::All
                    && self.coverage_filter == CoverageFilter::All
                    && self.workflow.region.is_none()
                    && self
                        .font_indices(cx)
                        .iter()
                        .any(|index| self.fonts[*index].id == face.id),
                serde_json::json!({"face_id":face.id}),
            );
        }
        if let Some(family) = self.catalog.first().cloned() {
            self.switch_page(Page::Discover, cx);
            self.coverage_filter = CoverageFilter::Error;
            self.workflow.region = Some(DistributionRegion::PanCjk);
            self.navigate_to(
                crate::linkage::JumpTarget::CatalogFamily {
                    family_id: family.id.clone(),
                },
                cx,
            );
            self.workflow_smoke.check(
                "direct_catalog_navigation_clears_blocking_filters",
                self.coverage_filter == CoverageFilter::All
                    && self.workflow.region.is_none()
                    && self
                        .catalog_indices(cx)
                        .iter()
                        .any(|index| self.catalog[*index].id == family.id),
                serde_json::json!({"family_id":family.id}),
            );
        }
        self.switch_page(Page::Local, cx);
        self.clear_browse_filters(cx);
        Ok(())
    }
}
