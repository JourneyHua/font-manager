use crate::{
    App, Msg,
    preview::{GlyphCoverage, Spec},
};
use fm_core::{FontFace, Instance, Library, VerifyStatus, Workspace, evidence::Evidence};
use iced::{
    Task,
    widget::operation::{self, AbsoluteOffset},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Page {
    #[default]
    Library,
    Favorites,
    Folder(PathBuf),
    Project(String),
    Compare,
    Discover,
    History,
    Settings,
}
impl Page {
    pub fn browse(&self) -> bool {
        matches!(
            self,
            Self::Library | Self::Favorites | Self::Folder(_) | Self::Project(_)
        )
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Copy)]
pub enum View {
    #[default]
    List,
    Grid,
    Compact,
}
impl View {
    pub fn height(self) -> f32 {
        match self {
            Self::List => 146.,
            Self::Grid => 164.,
            Self::Compact => 48.,
        }
    }
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Filters {
    pub query: String,
    pub coverage: u8,
    pub evidence: u8,
    pub offset: f32,
    pub selection: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Ui {
    pub page: Page,
    pub filters: Filters,
    pub saved: BTreeMap<String, Filters>,
    pub mode: View,
    pub left: f32,
    pub right: f32,
    pub nav: bool,
    pub inspect: bool,
    pub theme: u8,
    pub axes: BTreeMap<String, BTreeMap<String, f32>>,
    pub chosen: BTreeMap<String, String>,
    pub vertical: bool,
    pub advanced: bool,
    pub expanded: Option<String>,
    pub cjk: bool,
}
impl Default for Ui {
    fn default() -> Self {
        Self {
            page: Page::Library,
            filters: Filters::default(),
            saved: BTreeMap::new(),
            mode: View::List,
            left: 192.,
            right: 338.,
            nav: true,
            inspect: true,
            theme: 0,
            axes: BTreeMap::new(),
            chosen: BTreeMap::new(),
            vertical: false,
            advanced: false,
            expanded: None,
            cjk: false,
        }
    }
}
pub type Coverage = Result<GlyphCoverage, String>;
#[derive(Clone, Debug)]
pub struct Row {
    pub id: String,
    pub children: usize,
    pub indent: bool,
}

pub fn rows(
    lib: &Library,
    w: &Workspace,
    ui: &Ui,
    coverage: &HashMap<String, Coverage>,
    evidence: &HashMap<String, Evidence>,
    sort: bool,
) -> Vec<Row> {
    let query = ui.filters.query.trim().to_lowercase();
    let mut result = Vec::new();
    let mut rest = Vec::new();
    let project = if let Page::Project(id) = &ui.page {
        w.projects.iter().find(|p| &p.id == id)
    } else {
        None
    };
    for (name, ids) in &lib.groups {
        let mut candidates: Vec<_> = ids
            .iter()
            .filter(|id| {
                let id = id.as_str();
                let f = &lib.faces[id];
                if !query.is_empty() && !lib.terms[id].contains(&query) {
                    return false;
                }
                match &ui.page {
                    Page::Favorites if !w.favorites.contains(id) => return false,
                    Page::Project(_)
                        if !project.is_some_and(|p| p.draft.instances().any(|s| s.id == id)) =>
                    {
                        return false;
                    }
                    Page::Folder(path)
                        if !lib.locations[&f.sha256]
                            .iter()
                            .any(|(p, _)| p.starts_with(path)) =>
                    {
                        return false;
                    }
                    _ => {}
                }
                let cov = coverage.get(id);
                let ok = match ui.filters.coverage {
                    1 => matches!(cov,Some(Ok(c)) if c.is_complete()),
                    2 => matches!(cov,Some(Ok(c)) if !c.missing_cjk.is_empty()),
                    3 => matches!(cov,Some(Ok(c)) if !c.is_complete()),
                    4 => cov.is_none(),
                    5 => matches!(cov, Some(Err(_))),
                    _ => true,
                };
                if !ok {
                    return false;
                }
                let ev = evidence.get(id);
                match ui.filters.evidence {
                    1 => ev.is_some_and(|v| v.source == VerifyStatus::VerifiedOfficial),
                    2 => ev.is_some_and(|v| v.grade() == 'C'),
                    3 => ev.is_some_and(|v| !v.applicable.is_empty()),
                    4 => ev.is_some_and(|v| v.grade() == 'D'),
                    5 => ev.is_some_and(|v| v.conflict),
                    6 => ev.is_some_and(|v| v.grade() == 'B'),
                    _ => true,
                }
            })
            .collect();
        if candidates.is_empty() {
            continue;
        }
        candidates.sort_by_key(|id| {
            let f = &lib.faces[*id];
            let missing = match coverage.get(*id) {
                Some(Ok(g)) => g.count(),
                Some(Err(_)) => usize::MAX,
                None => usize::MAX - 1,
            };
            let regular = matches!(
                f.subfamily.to_ascii_lowercase().as_str(),
                "regular" | "normal" | "常规" | "标准"
            );
            (
                ui.chosen.get(name) != Some(*id),
                missing,
                !regular,
                f.weight.abs_diff(400),
            )
        });
        let bucket =
            if sort && !matches!(coverage.get(candidates[0]),Some(Ok(c)) if c.is_complete()) {
                &mut rest
            } else {
                &mut result
            };
        bucket.push(Row {
            id: candidates[0].clone(),
            children: candidates.len(),
            indent: false,
        });
        if ui.expanded.as_ref() == Some(name) {
            bucket.extend(candidates.into_iter().skip(1).map(|id| Row {
                id: id.clone(),
                children: 0,
                indent: true,
            }));
        }
    }
    result.extend(rest);
    result
}

impl App {
    pub fn current(&self) -> Option<&FontFace> {
        self.ui
            .filters
            .selection
            .as_ref()
            .and_then(|id| self.lib.faces.get(id))
    }
    pub fn instance(&self, id: &str) -> Option<Instance> {
        let mut s = Instance::of(self.lib.faces.get(id)?);
        if let Some(axes) = self.ui.axes.get(id) {
            s.axes.clone_from(axes);
        }
        Some(s)
    }
    pub fn evidence(&mut self) {
        self.evidence = self
            .lib
            .faces
            .iter()
            .map(|(id, f)| {
                (
                    id.clone(),
                    fm_core::evidence::explain(
                        &self.catalog,
                        f,
                        self.verified.contains(&f.sha256),
                        &self.w.grants,
                        self.w.project(),
                    ),
                )
            })
            .collect();
    }
    pub fn regroup(&mut self) {
        if !self.ui.page.browse() {
            return;
        }
        let mut next = rows(
            &self.lib,
            &self.w,
            &self.ui,
            &self.coverage,
            &self.evidence,
            !self.pinned,
        );
        if self.pinned {
            let positions: HashMap<_, _> = self
                .rows
                .iter()
                .enumerate()
                .filter(|(_, r)| !r.indent)
                .filter_map(|(i, r)| self.lib.faces.get(&r.id).map(|f| (f.family.as_str(), i)))
                .collect();
            next.sort_by_key(|r| {
                positions
                    .get(self.lib.faces[&r.id].family.as_str())
                    .copied()
                    .unwrap_or(usize::MAX)
            });
        }
        self.rows = next;
        if self
            .ui
            .filters
            .selection
            .as_ref()
            .is_none_or(|id| !self.rows.iter().any(|r| &r.id == id))
            || (!self.pinned
                && self.ui.chosen.is_empty()
                && self.ui.filters.selection.as_ref() != self.rows.first().map(|r| &r.id))
        {
            self.ui.filters.selection = self.rows.first().map(|r| r.id.clone());
            self.axes.clear();
            self.inspect_current();
        }
    }
    pub fn navigate(&mut self, page: Page) -> Task<Msg> {
        if self.ui.page != page {
            self.ui
                .saved
                .insert(format!("{:?}", self.ui.page), self.ui.filters.clone());
            self.ui.filters = self
                .ui
                .saved
                .get(&format!("{page:?}"))
                .cloned()
                .unwrap_or_default();
            self.ui.page = page;
        }
        self.pinned = self.ui.filters.offset > 0.;
        self.drag = None;
        self.ui.expanded = None;
        self.compare_pos = 0.;
        self.regroup();
        self.inspect_current();
        self.dirty = true;
        self.scroll(self.ui.filters.offset)
    }
    pub fn scroll(&mut self, y: f32) -> Task<Msg> {
        self.ui.filters.offset = y.max(0.);
        operation::scroll_to(
            "library",
            AbsoluteOffset {
                x: 0.,
                y: self.ui.filters.offset,
            },
        )
    }
    pub fn nav_visible(&self) -> bool {
        self.ui.nav && !self.full && self.width >= self.ui.left + self.ui.right + 415.
    }
    pub fn inspector_visible(&self) -> bool {
        self.ui.inspect
            && !self.full
            && (self.ui.page.browse() || self.ui.page == Page::Compare)
            && self.width >= self.ui.right + 345.
    }
    pub fn center_width(&self) -> f32 {
        (self.width
            - if self.nav_visible() {
                self.ui.left + 5.
            } else {
                0.
            }
            - if self.inspector_visible() {
                self.ui.right + 5.
            } else {
                0.
            })
        .max(300.)
    }
    pub fn cols(&self) -> usize {
        if self.ui.mode == View::Grid {
            (self.center_width() / 292.).floor().max(1.) as usize
        } else {
            1
        }
    }
    pub fn range(&self) -> std::ops::Range<usize> {
        let cols = self.cols();
        let h = self.ui.mode.height();
        let start = (self.ui.filters.offset / h) as usize;
        let n = self.rows.len().div_ceil(cols);
        start.saturating_sub(1).min(n)..(start + (self.viewport / h).ceil() as usize + 2).min(n)
    }
    pub fn spec(&self, item: Instance, width: f32, height: u32) -> Spec {
        Spec {
            item,
            layout: self.w.layout.clone(),
            width: width.max(180.) as u32,
            height,
            dark: self.dark(),
        }
    }
    pub fn preview_requests(&self) -> Vec<(String, Spec)> {
        let mut out = vec![];
        let main = self.center_width();
        if self.full {
            if let Some(s) = self.current().and_then(|f| self.instance(&f.id)) {
                out.push(("full".into(), self.spec(s, main - 50., 4096)));
            }
            return out;
        }
        if self.inspector_visible()
            && let Some(s) = self.current().and_then(|f| self.instance(&f.id))
        {
            out.push(("detail".into(), self.spec(s, self.ui.right - 40., 1200)));
        }
        if self.ui.page.browse() && self.ui.mode != View::Compact {
            let cols = self.cols();
            for line in self.range() {
                for r in self.rows.iter().skip(line * cols).take(cols) {
                    if let Some(s) = self.instance(&r.id) {
                        out.push((
                            r.id.clone(),
                            self.spec(s, main / cols as f32 - 44., if cols == 1 { 80 } else { 96 }),
                        ));
                    }
                }
            }
        } else if self.ui.page == Page::Compare {
            let cols = self.compare_cols();
            let start = (self.compare_pos / 300.) as usize;
            for (i, item) in self
                .w
                .compare
                .iter()
                .enumerate()
                .skip(start.saturating_sub(1) * cols)
                .take(8 * cols)
            {
                out.push((
                    format!("compare{i}"),
                    self.spec(item.clone(), main / cols as f32 - 44., 216),
                ));
            }
        } else if self.ui.page == Page::Discover
            && let Some(id) = &self.online_preview
            && let Some(s) = self.instance(id)
        {
            out.push(("online".into(), self.spec(s, main * 0.43, 460)));
        }
        out
    }
    pub fn compare_cols(&self) -> usize {
        if self.ui.vertical || self.center_width() < 630. {
            1
        } else {
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preview::GlyphCoverage;
    use fm_core::{AppPaths, FontOrigin, Project, Store, scan};
    use std::path::Path;
    fn sample(id: &str, name: &str, style: &str) -> FontFace {
        FontFace {
            id: id.into(),
            sha256: scan::digest(id.as_bytes()),
            family: name.into(),
            subfamily: style.into(),
            ..Default::default()
        }
    }
    #[test]
    fn regular_fallback_expansion_and_explicit_selection_keep_the_group_together() {
        let mut lib = Library::default();
        lib.extend([
            sample("a", "First", "Regular"),
            sample("b", "First", "Bold"),
            sample("c", "Second", "Regular"),
        ]);
        let mut ui = Ui {
            expanded: Some("first".into()),
            ..Default::default()
        };
        let w = Workspace::default();
        let mut coverage = HashMap::new();
        let e = HashMap::new();
        assert_eq!(rows(&lib, &w, &ui, &coverage, &e, true)[0].id, "a");
        coverage.insert(
            "a".into(),
            Ok(GlyphCoverage {
                missing_cjk: vec!['字'],
                ..Default::default()
            }),
        );
        coverage.insert("b".into(), Ok(GlyphCoverage::default()));
        coverage.insert("c".into(), Ok(GlyphCoverage::default()));
        let list = rows(&lib, &w, &ui, &coverage, &e, true);
        assert_eq!(
            list.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["b", "a", "c"]
        );
        ui.chosen.insert("first".into(), "a".into());
        let list = rows(&lib, &w, &ui, &coverage, &e, true);
        assert_eq!(list[1].id, "a");
        assert!(list[2].indent);
        ui.filters.coverage = 1;
        assert_eq!(rows(&lib, &w, &ui, &coverage, &e, true)[0].id, "b");
    }
    #[test]
    fn offline_draft_reopens_with_named_version_and_distinct_axes() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = AppPaths::new(tmp.path().into());
        let store = Store::open(&paths).unwrap();
        let mut app = App::new(paths.clone()).unwrap();
        let face = scan::scan_single_file(
            Path::new(r"C:\Windows\Fonts\segoeui.ttf"),
            "ttf",
            FontOrigin::Folder,
        )
        .unwrap()
        .remove(0);
        std::sync::Arc::make_mut(&mut app.lib).extend([face.clone()]);
        app.verified.insert(face.sha256);
        app.regroup();
        for weight in [320., 780.] {
            let _ = app.handle(Msg::Axis(*b"wght", weight)).unwrap();
            let _ = app.handle(Msg::Compare(face.id.clone())).unwrap();
        }
        app.form.name = "海报".into();
        let _ = app.handle(Msg::Create).unwrap();
        app.form.version = "定稿".into();
        let _ = app.handle(Msg::Snapshot).unwrap();
        let _ = app.handle(Msg::Preset("下一版".into())).unwrap();
        app.save().unwrap();
        drop(app);
        let w = store.workspace().unwrap();
        let p = w.project().unwrap();
        assert_eq!(p.versions.len(), 1);
        assert_eq!(p.draft.layout.text, "下一版");
        assert_ne!(p.draft.layout.text, p.versions[0].draft.layout.text);
        assert_eq!(w.compare.len(), 2);
        assert_eq!(p.draft.fonts[1].axes["wght"], 780.);
        let reopened = App::new(paths).unwrap();
        assert_eq!(reopened.editor.text(), "下一版");
        assert_eq!(
            reopened.w.project().map(|p: &Project| p.name.as_str()),
            Some("海报")
        );
    }
    #[test]
    fn coverage_is_independent_of_filter_order_and_old_generations() {
        let temp = tempfile::tempdir().unwrap();
        let mut app = App::new(AppPaths::new(temp.path().into())).unwrap();
        let f = scan::scan_single_file(
            Path::new(r"C:\Windows\Fonts\segoeui.ttf"),
            "ttf",
            FontOrigin::Folder,
        )
        .unwrap()
        .remove(0);
        std::sync::Arc::make_mut(&mut app.lib).extend([f.clone()]);
        app.verified.insert(f.sha256);
        let _ = app.handle(Msg::Coverage(1)).unwrap();
        let _ = app.handle(Msg::Preset("ABC".into())).unwrap();
        app.schedule_text(false);
        let _ = app.tick().unwrap();
        let start = std::time::Instant::now();
        while app.checking && start.elapsed().as_secs() < 5 {
            std::thread::yield_now();
            let _ = app.tick().unwrap();
        }
        assert_eq!(app.rows.len(), 1);
        let _ = app
            .handle(Msg::Preset("ABCDEFGHIJKLMNOPQRSTUVWXYZ12汉".into()))
            .unwrap();
        app.tx
            .send(crate::Event::Checked(
                0,
                vec![(f.id, Ok(GlyphCoverage::default()))],
                true,
            ))
            .unwrap();
        let _ = app.tick().unwrap();
        while app.checking && start.elapsed().as_secs() < 5 {
            std::thread::yield_now();
            let _ = app.tick().unwrap();
        }
        assert!(app.rows.is_empty());
        let _ = app.handle(Msg::Coverage(2)).unwrap();
        assert_eq!(app.rows.len(), 1);
    }
}
