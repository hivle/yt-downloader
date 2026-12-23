//! Icon in the system tray (Windows) or the menu bar (macOS) that the window can
//! hide to. On Windows the minimize button hides it and close still quits; on
//! macOS the red close button hides it and Quit is in the icon's menu.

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

/// Resource 1 is the icon embedded in the exe by the build script.
#[cfg(windows)]
fn app_icon() -> Option<Icon> {
    Icon::from_resource(1, None).ok()
}

/// The app icon as raw 44x44 pixels (22 points on a Retina menu bar).
#[cfg(not(windows))]
fn app_icon() -> Option<Icon> {
    Icon::from_rgba(include_bytes!("../assets/tray-44.rgba").to_vec(), 44, 44).ok()
}

impl Tray {
    /// Must be called on the thread that runs the window's event loop.
    pub fn new() -> Option<Tray> {
        let menu = Menu::new();
        let show = MenuItem::new("Show YT Downloader", true, None);
        let quit = MenuItem::new("Quit", true, None);
        menu.append(&show).ok()?;
        menu.append(&quit).ok()?;

        let icon = app_icon().or_else(fallback_icon)?;
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            // Windows: a click reopens the window and a right-click shows the menu.
            // macOS: a click shows the menu, as menu bar icons usually do.
            .with_menu_on_left_click(cfg!(target_os = "macos"))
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

    /// Whether the icon is really there. Windows accepts one only once its
    /// taskbar is ready, and says nothing when it doesn't.
    pub fn is_there(&self) -> bool {
        !cfg!(windows) || self._icon.set_icon(app_icon().or_else(fallback_icon)).is_ok()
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
