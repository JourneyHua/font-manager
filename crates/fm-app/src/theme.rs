//! Cohesive Studio Light/Dark palette and Iced 0.14 widget styling helpers.

use iced::{
    Background, Border, Color, Element, Shadow, Theme, Vector,
    widget::{button, container, text, text_input},
};

#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub canvas: Color,
    pub sidebar: Color,
    pub surface: Color,
    pub surface_alt: Color,
    pub selected_bg: Color,
    pub border: Color,
    pub text: Color,
    pub muted: Color,
    pub accent: Color,
    pub accent_hover: Color,
    pub accent_soft: Color,
    pub success: Color,
    pub success_soft: Color,
    pub info: Color,
    pub info_soft: Color,
    pub warning: Color,
    pub warning_soft: Color,
    pub danger: Color,
    pub danger_soft: Color,
}

const fn rgb_u8(r: u8, g: u8, b: u8) -> Color {
    Color::from_rgb(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0)
}

pub fn palette(dark: bool) -> Palette {
    if dark {
        Palette {
            canvas: rgb_u8(16, 18, 24),
            sidebar: rgb_u8(21, 24, 32),
            surface: rgb_u8(28, 32, 42),
            surface_alt: rgb_u8(35, 40, 52),
            selected_bg: rgb_u8(36, 36, 62),
            border: rgb_u8(46, 52, 68),
            text: rgb_u8(240, 242, 248),
            muted: rgb_u8(148, 158, 178),
            accent: rgb_u8(139, 125, 255),
            accent_hover: rgb_u8(158, 146, 255),
            accent_soft: rgb_u8(44, 40, 78),
            success: rgb_u8(52, 211, 153),
            success_soft: rgb_u8(20, 56, 46),
            info: rgb_u8(96, 165, 250),
            info_soft: rgb_u8(24, 46, 74),
            warning: rgb_u8(251, 191, 36),
            warning_soft: rgb_u8(64, 48, 20),
            danger: rgb_u8(248, 113, 113),
            danger_soft: rgb_u8(66, 28, 34),
        }
    } else {
        Palette {
            canvas: rgb_u8(245, 246, 250),
            sidebar: rgb_u8(237, 239, 246),
            surface: rgb_u8(255, 255, 255),
            surface_alt: rgb_u8(247, 248, 252),
            selected_bg: rgb_u8(238, 240, 255),
            border: rgb_u8(224, 228, 238),
            text: rgb_u8(26, 30, 44),
            muted: rgb_u8(108, 116, 136),
            accent: rgb_u8(91, 76, 230),
            accent_hover: rgb_u8(74, 59, 210),
            accent_soft: rgb_u8(236, 234, 254),
            success: rgb_u8(16, 133, 86),
            success_soft: rgb_u8(230, 247, 240),
            info: rgb_u8(37, 99, 235),
            info_soft: rgb_u8(235, 243, 255),
            warning: rgb_u8(180, 83, 9),
            warning_soft: rgb_u8(254, 243, 199),
            danger: rgb_u8(205, 43, 49),
            danger_soft: rgb_u8(254, 236, 236),
        }
    }
}

#[derive(Clone, Copy)]
pub enum BadgeTone {
    Accent,
    Success,
    Info,
    Warning,
    Neutral,
}

pub fn pill<'a, M: 'a>(label: impl Into<String>, tone: BadgeTone, dark: bool) -> Element<'a, M> {
    let p = palette(dark);
    let (bg, fg) = match tone {
        BadgeTone::Accent => (p.accent_soft, p.accent),
        BadgeTone::Success => (p.success_soft, p.success),
        BadgeTone::Info => (p.info_soft, p.info),
        BadgeTone::Warning => (p.warning_soft, p.warning),
        BadgeTone::Neutral => (p.surface_alt, p.muted),
    };
    container(text(label.into()).size(11).color(fg))
        .padding([3, 8])
        .style(move |_theme: &Theme| container::Style {
            background: Some(Background::Color(bg)),
            border: Border {
                color: Color::TRANSPARENT,
                width: 0.0,
                radius: 999.0.into(),
            },
            ..Default::default()
        })
        .into()
}

pub fn canvas_style(dark: bool) -> impl Fn(&Theme) -> container::Style {
    let p = palette(dark);
    move |_| container::Style {
        background: Some(Background::Color(p.canvas)),
        text_color: Some(p.text),
        ..Default::default()
    }
}

pub fn sidebar_style(dark: bool) -> impl Fn(&Theme) -> container::Style {
    let p = palette(dark);
    move |_| container::Style {
        background: Some(Background::Color(p.sidebar)),
        border: Border {
            color: p.border,
            width: 1.0,
            radius: 0.0.into(),
        },
        text_color: Some(p.text),
        ..Default::default()
    }
}

pub fn topbar_style(dark: bool) -> impl Fn(&Theme) -> container::Style {
    let p = palette(dark);
    move |_| container::Style {
        background: Some(Background::Color(p.surface)),
        border: Border {
            color: p.border,
            width: 1.0,
            radius: 0.0.into(),
        },
        text_color: Some(p.text),
        ..Default::default()
    }
}

pub fn card_style(dark: bool) -> impl Fn(&Theme) -> container::Style {
    let p = palette(dark);
    move |_| container::Style {
        background: Some(Background::Color(p.surface)),
        border: Border {
            color: p.border,
            width: 1.0,
            radius: 12.0.into(),
        },
        shadow: Shadow {
            color: Color::from_rgba(0.0, 0.0, 0.0, if dark { 0.22 } else { 0.04 }),
            offset: Vector::new(0.0, 2.0),
            blur_radius: 8.0,
        },
        text_color: Some(p.text),
        ..Default::default()
    }
}

pub fn recessed_style(dark: bool) -> impl Fn(&Theme) -> container::Style {
    let p = palette(dark);
    move |_| container::Style {
        background: Some(Background::Color(p.surface_alt)),
        border: Border {
            color: p.border,
            width: 1.0,
            radius: 10.0.into(),
        },
        text_color: Some(p.text),
        ..Default::default()
    }
}

pub fn nav_button_style(
    active: bool,
    dark: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    let p = palette(dark);
    move |_, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        let bg = if active {
            p.accent_soft
        } else if hovered {
            p.surface
        } else {
            Color::TRANSPARENT
        };
        let fg = if active { p.accent } else { p.text };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: fg,
            border: Border {
                color: if active { p.accent } else { Color::TRANSPARENT },
                width: if active { 1.0 } else { 0.0 },
                radius: 8.0.into(),
            },
            ..Default::default()
        }
    }
}

pub fn primary_button_style(dark: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    let p = palette(dark);
    move |_, status| {
        let bg = match status {
            button::Status::Hovered => p.accent_hover,
            button::Status::Disabled => p.border,
            _ => p.accent,
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: Color::WHITE,
            border: Border {
                color: Color::TRANSPARENT,
                width: 0.0,
                radius: 8.0.into(),
            },
            ..Default::default()
        }
    }
}

pub fn secondary_button_style(dark: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    let p = palette(dark);
    move |_, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: Some(Background::Color(if hovered {
                p.surface_alt
            } else {
                p.surface
            })),
            text_color: p.text,
            border: Border {
                color: if hovered { p.accent } else { p.border },
                width: 1.0,
                radius: 8.0.into(),
            },
            ..Default::default()
        }
    }
}

pub fn danger_button_style(dark: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    let p = palette(dark);
    move |_, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: Some(Background::Color(if hovered {
                p.danger
            } else {
                p.danger_soft
            })),
            text_color: if hovered { Color::WHITE } else { p.danger },
            border: Border {
                color: p.danger,
                width: 1.0,
                radius: 8.0.into(),
            },
            ..Default::default()
        }
    }
}

pub fn chip_button_style(
    active: bool,
    dark: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    let p = palette(dark);
    move |_, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: Some(Background::Color(if active {
                p.accent
            } else if hovered {
                p.accent_soft
            } else {
                p.surface
            })),
            text_color: if active {
                Color::WHITE
            } else if hovered {
                p.accent
            } else {
                p.muted
            },
            border: Border {
                color: if active { p.accent } else { p.border },
                width: 1.0,
                radius: 999.0.into(),
            },
            ..Default::default()
        }
    }
}

pub fn font_card_style(
    selected: bool,
    dark: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    let p = palette(dark);
    move |_, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: Some(Background::Color(if selected {
                p.selected_bg
            } else if hovered {
                p.surface_alt
            } else {
                p.surface
            })),
            text_color: p.text,
            border: Border {
                color: if selected {
                    p.accent
                } else if hovered {
                    p.muted
                } else {
                    p.border
                },
                width: if selected { 1.5 } else { 1.0 },
                radius: 10.0.into(),
            },
            shadow: Shadow {
                color: Color::from_rgba(0.0, 0.0, 0.0, if dark { 0.18 } else { 0.03 }),
                offset: Vector::new(0.0, 1.0),
                blur_radius: 4.0,
            },
            ..Default::default()
        }
    }
}

pub fn input_style(dark: bool) -> impl Fn(&Theme, text_input::Status) -> text_input::Style {
    let p = palette(dark);
    move |_, status| {
        let focused = matches!(status, text_input::Status::Focused { .. });
        text_input::Style {
            background: Background::Color(p.surface_alt),
            border: Border {
                color: if focused { p.accent } else { p.border },
                width: if focused { 1.5 } else { 1.0 },
                radius: 8.0.into(),
            },
            icon: p.muted,
            placeholder: p.muted,
            value: p.text,
            selection: p.accent_soft,
        }
    }
}
