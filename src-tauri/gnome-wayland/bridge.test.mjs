import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { runInNewContext } from "node:vm";

const source = readFileSync(new URL("./bridge.js", import.meta.url), "utf8");

function setup() {
  const notifications = [];
  const recordedKeys = [];
  const released = [];
  const owner = ":1.2";
  const app = fakeWindow(42);
  const original = fakeWindow(17);
  const other = fakeWindow(18);
  let nextShortcut = 0;
  let clock = 1;
  let formats = [];

  const display = {
    focus_window: original,
    grab_accelerator(value) {
      return value === "taken" ? 0 : ++nextShortcut;
    },
    ungrab_accelerator(id) {
      released.push(id);
    },
  };
  const keyboard = {
    notify_keyval(_time, key, state) {
      recordedKeys.push([key, state]);
    },
  };
  const global = {
    display,
    get_pointer() {
      return [0, 0, 0];
    },
    stage: {
      context: {
        get_backend() {
          return {
            get_default_seat() {
              return {
                create_virtual_device() {
                  return keyboard;
                },
              };
            },
          };
        },
      },
    },
  };
  const Main = {
    activateWindow(window) {
      display.focus_window = window;
    },
    sessionMode: {},
    wm: { allowKeybinding() {} },
  };

  const createBridge = runInNewContext(`${source}\ncreateBridge`, {
    global,
    imports: { gi: { GioUnix: {} } },
  });
  const bridge = createBridge({
    Clutter: {
      InputDeviceType: {},
      KEY_Control_L: 65507,
      KEY_v: 118,
      KeyState: { PRESSED: "press", RELEASED: "release" },
      ModifierType: {},
    },
    Gio: {},
    GLib: {
      get_monotonic_time() {
        return clock;
      },
      timeout_add(_priority, interval, callback) {
        clock += interval * 1000;
        callback();
      },
      uuid_string_random() {
        return "01020304-0000-4000-8000-000000000001";
      },
      Variant: class {
        constructor(signature, value) {
          this.signature = signature;
          this.value = value;
        }
      },
    },
    Main,
    Meta: {
      external_binding_name_for_action(id) {
        return `external-${id}`;
      },
      KeyBindingFlags: { IGNORE_AUTOREPEAT: 1, NONE: 0, TRIGGER_RELEASE: 2 },
      SelectionType: { SELECTION_CLIPBOARD: 0 },
    },
    Shell: { ActionMode: { NONE: 0, NORMAL: 1 } },
  });
  bridge._appOwner = owner;
  bridge._appPid = app.get_pid();
  bridge._generation = 1;
  bridge._lifetime = { is_cancelled: () => false };
  bridge._reads = new Set();
  bridge._selection = { get_mimetypes: () => formats };
  bridge._shortcuts = new Map();
  bridge._notify = (method, args) => notifications.push([method, args]);

  return {
    app,
    bridge,
    display,
    Main,
    notifications,
    original,
    other,
    owner,
    recordedKeys,
    released,
    selection(value) {
      formats = value;
      bridge._ownerChanged(0, {});
    },
  };
}

function fakeWindow(pid) {
  return {
    connect() {
      return 1;
    },
    disconnect() {},
    get_pid() {
      return pid;
    },
  };
}

test("history recalls a saved target and never retargets a newer focus", () => {
  const { app, bridge, display, other } = setup();
  assert.equal(bridge._recallTarget(), 0);
  const original = bridge._rememberTarget();
  assert.notEqual(original, 0);
  display.focus_window = app;
  assert.equal(bridge._recallTarget(), original);
  display.focus_window = other;
  assert.equal(bridge._recallTarget(), 0);
  bridge._focusChanged();
  assert.equal(bridge._recallTarget(), 0);
});

test("paste requires the saved focus and published generation", async () => {
  const { app, bridge, display, Main, original, other, recordedKeys } = setup();
  const token = bridge._rememberTarget();
  bridge._ownedSelection = {};
  display.focus_window = app;
  assert.equal(await bridge._pasteTarget(token, 99), false);
  display.focus_window = other;
  assert.equal(await bridge._pasteTarget(token, bridge._generation), false);
  display.focus_window = app;
  Main.sessionMode.isLocked = true;
  assert.equal(await bridge._pasteTarget(token, bridge._generation), false);
  assert.deepEqual(recordedKeys, []);

  Main.sessionMode.isLocked = false;
  Main.activateWindow = () => {
    display.focus_window = other;
  };
  assert.equal(await bridge._pasteTarget(token, bridge._generation), false);
  assert.deepEqual(recordedKeys, []);

  display.focus_window = app;
  Main.activateWindow = () => {
    display.focus_window = original;
  };
  assert.equal(await bridge._pasteTarget(token, bridge._generation), true);
  assert.deepEqual(recordedKeys, [
    [65507, "press"],
    [118, "press"],
    [118, "release"],
    [65507, "release"],
  ]);
});

test("GTK marker requires a focused reservation and cannot be confirmed after clipboard replacement", async () => {
  const { app, bridge, display, notifications, selection } = setup();
  const nonce =
    "application/vnd.ecopastesuper.clipboard-owner.12345678123456781234567812345678";
  assert.equal(bridge._expectGtkSelection(nonce), false);
  selection([nonce]);
  assert.equal(notifications.length, 1);
  assert.equal(await bridge._confirmGtkSelection(nonce), 0);

  display.focus_window = app;
  assert.equal(bridge._expectGtkSelection(nonce), true);
  selection(["text/plain", nonce]);
  assert.equal(notifications.length, 1);
  assert.equal(await bridge._confirmGtkSelection(nonce), bridge._generation);
  selection(["text/plain"]);
  assert.equal(bridge._gtkGeneration, 0);

  assert.equal(bridge._expectGtkSelection(nonce), true);
  selection(["text/plain", nonce]);
  selection(["text/plain"]);
  assert.equal(await bridge._confirmGtkSelection(nonce), 0);
});

test("shortcut collisions are reported and paste-plain on our own window has no target", () => {
  const { app, bridge, display, notifications, released } = setup();
  assert.deepEqual(
    Array.from(
      bridge._setShortcuts([
        ["paste_plain", "<Control><Shift>v"],
        ["open_clipboard", "taken"],
      ]),
    ),
    ["open_clipboard"],
  );
  bridge._acceleratorActivated(1);
  const [first, args] = notifications.shift();
  assert.equal(first, "ShortcutActivated");
  assert.equal(args.signature, "(su)");
  assert.equal(args.value[0], "paste_plain");
  assert.notEqual(args.value[1], 0);

  display.focus_window = app;
  bridge._acceleratorActivated(1);
  assert.equal(notifications[0][1].value[1], 0);
  bridge._appDisappeared();
  assert.deepEqual(released, [1]);
});

test("the DBus dispatcher rejects a sender that does not own the app bus name", async () => {
  const { bridge, owner } = setup();
  const replies = [];
  bridge._queryBus = async () => owner;
  await bridge._dispatch(
    {
      get_sender: () => ":1.3",
      return_dbus_error: (_name, message) => replies.push(message),
      return_value: () => assert.fail("Rogue peer received a reply"),
    },
    "(u)",
    () => assert.fail("Rogue peer executed a command"),
  );
  assert.deepEqual(replies, ["Unauthorized clipboard companion"]);
});
