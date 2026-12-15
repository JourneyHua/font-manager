use crate::{
    App, Confirm, Field, Msg, Param,
    theme::{self, ALERT, El, GREEN, action, btn, tag},
};
use fm_core::{AttestationKind, FontOrigin, LicenseKind, evidence::Scope};
use iced::{
    Alignment,
    Length::{Fill, FillPortion},
    widget::{column, container, row, rule, scrollable, slider, space, text, text_input},
};
fn field<'a>(hint: &str, value: &str, field: Field) -> El<'a> {
    text_input(hint, value)
        .size(13)
        .padding(7)
        .on_input(move |s| Msg::Edit(field, s))
        .into()
}
impl App {
    pub fn inspector(&self) -> El<'_> {
        let mut c = column![].spacing(10).width(Fill);
        if let Some(f) = self.current() {
            let id = &f.id;
            let selected = self.instance(id).unwrap();
            let registered = self.lib.installed(&f.sha256);
            c = c
                .push(text(&f.family).size(21))
                .push(self.hint(format!(
                    "{}  ·  {}  ·  {}  ·  #{}",
                    f.subfamily, f.version, f.format, f.face_index
                )))
                .push(self.picture("detail"))
                .push(self.coverage_label(id));
            if fm_platform::conflict(&self.lib, f) {
                c = c.push(
                    text("存在另一个同名版本，外部软件可能使用已安装的版本。")
                        .size(13)
                        .color(ALERT),
                );
            }
            let mut actions = row![].spacing(5);
            if registered {
                let known = self.lib.locations[&f.sha256].iter().any(|(path, _)| {
                    self.registered
                        .contains(&path.to_string_lossy().to_lowercase())
                });
                actions = actions.push(self.hint(if known {
                    "已注册到 Windows"
                } else {
                    "安装目录内 · 注册待核对"
                }));
            } else {
                let own = self.w.manual.contains(id) && self.restored;
                actions = actions.push(btn(
                    if own {
                        "停止手动启用"
                    } else {
                        "临时启用"
                    },
                    Msg::Activate(id.clone()),
                    !own,
                ));
            }
            if self.active.loaded.contains(&f.sha256) {
                c = c.push(text("本次会话已加载整份文件").size(12).color(GREEN));
            }
            actions = actions.push(action(
                if self.w.compare.iter().any(|i| i.same(&selected)) {
                    "移出对比"
                } else {
                    "加入对比"
                },
                Msg::Compare(id.clone()),
            ));
            if let Some(p) = self.w.project() {
                actions = actions.push(action(
                    if p.draft.fonts.iter().any(|i| i.same(&selected)) {
                        "移出项目"
                    } else {
                        "加入项目"
                    },
                    Msg::ToggleProject(p.id.clone(), id.clone()),
                ));
            }
            c = c.push(actions.wrap()).push(self.file_actions(f));
            if !self.axes.is_empty() {
                c = c.push(row![
                    text("可变轴").size(14),
                    space().width(Fill),
                    action("重置", Msg::Reset)
                ]);
                for axis in &self.axes {
                    let key = axis.tag;
                    let v = selected
                        .axes
                        .get(&String::from_utf8_lossy(&key).to_string())
                        .copied()
                        .unwrap_or(axis.default);
                    c = c.push(self.hint(format!("{}  {v:.1}", axis.label))).push(
                        slider(axis.min..=axis.max, v, move |v| Msg::Axis(key, v))
                            .step(((axis.max - axis.min) / 500.).min(1.)),
                    );
                }
            }
            if let Some(group) = self.lib.groups.get(&f.family.to_lowercase())
                && group.len() > 1
            {
                let mut styles = row![].spacing(4);
                for key in group {
                    let m = &self.lib.faces[key];
                    styles = styles.push(tag(
                        format!("{} {}", m.subfamily, &m.sha256[..6]),
                        Msg::Select(key.clone()),
                        key == id,
                    ));
                }
                c = c
                    .push(self.hint("同一家族的字面与版本"))
                    .push(scrollable(styles.wrap()).height(78));
            }
            c = c
                .push(rule::horizontal(1))
                .push(text("文件来源与许可").size(16));
            if let Some(e) = self.evidence.get(id) {
                if e.conflict {
                    c = c.push(text("存在冲突，请核对适用范围与声明").size(14).color(ALERT));
                }
                c = c.push(self.hint(format!(
                    "{}  ·  适用登记 {} 条",
                    e.source.label(),
                    e.applicable.len()
                )));
                if e.grade() == 'D' {
                    c = c.push(self.hint("暂无可靠发行来源，已列入待补来源。"));
                }
                for link in &e.links {
                    c = c
                        .push(action(
                            format!("{} · {}", link.grade, link.label),
                            Msg::Link(link.url.clone()),
                        ))
                        .push(self.hint(format!("{}\n{}", link.reason, link.note)));
                    if !link.terms.is_empty() {
                        c = c.push(tag(
                            "查看许可与适用条件",
                            Msg::Link(link.terms.clone()),
                            false,
                        ));
                    }
                }
                if !e.links.is_empty() {
                    c = c.push(self.hint(format!(
                        "资料核对 {} · 仅 A 级确认文件内容。来源等级不代表商用授权。",
                        self.catalog.snapshot.provenance.checked
                    )));
                }
                for &(i, j) in &e.matches {
                    let family = self.catalog.family(i);
                    c = c.push(self.hint(&family.license_summary));
                    c = c
                        .push(self.hint(format!("{} · {}", family.name, family.files[j].style)))
                        .push(action(
                            "查看固定发行文件",
                            Msg::Link(family.files[j].download_url.clone()),
                        ));
                    if let Some(cache) = self.catalog.cached.get(&(i, j)) {
                        c = c
                            .push(self.hint(format!(
                                "许可资料 {} 份 · {}",
                                cache.receipt.documents.len(),
                                cache.receipt.when
                            )))
                            .push(action(
                                "查看本地许可资料",
                                Msg::Open(cache.path.parent().unwrap().to_owned()),
                            ));
                    } else if !family.license_url.is_empty() {
                        c = c.push(action(
                            "查看上游许可",
                            Msg::Link(family.license_url.clone()),
                        ));
                    }
                }
                if !e.references.is_empty() {
                    c = c.push(
                        self.hint(format!("{} 个同名候选 · 名称仅作参考", e.references.len())),
                    );
                    let links = e.references.iter().fold(column![].spacing(3), |col, &i| {
                        let fam = self.catalog.family(i);
                        col.push(action(
                            format!("{} · 查看发行版", fam.name),
                            Msg::ShowSource(i),
                        ))
                    });
                    c = c.push(scrollable(links).height(if e.references.len() > 2 {
                        90
                    } else {
                        50
                    }));
                }
            }
            c = c.push(action(
                if self.grant_panel {
                    "收起登记"
                } else {
                    "添加授权记录"
                },
                Msg::GrantPanel,
            ));
            if self.grant_panel {
                c = c.push(self.grant_form());
            }
            for (i, g) in self
                .w
                .grants
                .iter()
                .enumerate()
                .filter(|(_, g)| g.hash == f.sha256)
            {
                let scope = match &g.scope {
                    Scope::Client(s) => format!("客户 {s}"),
                    Scope::Project(id) => format!(
                        "项目 {}",
                        self.w
                            .projects
                            .iter()
                            .find(|p| &p.id == id)
                            .map_or("已移除", |p| &p.name)
                    ),
                    Scope::Global => "全局登记".into(),
                    Scope::Unassigned => "待分配".into(),
                };
                let status = if !self.verified.contains(&g.hash) {
                    "文件待复核"
                } else if g.expired() {
                    "已过期"
                } else if !g.applies(self.w.project()) {
                    "当前范围外"
                } else {
                    "当前范围"
                };
                c = c.push(self.hint(format!(
                    "{} · {scope} · {status}\n{} {} {}",
                    g.kind.label(),
                    g.purpose,
                    g.expires,
                    g.note
                )));
                if let Some(path) = &g.attachment {
                    c = c.push(action("打开凭据", Msg::Open(path.clone())));
                }
                c = c.push(tag(
                    "移除登记",
                    Msg::Confirm(Confirm::RemoveGrant(i)),
                    false,
                ));
            }
            c = c.push(action(
                if self.ui.advanced {
                    "收起详情"
                } else {
                    "字面、路径与摘要"
                },
                Msg::ToggleDetails,
            ));
            if self.ui.advanced {
                c = c.push(self.hint(format!(
                    "设计者 {}\n字重 {} · 样字覆盖 {}\n{}",
                    f.designer,
                    f.weight,
                    f.scripts.join(" / "),
                    f.description
                )));
                c = c.push(self.hint(format!(
                    "{} · {} 个字形\n{}\n{}\n{}\nSHA-256 {}",
                    f.manufacturer,
                    f.glyph_count,
                    f.aliases.join(" / "),
                    f.copyright,
                    f.license_text,
                    f.sha256
                )));
                if fm_core::catalog::https(&f.license_url) {
                    c = c.push(action("内嵌许可链接", Msg::Link(f.license_url.clone())));
                }
                for (path, origin) in &self.lib.locations[&f.sha256] {
                    c = c.push(self.hint(format!("{} · {}", origin.label(), path.display())));
                    if let Some(parent) = path.parent() {
                        c = c.push(tag("打开所在目录", Msg::Open(parent.to_owned()), false));
                    }
                }
                c = c.push(action("重新核对字库", Msg::Recheck));
            }
        } else {
            c = c.push(self.hint("选中一个字面，查看实际预览和来源。"));
        }
        if self.w.current.is_some() {
            c = c.push(rule::horizontal(1)).push(self.project_panel());
        }
        container(scrollable(c).height(Fill))
            .padding(14)
            .style(theme::sheet)
            .width(self.ui.right)
            .height(Fill)
            .into()
    }
    fn grant_form(&self) -> El<'_> {
        let g = &self.form.grant;
        let mut kinds = row![].spacing(4);
        for kind in [
            AttestationKind::PurchasedCommercial,
            AttestationKind::ClientAuthorized,
            AttestationKind::ManualFreeCommercial,
            AttestationKind::PersonalOnly,
        ] {
            kinds = kinds.push(tag(kind.label(), Msg::GrantKind(kind), g.kind == kind));
        }
        let mut scopes = row![].spacing(4);
        for (i, label) in ["全局", "当前客户", "当前项目"].into_iter().enumerate() {
            scopes = scopes.push(tag(
                label,
                Msg::GrantScope(i as u8),
                self.form.scope == i as u8,
            ));
        }
        column![
            kinds.wrap(),
            scopes.wrap(),
            field("用途，可选", &g.purpose, Field::GrantUse),
            field("到期日 YYYY-MM-DD，可选", &g.expires, Field::Expires),
            field("备注或凭据编号", &g.note, Field::Note),
            row![
                action(
                    if g.attachment.is_some() {
                        "更换凭据"
                    } else {
                        "添加凭据"
                    },
                    Msg::Attach
                ),
                btn("保存登记", Msg::SaveGrant, true)
            ]
            .spacing(6)
        ]
        .spacing(6)
        .into()
    }
    fn project_panel(&self) -> El<'_> {
        let Some(p) = self.w.project() else {
            return self.hint("项目未选择");
        };
        let id = &p.id;
        let mut c = column![
            text(format!("项目 · {}", p.name)).size(17),
            self.hint(format!("创建 {}\n最近打开 {}", p.created, p.accessed)),
            row![
                field("项目名", &self.form.rename, Field::Rename),
                action("改名", Msg::Rename)
            ]
            .spacing(6),
            field("客户", &p.draft.client, Field::Client),
            field("用途", &p.draft.purpose, Field::Purpose),
            row![
                btn(
                    if self.restored && self.w.active.contains(id) {
                        "停用项目"
                    } else {
                        "启用项目"
                    },
                    Msg::EnableProject(id.clone()),
                    true
                ),
                action("冻结原件", Msg::Confirm(Confirm::Freeze(id.clone()))),
                action("复制", Msg::CopyProject(id.clone())),
                action(
                    if p.archived { "取消归档" } else { "归档" },
                    Msg::Archive(id.clone())
                ),
                action("删除", Msg::Confirm(Confirm::Delete(id.clone()))),
                action("离开项目", Msg::Current(None))
            ]
            .spacing(6)
            .wrap(),
            self.hint(format!("{} 个字面实例", p.draft.fonts.len()))
        ]
        .spacing(8);
        for (i, item) in p.draft.instances().enumerate() {
            if let Some(f) = self.lib.faces.get(&item.id) {
                let frozen = self.lib.locations[&f.sha256]
                    .iter()
                    .any(|(_, o)| *o == FontOrigin::Archive);
                c = c.push(action(
                    format!(
                        "{} {} {}",
                        if frozen { "已冻结" } else { "引用" },
                        item.label,
                        item.axis_summary()
                    ),
                    Msg::ProjectInstance(item.clone()),
                ));
            } else {
                c = c.push(
                    text(format!(
                        "原件缺失 · {}\n{}",
                        item.label,
                        item.original.display()
                    ))
                    .color(ALERT)
                    .size(13),
                );
            }
            if i < p.draft.fonts.len() {
                c = c.push(tag("移除此实例", Msg::RemoveInstance(i), false));
            }
        }
        c = c.push(
            row![
                field("命名版本", &self.form.version, Field::Version),
                action("保存", Msg::Snapshot)
            ]
            .spacing(6),
        );
        for (i, v) in p.versions.iter().enumerate().rev() {
            c = c.push(action(
                format!("恢复 {} · {}", v.name, v.saved),
                Msg::Restore(i),
            ));
        }
        c.into()
    }
    pub fn settings(&self) -> El<'_> {
        let mut c = column![
            text("外观与工作台").size(19),
            row![
                tag("跟随系统", Msg::Theme(0), self.ui.theme == 0),
                tag("浅色", Msg::Theme(1), self.ui.theme == 1),
                tag("深色", Msg::Theme(2), self.ui.theme == 2)
            ]
            .spacing(6),
            row![
                self.hint("导航宽度"),
                slider(164.0..=280., self.ui.left, |v| Msg::Set(Param::Left, v)).width(170),
                self.hint("检查器宽度"),
                slider(280.0..=470., self.ui.right, |v| Msg::Set(Param::Right, v)).width(170)
            ]
            .spacing(9)
            .wrap(),
            text("项目与会话").size(19),
            self.new_project(),
            tag(
                if self.w.auto_restore {
                    "自动恢复已开启"
                } else {
                    "自动恢复已关闭"
                },
                Msg::AutoRestore,
                self.w.auto_restore
            ),
            self.hint("有外部字体启用时关闭窗口会进入托盘，退出时释放本次加载的资源。")
        ]
        .spacing(12);
        if !self.active.errors.is_empty() {
            for err in &self.active.errors {
                c = c.push(text(err).size(13).color(ALERT));
            }
        }
        if self.restored
            && (!self.w.active.is_empty()
                || !self.w.manual.is_empty()
                || !self.active.loaded.is_empty())
        {
            c = c.push(row![
                action("重试启用", Msg::RestoreSession),
                action("停用全部", Msg::StopAll)
            ]);
        }
        for p in &self.w.projects {
            c = c.push(action(
                format!(
                    "{}  ·  {} 个字面{}",
                    p.name,
                    p.draft.fonts.len(),
                    if p.archived { " · 已归档" } else { "" }
                ),
                Msg::Current(Some(p.id.clone())),
            ));
        }
        if self.w.current.is_some() {
            c = c.push(self.project_panel());
        }
        c = c
            .push(rule::horizontal(1))
            .push(text("资料库与空间").size(19))
            .push(self.hint(self.paths.root.display().to_string()))
            .push(
                row![
                    action("打开资料目录", Msg::Open(self.paths.root.clone())),
                    action("添加目录", Msg::Folder(false)),
                    action("添加文件", Msg::Folder(true)),
                    action("增量扫描", Msg::Scan(false)),
                    action("完整重建索引", Msg::Scan(true)),
                    action("导入 0.1.1 资料", Msg::Import)
                ]
                .spacing(6)
                .wrap(),
            );
        for p in &self.lib.offline {
            c = c.push(self.hint(format!("离线 · {}", p.display())));
        }
        for issue in &self.lib.issues {
            c = c.push(self.hint(issue));
        }
        let mib = |n: u64| n as f64 / 1048576.;
        c = c
            .push(self.hint(format!(
                "归档 {:.2} MiB    授权附件 {:.2} MiB    下载 {:.2} MiB    图片 {:.2} / 96 MiB",
                mib(self.usage[0]),
                mib(self.usage[1]),
                mib(self.usage[2]),
                mib(self.cache_bytes as u64)
            )))
            .push(
                row![
                    action("清理无引用归档和附件", Msg::Confirm(Confirm::Prune)),
                    action("清理下载缓存", Msg::Confirm(Confirm::ClearCache))
                ]
                .wrap(),
            );
        c = c
            .push(text("来源目录").size(19))
            .push(self.hint(format!(
                "核对日期 {} · 已匹配 {} 个字面 · 官方资料相符 {} · 候选 {} · 待补 {}",
                self.catalog.snapshot.provenance.checked,
                self.evidence.values().filter(|e| e.grade() == 'A').count(),
                self.evidence.values().filter(|e| e.grade() == 'B').count(),
                self.evidence.values().filter(|e| e.grade() == 'C').count(),
                self.evidence.values().filter(|e| e.grade() == 'D').count()
            )))
            .push(
                row![
                    btn("检查并更新官方资料", Msg::SourceUpdate, true),
                    action("导出本机来源档案…", Msg::ExportSources),
                    action(
                        "发行记录",
                        Msg::Link("https://github.com/JourneyHua/font-manager/releases".into())
                    )
                ]
                .wrap(),
            )
            .push(self.hint("导出会重新读取字库，包含本机路径及文件摘要，仅保存在你选择的位置。"))
            .push(self.hint(format!(
                "{} · 自定义目录只提供参考链接",
                self.catalog.snapshot.snapshot_id
            )))
            .push(row![
                field("自定义 HTTPS 快照地址", &self.form.url, Field::Url),
                action("导入参考", Msg::Sync)
            ])
            .push(rule::horizontal(1))
            .push(action("停用并退出", Msg::Quit));
        scrollable(c.padding(20)).height(Fill).into()
    }
    pub fn history(&self) -> El<'_> {
        let mut c = column![
            self.change_history(),
            rule::horizontal(1),
            text("旧版操作与备份").size(20),
            self.hint("旧版备份可校验、导出或恢复到原安装范围。不会覆盖未经核对的现有文件。")
        ]
        .spacing(12);
        for (i, op) in self.w.history.iter().enumerate() {
            c = c
                .push(rule::horizontal(1))
                .push(text(format!("{} · {} · {}", op.kind, op.created_at, op.status)).size(15))
                .push(self.hint(format!("{}  {}", op.path.display(), op.message)));
            if let Some(p) = &op.backup_path {
                let mut actions = row![
                    action(
                        "恢复旧版备份…",
                        Msg::Manage(crate::manage::Action::Restore(i, true))
                    ),
                    action("校验备份", Msg::CheckBackup(i, false)),
                    action("导出副本", Msg::CheckBackup(i, true))
                ]
                .spacing(5);
                if let Some(dir) = p.parent() {
                    actions = actions.push(action("打开备份目录", Msg::Open(dir.to_owned())));
                }
                c = c.push(actions.wrap());
            }
        }
        if self.w.history.is_empty() {
            c = c.push(self.hint("没有历史操作"));
        }
        c = c.push(
            text(format!(
                "历史核验 · {} 条待复核",
                self.w.historical_evidence.len()
            ))
            .size(18),
        );
        for raw in self.w.historical_evidence.iter().take(self.limit) {
            c = c.push(self.hint(raw.chars().take(350).collect::<String>()));
        }
        if self.limit < self.w.historical_evidence.len() {
            c = c.push(action("查看更多", Msg::More));
        }
        scrollable(c.padding(20)).height(Fill).into()
    }
    pub fn discover(&self) -> El<'_> {
        let query = self.ui.filters.query.trim().to_lowercase();
        let mut list = column![
            row![
                tag("仅 CJK", Msg::Cjk, self.ui.cjk),
                self.hint("浏览仅查本地目录，点击试字或保存时获取文件")
            ]
            .spacing(6)
            .align_y(Alignment::Center)
        ]
        .spacing(5)
        .width(Fill);
        let filtered = self
            .catalog
            .snapshot
            .families
            .iter()
            .enumerate()
            .filter(|(_, f)| {
                (!self.ui.cjk || f.is_cjk)
                    && (query.is_empty()
                        || f.name.to_lowercase().contains(&query)
                        || f.provider.to_lowercase().contains(&query)
                        || f.aliases.iter().any(|a| a.to_lowercase().contains(&query)))
            });
        let mut count = 0;
        for (i, fam) in filtered.take(self.limit) {
            count += 1;
            list = list.push(btn(
                format!(
                    "{}  ·  {}",
                    fam.name,
                    if !fam.documents.is_empty() && !fam.reviewed {
                        "需核对原文"
                    } else if self.catalog.is_official(i) {
                        fam.license_kind.label()
                    } else {
                        "自定义参考"
                    }
                ),
                Msg::Family(i),
                Some(i) == self.online_family,
            ));
        }
        if count == self.limit {
            list = list.push(action("更多来源", Msg::More));
        }
        let mut detail = column![].spacing(9).width(Fill);
        if let Some(i) = self.online_family
            && let Some(fam) = self.catalog.snapshot.families.get(i)
        {
            detail = detail
                .push(text(&fam.name).size(20))
                .push(self.hint(&fam.provider))
                .push(self.hint(&fam.license_summary))
                .push(action("查看来源", Msg::Link(fam.source_url.clone())));
            if let Some(id) = &self.online_preview {
                detail = detail
                    .push(self.picture("online"))
                    .push(self.coverage_label(id))
                    .push(action("加入对比", Msg::Compare(id.clone())));
                if let Some(f) = self.lib.faces.get(id) {
                    detail = detail.push(self.file_actions(f));
                }
            }
            if fam.license_kind != LicenseKind::Unknown {
                for url in &fam.documents {
                    detail = detail.push(action("许可资料", Msg::Link(url.clone())));
                }
                for (j, file) in fam.files.iter().enumerate() {
                    let item = self.catalog.cached.get(&(i, j));
                    let hash = item.map_or(file.sha256.as_str(), |d| d.receipt.sha256.as_str());
                    let available = self.lib.locations.get(hash);
                    let label = if available.is_some() && self.lib.installed(hash) {
                        "已在安装目录"
                    } else if item.is_some() {
                        "已缓存"
                    } else if available.is_some() {
                        "本机已有"
                    } else {
                        "按需获取"
                    };
                    detail = detail
                        .push(rule::horizontal(1))
                        .push(text(&file.style).size(14))
                        .push(self.hint(label))
                        .push(
                            row![
                                action("试字", Msg::Download(i, j, true)),
                                action("保存原件与许可", Msg::Download(i, j, false))
                            ]
                            .spacing(4)
                            .wrap(),
                        );
                    if let Some(item) = item {
                        if let Some(f) = self.lib.faces.get(&format!("{}#0", item.receipt.sha256)) {
                            detail = detail.push(self.file_actions(f));
                        }
                        detail = detail.push(action(
                            "查看原件与许可",
                            Msg::Open(item.path.parent().unwrap().to_owned()),
                        ));
                    }
                }
            }
        } else {
            detail = detail.push(self.hint(
                "浏览目录时只读取本地元数据。选择具体发行版后，可试字、按样式下载并查看对应许可。",
            ));
        }
        row![
            scrollable(list.padding(12))
                .width(FillPortion(5))
                .height(Fill),
            rule::vertical(1),
            scrollable(detail.padding(14))
                .width(FillPortion(6))
                .height(Fill)
        ]
        .height(Fill)
        .into()
    }
}
