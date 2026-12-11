//! GNOME Wayland integration. X11 sessions keep their existing native backends.

mod bridge;
pub(crate) mod installation;

pub(crate) use bridge::{
    describe_selection, focus_window, init, last_write_generation, paste_target, read_selection,
    recall_target, remember_target, set_shortcuts, write_selection,
};

/// The session type is authoritative even when XWayland also exposes DISPLAY.
pub(crate) fn is_wayland() -> bool {
    let session = std::env::var("XDG_SESSION_TYPE").ok();
    let display = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|value| !value.is_empty());
    wayland_session(session.as_deref(), display)
}

pub(crate) fn is_gnome_wayland() -> bool {
    is_wayland()
        && std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|desktop| {
            desktop
                .split(':')
                .any(|name| name.eq_ignore_ascii_case("GNOME"))
        })
}

fn wayland_session(session: Option<&str>, wayland_display: bool) -> bool {
    match session {
        Some("wayland") => true,
        Some("x11") => false,
        _ => wayland_display,
    }
}

#[cfg(test)]
mod tests {
    use super::wayland_session;

    #[test]
    fn detects_the_session_before_falling_back_to_the_display() {
        assert!(wayland_session(Some("wayland"), false));
        assert!(!wayland_session(Some("x11"), true));
        assert!(wayland_session(None, true));
        assert!(!wayland_session(Some("tty"), false));
    }
}
