use crate::{App, Msg};
use iced::{
    Color, Element, Theme,
    widget::{button, container, svg, text},
};
pub type El<'a> = Element<'a, Msg>;
pub const GREEN: Color = Color::from_rgb(0.02, 0.49, 0.38);
pub const ALERT: Color = Color::from_rgb(0.81, 0.34, 0.15);
pub fn muted(dark: bool) -> Color {
    if dark {
        Color::from_rgb8(170, 187, 186)
    } else {
        Color::from_rgb8(86, 101, 99)
    }
}
impl App {
    pub fn dark(&self) -> bool {
        self.ui.theme == 2 || self.ui.theme == 0 && self.system_dark
    }
    pub fn theme(&self) -> Theme {
        let mut p = if self.dark() {
            Theme::Dark.palette()
        } else {
            Theme::Light.palette()
        };
        p.primary = GREEN;
        p.background = if self.dark() {
            Color::from_rgb8(24, 28, 32)
        } else {
            Color::from_rgb8(246, 248, 247)
        };
        p.text = if self.dark() {
            Color::from_rgb8(236, 242, 240)
        } else {
            Color::from_rgb8(26, 39, 37)
        };
        Theme::custom("Studio", p)
    }
    pub fn hint<'a>(&self, value: impl Into<String>) -> El<'a> {
        text(value.into()).size(12).color(muted(self.dark())).into()
    }
}
pub fn btn<'a>(value: impl Into<String>, msg: Msg, selected: bool) -> El<'a> {
    button(text(value.into()).size(13))
        .padding([6, 10])
        .style(move |t, s| {
            if selected {
                button::primary(t, s)
            } else {
                button::subtle(t, s)
            }
        })
        .on_press(msg)
        .into()
}
pub fn action<'a>(value: impl Into<String>, msg: Msg) -> El<'a> {
    btn(value, msg, false)
}
pub fn tag<'a>(value: impl Into<String>, msg: Msg, selected: bool) -> El<'a> {
    button(text(value.into()).size(12))
        .padding([4, 7])
        .style(move |t, s| {
            if selected {
                button::primary(t, s)
            } else {
                button::subtle(t, s)
            }
        })
        .on_press(msg)
        .into()
}
pub fn panel(t: &Theme) -> container::Style {
    container::Style {
        background: Some(t.extended_palette().background.weakest.color.into()),
        ..Default::default()
    }
}
pub fn sheet(t: &Theme) -> container::Style {
    container::Style {
        background: Some(
            if t.extended_palette().is_dark {
                Color::from_rgb8(29, 33, 38)
            } else {
                Color::WHITE
            }
            .into(),
        ),
        ..Default::default()
    }
}
pub fn icon<'a>(kind: &str, msg: Msg, on: bool) -> El<'a> {
    let d = match kind {
        "favorite" => "M12 2 15 9 22 9 17 14 19 21 12 17 5 21 7 14 2 9 9 9Z",
        "compare" => "M3 4H9V20H3Z M15 4H21V20H15Z",
        "left" => "M2 4H22V20H2Z M8 4V20",
        "right" => "M2 4H22V20H2Z M16 4V20",
        "expand" => "M6 9L12 15L18 9",
        "close" => "M6 6L18 18M18 6L6 18",
        "full" => "M3 9V3H9M15 3H21V9M3 15V21H9M15 21H21V15",
        _ => "M4 12H20M12 4V20",
    };
    let raw = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="{d}" stroke="black" stroke-linejoin="round" stroke-linecap="round" stroke-width="1.7" fill="none"/></svg>"#
    );
    let glyph = svg(svg::Handle::from_memory(raw.into_bytes()))
        .width(16)
        .height(16)
        .style(move |t: &Theme, _| svg::Style {
            color: Some(if on { GREEN } else { t.palette().text }),
        });
    button(glyph)
        .padding(6)
        .style(button::subtle)
        .on_press(msg)
        .into()
}
