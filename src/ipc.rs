//! Session-bus control interface for CLI ↔ daemon communication.

use anyhow::{Context, Result};
use tokio::sync::{mpsc, oneshot};
use zbus::{connection::Builder, interface, Connection, proxy};

use crate::status::FixStatus;

/// Session-bus name for the tray daemon IPC.
///
/// Must **not** match the GTK application id (`org.voxelnorth.Saphire`).
/// GtkApplication claims that name and expects `org.gtk.Application` /
/// `org.gtk.Actions`; if the daemon owns it instead, opening preferences fails
/// with `UnknownInterface: org.gtk.Actions`.
pub const BUS_NAME: &str = "org.voxelnorth.Saphire.Daemon";
pub const OBJECT_PATH: &str = "/org/voxelnorth/Saphire";

pub enum Command {
    GetStatus {
        reply: oneshot::Sender<FixStatus>,
    },
    Start {
        reply: oneshot::Sender<Result<FixStatus, String>>,
    },
    Stop {
        reply: oneshot::Sender<Result<FixStatus, String>>,
    },
    Toggle {
        reply: oneshot::Sender<Result<FixStatus, String>>,
    },
    SetMode {
        width: u32,
        height: u32,
        fps: u32,
        reply: oneshot::Sender<Result<FixStatus, String>>,
    },
    Install {
        reply: oneshot::Sender<Result<FixStatus, String>>,
    },
    Uninstall {
        reply: oneshot::Sender<Result<FixStatus, String>>,
    },
    OpenPreferences {
        reply: oneshot::Sender<()>,
    },
    Quit {
        reply: oneshot::Sender<()>,
    },
}

struct SaphireService {
    tx: mpsc::UnboundedSender<Command>,
}

fn status_tuple(s: &FixStatus) -> (bool, bool, bool, bool, u32, u32, u32, String) {
    (
        s.installed,
        s.active,
        s.camera_present,
        s.virtual_present,
        s.width,
        s.height,
        s.fps,
        s.virtual_device.clone(),
    )
}

fn status_from_tuple(
    installed: bool,
    active: bool,
    camera_present: bool,
    virtual_present: bool,
    width: u32,
    height: u32,
    fps: u32,
    virtual_device: String,
) -> FixStatus {
    FixStatus {
        installed,
        active,
        camera_present,
        virtual_present,
        width,
        height,
        fps,
        virtual_device,
    }
}

#[interface(name = "org.voxelnorth.Saphire1")]
impl SaphireService {
    async fn get_status(
        &self,
    ) -> zbus::fdo::Result<(bool, bool, bool, bool, u32, u32, u32, String)> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Command::GetStatus { reply })
            .map_err(|_| zbus::fdo::Error::Failed("daemon not accepting commands".into()))?;
        let s = rx
            .await
            .map_err(|_| zbus::fdo::Error::Failed("daemon dropped reply".into()))?;
        Ok(status_tuple(&s))
    }

    async fn start(&self) -> zbus::fdo::Result<(bool, bool, bool, bool, u32, u32, u32, String)> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Command::Start { reply })
            .map_err(|_| zbus::fdo::Error::Failed("daemon not accepting commands".into()))?;
        let r = rx
            .await
            .map_err(|_| zbus::fdo::Error::Failed("daemon dropped reply".into()))?;
        r.map(|s| status_tuple(&s))
            .map_err(zbus::fdo::Error::Failed)
    }

    async fn stop(&self) -> zbus::fdo::Result<(bool, bool, bool, bool, u32, u32, u32, String)> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Command::Stop { reply })
            .map_err(|_| zbus::fdo::Error::Failed("daemon not accepting commands".into()))?;
        let r = rx
            .await
            .map_err(|_| zbus::fdo::Error::Failed("daemon dropped reply".into()))?;
        r.map(|s| status_tuple(&s))
            .map_err(zbus::fdo::Error::Failed)
    }

    async fn toggle(&self) -> zbus::fdo::Result<(bool, bool, bool, bool, u32, u32, u32, String)> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Command::Toggle { reply })
            .map_err(|_| zbus::fdo::Error::Failed("daemon not accepting commands".into()))?;
        let r = rx
            .await
            .map_err(|_| zbus::fdo::Error::Failed("daemon dropped reply".into()))?;
        r.map(|s| status_tuple(&s))
            .map_err(zbus::fdo::Error::Failed)
    }

    async fn set_mode(
        &self,
        width: u32,
        height: u32,
        fps: u32,
    ) -> zbus::fdo::Result<(bool, bool, bool, bool, u32, u32, u32, String)> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Command::SetMode {
                width,
                height,
                fps,
                reply,
            })
            .map_err(|_| zbus::fdo::Error::Failed("daemon not accepting commands".into()))?;
        let r = rx
            .await
            .map_err(|_| zbus::fdo::Error::Failed("daemon dropped reply".into()))?;
        r.map(|s| status_tuple(&s))
            .map_err(zbus::fdo::Error::Failed)
    }

    async fn install(&self) -> zbus::fdo::Result<(bool, bool, bool, bool, u32, u32, u32, String)> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Command::Install { reply })
            .map_err(|_| zbus::fdo::Error::Failed("daemon not accepting commands".into()))?;
        let r = rx
            .await
            .map_err(|_| zbus::fdo::Error::Failed("daemon dropped reply".into()))?;
        r.map(|s| status_tuple(&s))
            .map_err(zbus::fdo::Error::Failed)
    }

    async fn uninstall(
        &self,
    ) -> zbus::fdo::Result<(bool, bool, bool, bool, u32, u32, u32, String)> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Command::Uninstall { reply })
            .map_err(|_| zbus::fdo::Error::Failed("daemon not accepting commands".into()))?;
        let r = rx
            .await
            .map_err(|_| zbus::fdo::Error::Failed("daemon dropped reply".into()))?;
        r.map(|s| status_tuple(&s))
            .map_err(zbus::fdo::Error::Failed)
    }

    async fn open_preferences(&self) -> zbus::fdo::Result<()> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Command::OpenPreferences { reply })
            .map_err(|_| zbus::fdo::Error::Failed("daemon not accepting commands".into()))?;
        rx.await
            .map_err(|_| zbus::fdo::Error::Failed("daemon dropped reply".into()))
    }

    async fn quit(&self) -> zbus::fdo::Result<()> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Command::Quit { reply })
            .map_err(|_| zbus::fdo::Error::Failed("daemon not accepting commands".into()))?;
        rx.await
            .map_err(|_| zbus::fdo::Error::Failed("daemon dropped reply".into()))
    }
}

pub async fn connect_as_daemon(
    tx: mpsc::UnboundedSender<Command>,
) -> Result<Connection> {
    let conn = Builder::session()?
        .name(BUS_NAME)?
        .serve_at(OBJECT_PATH, SaphireService { tx })?
        .build()
        .await
        .context("claim session bus name (is Saphire already running?)")?;
    Ok(conn)
}

#[proxy(
    default_service = "org.voxelnorth.Saphire.Daemon",
    default_path = "/org/voxelnorth/Saphire",
    interface = "org.voxelnorth.Saphire1"
)]
trait Saphire1 {
    async fn get_status(&self) -> zbus::Result<(bool, bool, bool, bool, u32, u32, u32, String)>;
    async fn start(&self) -> zbus::Result<(bool, bool, bool, bool, u32, u32, u32, String)>;
    async fn stop(&self) -> zbus::Result<(bool, bool, bool, bool, u32, u32, u32, String)>;
    async fn toggle(&self) -> zbus::Result<(bool, bool, bool, bool, u32, u32, u32, String)>;
    async fn set_mode(
        &self,
        width: u32,
        height: u32,
        fps: u32,
    ) -> zbus::Result<(bool, bool, bool, bool, u32, u32, u32, String)>;
    async fn install(&self) -> zbus::Result<(bool, bool, bool, bool, u32, u32, u32, String)>;
    async fn uninstall(&self) -> zbus::Result<(bool, bool, bool, bool, u32, u32, u32, String)>;
    async fn open_preferences(&self) -> zbus::Result<()>;
    async fn quit(&self) -> zbus::Result<()>;
}

pub struct Client {
    proxy: Saphire1Proxy<'static>,
    _conn: Connection,
}

impl Client {
    pub async fn connect() -> Result<Self> {
        let conn = Connection::session().await.context("session bus")?;

        let dbus = zbus::fdo::DBusProxy::new(&conn).await?;
        let has_owner = dbus
            .name_has_owner(
                zbus::names::BusName::try_from(BUS_NAME)
                    .map_err(|e| anyhow::anyhow!("bus name: {e}"))?
                    .into(),
            )
            .await
            .unwrap_or(false);
        if !has_owner {
            anyhow::bail!("Saphire daemon is not running (start with `saphire daemon`)");
        }

        let proxy = Saphire1Proxy::new(&conn)
            .await
            .context("connect to Saphire daemon")?;
        let proxy: Saphire1Proxy<'static> = unsafe {
            // SAFETY: `_conn` is stored in the same struct and outlives all proxy use.
            std::mem::transmute(proxy)
        };

        Ok(Self {
            proxy,
            _conn: conn,
        })
    }

    pub async fn get_status(&self) -> Result<FixStatus> {
        let t = self.proxy.get_status().await?;
        Ok(status_from_tuple(t.0, t.1, t.2, t.3, t.4, t.5, t.6, t.7))
    }

    pub async fn start(&self) -> Result<FixStatus> {
        let t = self.proxy.start().await?;
        Ok(status_from_tuple(t.0, t.1, t.2, t.3, t.4, t.5, t.6, t.7))
    }

    pub async fn stop(&self) -> Result<FixStatus> {
        let t = self.proxy.stop().await?;
        Ok(status_from_tuple(t.0, t.1, t.2, t.3, t.4, t.5, t.6, t.7))
    }

    pub async fn toggle(&self) -> Result<FixStatus> {
        let t = self.proxy.toggle().await?;
        Ok(status_from_tuple(t.0, t.1, t.2, t.3, t.4, t.5, t.6, t.7))
    }

    pub async fn set_mode(&self, width: u32, height: u32, fps: u32) -> Result<FixStatus> {
        let t = self.proxy.set_mode(width, height, fps).await?;
        Ok(status_from_tuple(t.0, t.1, t.2, t.3, t.4, t.5, t.6, t.7))
    }

    pub async fn install(&self) -> Result<FixStatus> {
        let t = self.proxy.install().await?;
        Ok(status_from_tuple(t.0, t.1, t.2, t.3, t.4, t.5, t.6, t.7))
    }

    pub async fn uninstall(&self) -> Result<FixStatus> {
        let t = self.proxy.uninstall().await?;
        Ok(status_from_tuple(t.0, t.1, t.2, t.3, t.4, t.5, t.6, t.7))
    }

    pub async fn open_preferences(&self) -> Result<()> {
        self.proxy.open_preferences().await?;
        Ok(())
    }

    pub async fn quit(&self) -> Result<()> {
        self.proxy.quit().await?;
        Ok(())
    }
}
