use std::sync::mpsc::{
    RecvTimeoutError,
    Sender,
    channel,
};
use std::thread::{
    self,
    JoinHandle,
};
use std::time::Duration;

use anyhow::{
    Context,
    Result,
    bail,
};
use ksni::blocking::TrayMethods;
use ksni::menu::StandardItem;
use ksni::{
    Icon,
    MenuItem,
    ToolTip,
};
use tokio::sync::mpsc::UnboundedSender;

use super::{
    Anchor,
    Event,
    ICON_SIZE,
    IconState,
    MENU,
    Status,
    icon_rgba,
};

const REGISTRATION_TIMEOUT: Duration = Duration::from_secs(2);

pub(in crate::ui) struct Tray {
    updates: Option<Sender<Status>>,
    worker: Option<JoinHandle<()>>,
    status: Status,
}

impl Tray {
    pub(in crate::ui) fn new(tx: UnboundedSender<Event>) -> Result<Self> {
        let (updates, incoming) = channel::<Status>();
        let (started, ready) = channel();
        let status = Status::default();
        let item = StatusItem {
            icon: pixmap(status.icon),
            status: status.clone(),
            tx: tx.clone(),
        };
        let worker = thread::Builder::new()
            .name("brook-tray".into())
            .spawn(move || {
                let handle = match item.spawn() {
                    Ok(handle) => handle,
                    Err(error) => {
                        let _ = started.send(Err(error));
                        return;
                    }
                };
                if started.send(Ok(())).is_ok() {
                    // A blocking D-Bus update stays off the GPUI thread. Coalesce
                    // pending updates so a busy queue does not build a backlog.
                    while let Ok(status) = incoming.recv() {
                        let status = incoming.try_iter().last().unwrap_or(status);
                        if handle.update(|item| item.update(status)).is_none() {
                            let _ = tx.send(Event::Unavailable);
                            break;
                        }
                    }
                }
                handle.shutdown().wait();
            })
            .context("Could not start the system tray service")?;

        let registration = match ready.recv_timeout(REGISTRATION_TIMEOUT) {
            Ok(result) => result.context("Could not register the system tray icon"),
            Err(error @ RecvTimeoutError::Disconnected) => {
                Err(error).context("System tray service stopped before registration")
            }
            Err(RecvTimeoutError::Timeout) => {
                // Returning detaches the worker and closes both channels.
                // A late registration is shut down by the worker.
                bail!("Timed out while registering the system tray icon");
            }
        };
        if let Err(error) = registration {
            drop(updates);
            let _ = worker.join();
            return Err(error);
        }
        Ok(Self {
            updates: Some(updates),
            worker: Some(worker),
            status,
        })
    }

    pub(in crate::ui) fn update(&mut self, status: &Status) {
        if self.status != *status {
            self.status = status.clone();
            if let Some(updates) = self.updates.as_ref() {
                let _ = updates.send(status.clone());
            }
        }
    }

    pub(in crate::ui) fn anchor(&self) -> Option<Anchor> {
        None
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        self.updates.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct StatusItem {
    icon: Icon,
    status: Status,
    tx: UnboundedSender<Event>,
}

impl StatusItem {
    fn update(&mut self, status: Status) {
        if self.status.icon != status.icon {
            self.icon = pixmap(status.icon);
        }
        self.status = status;
    }
}

impl ksni::Tray for StatusItem {
    fn id(&self) -> String {
        "brook".into()
    }

    fn title(&self) -> String {
        "Brook".into()
    }

    fn activate(&mut self, x: i32, y: i32, _: Option<String>) {
        let _ = self.tx.send(Event::Toggle(activation_anchor(x, y)));
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        vec![self.icon.clone()]
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            title: "Brook".into(),
            description: self.status.text.clone(),
            ..ToolTip::default()
        }
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let mut menu = Vec::with_capacity(MENU.len() + 3);
        menu.push(
            StandardItem {
                label: self.status.text.clone(),
                enabled: false,
                ..StandardItem::default()
            }
            .into(),
        );
        menu.push(MenuItem::Separator);
        for &(event, title) in MENU {
            if event == Event::Quit {
                menu.push(MenuItem::Separator);
            }
            menu.push(
                StandardItem {
                    label: title.into(),
                    activate: Box::new(move |tray: &mut Self, _| {
                        let _ = tray.tx.send(event);
                    }),
                    ..StandardItem::default()
                }
                .into(),
            );
        }
        menu
    }

    fn tray_unavailable(&self, _: ksni::Error) -> bool {
        let _ = self.tx.send(Event::Unavailable);
        false
    }
}

fn activation_anchor(x: i32, y: i32) -> Option<Anchor> {
    if (x == 0 && y == 0) || (x < 0 && y < 0) {
        return None;
    }
    Some(Anchor {
        display: None,
        x: x as f32,
        y: y as f32,
    })
}

fn pixmap(state: IconState) -> Icon {
    let mut data = icon_rgba(state, false);
    for pixel in data.as_chunks_mut::<4>().0 {
        pixel.rotate_right(1);
    }
    Icon {
        width: ICON_SIZE as i32,
        height: ICON_SIZE as i32,
        data,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_missing_sni_coordinates() {
        assert_eq!(activation_anchor(0, 0), None);
        assert_eq!(activation_anchor(-1, -1), None);
        assert_eq!(
            activation_anchor(-20, 10),
            Some(Anchor {
                display: None,
                x: -20.,
                y: 10.,
            }),
        );
    }
}
