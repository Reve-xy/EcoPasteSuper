use anyhow::{ensure, Context, Result};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{ConnectionExt as _, KEY_PRESS_EVENT, KEY_RELEASE_EVENT};
use x11rb::protocol::xtest::ConnectionExt as _;

const CONTROL_LEFT: u32 = 0xffe3;
const CONTROL_RIGHT: u32 = 0xffe4;
const LOWERCASE_V: u32 = b'v' as u32;

/// Send Ctrl+V to the current X11 focus using the server's keyboard mapping.
pub fn simulate_paste() -> crate::core::Result<()> {
    simulate_paste_with_check(|| Ok(()))
}

/// Recheck the target immediately before sending keys to the active window.
pub(crate) fn simulate_paste_with_check(
    check_focus: impl FnOnce() -> Result<()>,
) -> crate::core::Result<()> {
    inject_paste(check_focus).map_err(Into::into)
}

fn inject_paste(check_focus: impl FnOnce() -> Result<()>) -> Result<()> {
    let (connection, screen) = x11rb::connect(None)?;
    let setup = connection.setup();
    let mapping = connection
        .get_keyboard_mapping(setup.min_keycode, setup.max_keycode - setup.min_keycode + 1)?
        .reply()?;
    ensure!(
        mapping.keysyms_per_keycode > 0,
        "X11 keyboard mapping is empty"
    );
    let key_at = |symbol| {
        mapping
            .keysyms
            .chunks_exact(usize::from(mapping.keysyms_per_keycode))
            .position(|symbols| symbols.contains(&symbol))
            .map(|index| setup.min_keycode + index as u8)
    };
    let left = key_at(CONTROL_LEFT);
    let right = key_at(CONTROL_RIGHT);
    let control = left.or(right).context("X11 Control key is unavailable")?;
    let v = key_at(LOWERCASE_V).context("X11 V key is unavailable")?;
    let pressed = connection.query_keymap()?.reply()?.keys;
    let control_pressed = [left, right].into_iter().flatten().any(|key| {
        let index = usize::from(key);
        pressed[index / 8] & (1 << (index % 8)) != 0
    });
    let root = setup.roots[screen].root;
    let send = |event, key| -> Result<()> {
        connection
            .xtest_fake_input(event, key, 0, root, 0, 0, 0)?
            .check()?;
        Ok(())
    };

    check_focus()?;
    if !control_pressed {
        send(KEY_PRESS_EVENT, control)?;
    }
    let key_result = send(KEY_PRESS_EVENT, v).and_then(|()| send(KEY_RELEASE_EVENT, v));
    let control_result = if control_pressed {
        Ok(())
    } else {
        send(KEY_RELEASE_EVENT, control)
    };
    key_result.and(control_result)
}
