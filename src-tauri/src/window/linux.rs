use std::sync::Mutex;
use std::time::Duration;

use anyhow::{anyhow, bail, Context};
use tauri::AppHandle;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ClientMessageEvent, ConnectionExt as _, EventMask, Window,
};
use x11rb::rust_connection::RustConnection;

use crate::core::Result;

static HISTORY_TARGET: Mutex<Option<X11PasteTarget>> = Mutex::new(None);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum HistoryPasteTarget {
    X11(X11PasteTarget),
    Wayland(u32),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct X11PasteTarget {
    window: Window,
    pid: u32,
}

impl HistoryPasteTarget {
    /// Preserve the application that had focus when opening history.
    pub(super) fn remember() {
        if crate::gnome_wayland::is_wayland() {
            if let Err(err) = crate::gnome_wayland::remember_target() {
                log::debug!("could not remember the Wayland paste target: {err}");
            }
            return;
        }

        let target = X11Focus::connect()
            .and_then(|focus| focus.foreground())
            .ok()
            .flatten()
            .filter(|target| target.pid != std::process::id());
        *HISTORY_TARGET
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = target;
    }

    pub(crate) fn capture(_app: &AppHandle) -> Option<Self> {
        if crate::gnome_wayland::is_wayland() {
            let token = crate::gnome_wayland::recall_target().ok()?;
            return (token != 0).then_some(Self::Wayland(token));
        }

        let foreground = X11Focus::connect().ok()?.foreground().ok()??;
        if foreground.pid != std::process::id() {
            return Some(Self::X11(foreground));
        }

        HISTORY_TARGET
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .map(Self::X11)
    }

    /// Activate the recorded window and verify focus before delivering any keys.
    pub(crate) async fn paste(self, app: &AppHandle, generation: Option<u32>) -> Result<()> {
        match self {
            Self::X11(target) => target.paste().await?,
            Self::Wayland(token) => {
                let generation = generation.context("missing Wayland clipboard write")?;
                tauri::async_runtime::spawn_blocking(move || {
                    crate::gnome_wayland::paste_target(token, generation)
                })
                .await
                .map_err(anyhow::Error::from)??;
            }
        }

        if !super::is_clipboard_window_pinned() {
            if let Err(error) = super::hide_window(app, super::CLIPBOARD_WINDOW_LABEL) {
                log::warn!("hide clipboard window after paste failed: {error}");
            }
        }
        Ok(())
    }
}

impl X11PasteTarget {
    async fn paste(self) -> Result<()> {
        let focus = X11Focus::connect()?;
        if focus.foreground()? != Some(self) {
            focus.activate(self)?;
            for _ in 0..15 {
                let current = focus.foreground()?;
                if current == Some(self) {
                    break;
                }
                if current.is_some_and(|window| window.pid != std::process::id()) {
                    return Err(anyhow!("focus moved to a different X11 application").into());
                }
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        }
        if focus.foreground()? != Some(self) {
            return Err(anyhow!("the X11 paste target did not receive focus").into());
        }

        crate::keystroke::simulate_paste_with_check(|| {
            if focus.foreground()? != Some(self) {
                bail!("focus changed before X11 paste");
            }
            Ok(())
        })?;
        Ok(())
    }
}

struct X11Focus {
    connection: RustConnection,
    root: Window,
    active: Atom,
    window_pid: Atom,
}

impl X11Focus {
    fn connect() -> anyhow::Result<Self> {
        let (connection, screen) = x11rb::connect(None)?;
        let root = connection.setup().roots[screen].root;
        let active = connection
            .intern_atom(false, b"_NET_ACTIVE_WINDOW")?
            .reply()?
            .atom;
        let window_pid = connection.intern_atom(false, b"_NET_WM_PID")?.reply()?.atom;
        Ok(Self {
            connection,
            root,
            active,
            window_pid,
        })
    }

    fn property(
        &self,
        window: Window,
        property: Atom,
        kind: AtomEnum,
    ) -> anyhow::Result<Option<u32>> {
        let reply = self
            .connection
            .get_property(false, window, property, kind, 0, 1)?
            .reply()?;
        Ok(reply
            .value32()
            .and_then(|mut values| values.next())
            .filter(|value| *value != 0))
    }

    fn foreground(&self) -> anyhow::Result<Option<X11PasteTarget>> {
        let Some(window) = self.property(self.root, self.active, AtomEnum::WINDOW)? else {
            return Ok(None);
        };
        let pid = self.property(window, self.window_pid, AtomEnum::CARDINAL)?;
        Ok(pid.map(|pid| X11PasteTarget { window, pid }))
    }

    /// EWMH activation is requested from the window manager only while EcoPaste owns focus.
    fn activate(&self, target: X11PasteTarget) -> anyhow::Result<()> {
        let front = self.foreground()?.context("no active X11 window")?;
        if front.pid != std::process::id()
            || self.property(target.window, self.window_pid, AtomEnum::CARDINAL)?
                != Some(target.pid)
        {
            bail!("the recorded X11 paste target is no longer available");
        }
        let event =
            ClientMessageEvent::new(32, target.window, self.active, [2, 0, front.window, 0, 0]);
        self.connection
            .send_event(
                false,
                self.root,
                EventMask::SUBSTRUCTURE_NOTIFY | EventMask::SUBSTRUCTURE_REDIRECT,
                event,
            )?
            .check()?;
        Ok(())
    }
}
