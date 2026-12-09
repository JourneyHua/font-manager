//! Theme-aware window chrome and one consistent set of vector action icons.
use super::*;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum ThemeMode {
    #[default]
    System,
    Light,
    Dark,
}

/// Keep the selected multicolor artwork intact; action SVGs are monochrome masks.
pub(super) fn app_icon(size: f32) -> Img {
    static IMAGE: std::sync::OnceLock<Arc<Image>> = std::sync::OnceLock::new();
    let image = IMAGE.get_or_init(|| {
        Arc::new(Image::from_bytes(
            ImageFormat::Svg,
            include_bytes!("../../resources/app-icon.svg").to_vec(),
        ))
    });
    img(image.clone()).size(px(size)).flex_shrink_0()
}

pub(super) fn icon(name: &str) -> Svg {
    let paths = match name {
        "check" => "<rect x='3' y='3' width='18' height='18' rx='4'/><path d='m7 12 3 3 7-7'/>",
        "square" => "<rect x='3' y='3' width='18' height='18' rx='4'/>",
        "close" => "<path d='m6 6 12 12M18 6 6 18'/>",
        "min" => "<path d='M5 12h14'/>",
        "max" => "<rect x='5' y='5' width='14' height='14' rx='1'/>",
        "trash" => "<path d='M4 7h16M9 7V4h6v3M6 7l1 13h10l1-13M10 11v5M14 11v5'/>",
        "download" => "<path d='M12 3v12m-5-5 5 5 5-5M5 16v5h14v-5'/>",
        "restore" => "<path d='M4 11a8 8 0 1 1 2 7M4 4v7h7M12 7v5l3 2'/>",
        "refresh" => {
            "<path d='M20 7v5h-5M4 17v-5h5M5 7a8 8 0 0 1 13-2l2 2M4 17l2 2a8 8 0 0 0 13-2'/>"
        }
        "folder" => "<path d='M3 7V5h7l2 3h9v12H3V7Z'/>",
        "plus" => "<path d='M12 5v14M5 12h14'/>",
        "heart" => "<path d='M20 5c-3-3-6-1-8 1-2-2-5-4-8-1-4 4 1 9 8 15 7-6 12-11 8-15Z'/>",
        "compare" => {
            "<rect x='2' y='4' width='8' height='16' rx='2'/><rect x='14' y='4' width='8' height='16' rx='2'/>"
        }
        "settings" => {
            "<path d='m9 3-1 3-3 1 1 4-2 2 2 4 3-1 3 2 3-2 3 1 2-4-2-2 1-4-3-1-1-3Z'/><circle cx='12' cy='11' r='3'/>"
        }
        "left" => "<path d='m14 5-7 7 7 7'/>",
        "right" => "<path d='m10 5 7 7-7 7'/>",
        "library" => {
            "<rect x='4' y='3' width='16' height='18' rx='3'/><path d='M8 7h8M8 11h8M8 15h5'/>"
        }
        _ => "<circle cx='11' cy='11' r='7'/><path d='m16 16 5 5'/>",
    };
    svg().data(format!("<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='none' stroke='black' stroke-width='1.7' stroke-linecap='round' stroke-linejoin='round'>{paths}</svg>").as_bytes()).size(px(16.)).flex_shrink_0()
}
pub(super) fn action_icon(label: &str) -> Option<Svg> {
    let name = if label.starts_with('☑') {
        "check"
    } else if label.starts_with('☐') {
        "square"
    } else if label.contains("卸载") {
        "trash"
    } else if label.contains("恢复") || label.contains("撤销") {
        "restore"
    } else if label.contains("取消") {
        "close"
    } else if label.contains("文件夹") {
        "folder"
    } else if label.contains("安装") || label.contains("下载") {
        "download"
    } else if label.contains("刷新") || label.contains("扫描") || label.contains("核查") {
        "refresh"
    } else if label.contains("添加") || label.contains("创建") {
        "plus"
    } else if label.contains("收藏") {
        "heart"
    } else if label.contains("对比") {
        "compare"
    } else if label.contains("设置") {
        "settings"
    } else if label.contains("上一页") {
        "left"
    } else if label.contains("下一页") {
        "right"
    } else if label.contains("本机字体") {
        "library"
    } else if label.contains("发现字体") {
        "search"
    } else {
        return None;
    };
    Some(icon(name))
}
impl FontApp {
    pub(super) fn render_titlebar(&self, p: Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        div()
            .id("app-titlebar")
            .window_control_area(WindowControlArea::Drag)
            .h(px(36.))
            .flex_shrink_0()
            .bg(rgb(p.panel))
            .border_b_1()
            .border_color(rgb(p.border))
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .px_4()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(app_icon(20.))
                    .text_xs()
                    .text_color(rgb(p.muted))
                    .child("字集 FontManager"),
            )
            .child(
                div()
                    .h_full()
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .id("window-minimize")
                            .window_control_area(WindowControlArea::Min)
                            .w(px(46.))
                            .h_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .hover(move |s| s.bg(rgb(p.subtle)))
                            .child(icon("min").text_color(rgb(p.text)))
                            .on_click(cx.listener(|_, _, window, _| window.minimize_window())),
                    )
                    .child(
                        div()
                            .id("window-maximize")
                            .window_control_area(WindowControlArea::Max)
                            .w(px(46.))
                            .h_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .hover(move |s| s.bg(rgb(p.subtle)))
                            .child(icon("max").text_color(rgb(p.text)))
                            .on_click(cx.listener(|_, _, window, _| window.zoom_window())),
                    )
                    .child(
                        div()
                            .id("window-close")
                            .window_control_area(WindowControlArea::Close)
                            .w(px(46.))
                            .h_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .hover(|s| s.bg(rgb(0xc9475a)).text_color(rgb(0xffffff)))
                            .child(icon("close").text_color(rgb(p.text)))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.cancel.store(true, Ordering::Relaxed);
                                this.workflow.source_cancel.store(true, Ordering::Relaxed);
                                window.remove_window();
                                cx.quit();
                            })),
                    ),
            )
    }
}
