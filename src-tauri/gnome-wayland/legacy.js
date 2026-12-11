const { Clutter, Gio, GLib, Meta, Shell } = imports.gi;
const Main = imports.ui.main;

let bridge;

// biome-ignore lint/correctness/noUnusedVariables: The legacy GNOME Shell loader calls init.
function init() {}

// biome-ignore lint/correctness/noUnusedVariables: The legacy GNOME Shell loader calls enable.
function enable() {
  bridge = createBridge({ Clutter, Gio, GLib, Main, Meta, Shell });
  bridge.enable();
}

// biome-ignore lint/correctness/noUnusedVariables: The legacy GNOME Shell loader calls disable.
function disable() {
  bridge?.disable();
  bridge = null;
}
