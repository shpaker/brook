use std::sync::{
    Arc,
    Mutex,
    Once,
};

use anyhow::{
    Context,
    Result,
};
use tokio::sync::mpsc::UnboundedSender;
use tray_icon::menu::{
    Menu,
    MenuEvent,
    MenuId,
    MenuItem,
    PredefinedMenuItem,
};
use tray_icon::{
    Icon,
    MouseButton,
    MouseButtonState,
    TrayIcon,
    TrayIconBuilder,
    TrayIconEvent,
    TrayIconId,
};

use super::{
    Anchor,
    Event,
    ICON_SIZE,
    IconState,
    MENU,
    Status,
    icon_rgba,
};

const TEMPLATE: bool = cfg!(target_os = "macos");

struct Routing {
    icon: TrayIconId,
    actions: Vec<(MenuId, Event)>,
    tx: UnboundedSender<Event>,
}

static ROUTING: Mutex<Option<Routing>> = Mutex::new(None);
static INSTALL_HANDLERS: Once = Once::new();

pub(in crate::ui) struct Tray {
    icon: TrayIcon,
    label: MenuItem,
    tx: UnboundedSender<Event>,
    status: Status,
}

impl Tray {
    pub(in crate::ui) fn new(tx: UnboundedSender<Event>) -> Result<Self> {
        let status = Status::default();
        let menu = Menu::new();
        let label = MenuItem::new(&status.text, false, None);
        menu.append(&label)?;
        menu.append(&PredefinedMenuItem::separator())?;

        let mut actions = Vec::with_capacity(MENU.len());
        for &(event, title) in MENU {
            if event == Event::Quit {
                menu.append(&PredefinedMenuItem::separator())?;
            }
            let item = MenuItem::new(title, true, None);
            menu.append(&item)?;
            actions.push((item.id().clone(), event));
        }

        install_handlers();
        let builder = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip(&status.text)
            .with_menu_on_left_click(false)
            .with_menu_on_right_click(true);
        let image = make_icon(status.icon)?;
        #[cfg(target_os = "macos")]
        let builder = builder.with_icon_templated(image);
        #[cfg(target_os = "windows")]
        let builder = builder.with_icon(image);
        let icon = builder
            .build()
            .context("Could not create the system tray icon")?;
        // On Windows a build can succeed before Explorer accepts the registration.
        // A successful modification verifies the icon is reachable even in overflow.
        icon.set_tooltip(Some(&status.text))
            .context("Could not register the system tray icon")?;

        *ROUTING.lock().expect("tray routing poisoned") = Some(Routing {
            icon: icon.id().clone(),
            actions,
            tx: tx.clone(),
        });
        Ok(Self {
            icon,
            label,
            tx,
            status,
        })
    }

    pub(in crate::ui) fn update(&mut self, status: &Status) {
        let result = (|| -> Result<()> {
            if self.status.icon != status.icon {
                let image = Some(make_icon(status.icon)?);
                #[cfg(target_os = "macos")]
                self.icon.set_icon_templated(image)?;
                #[cfg(target_os = "windows")]
                self.icon.set_icon(image)?;
            }
            if self.status.text != status.text {
                self.icon.set_tooltip(Some(&status.text))?;
                self.label.set_text(&status.text);
            }
            Ok(())
        })();
        if let Err(error) = result {
            eprintln!("Could not update the system tray icon: {error:#}");
            let _ = self.tx.send(Event::Unavailable);
        }
        self.status = status.clone();
    }

    pub(in crate::ui) fn anchor(&self) -> Option<Anchor> {
        current_anchor(&self.icon)
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        let mut route = ROUTING.lock().expect("tray routing poisoned");
        if route
            .as_ref()
            .is_some_and(|route| route.icon == *self.icon.id())
        {
            *route = None;
        }
    }
}

fn make_icon(state: IconState) -> Result<Icon> {
    Ok(Icon::from_rgba_with_scale(
        icon_rgba(state, TEMPLATE),
        ICON_SIZE,
        ICON_SIZE,
        2.0,
    )?)
}

fn install_handlers() {
    INSTALL_HANDLERS.call_once(|| {
        TrayIconEvent::set_event_handler(Some(|event: TrayIconEvent| {
            if !matches!(
                event,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Down,
                    ..
                }
            ) {
                return;
            }
            #[cfg(target_os = "macos")]
            if control_pressed() {
                return;
            }
            let routing = ROUTING.lock().expect("tray routing poisoned");
            if let Some(route) = routing.as_ref().filter(|route| route.icon == *event.id()) {
                let _ = route.tx.send(Event::Toggle(event_anchor(&event)));
            }
        }));
        MenuEvent::set_event_handler(Some(Arc::new(|event: MenuEvent| {
            let routing = ROUTING.lock().expect("tray routing poisoned");
            if let Some(route) = routing.as_ref()
                && let Some((_, action)) = route.actions.iter().find(|(id, _)| id == event.id())
            {
                let _ = route.tx.send(*action);
            }
        })));
    });
}

#[cfg(target_os = "macos")]
fn control_pressed() -> bool {
    // AppKit treats Control-click as right-click, but tray-icon reports the
    // physical left button before showing its menu.
    const CONTROL: usize = 1 << 18;
    let modifiers: usize = unsafe { objc2::msg_send![objc2::class!(NSEvent), modifierFlags] };
    modifiers & CONTROL != 0
}

#[cfg(target_os = "macos")]
fn event_anchor(_: &TrayIconEvent) -> Option<Anchor> {
    // The event's rect is a global origin multiplied by its monitor scale. Read
    // the actual screen and frame from the status item on the main thread.
    None
}

#[cfg(target_os = "macos")]
fn current_anchor(icon: &TrayIcon) -> Option<Anchor> {
    use objc2::MainThreadMarker;
    use objc2_foundation::{
        NSNumber,
        ns_string,
    };

    let mtm = MainThreadMarker::new()?;
    let window = icon.ns_status_item()?.button(mtm)?.window()?;
    let screen = window.screen()?;
    let id = screen
        .deviceDescription()
        .objectForKey(ns_string!("NSScreenNumber"))?
        .downcast::<NSNumber>()
        .ok()?
        .unsignedIntValue();
    let frame = window.frame();
    let display = screen.frame();
    Some(Anchor {
        display: Some(gpui::DisplayId::new(id.into())),
        x: (frame.origin.x + frame.size.width * 0.5 - display.origin.x) as f32,
        y: (display.origin.y + display.size.height - frame.origin.y - frame.size.height * 0.5)
            as f32,
    })
}

#[cfg(target_os = "windows")]
fn event_anchor(event: &TrayIconEvent) -> Option<Anchor> {
    let TrayIconEvent::Click { rect, position, .. } = event else {
        return None;
    };
    rect_anchor(rect).or_else(|| physical_anchor(position.x, position.y))
}

#[cfg(target_os = "windows")]
fn current_anchor(icon: &TrayIcon) -> Option<Anchor> {
    rect_anchor(&icon.rect()?)
}

#[cfg(target_os = "windows")]
fn rect_anchor(rect: &tray_icon::Rect) -> Option<Anchor> {
    if rect.size.width == 0 || rect.size.height == 0 {
        return None;
    }
    physical_anchor(
        rect.position.x + f64::from(rect.size.width) * 0.5,
        rect.position.y + f64::from(rect.size.height) * 0.5,
    )
}

#[cfg(target_os = "windows")]
fn physical_anchor(x: f64, y: f64) -> Option<Anchor> {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW,
        MONITOR_DEFAULTTONULL,
        MONITORINFO,
        MonitorFromPoint,
    };
    use windows_sys::Win32::UI::HiDpi::{
        GetDpiForMonitor,
        MDT_EFFECTIVE_DPI,
    };

    let point = POINT {
        x: x.floor() as i32,
        y: y.floor() as i32,
    };
    // The shell reports the icon rectangle in device pixels. GPUI identifies
    // displays with HMONITOR and uses that monitor's effective DPI.
    let monitor = unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONULL) };
    if monitor.is_null() {
        return None;
    }
    let mut bounds = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let mut dpi_x = 0;
    let mut dpi_y = 0;
    if unsafe { GetMonitorInfoW(monitor, &mut bounds) } == 0
        || unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) } != 0
        || dpi_x == 0
        || dpi_y == 0
    {
        return None;
    }
    Some(Anchor {
        display: Some(gpui::DisplayId::new(monitor as usize as u64)),
        x: ((x - f64::from(bounds.rcMonitor.left)) * 96. / f64::from(dpi_x)) as f32,
        y: ((y - f64::from(bounds.rcMonitor.top)) * 96. / f64::from(dpi_y)) as f32,
    })
}
