use anyhow::Result;
use tray_icon::{
    MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    menu::{Menu, MenuEvent, MenuItem},
};

pub struct Tray {
    _icon: TrayIcon,
    open: MenuItem,
    exit: MenuItem,
}
pub enum Command {
    Show,
    Exit,
}
impl Tray {
    pub fn create() -> Result<Self> {
        let menu = Menu::new();
        let open = MenuItem::new("打开字集", true, None);
        let exit = MenuItem::new("停用并退出", true, None);
        menu.append(&open)?;
        menu.append(&exit)?;
        let data = image::load_from_memory(crate::ICON)?.into_rgba8();
        let (w, h) = data.dimensions();
        let icon = tray_icon::Icon::from_rgba(data.into_raw(), w, h)?;
        let tray = TrayIconBuilder::new()
            .with_tooltip("字集 · 临时字体正在使用")
            .with_icon(icon)
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .build()?;
        Ok(Self {
            _icon: tray,
            open,
            exit,
        })
    }
    pub fn command(&self) -> Option<Command> {
        while let Ok(e) = MenuEvent::receiver().try_recv() {
            if e.id == *self.exit.id() {
                return Some(Command::Exit);
            }
            if e.id == *self.open.id() {
                return Some(Command::Show);
            }
        }
        while let Ok(e) = TrayIconEvent::receiver().try_recv() {
            if matches!(
                e,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } | TrayIconEvent::DoubleClick { .. }
            ) {
                return Some(Command::Show);
            }
        }
        None
    }
}
