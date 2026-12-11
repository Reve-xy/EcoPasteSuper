use std::{
    cell::Cell,
    fs::File,
    io::{Read, Seek, Write},
    os::fd::AsFd,
    sync::{mpsc, Mutex, OnceLock},
    time::{Duration, Instant},
};

use tauri::AppHandle;
use zbus::{blocking::Connection, message::Header, zvariant::Fd};

use crate::{
    core::{AppError, Result},
    i18n::commands::{Key, Message},
};

pub(super) const SHELL_BUS: &str = "org.gnome.Shell";
pub(super) const SHELL_PATH: &str = "/org/gnome/Shell";
const GNOME_PATH: &str = "/com/reve/EcoPasteSuper/Gnome";
const GNOME_INTERFACE: &str = "com.reve.EcoPasteSuper.Gnome";
const APP_BUS: &str = "com.reve.EcoPasteSuper.Wayland";
const APP_PATH: &str = "/com/reve/EcoPasteSuper/Wayland";
const PROTOCOL_VERSION: u32 = 1;

static SESSION: OnceLock<Connection> = OnceLock::new();
static APP: OnceLock<AppHandle> = OnceLock::new();
static PUBLISH: Mutex<()> = Mutex::new(());

thread_local! {
    static WRITE_GENERATION: Cell<Option<u32>> = const { Cell::new(None) };
}

#[derive(Clone)]
struct ShellEvents(AppHandle);

#[zbus::interface(name = "com.reve.EcoPasteSuper.Wayland")]
impl ShellEvents {
    async fn selection_changed(
        &self,
        #[zbus(connection)] connection: &zbus::Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> zbus::fdo::Result<()> {
        verify_shell(connection, &header).await?;
        crate::clipboard::gnome_selection_changed(&self.0);
        Ok(())
    }

    async fn bridge_changed(
        &self,
        #[zbus(connection)] connection: &zbus::Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> zbus::fdo::Result<()> {
        verify_shell(connection, &header).await?;
        crate::clipboard::gnome_bridge_changed(&self.0);
        let app = self.0.clone();
        tauri::async_runtime::spawn_blocking(move || crate::shortcut::gnome_bridge_changed(&app));
        Ok(())
    }

    async fn shortcut_activated(
        &self,
        action: String,
        target: u32,
        #[zbus(connection)] connection: &zbus::Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> zbus::fdo::Result<()> {
        verify_shell(connection, &header).await?;
        let app = self.0.clone();
        tauri::async_runtime::spawn_blocking(move || {
            crate::shortcut::gnome_shortcut_activated(&app, &action, target);
        });
        Ok(())
    }
}

/// Only the process that owns the current GNOME Shell name can notify the application.
async fn verify_shell(connection: &zbus::Connection, header: &Header<'_>) -> zbus::fdo::Result<()> {
    let name = zbus::names::BusName::from_static_str(SHELL_BUS)
        .map_err(|error| zbus::fdo::Error::Failed(error.to_string()))?;
    let shell = zbus::fdo::DBusProxy::new(connection)
        .await?
        .get_name_owner(name)
        .await?;
    if header
        .sender()
        .is_some_and(|sender| sender.as_str() == shell.as_str())
    {
        return Ok(());
    }
    Err(zbus::fdo::Error::AccessDenied(
        "GNOME Shell sender required".into(),
    ))
}

/// Own the application bus name before requesting shortcuts or any clipboard data.
pub(crate) fn init(app: &AppHandle) {
    if !super::is_gnome_wayland() {
        return;
    }
    let _ = APP.set(app.clone());
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let start = || {
            zbus::blocking::connection::Builder::session()?
                .serve_at(APP_PATH, ShellEvents(app.clone()))?
                .name(APP_BUS)?
                .method_timeout(Duration::from_secs(5))
                .build()
        };
        match start() {
            Ok(connection) => {
                if SESSION.set(connection).is_ok() {
                    crate::clipboard::gnome_bridge_changed(&app);
                    crate::shortcut::gnome_bridge_changed(&app);
                }
            }
            Err(error) => log::warn!("GNOME Wayland session bus unavailable: {error}"),
        }
    });
}

pub(super) fn connected() -> bool {
    call::<_, u32>("GetVersion", &()).is_ok_and(|actual| actual == PROTOCOL_VERSION)
}

pub(crate) fn describe_selection() -> Result<(u32, Vec<String>)> {
    call("DescribeSelection", &())
}

/// Return an entire MIME stream from one selection generation, subject to the caller's limit.
pub(crate) fn read_selection(
    generation: u32,
    mime: &str,
    maximum_bytes: Option<u64>,
) -> Result<Vec<u8>> {
    let mut file = clipboard_file()?;
    let read_limit = maximum_bytes.map_or(0, |limit| limit.min((1 << 53) - 2));
    let received: bool = call(
        "ReadSelection",
        &(generation, mime, read_limit, Fd::from(file.as_fd())),
    )?;
    if !received {
        return Err(clipboard_error());
    }
    read_clipboard_file(&mut file, maximum_bytes).map_err(|error| {
        log::debug!("GNOME Wayland clipboard read: {error}");
        clipboard_error()
    })
}

fn read_clipboard_file(file: &mut File, maximum_bytes: Option<u64>) -> std::io::Result<Vec<u8>> {
    file.seek(std::io::SeekFrom::Start(0))?;
    let mut bytes = Vec::new();
    if let Some(limit) = maximum_bytes {
        if file.metadata()?.len() > limit {
            return Err(std::io::Error::other("selection exceeds the capture limit"));
        }
        file.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > limit {
            return Err(std::io::Error::other("selection exceeds the capture limit"));
        }
    } else {
        file.read_to_end(&mut bytes)?;
    }
    Ok(bytes)
}

/// Offer complete native formats through private descriptors that are never named on the bus.
pub(crate) fn write_selection(offers: Vec<(String, Vec<u8>)>) -> Result<u32> {
    WRITE_GENERATION.set(None);
    let _publish = if gtk::is_initialized_main_thread() {
        PUBLISH.try_lock().map_err(|_| clipboard_write_error())?
    } else {
        PUBLISH.lock().unwrap_or_else(|error| error.into_inner())
    };
    let generation = match offers.as_slice() {
        [] => return Err(clipboard_write_error()),
        [(mime, bytes)] => write_shell_selection(mime, bytes)?,
        _ => write_gtk_selection(offers)?,
    };
    if generation == 0 {
        return Err(clipboard_write_error());
    }
    WRITE_GENERATION.set(Some(generation));
    Ok(generation)
}

fn write_shell_selection(mime: &str, bytes: &[u8]) -> Result<u32> {
    let mut file = clipboard_file()?;
    file.write_all(bytes)
        .and_then(|()| file.seek(std::io::SeekFrom::Start(0)).map(|_| ()))
        .map_err(|error| {
            log::debug!("GNOME Wayland clipboard offer: {error}");
            clipboard_write_error()
        })?;
    let offer = [(mime, Fd::from(file.as_fd()))];
    call("WriteSelection", &(&offer[..],))
}

/// GTK owns all offered formats. The Shell confirms the resulting selection before paste.
fn write_gtk_selection(mut offers: Vec<(String, Vec<u8>)>) -> Result<u32> {
    let marker = format!(
        "application/vnd.ecopastesuper.clipboard-owner.{}",
        uuid::Uuid::new_v4().simple()
    );
    if !call::<_, bool>("ExpectGtkSelection", &(&marker,))? {
        return Err(clipboard_write_error());
    }
    offers.push((marker.clone(), Vec::new()));

    if gtk::is_initialized_main_thread() {
        if !publish_gtk_formats(offers) {
            return Err(clipboard_write_error());
        }
    } else {
        let app = APP.get().ok_or_else(clipboard_write_error)?;
        let (sent, received) = mpsc::sync_channel(1);
        let timeout = Duration::from_millis(550);
        let expires = Instant::now() + timeout;
        app.run_on_main_thread(move || {
            let accepted = Instant::now() < expires && publish_gtk_formats(offers);
            let _ = sent.send(accepted);
        })
        .map_err(|_| clipboard_write_error())?;
        if !received.recv_timeout(timeout).unwrap_or(false) {
            return Err(clipboard_write_error());
        }
    }
    call("ConfirmGtkSelection", &(&marker,))
}

fn publish_gtk_formats(offers: Vec<(String, Vec<u8>)>) -> bool {
    let Some(display) = gtk::gdk::Display::default() else {
        return false;
    };
    let targets: Vec<_> = offers
        .iter()
        .enumerate()
        .map(|(index, (mime, _))| {
            gtk::TargetEntry::new(mime, gtk::TargetFlags::empty(), index as u32)
        })
        .collect();
    let clipboard = gtk::Clipboard::get(&gtk::gdk::SELECTION_CLIPBOARD);
    let accepted = clipboard.set_with_data(&targets, move |_, selection, index| {
        if let Some((mime, bytes)) = offers.get(index as usize) {
            selection.set(&gtk::gdk::Atom::intern(mime), 8, bytes);
        }
    });
    display.flush();
    accepted
}

/// Consume the generation produced by the immediately preceding write on this thread.
pub(crate) fn last_write_generation() -> Option<u32> {
    WRITE_GENERATION.take()
}

pub(crate) fn set_shortcuts(bindings: &[(String, String)]) -> Result<Vec<String>> {
    call("SetShortcuts", &(bindings,))
}

pub(crate) fn remember_target() -> Result<u32> {
    call("RememberTarget", &())
}

pub(crate) fn recall_target() -> Result<u32> {
    call("RecallTarget", &())
}

pub(crate) fn paste_target(target: u32, generation: u32) -> Result<()> {
    if call::<_, bool>("PasteTarget", &(target, generation))? {
        Ok(())
    } else {
        Err(clipboard_error())
    }
}

/// Apply GNOME's focus policy to a window already requested by a user action.
pub(crate) fn focus_window(title: &str) {
    if title.is_empty() || SESSION.get().is_none() {
        return;
    }
    let title = title.to_owned();
    tauri::async_runtime::spawn_blocking(move || {
        let _ = call::<_, bool>("FocusAppWindow", &(title,));
    });
}

fn clipboard_file() -> Result<File> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|path| !path.is_empty())
        .map_or_else(tempfile::tempfile, tempfile::tempfile_in)
        .map_err(|error| {
            log::debug!("GNOME Wayland clipboard descriptor: {error}");
            clipboard_error()
        })
}

fn call<B, R>(method: &str, body: &B) -> Result<R>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
    R: for<'de> zbus::zvariant::DynamicDeserialize<'de>,
{
    let connection = SESSION.get().ok_or_else(clipboard_error)?;
    let response = connection
        .call_method(
            Some(SHELL_BUS),
            GNOME_PATH,
            Some(GNOME_INTERFACE),
            method,
            body,
        )
        .and_then(|message| message.body().deserialize());
    response.map_err(|error| {
        log::debug!("GNOME Wayland {method}: {error}");
        clipboard_error()
    })
}

fn clipboard_error() -> AppError {
    AppError::Other(anyhow::Error::new(Message::new(
        Key::GnomeWaylandIntegrationUnavailable,
    )))
}

fn clipboard_write_error() -> AppError {
    AppError::Other(anyhow::Error::new(Message::new(
        Key::GnomeWaylandClipboardWriteFailed,
    )))
}

#[cfg(test)]
mod tests {
    use super::read_clipboard_file;
    use std::io::Write;

    #[test]
    fn descriptor_reader_checks_the_cap_and_preserves_binary_content() {
        let original = [0, 1, 127, 255];
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&original).unwrap();
        assert!(read_clipboard_file(&mut file, Some(3)).is_err());
        assert_eq!(read_clipboard_file(&mut file, Some(4)).unwrap(), original);
        assert_eq!(read_clipboard_file(&mut file, None).unwrap(), original);
    }
}
