use crate::{
    App, Confirm, Msg,
    theme::{ALERT, El, action, btn, tag},
};
use anyhow::{Context, Result, ensure};
use fm_core::FontFace;
use fm_platform::install::{self, InstallScope, Plan, Record};
use iced::widget::{column, row, rule, text};
use std::collections::BTreeSet;

#[derive(Clone, Debug)]
pub enum Action {
    Mode,
    Mark(String),
    Clear,
    Plan(Option<String>, InstallScope, bool),
    Restore(usize, bool),
    Check(usize, bool),
}
#[derive(Default)]
pub struct State {
    pub selecting: bool,
    pub running: bool,
    pub selected: BTreeSet<String>,
    pub pending: Vec<(Plan, String)>,
    pub history: Vec<Record>,
}
fn change(id: Option<String>, scope: InstallScope, remove: bool) -> Msg {
    Msg::Manage(Action::Plan(id, scope, remove))
}
impl App {
    pub fn file_actions(&self, f: &FontFace) -> El<'_> {
        let mut actions = row![].spacing(4);
        if !self.lib.installed(&f.sha256) {
            let label = if fm_platform::conflict(&self.lib, f) {
                "替换安装…"
            } else {
                "安装到当前用户…"
            };
            actions = actions
                .push(btn(
                    label,
                    change(Some(f.id.clone()), InstallScope::User, false),
                    true,
                ))
                .push(action(
                    "所有用户…",
                    change(Some(f.id.clone()), InstallScope::Global, false),
                ));
        } else {
            for (_, origin) in &self.lib.locations[&f.sha256] {
                if let Some(scope) = InstallScope::from_origin(*origin) {
                    actions = actions.push(action(
                        format!("卸载 · {}…", scope.label()),
                        change(Some(f.id.clone()), scope, true),
                    ));
                }
            }
            if let Some(ids) = self.lib.groups.get(&f.family.to_lowercase()) {
                for id in ids {
                    let g = &self.lib.faces[id];
                    if !self.lib.installed(&g.sha256) && install::same_style(f, g) {
                        actions = actions.push(action(
                            format!("换为 {} · {}…", g.version, &g.sha256[..8]),
                            change(Some(id.clone()), InstallScope::User, false),
                        ));
                    }
                }
            }
        }
        actions.wrap().into()
    }
    pub fn batch_actions(&self) -> El<'_> {
        row![
            self.hint(format!("已选 {} 份文件", self.manage.selected.len())),
            action("安装或替换", change(None, InstallScope::User, false)),
            action("所有用户安装", change(None, InstallScope::Global, false)),
            action("卸载用户字体", change(None, InstallScope::User, true)),
            action("卸载全局字体", change(None, InstallScope::Global, true)),
            action("清空", Msg::Manage(Action::Clear))
        ]
        .spacing(5)
        .wrap()
        .into()
    }
    fn describe_plan(&self, plan: &Plan) -> Result<String> {
        let mut lines = vec![format!(
            "{} · {} · {}",
            plan.kind(),
            plan.scope.label(),
            plan.target()?.display()
        )];
        for (label, file) in [("原版", &plan.old), ("目标", &plan.new)] {
            let Some(file) = file else { continue };
            ensure!(fm_core::scan::valid_hash(&file.sha), "文件记录的指纹不完整");
            let mut names = self
                .lib
                .faces
                .values()
                .filter(|f| f.sha256 == file.sha)
                .map(|f| format!("{} {} #{}", f.full_name, f.version, f.face_index))
                .collect::<Vec<_>>();
            if names.is_empty() {
                let ext = fm_core::scan::font_extension(&file.path).context("不支持的字体格式")?;
                let faces =
                    fm_core::scan::scan_single_file(&file.path, &ext, fm_core::FontOrigin::Folder)?;
                ensure!(faces.iter().all(|f| f.sha256 == file.sha), "备份已改变");
                names = faces
                    .iter()
                    .map(|f| format!("{} {} #{}", f.full_name, f.version, f.face_index))
                    .collect();
            }
            lines.push(format!(
                "{label} · {} · {}\n{}",
                file.path.display(),
                &file.sha[..12],
                names.join("、")
            ));
            let deps = self
                .w
                .projects
                .iter()
                .filter(|p| {
                    std::iter::once(&p.draft)
                        .chain(p.versions.iter().map(|v| &v.draft))
                        .any(|d| d.instances().any(|v| v.hash() == file.sha))
                })
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>();
            if !deps.is_empty() {
                lines.push(format!("关联项目（含历史版本） · {}", deps.join("、")));
            }
        }
        Ok(lines.join("\n"))
    }
    pub fn manage_action(&mut self, action: Action) -> Result<()> {
        ensure!(!self.busy && !self.changing, "请等待当前操作结束");
        let mut plans = vec![];
        let mut notes = vec![];
        match action {
            Action::Mode => {
                self.manage.selecting = !self.manage.selecting;
                self.manage.selected.clear();
                return Ok(());
            }
            Action::Clear => {
                self.manage.selected.clear();
                return Ok(());
            }
            Action::Mark(hash) => {
                if !self.manage.selected.remove(&hash) {
                    self.manage.selected.insert(hash);
                }
                return Ok(());
            }
            Action::Plan(id, scope, remove) => {
                let ids = if let Some(id) = id {
                    vec![id]
                } else {
                    self.manage
                        .selected
                        .iter()
                        .map(|hash| format!("{hash}#0"))
                        .collect()
                };
                ensure!(!ids.is_empty(), "请先选择文件");
                let mut targets = BTreeSet::new();
                for id in ids {
                    let label = self
                        .lib
                        .faces
                        .get(&id)
                        .map_or(id.as_str(), |v| v.full_name.as_str());
                    match Plan::prepare(&self.lib, &id, scope, remove) {
                        Ok(Some(plan)) => {
                            let target = plan.target()?.to_string_lossy().to_lowercase();
                            ensure!(targets.insert(target), "多份文件使用同一个目标，请分别操作");
                            if let Some(f) = &plan.new {
                                ensure!(
                                    !self.active.loaded.contains(&f.sha),
                                    "请先停止临时启用 {label}"
                                );
                            }
                            plans.push(plan);
                        }
                        Ok(None) => notes.push(format!("{label} · 已安装相同文件，跳过")),
                        Err(e) => notes.push(format!("{label} · 跳过 · {e}")),
                    }
                }
            }
            Action::Restore(i, legacy) => {
                let record = if legacy {
                    Record {
                        operation: self.w.history.get(i).context("旧记录不存在")?.clone(),
                        installed: None,
                        summary: String::new(),
                    }
                } else {
                    self.manage.history.get(i).context("记录不存在")?.clone()
                };
                if record.operation.sha256.is_empty() {
                    notes.push("旧记录缺少原始摘要，本次仅核对备份格式并计算当前指纹。".to_owned());
                }
                plans.push(Plan::restore(&record)?);
            }
            Action::Check(i, export) => {
                let op = self
                    .manage
                    .history
                    .get(i)
                    .context("记录不存在")?
                    .operation
                    .clone();
                self.backup_file(op, export)?;
                return Ok(());
            }
        }
        if plans.is_empty() {
            self.notice = notes.join(" · ");
            return Ok(());
        }
        self.manage.pending.clear();
        for plan in plans {
            let text = self.describe_plan(&plan)?;
            notes.push(text.clone());
            self.manage.pending.push((plan, text));
        }
        self.confirm = Some(Confirm::Changes(notes.join("\n\n")));
        Ok(())
    }
    pub fn commit_changes(&mut self) -> Result<()> {
        ensure!(
            !self.busy && !self.changing && !self.manage.pending.is_empty(),
            "当前无法执行，请重试"
        );
        ensure!(!self.scanning, "扫描尚未结束，请稍后重新选择");
        let plans = std::mem::take(&mut self.manage.pending);
        self.manage.running = true;
        self.manage.selected.clear();
        let paths = self.paths.clone();
        self.job(move || {
            let n = plans.len();
            let mut failed = vec![];
            for (plan, text) in plans {
                if let Err(e) = install::execute(&paths, &plan, text) {
                    failed.push(format!("{e:#}"));
                }
            }
            Ok(format!(
                "完成 {} / {n} 份 · 可在装卸历史中核对与恢复。{}",
                n - failed.len(),
                failed.join(" · ")
            ))
        });
        Ok(())
    }
    pub fn change_history(&self) -> El<'_> {
        let mut c = column![
            text("装卸历史与备份").size(20),
            self.hint(
                "恢复时会核对当前版本和备份指纹。替换后的文件已再次变化时，请先核对当前版本。"
            )
        ]
        .spacing(8);
        if self.manage.history.is_empty() {
            c = c.push(self.hint("暂无永久字体操作"));
        }
        for (i, r) in self.manage.history.iter().enumerate() {
            let o = &r.operation;
            c = c
                .push(rule::horizontal(1))
                .push(text(format!("{} · {} · {}", o.kind, o.created_at, o.status)).size(15))
                .push(self.hint(&r.summary));
            if !o.message.is_empty() {
                c = c.push(text(&o.message).size(13).color(ALERT));
            }
            if let Some(path) = &o.backup_path {
                c = c
                    .push(self.hint(format!("备份 SHA-256 {}", o.sha256)))
                    .push(
                        row![
                            btn("恢复…", Msg::Manage(Action::Restore(i, false)), true),
                            action("校验", Msg::Manage(Action::Check(i, false))),
                            action("导出", Msg::Manage(Action::Check(i, true))),
                            action(
                                "所在目录",
                                Msg::Open(path.parent().unwrap_or(path).to_owned())
                            ),
                            tag("清理此备份", Msg::Confirm(Confirm::ClearBackup(i)), false)
                        ]
                        .wrap(),
                    );
            }
        }
        c.into()
    }
}
