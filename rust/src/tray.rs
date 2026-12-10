//! System-tray icon (Windows). The minimize button hides the window here;
//! clicking the icon brings it back. Closing the window still quits the app.

use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

pub enum Action {
    Show,
    Quit,
}

pub struct Tray {
    _icon: TrayIcon,
    show_id: MenuId,
    quit_id: MenuId,
}

/// Plain purple square, used only if the exe's own icon can't be loaded.
fn fallback_icon() -> Option<Icon> {
    let (w, h) = (32u32, 32u32);
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for _ in 0..w * h {
        rgba.extend_from_slice(&[0x6d, 0x5d, 0xfc, 0xff]);
    }
    Icon::from_rgba(rgba, w, h).ok()
}

impl Tray {
    /// Must be called on the thread that runs the window's event loop.
    pub fn new() -> Option<Tray> {
        let menu = Menu::new();
        let show = MenuItem::new("Show YT Downloader", true, None);
        let quit = MenuItem::new("Quit", true, None);
        menu.append(&show).ok()?;
        menu.append(&quit).ok()?;

        // Resource 1 is the icon embedded in the exe by the build script.
        let icon = Icon::from_resource(1, None).ok().or_else(fallback_icon)?;
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .with_tooltip("YT Downloader")
            .with_icon(icon)
            .build()
            .ok()?;
        Some(Tray {
            _icon: tray,
            show_id: show.id().clone(),
            quit_id: quit.id().clone(),
        })
    }

    /// The next thing the user asked for through the tray icon, if anything.
    pub fn poll(&self) -> Option<Action> {
        let mut action = None;
        while let Ok(event) = TrayIconEvent::receiver().try_recv() {
            match event {
                TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. }
                | TrayIconEvent::DoubleClick { button: MouseButton::Left, .. } => action = Some(Action::Show),
                _ => {}
            }
        }
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            if event.id == self.show_id {
                action = Some(Action::Show);
            } else if event.id == self.quit_id {
                action = Some(Action::Quit);
            }
        }
        action
    }
}
