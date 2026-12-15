use crate::{
    App, Confirm, Drag, Field, Msg, Param,
    theme::{self, ALERT, El, GREEN, action, btn, icon, tag},
    workspace::{Page, Row, View},
};
use iced::{
    Alignment,
    Length::{self, Fill},
    widget::{
        column, container, image, mouse_area, row, rule, scrollable, slider, space, text,
        text_editor, text_input,
    },
};

impl App {
    pub fn view(&self) -> El<'_> {
        if let Some(Confirm::Changes(description)) = &self.confirm {
            return container(
                column![
                    text("确认字体操作").size(24),
                    self.hint("逐份执行，卸载和替换前自动备份。集合字体的所有字面会同时变化。"),
                    scrollable(text(description).size(15)).height(Fill),
                    row![
                        btn("确认执行", Msg::Accept, true),
                        action("取消", Msg::Cancel)
                    ]
                    .spacing(12)
                ]
                .spacing(16),
            )
            .padding(28)
            .width(Fill)
            .height(Fill)
            .style(theme::sheet)
            .into();
        }
        if self.full {
            return container(
                column![
                    row![
                        text(self.current().map_or("试字", |f| &f.full_name)).size(20),
                        space().width(Fill),
                        action("退出全屏  Esc", Msg::Full)
                    ],
                    scrollable(self.picture("full")).height(Fill)
                ]
                .spacing(22),
            )
            .padding(24)
            .style(theme::sheet)
            .into();
        }
        let mut body = row![].height(Fill);
        if self.nav_visible() {
            body = body.push(self.navigation()).push(rule::vertical(1));
        }
        let mut main = column![].height(Fill).width(Fill);
        let mut top = row![icon("left", Msg::ToggleNav, self.ui.nav)]
            .spacing(7)
            .align_y(Alignment::Center);
        if self.ui.page.browse() || self.ui.page == Page::Discover {
            top = top.push(
                text_input("搜索家族、样式、版本或厂商", &self.ui.filters.query)
                    .id("search")
                    .padding(8)
                    .size(14)
                    .width(Fill)
                    .on_input(Msg::Search),
            );
        } else {
            top = top
                .push(
                    text(match self.ui.page {
                        Page::Compare => "对比工作台",
                        Page::History => "历史资料",
                        _ => "设置",
                    })
                    .size(20),
                )
                .push(space().width(Fill));
        }
        if self.ui.page.browse() {
            for (label, m) in [
                ("列表", View::List),
                ("网格", View::Grid),
                ("紧凑", View::Compact),
            ] {
                top = top.push(tag(label, Msg::Mode(m), self.ui.mode == m));
            }
        }
        if self.ui.page.browse() || self.ui.page == Page::Compare {
            top = top.push(icon("right", Msg::ToggleInspector, self.ui.inspect));
        }
        main = main.push(
            container(top)
                .padding([10, 14])
                .style(theme::sheet)
                .width(Fill),
        );
        if !self.nav_visible() {
            main = main.push(
                row![
                    action("本机", Msg::Go(Page::Library)),
                    action("收藏", Msg::Go(Page::Favorites)),
                    action("项目", Msg::Go(Page::Settings)),
                    action("发现", Msg::Go(Page::Discover)),
                    action("对比", Msg::Go(Page::Compare)),
                    action("历史", Msg::Go(Page::History))
                ]
                .spacing(4)
                .wrap(),
            );
        }
        if self.ui.page.browse() || matches!(self.ui.page, Page::Compare | Page::Discover) {
            main = main.push(self.editor_view());
        }
        if let Some(confirm) = &self.confirm {
            let msg = match confirm {
                Confirm::Changes(_) => unreachable!(),
                Confirm::ClearBackup(_) => "清理此份备份？此操作无法撤销。",
                Confirm::Delete(_) => "删除项目及其命名版本？归档与凭据继续保留。",
                Confirm::Prune => "清理没有项目或收藏引用的归档、无记录引用的附件？",
                Confirm::ClearCache => "清理未被项目和收藏引用的下载缓存及配套许可？",
                Confirm::Freeze(_) => "确认许可允许归档，并保存项目所用的字体原件？",
                Confirm::RemoveGrant(_) => "移除这条登记？凭据暂时保留。",
            };
            main = main.push(
                container(
                    row![
                        text(msg).size(13).color(ALERT).width(Fill),
                        btn("确认", Msg::Accept, true),
                        action("取消", Msg::Cancel)
                    ]
                    .align_y(Alignment::Center),
                )
                .padding(8),
            );
        }
        if !self.notice.is_empty() {
            main = main.push(
                container(
                    row![
                        text(self.notice.chars().take(160).collect::<String>())
                            .size(13)
                            .width(Fill),
                        icon("close", Msg::CloseNotice, false)
                    ]
                    .align_y(Alignment::Center),
                )
                .style(theme::panel)
                .padding([4, 12]),
            );
        }
        main = main.push(match &self.ui.page {
            Page::Compare => self.comparison(),
            Page::Discover => self.discover(),
            Page::History => self.history(),
            Page::Settings => self.settings(),
            _ => self.local(),
        });
        if !self.w.compare.is_empty() && self.ui.page.browse() {
            main = main.push(self.candidates());
        }
        body = body.push(main);
        if self.inspector_visible() {
            body = body.push(rule::vertical(1)).push(self.inspector());
        }
        let status = if self.scanning {
            format!("正在索引 · {} 个字面", self.lib.faces.len())
        } else if self.changing {
            "正在更新本次会话".to_string()
        } else if self.busy {
            "正在处理文件与来源资料".to_string()
        } else {
            self.status.clone()
        };
        let mut bottom = row![
            self.hint(status),
            space().width(Fill),
            self.hint(format!(
                "已检查 {}/{}    ·    临时启用 {}",
                self.coverage.len(),
                self.lib.faces.len(),
                self.active.loaded.len()
            ))
        ]
        .spacing(8)
        .align_y(Alignment::Center);
        if self.scanning {
            bottom = bottom.push(tag("取消", Msg::CancelScan, false));
        }
        if !self.restored && (!self.w.active.is_empty() || !self.w.manual.is_empty()) {
            bottom = bottom.push(tag("恢复上次启用", Msg::RestoreSession, true));
        }
        column![
            body,
            rule::horizontal(1),
            container(bottom)
                .height(34)
                .center_y(34)
                .padding([0, 14])
                .width(Fill)
                .style(theme::sheet)
        ]
        .into()
    }
    fn navigation(&self) -> El<'_> {
        let mut nav = column![
            row![text("字集").size(26), self.hint("3.0")]
                .spacing(10)
                .align_y(Alignment::Center),
            space().height(12)
        ]
        .spacing(6);
        for (page, label) in [
            (Page::Library, "本机字库"),
            (Page::Favorites, "我的收藏"),
            (Page::Compare, "对比工作台"),
            (Page::Discover, "发现字体"),
        ] {
            nav = nav.push(btn(label, Msg::Go(page.clone()), self.ui.page == page));
        }
        nav = nav
            .push(space().height(10))
            .push(self.hint("项目"))
            .push(self.new_project());
        for p in self.w.projects.iter().filter(|p| !p.archived) {
            nav = nav.push(
                mouse_area(
                    container(btn(
                        format!("{}  {}", p.name, p.draft.fonts.len()),
                        Msg::Current(Some(p.id.clone())),
                        self.w.current.as_ref() == Some(&p.id),
                    ))
                    .width(Fill),
                )
                .on_release(Msg::DropProject(p.id.clone())),
            );
        }
        nav = nav
            .push(space().height(8))
            .push(self.hint("添加的目录与文件"));
        for p in &self.w.folders {
            nav = nav.push(btn(
                p.file_name().unwrap_or_default().to_string_lossy(),
                Msg::Go(Page::Folder(p.clone())),
                self.ui.page == Page::Folder(p.clone()),
            ));
        }
        nav = nav.push(
            row![
                action("加目录", Msg::Folder(false)),
                action("加文件", Msg::Folder(true))
            ]
            .spacing(3)
            .wrap(),
        );
        container(
            column![
                scrollable(nav).height(Fill),
                rule::horizontal(1),
                action("装卸历史与备份", Msg::Go(Page::History)),
                action("设置与资料库", Msg::Go(Page::Settings))
            ]
            .spacing(6),
        )
        .width(self.ui.left)
        .height(Fill)
        .padding(15)
        .style(theme::panel)
        .into()
    }
    pub fn new_project(&self) -> El<'_> {
        row![
            text_input("新项目名", &self.form.name)
                .size(13)
                .padding(6)
                .on_input(|s| Msg::Edit(Field::Name, s))
                .on_submit(Msg::Create),
            icon("add", Msg::Create, false)
        ]
        .spacing(3)
        .align_y(Alignment::Center)
        .into()
    }
    fn editor_view(&self) -> El<'_> {
        let layout = &self.w.layout;
        let mut controls = row![
            text(format!("{:.0} px", layout.size)).size(13),
            slider(12.0..=128., layout.size, |v| Msg::Set(Param::Size, v)).width(104),
            tag("排版", Msg::ToggleLayout, self.layout_panel),
            tag(
                if layout.pairing.enabled {
                    "搭配模式"
                } else {
                    "精确试字"
                },
                Msg::Pair(0),
                layout.pairing.enabled
            )
        ]
        .align_y(Alignment::Center)
        .spacing(7);
        if self.ui.page == Page::Compare {
            controls = controls.push(tag(
                if self.ui.vertical {
                    "改为并排"
                } else {
                    "纵向排列"
                },
                Msg::CompareOrder,
                false,
            ));
        }
        if self.current().is_some() {
            controls = controls.push(icon("full", Msg::Full, false));
        }
        let mut editor = column![
            text_editor(&self.editor)
                .id("sample")
                .height(if self.height < 680. { 50. } else { 70. })
                .padding(9)
                .size(16)
                .placeholder("粘贴项目文案，检查全文缺字")
                .key_binding(|e| {
                    if matches!(e.status, text_editor::Status::Focused { .. })
                        && e.modifiers.command()
                    {
                        match e.key.as_ref() {
                            iced::keyboard::Key::Character("z") => {
                                return Some(text_editor::Binding::Custom(Msg::UndoText(
                                    e.modifiers.shift(),
                                )));
                            }
                            iced::keyboard::Key::Character("y") => {
                                return Some(text_editor::Binding::Custom(Msg::UndoText(true)));
                            }
                            _ => {}
                        }
                    }
                    text_editor::Binding::from_key_press(e)
                })
                .on_action(Msg::Text),
            controls.wrap()
        ]
        .spacing(7);
        if self.layout_panel {
            editor = editor.push(
                scrollable(self.layout_controls())
                    .height(Length::Fixed((self.height * 0.24).min(216.))),
            );
        }
        if layout.pairing.enabled {
            let p = &layout.pairing;
            editor = editor.push(self.hint(format!(
                "中文及其他 · 当前字面　 英文 · {}　 数字 · {}",
                p.latin.as_ref().map_or("当前字面", |s| &s.label),
                p.digits.as_ref().map_or(
                    if p.digits_follow_primary {
                        "当前字面"
                    } else {
                        "跟随英文"
                    },
                    |s| &s.label
                )
            )));
        }
        container(editor)
            .padding([5, 14])
            .width(Fill)
            .style(theme::sheet)
            .into()
    }
    fn layout_controls(&self) -> El<'_> {
        let l = &self.w.layout;
        let mut templates = row![].spacing(5);
        for (label, sample) in [
            ("中英混排", "字里行间，皆有风景。Studio 2026"),
            ("标题", "春季新品上市"),
            (
                "正文",
                "微光穿过街巷，照亮一行行文字。\n从一页纸开始，记录城市的四季。",
            ),
            (
                "英文",
                "The quick brown fox jumps over the lazy dog. 0123456789",
            ),
        ] {
            templates = templates.push(tag(label, Msg::Preset(sample.into()), false));
        }
        for name in self.w.templates.keys() {
            templates = templates.push(tag(name, Msg::Preset(name.clone()), false));
        }
        let mut c = column![
            row![
                self.hint(format!("字距 {:.1}", l.tracking)),
                slider(-3.0..=16., l.tracking, |v| Msg::Set(Param::Tracking, v))
                    .step(0.5_f32)
                    .width(90),
                self.hint(format!("行距 {:.1}", l.leading)),
                slider(1.0..=2.8, l.leading, |v| Msg::Set(Param::Leading, v))
                    .step(0.1_f32)
                    .width(90),
                tag("左", Msg::Align(0), l.align == 0),
                tag("居中", Msg::Align(1), l.align == 1),
                tag("右", Msg::Align(2), l.align == 2)
            ]
            .spacing(7)
            .align_y(Alignment::Center)
            .wrap(),
            row![
                self.hint("文字"),
                text_input("#1C202E", &l.ink)
                    .width(105)
                    .size(13)
                    .on_input(|s| Msg::Edit(Field::Ink, s)),
                self.hint("背景"),
                text_input("#FFFFFF", &l.paper)
                    .width(105)
                    .size(13)
                    .on_input(|s| Msg::Edit(Field::Paper, s)),
                tag("跟随主题", Msg::ResetColors, false)
            ]
            .align_y(Alignment::Center)
            .spacing(6)
            .wrap(),
            templates.wrap(),
            row![
                text_input("模板名", &self.form.template)
                    .size(13)
                    .on_input(|s| Msg::Edit(Field::Template, s)),
                action("保存模板", Msg::SaveTemplate)
            ]
            .spacing(6)
        ]
        .spacing(7);
        if l.pairing.enabled {
            c = c.push(
                row![
                    action("当前设为英文", Msg::Pair(1)),
                    action("当前设为数字", Msg::Pair(2)),
                    tag(
                        "数字跟随中文",
                        Msg::Pair(3),
                        l.pairing.digits_follow_primary
                    ),
                    tag(
                        "英文标点用中文",
                        Msg::Pair(4),
                        l.pairing.punctuation_follows_primary
                    ),
                    action("清除搭配", Msg::Pair(5))
                ]
                .spacing(4)
                .wrap(),
            );
        }
        c.into()
    }
    fn local(&self) -> El<'_> {
        let mut coverage = row![].spacing(4);
        for (i, s) in ["全部", "完整", "缺汉字", "有缺字", "未检查", "失败"]
            .into_iter()
            .enumerate()
        {
            coverage = coverage.push(tag(
                s,
                Msg::Coverage(i as u8),
                self.ui.filters.coverage == i as u8,
            ));
        }
        if self.pinned {
            coverage = coverage.push(tag("完整优先", Msg::Sort, false));
        }
        let mut evidence = row![].spacing(4);
        for (i, s) in [
            "全部依据",
            "A 文件一致",
            "C 候选来源",
            "有登记",
            "D 待补来源",
            "冲突",
            "B 官方资料",
        ]
        .into_iter()
        .enumerate()
        {
            evidence = evidence.push(tag(
                s,
                Msg::Evidence(i as u8),
                self.ui.filters.evidence == i as u8,
            ));
        }
        evidence = evidence.push(tag(
            "批量装卸",
            Msg::Manage(crate::manage::Action::Mode),
            self.manage.selecting,
        ));
        let mut head = column![coverage.wrap(), evidence.wrap()].spacing(4);
        if self.manage.selecting {
            head = head.push(self.batch_actions());
        }
        if let Page::Folder(path) = &self.ui.page {
            head = head.push(
                row![
                    self.hint(path.display().to_string()),
                    action("从列表移除", Msg::Forget(path.clone()))
                ]
                .wrap(),
            );
        }
        if let Page::Project(_) = &self.ui.page
            && let Some(p) = self.w.project()
        {
            head = head.push(
                row![
                    text(&p.name).size(18),
                    action("从本机挑选", Msg::Go(Page::Library)),
                    btn(
                        if self.restored && self.w.active.contains(&p.id) {
                            "停用项目"
                        } else {
                            "启用项目"
                        },
                        Msg::EnableProject(p.id.clone()),
                        self.restored && self.w.active.contains(&p.id)
                    )
                ]
                .align_y(Alignment::Center)
                .spacing(5)
                .wrap(),
            );
        }
        let mut list = column![].width(Fill);
        let cols = self.cols();
        let h = self.ui.mode.height();
        let range = self.range();
        if self.rows.is_empty() {
            list = list.push(
                container(self.hint(if self.scanning || self.checking {
                    "正在检查字库…"
                } else if matches!(self.ui.page, Page::Project(_)) {
                    "到本机字库选择字体，在右侧加入当前项目。"
                } else {
                    "暂无符合条件的字体。可调整筛选，或拖入文件与目录。"
                }))
                .padding(32),
            );
        }
        list = list.push(space().height(range.start as f32 * h));
        for line in range.clone() {
            let mut cells = row![].width(Fill).spacing(6);
            for c in 0..cols {
                cells = if let Some(r) = self.rows.get(line * cols + c) {
                    cells.push(self.card(r))
                } else {
                    cells.push(space().width(Fill))
                };
            }
            list = list.push(cells.height(h));
        }
        list = list.push(
            space().height(self.rows.len().div_ceil(cols).saturating_sub(range.end) as f32 * h),
        );
        column![
            container(head).padding([8, 14]),
            container(
                scrollable(list)
                    .id("library")
                    .on_scroll(|vp| Msg::Scroll(vp.absolute_offset().y, vp.bounds().height))
                    .height(Fill)
            )
            .padding([0, 12])
            .width(Fill)
            .height(Fill)
        ]
        .height(Fill)
        .into()
    }
    fn card(&self, r: &Row) -> El<'_> {
        let f = &self.lib.faces[&r.id];
        let id = f.id.clone();
        let selected = self.ui.filters.selection.as_ref() == Some(&id);
        let item = self.instance(&id).unwrap();
        let compare = self.w.compare.iter().any(|i| i.same(&item));
        let mut header = row![].align_y(Alignment::Center).spacing(3);
        if self.manage.selecting {
            header = header.push(tag(
                if self.manage.selected.contains(&f.sha256) {
                    "已选"
                } else {
                    "选择"
                },
                Msg::Manage(crate::manage::Action::Mark(f.sha256.clone())),
                self.manage.selected.contains(&f.sha256),
            ));
        }
        if let Some(ev) = self.evidence.get(&id) {
            header = header.push(self.hint(ev.grade().to_string()));
        }
        if r.children > 1 {
            header = header.push(tag(
                format!("{} 款", r.children),
                Msg::Expand(f.family.to_lowercase()),
                self.ui.expanded.as_ref() == Some(&f.family.to_lowercase()),
            ));
        }
        let label = if r.indent {
            format!("    {}  {}", f.subfamily, f.version)
        } else {
            format!("{}   {}", f.family, f.subfamily)
        };
        header = header.push(
            mouse_area(container(text(label).size(14).height(22)).width(Fill))
                .on_press(Msg::Drag(Drag::Font(id.clone())))
                .on_release(Msg::Select(id.clone()))
                .interaction(iced::mouse::Interaction::Pointer),
        );
        if self.evidence.get(&id).is_some_and(|v| v.conflict) {
            header = header.push(text("冲突").color(ALERT).size(12));
        }
        if self.active.loaded.contains(&f.sha256) {
            header = header.push(text("已启用").color(GREEN).size(12));
        }
        header = header
            .push(icon(
                "favorite",
                Msg::Favorite(id.clone()),
                self.w.favorites.contains(&id),
            ))
            .push(icon("compare", Msg::Compare(id.clone()), compare));
        let mut content = column![header];
        if self.ui.mode != View::Compact {
            let h = if self.ui.mode == View::Grid { 95. } else { 78. };
            content = content
                .push(
                    mouse_area(
                        container(self.picture(&id))
                            .width(Fill)
                            .height(h)
                            .clip(true),
                    )
                    .on_press(Msg::Drag(Drag::Font(id.clone())))
                    .on_release(Msg::Select(id.clone()))
                    .interaction(iced::mouse::Interaction::Pointer),
                )
                .push(container(self.coverage_label(&id)).height(20).clip(true));
        }
        container(
            container(content)
                .width(Fill)
                .height(Fill)
                .padding([6, 10])
                .style(move |t| {
                    let mut s = theme::sheet(t);
                    if selected {
                        s.border = iced::Border {
                            color: GREEN,
                            width: 1.5,
                            radius: 4.into(),
                        };
                    }
                    s
                }),
        )
        .padding([3, 0])
        .width(Fill)
        .height(Fill)
        .into()
    }
    pub fn coverage_label(&self, id: &str) -> El<'_> {
        match self.coverage.get(id) {
            Some(Ok(c)) if c.is_complete() => text("全文完整").color(GREEN).size(12).into(),
            Some(Ok(c)) => text(c.summary()).color(ALERT).size(12).into(),
            Some(Err(e)) => text(format!("检查失败 · {e}")).color(ALERT).size(12).into(),
            None => self.hint("未检查"),
        }
    }
    pub fn picture(&self, id: &str) -> El<'_> {
        match self.cache.get(id) {
            Some(pic) => match &pic.image {
                Ok(handle) => {
                    let mut col = column![image(handle.clone()).width(Fill)];
                    if !pic.note.is_empty() {
                        col = col.push(self.hint(&pic.note));
                    }
                    col.into()
                }
                Err(e) => self.hint(format!("预览不可用 · {e}")),
            },
            None => self.hint("正在生成预览…"),
        }
    }
    fn candidates(&self) -> El<'_> {
        let mut bar = row![btn(
            format!("对比  {}", self.w.compare.len()),
            Msg::Go(Page::Compare),
            true
        )]
        .spacing(8)
        .align_y(Alignment::Center);
        for (i, s) in self
            .w
            .compare
            .iter()
            .take((self.center_width() / 180.).floor() as usize)
            .enumerate()
        {
            let label = s.label.chars().take(10).collect::<String>();
            bar = bar
                .push(
                    mouse_area(container(text(label).size(12)).padding(6))
                        .on_press(Msg::Drag(Drag::Candidate(i)))
                        .on_release(Msg::DropCompare(i))
                        .interaction(iced::mouse::Interaction::Grab),
                )
                .push(icon("close", Msg::RemoveCompare(i), false));
        }
        container(bar)
            .padding([6, 14])
            .width(Fill)
            .style(theme::panel)
            .into()
    }
    fn comparison(&self) -> El<'_> {
        let mut cards = column![].width(Fill);
        let cols = self.compare_cols();
        let count = self.w.compare.len().div_ceil(cols);
        let start = ((self.compare_pos / 300.) as usize)
            .saturating_sub(1)
            .min(count);
        let end = (start + 8).min(count);
        if self.w.compare.is_empty() {
            cards = cards.push(
                container(self.hint("点击卡片右侧的双栏图标，将不同字面和版本加入对比。"))
                    .padding(20),
            );
        }
        cards = cards.push(space().height(start as f32 * 300.));
        for line in start..end {
            let mut line_view = row![].spacing(8);
            for j in 0..cols {
                let i = line * cols + j;
                if let Some(item) = self.w.compare.get(i) {
                    let title = mouse_area(
                        container(
                            text(format!("{}  ·  {}", i + 1, item.label))
                                .height(22)
                                .size(14),
                        )
                        .width(Fill),
                    )
                    .on_press(Msg::Drag(Drag::Candidate(i)))
                    .on_release(Msg::DropCompare(i))
                    .interaction(iced::mouse::Interaction::Grab);
                    let controls = row![
                        action("编辑", Msg::EditInstance(i)),
                        tag("应用当前轴值", Msg::ApplyInstance(i), false),
                        icon("close", Msg::RemoveCompare(i), false)
                    ]
                    .spacing(4)
                    .wrap();
                    let label = if self.lib.faces.contains_key(&item.id) {
                        item.axis_summary()
                    } else {
                        "原件缺失".into()
                    };
                    let card = column![
                        title,
                        self.hint(label),
                        container(self.picture(&format!("compare{i}")))
                            .height(192)
                            .clip(true),
                        controls
                    ]
                    .spacing(3);
                    line_view = line_view.push(
                        container(
                            container(card)
                                .style(theme::sheet)
                                .padding(10)
                                .height(Fill)
                                .width(Fill),
                        )
                        .padding(4)
                        .height(Fill)
                        .width(Fill),
                    );
                } else {
                    line_view = line_view.push(space().width(Fill));
                }
            }
            cards = cards.push(line_view.height(300));
        }
        cards = cards.push(space().height((count - end) as f32 * 300.));
        scrollable(cards)
            .height(Fill)
            .on_scroll(|v| Msg::CompareScroll(v.absolute_offset().y))
            .into()
    }
}
