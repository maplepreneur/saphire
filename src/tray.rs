//! StatusNotifierItem tray (sapphire gem).

use ksni::menu::*;
use ksni::{Status, ToolTip, Tray};
use tokio::sync::mpsc;

use crate::icons;
use crate::ipc::Command;
use crate::status::FixStatus;

#[derive(Clone)]
pub struct GemTray {
    pub status: FixStatus,
    pub cmd_tx: mpsc::UnboundedSender<Command>,
    /// When true, report Status::Passive so hosts hide the tray icon.
    pub hidden: bool,
}

impl GemTray {
    pub fn apply_status(&mut self, status: &FixStatus) {
        self.status = status.clone();
    }

    pub fn set_hidden(&mut self, hidden: bool) {
        self.hidden = hidden;
    }

    fn send_toggle(&self) {
        let (reply, _rx) = tokio::sync::oneshot::channel();
        let _ = self.cmd_tx.send(Command::Toggle { reply });
    }

    fn send_start(&self) {
        let (reply, _rx) = tokio::sync::oneshot::channel();
        let _ = self.cmd_tx.send(Command::Start { reply });
    }

    fn send_stop(&self) {
        let (reply, _rx) = tokio::sync::oneshot::channel();
        let _ = self.cmd_tx.send(Command::Stop { reply });
    }

    fn send_preferences(&self) {
        let (reply, _rx) = tokio::sync::oneshot::channel();
        let _ = self.cmd_tx.send(Command::OpenPreferences { reply });
    }

    fn send_quit(&self) {
        let (reply, _rx) = tokio::sync::oneshot::channel();
        let _ = self.cmd_tx.send(Command::Quit { reply });
    }
}

impl Tray for GemTray {
    fn id(&self) -> String {
        "saphire".into()
    }

    fn title(&self) -> String {
        if self.status.active {
            format!("Saphire: {}", self.status.mode_summary())
        } else if self.status.installed {
            "Saphire: relay off".into()
        } else {
            "Saphire: not installed".into()
        }
    }

    fn status(&self) -> Status {
        // Passive = host should not show the icon (hide tray setting).
        if self.hidden {
            Status::Passive
        } else {
            Status::Active
        }
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        icons::icons_for(self.status.active)
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            title: "Saphire".into(),
            description: self.status.detail_lines().join("\n"),
            icon_pixmap: icons::icons_for(self.status.active),
            ..Default::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        if self.status.installed {
            self.send_toggle();
        } else {
            self.send_preferences();
        }
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        let installed = self.status.installed;
        let active = self.status.active;
        let summary = self.status.mode_summary();

        let mut items = vec![
            StandardItem {
                label: summary,
                enabled: false,
                activate: Box::new(|_this: &mut Self| {}),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
        ];

        if installed {
            items.push(
                CheckmarkItem {
                    label: "Relay running".into(),
                    checked: active,
                    activate: Box::new(|this: &mut Self| this.send_toggle()),
                    ..Default::default()
                }
                .into(),
            );
            if active {
                items.push(
                    StandardItem {
                        label: "Stop relay".into(),
                        activate: Box::new(|this: &mut Self| this.send_stop()),
                        ..Default::default()
                    }
                    .into(),
                );
            } else {
                items.push(
                    StandardItem {
                        label: "Start relay".into(),
                        activate: Box::new(|this: &mut Self| this.send_start()),
                        ..Default::default()
                    }
                    .into(),
                );
            }
        } else {
            items.push(
                StandardItem {
                    label: "Install fix…".into(),
                    activate: Box::new(|this: &mut Self| this.send_preferences()),
                    ..Default::default()
                }
                .into(),
            );
        }

        items.push(MenuItem::Separator);
        items.push(
            StandardItem {
                label: "Open Saphire…".into(),
                icon_name: "preferences-system".into(),
                activate: Box::new(|this: &mut Self| this.send_preferences()),
                ..Default::default()
            }
            .into(),
        );
        items.push(MenuItem::Separator);
        items.push(
            StandardItem {
                label: "Quit".into(),
                icon_name: "application-exit".into(),
                activate: Box::new(|this: &mut Self| this.send_quit()),
                ..Default::default()
            }
            .into(),
        );
        items
    }
}
