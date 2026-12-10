//! Iced 0.14 UI views and widget builders for FontManager 2.0.

use crate::{
    CoverageFilter, DiscoverInstallFilter, FontManagerApp, LicenseFilter, Message, NavTab,
    PendingDanger, theme,
};
use fm_core::{AttestationKind, FontOrigin, InstallRelation, VerifyStatus, build_lookup_url};
use fm_platform::InstallScope;
use iced::{
    Alignment, Element, Length,
    widget::{button, column, container, image, row, rule, scrollable, slider, text, text_input},
};

impl FontManagerApp {
    pub(crate) fn view(&self) -> Element<'_, Message> {
        let dark = self.dark;
        let p = theme::palette(dark);

        let rescan_btn = if self.scanning {
            button(text("扫描中…").size(13))
                .padding([8, 12])
                .width(Length::Fill)
                .style(theme::secondary_button_style(dark))
        } else {
            button(text("重新扫描").size(13))
                .on_press(Message::Rescan)
                .padding([8, 12])
                .width(Length::Fill)
                .style(theme::secondary_button_style(dark))
        };

        let sidebar = container(
            column![
                row![
                    text("字集").size(22).color(p.text),
                    theme::pill("v2.0", theme::BadgeTone::Accent, dark),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
                text("原生字体工作空间").size(12).color(p.muted),
                rule::horizontal(1),
                nav_btn(
                    "本机字体",
                    Some(self.fonts.len()),
                    NavTab::Local,
                    self.tab,
                    dark
                ),
                nav_btn(
                    "发现字库",
                    Some(self.catalog.snapshot.families.len()),
                    NavTab::Discover,
                    self.tab,
                    dark
                ),
                nav_btn(
                    "激活集",
                    Some(self.collections.len()),
                    NavTab::Collections,
                    self.tab,
                    dark
                ),
                nav_btn(
                    "我的收藏",
                    Some(self.favorites.len()),
                    NavTab::Favorites,
                    self.tab,
                    dark
                ),
                nav_btn("操作记录", None, NavTab::History, self.tab, dark),
                nav_btn("设置与同步", None, NavTab::Settings, self.tab, dark),
                container(text("")).height(Length::Fill),
                rule::horizontal(1),
                button(text("+ 添加外部目录").size(13))
                    .on_press(Message::AddFolder)
                    .padding([8, 12])
                    .width(Length::Fill)
                    .style(theme::primary_button_style(dark)),
                rescan_btn,
                button(if dark {
                    "切换浅色主题"
                } else {
                    "切换深色主题"
                })
                .on_press(Message::ToggleDark)
                .padding([8, 12])
                .width(Length::Fill)
                .style(theme::secondary_button_style(dark)),
            ]
            .spacing(8)
            .padding(14),
        )
        .width(216)
        .height(Length::Fill)
        .style(theme::sidebar_style(dark));

        let mut main_col = column![].width(Length::Fill).height(Length::Fill);

        // Context-aware top bar: only show controls relevant to the active tab
        match self.tab {
            NavTab::Local | NavTab::Favorites => {
                let top_bar = container(
                    row![
                        text_input("搜索字体家族、样式或厂商…", &self.search)
                            .on_input(Message::SearchChanged)
                            .padding([8, 12])
                            .width(Length::FillPortion(2))
                            .style(theme::input_style(dark)),
                        text_input("输入实时试字文案…", &self.sample)
                            .on_input(Message::SampleChanged)
                            .padding([8, 12])
                            .width(Length::FillPortion(3))
                            .style(theme::input_style(dark)),
                        row![
                            text(format!("{}px", self.font_size as u32))
                                .size(12)
                                .color(p.muted)
                                .width(36),
                            slider(16.0..=72.0, self.font_size, Message::FontSizeChanged)
                                .width(110),
                        ]
                        .spacing(6)
                        .align_y(Alignment::Center),
                    ]
                    .spacing(12)
                    .align_y(Alignment::Center)
                    .padding([10, 16]),
                )
                .width(Length::Fill)
                .style(theme::topbar_style(dark));
                main_col = main_col.push(top_bar);
            }
            NavTab::Discover => {
                let top_bar = container(
                    row![
                        text_input("搜索发现字库（支持中英文名或厂商）…", &self.search)
                            .on_input(Message::SearchChanged)
                            .padding([8, 12])
                            .width(Length::Fill)
                            .style(theme::input_style(dark)),
                    ]
                    .align_y(Alignment::Center)
                    .padding([10, 16]),
                )
                .width(Length::Fill)
                .style(theme::topbar_style(dark));
                main_col = main_col.push(top_bar);
            }
            NavTab::Collections | NavTab::History | NavTab::Settings => {}
        }

        // Non-blocking inline confirmation banner for destructive / overwrite actions
        if let Some(danger) = &self.pending_danger {
            let (prompt, confirm_label) = match danger {
                PendingDanger::Uninstall { font_name, .. } => (
                    format!("确认卸载「{font_name}」？系统将自动备份，可随时一键恢复。"),
                    "确认卸载",
                ),
                PendingDanger::BatchUninstall { count } => (
                    format!(
                        "确认批量卸载已选的 {count} 个字体？均会自动备份，可在操作记录中恢复。"
                    ),
                    "确认批量卸载",
                ),
                PendingDanger::Repair { font_name, .. } => (
                    format!("确认用官方原版替换「{font_name}」？旧版文件将自动备份。"),
                    "确认替换",
                ),
            };
            let confirm_bar = container(
                row![
                    text(prompt).size(13).color(p.danger).width(Length::Fill),
                    button(text(confirm_label).size(12))
                        .padding([6, 12])
                        .style(theme::danger_button_style(dark))
                        .on_press(Message::ConfirmDanger),
                    button(text("取消").size(12))
                        .padding([6, 12])
                        .style(theme::secondary_button_style(dark))
                        .on_press(Message::CancelDanger),
                ]
                .spacing(8)
                .align_y(Alignment::Center)
                .padding([8, 16]),
            )
            .width(Length::Fill)
            .style(theme::recessed_style(dark));
            main_col = main_col.push(confirm_bar);
        }

        // Non-blocking feedback toast with one-click Undo / Restore
        if let Some(toast) = &self.toast {
            let mut toast_row = row![
                text(&toast.message)
                    .size(12)
                    .color(p.text)
                    .width(Length::Fill)
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .padding([7, 16]);
            if let (Some(label), Some(action)) = (&toast.undo_label, &toast.undo) {
                toast_row = toast_row.push(
                    button(text(label.clone()).size(12))
                        .padding([4, 10])
                        .style(theme::primary_button_style(dark))
                        .on_press(Message::RunUndo(action.clone())),
                );
            }
            toast_row = toast_row.push(
                button(text("×").size(12))
                    .padding([3, 8])
                    .style(theme::secondary_button_style(dark))
                    .on_press(Message::DismissToast),
            );
            main_col = main_col.push(
                container(toast_row)
                    .width(Length::Fill)
                    .style(theme::recessed_style(dark)),
            );
        }

        let body: Element<'_, Message> = match self.tab {
            NavTab::Local | NavTab::Favorites => self.view_local_workspace(),
            NavTab::Discover => self.view_discover(),
            NavTab::Collections => self.view_collections(),
            NavTab::History => self.view_history(),
            NavTab::Settings => self.view_settings(),
        };

        let status_bar = container(
            row![
                text(&self.status_line).size(12).color(p.text),
                container(text("")).width(Length::Fill),
                text(format!("共 {} 款字体", self.fonts.len()))
                    .size(11)
                    .color(p.muted),
            ]
            .spacing(10)
            .align_y(Alignment::Center)
            .padding([6, 16]),
        )
        .width(Length::Fill)
        .style(theme::topbar_style(dark));

        main_col = main_col.push(body).push(status_bar);

        container(row![sidebar, main_col])
            .width(Length::Fill)
            .height(Length::Fill)
            .style(theme::canvas_style(dark))
            .into()
    }

    fn view_local_workspace(&self) -> Element<'_, Message> {
        let dark = self.dark;
        let p = theme::palette(dark);

        let license_row = row![
            filter_btn("全部", LicenseFilter::All, self.license_filter, dark),
            filter_btn(
                "免费商用/已授权",
                LicenseFilter::CommercialOk,
                self.license_filter,
                dark
            ),
            filter_btn(
                "已核实/人工",
                LicenseFilter::VerifiedOnly,
                self.license_filter,
                dark
            ),
            filter_btn(
                "系统/商业",
                LicenseFilter::CommercialSystem,
                self.license_filter,
                dark
            ),
            filter_btn(
                "待核实",
                LicenseFilter::UnknownOnly,
                self.license_filter,
                dark
            ),
        ]
        .spacing(6)
        .wrap();

        let coverage_row = row![
            cov_btn("全部字形", CoverageFilter::All, self.coverage_filter, dark),
            cov_btn(
                "试字完整",
                CoverageFilter::Complete,
                self.coverage_filter,
                dark
            ),
            cov_btn(
                "缺汉字",
                CoverageFilter::MissingCjk,
                self.coverage_filter,
                dark
            ),
            button(
                text(if self.selection_mode {
                    "退出多选"
                } else {
                    "多选"
                })
                .size(11)
            )
            .padding([4, 10])
            .style(theme::chip_button_style(self.selection_mode, dark))
            .on_press(Message::ToggleSelectionMode),
        ]
        .spacing(6)
        .wrap();

        let mut header_col = column![license_row, coverage_row].spacing(6);

        if self.selection_mode {
            let n = self.checked_fonts.len();
            let mut batch_row = row![
                theme::pill(format!("已选 {n} 项"), theme::BadgeTone::Accent, dark),
                button(text("全选当前").size(11))
                    .padding([4, 9])
                    .style(theme::secondary_button_style(dark))
                    .on_press(Message::SelectAllVisible),
            ]
            .spacing(6);
            if n > 0 {
                batch_row = batch_row
                    .push(
                        button(text("批量激活").size(11))
                            .padding([4, 9])
                            .style(theme::primary_button_style(dark))
                            .on_press(Message::BatchActivate(true)),
                    )
                    .push(
                        button(text("批量停用").size(11))
                            .padding([4, 9])
                            .style(theme::secondary_button_style(dark))
                            .on_press(Message::BatchActivate(false)),
                    )
                    .push(
                        button(text("批量用户安装").size(11))
                            .padding([4, 9])
                            .style(theme::secondary_button_style(dark))
                            .on_press(Message::BatchInstallUser),
                    )
                    .push(
                        button(text("批量卸载").size(11))
                            .padding([4, 9])
                            .style(theme::danger_button_style(dark))
                            .on_press(Message::RequestDanger(PendingDanger::BatchUninstall {
                                count: n,
                            })),
                    )
                    .push(
                        button(text("清空").size(11))
                            .padding([4, 9])
                            .style(theme::secondary_button_style(dark))
                            .on_press(Message::ClearSelection),
                    );
            }
            let batch_bar = container(batch_row.wrap())
                .padding(8)
                .width(Length::Fill)
                .style(theme::recessed_style(dark));
            header_col = header_col.push(batch_bar);
        }

        let filters = container(header_col).padding([10, 14]);

        let filtered = self.filtered_fonts();
        let total_filtered = filtered.len();
        let mut list_col = column![].spacing(10).padding([4, 14]);

        if self.scanning && self.fonts.is_empty() {
            list_col = list_col.push(
                container(
                    column![
                        text("正在首次扫描本机字体…").size(15).color(p.text),
                        text("后台线程正在读取系统与用户字体并计算 SHA-256，完成后自动展示列表。")
                            .size(12)
                            .color(p.muted),
                    ]
                    .spacing(6),
                )
                .width(Length::Fill)
                .padding(16)
                .style(theme::card_style(dark)),
            );
        }

        for face in filtered.into_iter().take(self.visible_limit) {
            let v = self.verify_face(face);
            let is_sel = self.selected_font_id.as_deref() == Some(face.id.as_str());
            let is_checked = self.checked_fonts.contains(&face.id);

            let mut badges = row![theme::pill(
                face.origin.label(),
                theme::BadgeTone::Neutral,
                dark
            )]
            .spacing(5)
            .align_y(Alignment::Center);

            if face.activated {
                badges = badges.push(theme::pill("已激活", theme::BadgeTone::Success, dark));
            }
            if face.is_variable {
                badges = badges.push(theme::pill("可变", theme::BadgeTone::Accent, dark));
            }
            let lic_tone = status_badge_tone(v.status);
            badges = badges.push(theme::pill(v.status.label(), lic_tone, dark));

            let mut header = row![].spacing(6).align_y(Alignment::Center);
            if self.selection_mode {
                header = header.push(
                    button(text(if is_checked { "☑" } else { "☐" }).size(14))
                        .padding([2, 6])
                        .style(theme::chip_button_style(is_checked, dark))
                        .on_press(Message::ToggleCheckFont(face.id.clone())),
                );
            }
            header = header
                .push(text(&face.family).size(15).color(p.text))
                .push(text(&face.subfamily).size(12).color(p.muted))
                .push(container(text("")).width(Length::Fill))
                .push(text(&face.format).size(11).color(p.muted));

            let mut card_col = column![header, badges.wrap()].spacing(6);

            if let Some((handle, coverage)) = self.thumb_cache.get(&face.id) {
                let thumb_frame = container(image(handle.clone()).width(Length::Fill))
                    .padding(4)
                    .style(theme::recessed_style(dark));
                card_col = card_col.push(thumb_frame);
                let cov_badge = if coverage.is_complete() {
                    theme::pill("试字完整 ✓", theme::BadgeTone::Success, dark)
                } else {
                    theme::pill(coverage.summary(), theme::BadgeTone::Warning, dark)
                };
                card_col = card_col.push(
                    row![
                        cov_badge,
                        container(text("")).width(Length::Fill),
                        text(format!("{} 字形", face.glyph_count))
                            .size(11)
                            .color(p.muted),
                    ]
                    .align_y(Alignment::Center),
                );
            } else if let Some(err) = self.thumb_errors.get(&face.id) {
                card_col =
                    card_col.push(text(format!("预览不可用：{err}")).size(11).color(p.danger));
            } else {
                card_col =
                    card_col.push(text("正在后台渲染真实字形缩略图…").size(11).color(p.muted));
            }

            let item = button(card_col)
                .width(Length::Fill)
                .padding(12)
                .style(theme::font_card_style(is_sel, dark))
                .on_press(Message::SelectFont(face.id.clone()));
            list_col = list_col.push(item);
        }

        if total_filtered > self.visible_limit {
            list_col = list_col.push(
                button(
                    text(format!(
                        "加载更多字体（已显示 {}/{}）",
                        self.visible_limit, total_filtered
                    ))
                    .size(12),
                )
                .width(Length::Fill)
                .padding([10, 14])
                .style(theme::secondary_button_style(dark))
                .on_press(Message::LoadMoreFonts),
            );
        }

        let list_pane = column![filters, scrollable(list_col).height(Length::Fill)]
            .width(Length::FillPortion(5));

        let detail_pane = container(self.view_detail_inspector())
            .width(Length::FillPortion(6))
            .height(Length::Fill)
            .padding([12, 16]);

        row![list_pane, detail_pane]
            .height(Length::Fill)
            .width(Length::Fill)
            .into()
    }

    fn view_detail_inspector(&self) -> Element<'_, Message> {
        let dark = self.dark;
        let p = theme::palette(dark);

        let Some(id) = self.selected_font_id.as_deref() else {
            let msg = if self.scanning {
                "正在首次扫描本机字体，完成后自动加载详情与实时预览…"
            } else {
                "请在左侧选择一款字体查看实时预览与授权依据"
            };
            return container(
                container(text(msg).size(14).color(p.muted))
                    .padding(24)
                    .style(theme::card_style(dark)),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .center_y(Length::Fill)
            .into();
        };
        let Some(face) = self.fonts.iter().find(|f| f.id == id) else {
            return text("未找到选中字体").color(p.muted).into();
        };
        let v = self.verify_face(face);
        let cache_key = self.detail_cache_key(&face.id);

        // 1. Hero header & primary action bar card
        let mut meta_pills = row![
            theme::pill(face.origin.label(), theme::BadgeTone::Neutral, dark),
            theme::pill(&face.format, theme::BadgeTone::Neutral, dark),
            theme::pill(
                format!("{} 字形", face.glyph_count),
                theme::BadgeTone::Neutral,
                dark
            ),
        ]
        .spacing(6);
        if face.is_variable {
            meta_pills = meta_pills.push(theme::pill("可变字体", theme::BadgeTone::Accent, dark));
        }
        if face.activated {
            meta_pills =
                meta_pills.push(theme::pill("临时激活中", theme::BadgeTone::Success, dark));
        }

        let activate_btn = if face.activated {
            button(text("停用临时激活").size(13))
                .padding([8, 14])
                .style(theme::danger_button_style(dark))
                .on_press(Message::ToggleActivateFont(face.id.clone()))
        } else {
            button(text("临时激活（免安装）").size(13))
                .padding([8, 14])
                .style(theme::primary_button_style(dark))
                .on_press(Message::ToggleActivateFont(face.id.clone()))
        };

        let mut action_row = row![
            activate_btn,
            button(
                text(if self.favorites.contains(&face.id) {
                    "★ 已收藏"
                } else {
                    "☆ 收藏"
                })
                .size(13)
            )
            .padding([8, 14])
            .style(theme::secondary_button_style(dark))
            .on_press(Message::ToggleFavorite(face.id.clone())),
        ]
        .spacing(8);

        if matches!(face.origin, FontOrigin::Folder | FontOrigin::Downloaded) {
            action_row = action_row
                .push(
                    button(text("安装到当前用户").size(13))
                        .padding([8, 14])
                        .style(theme::secondary_button_style(dark))
                        .on_press(Message::InstallFont(face.id.clone(), InstallScope::User)),
                )
                .push(
                    button(text("全局安装 (UAC)").size(13))
                        .padding([8, 14])
                        .style(theme::secondary_button_style(dark))
                        .on_press(Message::InstallFont(face.id.clone(), InstallScope::Global)),
                );
        } else if face.origin == FontOrigin::UserInstalled {
            if v.can_on_demand_verify {
                action_row = action_row.push(
                    button(text("官方原版覆盖修复").size(13))
                        .padding([8, 14])
                        .style(theme::primary_button_style(dark))
                        .on_press(Message::RequestDanger(PendingDanger::Repair {
                            font_id: face.id.clone(),
                            font_name: face.full_name.clone(),
                        })),
                );
            }
            action_row = action_row.push(
                button(text("卸载（自动备份）").size(13))
                    .padding([8, 14])
                    .style(theme::danger_button_style(dark))
                    .on_press(Message::RequestDanger(PendingDanger::Uninstall {
                        font_id: face.id.clone(),
                        font_name: face.full_name.clone(),
                        scope: InstallScope::User,
                    })),
            );
        } else if face.origin == FontOrigin::SystemInstalled {
            if v.can_on_demand_verify {
                action_row = action_row.push(
                    button(text("官方原版覆盖修复").size(13))
                        .padding([8, 14])
                        .style(theme::primary_button_style(dark))
                        .on_press(Message::RequestDanger(PendingDanger::Repair {
                            font_id: face.id.clone(),
                            font_name: face.full_name.clone(),
                        })),
                );
            }
            action_row = action_row.push(
                button(text("全局卸载 (需管理员)").size(13))
                    .padding([8, 14])
                    .style(theme::danger_button_style(dark))
                    .on_press(Message::RequestDanger(PendingDanger::Uninstall {
                        font_id: face.id.clone(),
                        font_name: face.full_name.clone(),
                        scope: InstallScope::Global,
                    })),
            );
        }

        let hero_card = container(
            column![
                text(&face.full_name).size(24).color(p.text),
                text(format!("家族: {} · 样式: {}", face.family, face.subfamily))
                    .size(13)
                    .color(p.muted),
                meta_pills.wrap(),
                action_row.wrap(),
            ]
            .spacing(10),
        )
        .width(Length::Fill)
        .padding(16)
        .style(theme::card_style(dark));

        // 2. Specimen preview & variable font axes card
        let mut specimen_col = column![
            row![
                text("字形预览").size(14).color(p.text),
                container(text("")).width(Length::Fill),
            ]
            .align_y(Alignment::Center),
        ]
        .spacing(10);

        if let Some((handle, coverage)) = self.detail_cache.get(&cache_key) {
            specimen_col = specimen_col
                .push(
                    container(image(handle.clone()).width(Length::Fill))
                        .padding(6)
                        .style(theme::recessed_style(dark)),
                )
                .push(
                    row![if coverage.is_complete() {
                        theme::pill(coverage.summary(), theme::BadgeTone::Success, dark)
                    } else {
                        theme::pill(coverage.summary(), theme::BadgeTone::Warning, dark)
                    },]
                    .spacing(6),
                );
        } else {
            specimen_col = specimen_col.push(
                container(
                    text("正在后台线程渲染真实文件预览…")
                        .size(13)
                        .color(p.muted),
                )
                .padding(24)
                .width(Length::Fill)
                .style(theme::recessed_style(dark)),
            );
        }

        if !self.selected_axes.is_empty() {
            let mut axes_col = column![
                row![
                    text("可变字体轴实时调节").size(13).color(p.text),
                    container(text("")).width(Length::Fill),
                    button(text("重置默认").size(11))
                        .padding([4, 10])
                        .style(theme::secondary_button_style(dark))
                        .on_press(Message::ResetAxes),
                ]
                .align_y(Alignment::Center),
            ]
            .spacing(8);
            for axis in &self.selected_axes {
                let current = self
                    .axis_values
                    .get(&axis.tag)
                    .copied()
                    .unwrap_or(axis.default);
                let tag = axis.tag;
                axes_col = axes_col.push(
                    row![
                        text(format!("{}: {:.0}", axis.label, current))
                            .size(12)
                            .color(p.muted)
                            .width(136),
                        slider(axis.min..=axis.max, current, move |v| {
                            Message::AxisChanged(tag, v)
                        })
                        .width(Length::Fill),
                    ]
                    .spacing(10)
                    .align_y(Alignment::Center),
                );
            }
            specimen_col = specimen_col.push(
                container(axes_col)
                    .padding(12)
                    .width(Length::Fill)
                    .style(theme::recessed_style(dark)),
            );
        }

        let specimen_card = container(specimen_col)
            .width(Length::Fill)
            .padding(16)
            .style(theme::card_style(dark));

        // 3. License & 4-Layer Provenance / Attestation card (progressive disclosure)
        let lic_tone = status_badge_tone(v.status);
        let mut license_col = column![
            row![
                text("授权状态").size(14).color(p.text),
                container(text("")).width(Length::Fill),
                theme::pill(v.status.label(), lic_tone, dark),
                theme::pill(v.license_kind.label(), theme::BadgeTone::Neutral, dark),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
            text(v.summary).size(13).color(p.text),
        ]
        .spacing(8);

        // Layer 3 & Layer 4 follow-up verification action bar
        let mut verify_actions = row![].spacing(8).align_y(Alignment::Center);
        if v.can_on_demand_verify {
            let btn = if self.verifying_on_demand {
                button(text("正在核验官方原件…").size(12))
                    .padding([7, 12])
                    .style(theme::secondary_button_style(dark))
            } else {
                button(text("联网核验原版").size(12))
                    .padding([7, 12])
                    .style(theme::primary_button_style(dark))
                    .on_press(Message::VerifyOnDemand(face.id.clone()))
            };
            verify_actions = verify_actions.push(btn);
        }
        if let Some(url) = v.source_url {
            verify_actions = verify_actions.push(
                button(text("官方来源 ↗").size(12))
                    .padding([7, 12])
                    .style(theme::secondary_button_style(dark))
                    .on_press(Message::OpenUrl(url)),
            );
        }
        if let Some(lurl) = v.license_url
            && lurl.starts_with("http")
        {
            verify_actions = verify_actions.push(
                button(text("许可协议 ↗").size(12))
                    .padding([7, 12])
                    .style(theme::secondary_button_style(dark))
                    .on_press(Message::OpenUrl(lurl)),
            );
        }
        if matches!(
            v.status,
            VerifyStatus::Unknown | VerifyStatus::CommercialSystem | VerifyStatus::EmbeddedOpenHint
        ) {
            verify_actions = verify_actions.push(
                button(text("搜索官方授权 ↗").size(12))
                    .padding([7, 12])
                    .style(theme::secondary_button_style(dark))
                    .on_press(Message::OpenUrl(build_lookup_url(face))),
            );
        }
        verify_actions = verify_actions
            .push(
                button(
                    text(if self.show_attestation_editor {
                        "收起授权登记"
                    } else {
                        "登记我的授权"
                    })
                    .size(12),
                )
                .padding([7, 12])
                .style(theme::secondary_button_style(dark))
                .on_press(Message::ToggleAttestationEditor),
            )
            .push(
                button(
                    text(if self.show_tech_details {
                        "收起文件详情"
                    } else {
                        "文件详情"
                    })
                    .size(12),
                )
                .padding([7, 12])
                .style(theme::secondary_button_style(dark))
                .on_press(Message::ToggleTechDetails),
            );
        license_col = license_col.push(verify_actions.wrap());

        // Show manual attestation panel only when user opens it
        if self.show_attestation_editor {
            let sha_key = face.sha256.clone();
            let has_attestation = self
                .attestations
                .contains_key(&sha_key.to_ascii_lowercase());
            let mut att_buttons = row![
                button(text("已购商用").size(11))
                    .padding([5, 10])
                    .style(theme::chip_button_style(false, dark))
                    .on_press(Message::SaveAttestation(
                        sha_key.clone(),
                        AttestationKind::PurchasedCommercial
                    )),
                button(text("客户授权").size(11))
                    .padding([5, 10])
                    .style(theme::chip_button_style(false, dark))
                    .on_press(Message::SaveAttestation(
                        sha_key.clone(),
                        AttestationKind::ClientAuthorized
                    )),
                button(text("免费商用").size(11))
                    .padding([5, 10])
                    .style(theme::chip_button_style(false, dark))
                    .on_press(Message::SaveAttestation(
                        sha_key.clone(),
                        AttestationKind::ManualFreeCommercial
                    )),
                button(text("仅个人学习").size(11))
                    .padding([5, 10])
                    .style(theme::chip_button_style(false, dark))
                    .on_press(Message::SaveAttestation(
                        sha_key.clone(),
                        AttestationKind::PersonalOnly
                    )),
            ]
            .spacing(6);
            if has_attestation {
                att_buttons = att_buttons.push(
                    button(text("清除登记").size(11))
                        .padding([5, 10])
                        .style(theme::danger_button_style(dark))
                        .on_press(Message::ClearAttestation(sha_key)),
                );
            }
            let att_panel = container(
                column![
                    text("登记我的授权记录（绑定当前文件，文件改动后自动失效）")
                        .size(12)
                        .color(p.muted),
                    text_input(
                        "备注（订单号 / 客户授权说明 / 官网核对日期）…",
                        &self.attestation_note
                    )
                    .on_input(Message::AttestationNoteChanged)
                    .padding([6, 10])
                    .style(theme::input_style(dark)),
                    att_buttons.wrap(),
                ]
                .spacing(8),
            )
            .padding(12)
            .width(Length::Fill)
            .style(theme::recessed_style(dark));
            license_col = license_col.push(att_panel);
        }

        // Progressive disclosure for file path, SHA-256, and raw embedded copyright/license text
        if self.show_tech_details {
            let mut tech_col = column![
                text(format!("路径：{}", face.path.display()))
                    .size(11)
                    .color(p.muted),
                text(format!("文件指纹 (SHA-256)：{}", face.sha256))
                    .size(11)
                    .color(p.muted),
            ]
            .spacing(4);
            if !face.copyright.is_empty() {
                tech_col = tech_col.push(
                    text(format!("内嵌版权：{}", face.copyright))
                        .size(11)
                        .color(p.text),
                );
            }
            if !face.license_text.is_empty() {
                let preview_lic: String = face.license_text.chars().take(240).collect();
                tech_col = tech_col.push(
                    text(format!("内嵌许可：{preview_lic}"))
                        .size(11)
                        .color(p.text),
                );
            }
            license_col = license_col.push(
                container(tech_col)
                    .padding(10)
                    .width(Length::Fill)
                    .style(theme::recessed_style(dark)),
            );
        }

        if !self.collections.is_empty() {
            let mut col_row = row![text("激活集:").size(12).color(p.muted)]
                .spacing(6)
                .align_y(Alignment::Center);
            for c in &self.collections {
                let is_member = self
                    .collection_members
                    .get(&c.name)
                    .is_some_and(|set| set.contains(&face.id));
                let label = if is_member {
                    format!("✓ {}", c.name)
                } else {
                    c.name.clone()
                };
                col_row = col_row.push(
                    button(text(label).size(12))
                        .padding([4, 10])
                        .style(theme::chip_button_style(is_member, dark))
                        .on_press(Message::ToggleFontInCollection(
                            c.name.clone(),
                            face.id.clone(),
                        )),
                );
            }
            license_col = license_col.push(rule::horizontal(1)).push(col_row.wrap());
        }

        let license_card = container(license_col)
            .width(Length::Fill)
            .padding(16)
            .style(theme::card_style(dark));

        scrollable(column![hero_card, specimen_card, license_card].spacing(12)).into()
    }

    fn view_discover(&self) -> Element<'_, Message> {
        let dark = self.dark;
        let p = theme::palette(dark);
        let matches = self.filtered_discover_families();
        let total_matches = matches.len();

        let filter_bar = row![
            discover_filter_btn(
                "全部",
                DiscoverInstallFilter::All,
                self.discover_install_filter,
                dark
            ),
            discover_filter_btn(
                "已安装",
                DiscoverInstallFilter::Installed,
                self.discover_install_filter,
                dark
            ),
            discover_filter_btn(
                "异版可覆盖修复",
                DiscoverInstallFilter::OtherVersion,
                self.discover_install_filter,
                dark
            ),
            discover_filter_btn(
                "未安装",
                DiscoverInstallFilter::NotInstalled,
                self.discover_install_filter,
                dark
            ),
            text("·").size(14).color(p.muted),
            button(text("仅中文字体").size(12))
                .padding([5, 11])
                .style(theme::chip_button_style(self.discover_cjk_only, dark))
                .on_press(Message::ToggleDiscoverCjkOnly),
            button(
                text(if self.selection_mode {
                    "退出多选"
                } else {
                    "多选"
                })
                .size(12)
            )
            .padding([5, 11])
            .style(theme::chip_button_style(self.selection_mode, dark))
            .on_press(Message::ToggleSelectionMode),
        ]
        .spacing(6)
        .wrap();

        let mut col = column![
            row![
                text("发现字库").size(22).color(p.text),
                theme::pill(
                    format!("共匹配 {total_matches} 个家族"),
                    theme::BadgeTone::Neutral,
                    dark
                ),
            ]
            .spacing(10)
            .align_y(Alignment::Center),
            text("覆盖 2,154 个官方开源与中文免费商用字体家族 · 支持直接下载安装、异版覆盖修复与批量操作")
                .size(13)
                .color(p.muted),
            filter_bar,
        ]
        .spacing(10)
        .padding(16);

        if self.selection_mode {
            let n = self.checked_discover.len();
            let mut batch_row = row![
                theme::pill(format!("已选 {n} 个家族"), theme::BadgeTone::Accent, dark),
                button(text("全选当前").size(11))
                    .padding([5, 10])
                    .style(theme::secondary_button_style(dark))
                    .on_press(Message::SelectAllDiscoverVisible),
            ]
            .spacing(8);
            if n > 0 {
                let any_not_installed = matches.iter().any(|(fam, rel)| {
                    self.checked_discover.contains(&fam.id) && *rel == InstallRelation::NotInstalled
                });
                let any_other_ver = matches.iter().any(|(fam, rel)| {
                    self.checked_discover.contains(&fam.id)
                        && *rel == InstallRelation::OtherVersionInstalled
                });
                if any_not_installed {
                    batch_row = batch_row.push(
                        button(text("批量下载并安装").size(11))
                            .padding([5, 10])
                            .style(theme::primary_button_style(dark))
                            .on_press(Message::BatchDiscoverInstall),
                    );
                }
                if any_other_ver {
                    batch_row = batch_row.push(
                        button(text("批量覆盖修复异版").size(11))
                            .padding([5, 10])
                            .style(theme::secondary_button_style(dark))
                            .on_press(Message::BatchDiscoverRepair),
                    );
                }
                batch_row = batch_row.push(
                    button(text("清空").size(11))
                        .padding([5, 10])
                        .style(theme::secondary_button_style(dark))
                        .on_press(Message::ClearDiscoverSelection),
                );
            }
            col = col.push(
                container(batch_row.wrap())
                    .padding(10)
                    .width(Length::Fill)
                    .style(theme::recessed_style(dark)),
            );
        }

        for (fam, rel) in matches.into_iter().take(self.discover_visible_limit) {
            let rel_tone = match rel {
                InstallRelation::ExactInstalled => theme::BadgeTone::Success,
                InstallRelation::OtherVersionInstalled => theme::BadgeTone::Warning,
                InstallRelation::NotInstalled => theme::BadgeTone::Neutral,
            };
            let has_direct_files = fam.license_kind != fm_core::LicenseKind::Unknown
                && fam.files.iter().any(|f| {
                    f.download_url
                        .starts_with("https://raw.githubusercontent.com/")
                });

            let mut right_actions = row![].spacing(8).align_y(Alignment::Center);
            if has_direct_files {
                match rel {
                    InstallRelation::NotInstalled => {
                        let btn = if self.busy_catalog_op {
                            button(text("处理中…").size(12))
                                .padding([7, 12])
                                .style(theme::secondary_button_style(dark))
                        } else {
                            button(text("下载并安装").size(12))
                                .padding([7, 12])
                                .style(theme::primary_button_style(dark))
                                .on_press(Message::DiscoverInstallFamily(fam.id.clone()))
                        };
                        right_actions = right_actions.push(btn);
                    }
                    InstallRelation::OtherVersionInstalled => {
                        let btn = if self.busy_catalog_op {
                            button(text("处理中…").size(12))
                                .padding([7, 12])
                                .style(theme::secondary_button_style(dark))
                        } else {
                            button(text("官方原版覆盖修复").size(12))
                                .padding([7, 12])
                                .style(theme::primary_button_style(dark))
                                .on_press(Message::DiscoverRepairFamily(fam.id.clone()))
                        };
                        right_actions = right_actions.push(btn);
                    }
                    InstallRelation::ExactInstalled => {
                        right_actions = right_actions.push(theme::pill(
                            "官方原版已装 ✓",
                            theme::BadgeTone::Success,
                            dark,
                        ));
                    }
                }
            } else if rel == InstallRelation::OtherVersionInstalled {
                right_actions = right_actions.push(theme::pill(
                    "无直链 · 请官网更新",
                    theme::BadgeTone::Info,
                    dark,
                ));
            }
            right_actions = right_actions.push(
                button(text("官方页面 ↗").size(12))
                    .padding([7, 12])
                    .style(theme::secondary_button_style(dark))
                    .on_press(Message::OpenUrl(fam.source_url.clone())),
            );

            let is_checked = self.checked_discover.contains(&fam.id);
            let mut title_row = row![].spacing(8).align_y(Alignment::Center);
            if self.selection_mode {
                title_row = title_row.push(
                    button(text(if is_checked { "☑" } else { "☐" }).size(14))
                        .padding([2, 6])
                        .style(theme::chip_button_style(is_checked, dark))
                        .on_press(Message::ToggleCheckDiscover(fam.id.clone())),
                );
            }
            title_row = title_row
                .push(text(&fam.name).size(15).color(p.text))
                .push(text(&fam.provider).size(12).color(p.muted))
                .push(theme::pill(
                    fam.license_kind.label(),
                    theme::BadgeTone::Accent,
                    dark,
                ))
                .push(theme::pill(rel.label(), rel_tone, dark));
            if fam.is_cjk {
                title_row = title_row.push(theme::pill("中文/CJK", theme::BadgeTone::Info, dark));
            }

            let card = container(
                row![
                    column![
                        title_row.wrap(),
                        text(&fam.license_summary).size(12).color(p.muted),
                    ]
                    .spacing(6)
                    .width(Length::Fill),
                    right_actions,
                ]
                .spacing(12)
                .align_y(Alignment::Center),
            )
            .width(Length::Fill)
            .padding(14)
            .style(theme::card_style(dark));
            col = col.push(card);
        }

        if total_matches > self.discover_visible_limit {
            col = col.push(
                button(
                    text(format!(
                        "加载更多家族（已显示 {}/{}）",
                        self.discover_visible_limit, total_matches
                    ))
                    .size(12),
                )
                .width(Length::Fill)
                .padding([10, 14])
                .style(theme::secondary_button_style(dark))
                .on_press(Message::LoadMoreDiscover),
            );
        }

        scrollable(col).height(Length::Fill).into()
    }

    fn view_collections(&self) -> Element<'_, Message> {
        let dark = self.dark;
        let p = theme::palette(dark);
        let mut col = column![
            text("激活集").size(22).color(p.text),
            text("按项目组织外部字体，一键动态激活给设计软件使用，用完即停、零系统目录污染。")
                .size(13)
                .color(p.muted),
            container(
                row![
                    text_input("输入新项目/激活集名称…", &self.new_collection_name)
                        .on_input(Message::NewCollectionNameChanged)
                        .padding([8, 12])
                        .width(300)
                        .style(theme::input_style(dark)),
                    button(text("新建激活集").size(13))
                        .padding([8, 14])
                        .style(theme::primary_button_style(dark))
                        .on_press(Message::CreateCollection),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
            )
            .width(Length::Fill)
            .padding(14)
            .style(theme::card_style(dark)),
        ]
        .spacing(12)
        .padding(16);

        for c in &self.collections {
            let toggle_btn = if c.active {
                button(text("一键停用").size(13))
                    .padding([8, 14])
                    .style(theme::danger_button_style(dark))
                    .on_press(Message::ToggleCollectionActive(c.name.clone()))
            } else {
                button(text("一键激活").size(13))
                    .padding([8, 14])
                    .style(theme::primary_button_style(dark))
                    .on_press(Message::ToggleCollectionActive(c.name.clone()))
            };
            let card = container(
                row![
                    column![
                        row![
                            text(&c.name).size(15).color(p.text),
                            theme::pill(
                                if c.active { "已激活" } else { "未激活" },
                                if c.active {
                                    theme::BadgeTone::Success
                                } else {
                                    theme::BadgeTone::Neutral
                                },
                                dark
                            ),
                        ]
                        .spacing(8)
                        .align_y(Alignment::Center),
                        text(format!("包含 {} 个字体面", c.member_count))
                            .size(12)
                            .color(p.muted),
                    ]
                    .spacing(4)
                    .width(Length::Fill),
                    toggle_btn,
                ]
                .spacing(12)
                .align_y(Alignment::Center),
            )
            .width(Length::Fill)
            .padding(14)
            .style(theme::card_style(dark));
            col = col.push(card);
        }
        scrollable(col).height(Length::Fill).into()
    }

    fn view_history(&self) -> Element<'_, Message> {
        let dark = self.dark;
        let p = theme::palette(dark);
        let mut col = column![
            text("操作记录").size(22).color(p.text),
            text("记录系统安装、卸载与原子替换事务（动态激活/停用不修改系统目录）。")
                .size(13)
                .color(p.muted),
        ]
        .spacing(10)
        .padding(16);

        if self.operations.is_empty() {
            col = col.push(
                container(text("暂无系统变更记录").size(13).color(p.muted))
                    .width(Length::Fill)
                    .padding(20)
                    .style(theme::card_style(dark)),
            );
        } else {
            for op in &self.operations {
                let can_restore = matches!(op.kind.as_str(), "uninstall" | "replace")
                    && op.backup_path.as_ref().is_some_and(|bp| bp.is_file())
                    && !op.path.is_file();
                let scope = if op.scope == "global" {
                    InstallScope::Global
                } else {
                    InstallScope::User
                };
                let mut top_row = row![
                    theme::pill(op.kind.clone(), theme::BadgeTone::Accent, dark),
                    theme::pill(op.scope.clone(), theme::BadgeTone::Neutral, dark),
                    theme::pill(op.status.clone(), theme::BadgeTone::Success, dark),
                    container(text("")).width(Length::Fill),
                    text(&op.created_at).size(11).color(p.muted),
                ]
                .spacing(6)
                .align_y(Alignment::Center);

                if can_restore && let Some(bp) = op.backup_path.clone() {
                    top_row = top_row.push(
                        button(text("从备份恢复").size(11))
                            .padding([4, 10])
                            .style(theme::primary_button_style(dark))
                            .on_press(Message::RestoreOperation {
                                backup_source: bp,
                                original_target: op.path.clone(),
                                scope,
                            }),
                    );
                }

                col = col.push(
                    container(
                        column![top_row, text(&op.message).size(13).color(p.text)].spacing(6),
                    )
                    .width(Length::Fill)
                    .padding(12)
                    .style(theme::card_style(dark)),
                );
            }
        }
        scrollable(col).height(Length::Fill).into()
    }

    fn view_settings(&self) -> Element<'_, Message> {
        let dark = self.dark;
        let p = theme::palette(dark);
        column![
            text("设置与静态索引快照同步").size(22).color(p.text),
            container(
                column![
                    text("本机数据与当前快照").size(15).color(p.text),
                    text(format!("数据目录：{}", self.paths.root.display()))
                        .size(13)
                        .color(p.muted),
                    text(format!(
                        "快照版本：{}（{} 个官方与精选家族 · {} 条预计算 SHA-256 指纹）",
                        self.catalog.snapshot.snapshot_id,
                        self.catalog.snapshot.families.len(),
                        self.catalog.verified_fingerprint_count()
                    ))
                    .size(13)
                    .color(p.muted),
                ]
                .spacing(8),
            )
            .width(Length::Fill)
            .padding(16)
            .style(theme::card_style(dark)),
            container(
                column![
                    text("在线同步最新静态快照").size(15).color(p.text),
                    text("支持直接拉取 HTTPS 托管的 .json 或 .json.gz 索引快照，无需升级客户端。")
                        .size(12)
                        .color(p.muted),
                    row![
                        text_input("https://.../catalog-v2.json.gz", &self.sync_url)
                            .on_input(Message::SyncUrlChanged)
                            .padding([8, 12])
                            .width(420)
                            .style(theme::input_style(dark)),
                        button(text("同步最新快照").size(13))
                            .padding([8, 14])
                            .style(theme::primary_button_style(dark))
                            .on_press(Message::SyncCatalogSnapshot),
                    ]
                    .spacing(10)
                    .align_y(Alignment::Center),
                ]
                .spacing(10),
            )
            .width(Length::Fill)
            .padding(16)
            .style(theme::card_style(dark)),
        ]
        .spacing(14)
        .padding(16)
        .into()
    }
}

fn status_badge_tone(status: VerifyStatus) -> theme::BadgeTone {
    match status {
        VerifyStatus::VerifiedOfficial => theme::BadgeTone::Success,
        VerifyStatus::UserAttested(k) if k.is_commercial_ok() => theme::BadgeTone::Success,
        VerifyStatus::UserAttested(_) => theme::BadgeTone::Warning,
        VerifyStatus::ReferenceMatch | VerifyStatus::EmbeddedOpenHint => theme::BadgeTone::Info,
        VerifyStatus::CommercialSystem => theme::BadgeTone::Warning,
        VerifyStatus::Unknown => theme::BadgeTone::Neutral,
    }
}

fn nav_btn<'a>(
    label: &'a str,
    count: Option<usize>,
    target: NavTab,
    current: NavTab,
    dark: bool,
) -> Element<'a, Message> {
    let active = target == current;
    let p = theme::palette(dark);
    let mut content = row![text(label).size(13)].align_y(Alignment::Center);
    if let Some(n) = count {
        content = content.push(container(text("")).width(Length::Fill)).push(
            text(n.to_string())
                .size(11)
                .color(if active { p.accent } else { p.muted }),
        );
    }
    button(content)
        .padding([8, 12])
        .style(theme::nav_button_style(active, dark))
        .on_press(Message::SwitchTab(target))
        .width(Length::Fill)
        .into()
}

fn filter_btn<'a>(
    label: &'a str,
    target: LicenseFilter,
    current: LicenseFilter,
    dark: bool,
) -> Element<'a, Message> {
    button(text(label).size(12))
        .padding([5, 11])
        .style(theme::chip_button_style(target == current, dark))
        .on_press(Message::LicenseFilterChanged(target))
        .into()
}

fn cov_btn<'a>(
    label: &'a str,
    target: CoverageFilter,
    current: CoverageFilter,
    dark: bool,
) -> Element<'a, Message> {
    button(text(label).size(12))
        .padding([5, 11])
        .style(theme::chip_button_style(target == current, dark))
        .on_press(Message::CoverageFilterChanged(target))
        .into()
}

fn discover_filter_btn<'a>(
    label: &'a str,
    target: DiscoverInstallFilter,
    current: DiscoverInstallFilter,
    dark: bool,
) -> Element<'a, Message> {
    button(text(label).size(12))
        .padding([5, 11])
        .style(theme::chip_button_style(target == current, dark))
        .on_press(Message::DiscoverInstallFilterChanged(target))
        .into()
}
