const APP_BUS = "com.reve.EcoPasteSuper.Wayland";
const APP_PATH = "/com/reve/EcoPasteSuper/Wayland";
const BRIDGE_PATH = "/com/reve/EcoPasteSuper/Gnome";
const BRIDGE_INTERFACE = "com.reve.EcoPasteSuper.Gnome";
const DBUS = "org.freedesktop.DBus";
const DBUS_PATH = "/org/freedesktop/DBus";
const TRANSFER_TIMEOUT_MS = 4000;
const GTK_MARKER =
  /^application\/vnd\.ecopastesuper\.clipboard-owner\.[0-9a-f]{32}$/;
const ACTIONS = new Set(["open_clipboard", "open_preference", "paste_plain"]);

const INTERFACE = `<node><interface name="${BRIDGE_INTERFACE}">
  <method name="GetVersion"><arg type="u" direction="out"/></method>
  <method name="DescribeSelection">
    <arg type="u" direction="out"/><arg type="as" direction="out"/>
  </method>
  <method name="ReadSelection">
    <arg type="u" direction="in"/><arg type="s" direction="in"/>
    <arg type="t" direction="in"/><arg type="h" direction="in"/>
    <arg type="b" direction="out"/>
  </method>
  <method name="WriteSelection">
    <arg type="a(sh)" direction="in"/><arg type="u" direction="out"/>
  </method>
  <method name="ExpectGtkSelection">
    <arg type="s" direction="in"/><arg type="b" direction="out"/>
  </method>
  <method name="ConfirmGtkSelection">
    <arg type="s" direction="in"/><arg type="u" direction="out"/>
  </method>
  <method name="SetShortcuts">
    <arg type="a(ss)" direction="in"/><arg type="as" direction="out"/>
  </method>
  <method name="RememberTarget"><arg type="u" direction="out"/></method>
  <method name="RecallTarget"><arg type="u" direction="out"/></method>
  <method name="PasteTarget">
    <arg type="u" direction="in"/><arg type="u" direction="in"/>
    <arg type="b" direction="out"/>
  </method>
  <method name="FocusAppWindow">
    <arg type="s" direction="in"/><arg type="b" direction="out"/>
  </method>
</interface></node>`;

let clipboardSerial = 0;
let focusSerial = 0;

// biome-ignore lint/correctness/noUnusedVariables: Evaluated together with the GNOME version's loader.
function createBridge({ Clutter, Gio, GLib, Meta, Shell, Main }) {
  const clipboard = Meta.SelectionType.SELECTION_CLIPBOARD;
  const fileForFd = (fd) => Gio.File.new_for_path(`/proc/self/fd/${fd}`);
  const now = () => GLib.get_monotonic_time();

  // GLib 2.80 moved the Unix stream classes to the GioUnix introspection namespace.
  let unixOutputStream;
  try {
    unixOutputStream = imports.gi.GioUnix.OutputStream;
  } catch {
    unixOutputStream = Gio.UnixOutputStream;
  }

  function closeStream(stream) {
    try {
      stream.close(null);
    } catch {
      // A one-shot stream must still fall out of scope after a close error.
    }
  }

  function validMime(mime) {
    return mime.length > 0 && mime.length <= 255 && /^[\x20-\x7e]+$/.test(mime);
  }

  function checkedFd(invocation, handle) {
    const list = invocation.get_message().get_unix_fd_list();
    const fd = list?.get(handle);
    if (fd === undefined) throw new Error("Missing clipboard file descriptor");
    try {
      const info = fileForFd(fd).query_info(
        "standard::type",
        Gio.FileQueryInfoFlags.NONE,
        null,
      );
      if (info.get_file_type() !== Gio.FileType.REGULAR)
        throw new Error("Clipboard transport requires a regular file");
      return fd;
    } catch (error) {
      GLib.close(fd);
      throw error;
    }
  }

  function nextSerial(serial) {
    if (serial === 0)
      return Number.parseInt(GLib.uuid_string_random().slice(0, 8), 16) || 1;
    return (serial + 1) >>> 0 || 1;
  }

  const MODIFIERS =
    Clutter.ModifierType.SHIFT_MASK |
    Clutter.ModifierType.CONTROL_MASK |
    Clutter.ModifierType.MOD1_MASK |
    Clutter.ModifierType.MOD4_MASK |
    Clutter.ModifierType.MOD5_MASK |
    Clutter.ModifierType.SUPER_MASK |
    Clutter.ModifierType.HYPER_MASK |
    Clutter.ModifierType.META_MASK;

  return new (class {
    enable() {
      if (Meta.is_wayland_compositor?.() === false) return;

      this._lifetime = new Gio.Cancellable();
      this._generation = clipboardSerial = nextSerial(clipboardSerial);
      this._gtkGeneration = 0;
      this._reads = new Set();
      this._shortcuts = new Map();
      try {
        this._selection = global.display.get_selection();
        this._selectionId = this._selection.connect(
          "owner-changed",
          (_selection, type, source) => this._ownerChanged(type, source),
        );
        this._acceleratorId = global.display.connect(
          "accelerator-activated",
          (_display, id) => this._acceleratorActivated(id),
        );
        this._focusId = global.display.connect("notify::focus-window", () =>
          this._focusChanged(),
        );
        this._sessionId = Main.sessionMode.connect?.("updated", () => {
          if (Main.sessionMode.isLocked || Main.sessionMode.isGreeter) {
            this._clearTarget();
            this._gtkReservation = null;
            this._gtkGeneration = 0;
            this._cancelReads();
          }
        });
        this._export();
        this._watchId = Gio.bus_watch_name_on_connection(
          Gio.DBus.session,
          APP_BUS,
          Gio.BusNameWatcherFlags.NONE,
          (_connection, _name, owner) => {
            if (!this._lifetime.is_cancelled()) {
              this._appOwner = owner;
              this._notify("BridgeChanged");
            }
          },
          () => this._appDisappeared(),
        );
      } catch (error) {
        this.disable();
        throw error;
      }
    }

    disable() {
      if (!this._lifetime || this._lifetime.is_cancelled()) return;
      this._lifetime.cancel();
      this._cancelReads();
      if (this._watchId) Gio.bus_unwatch_name(this._watchId);
      this._exported?.unexport();
      if (this._acceleratorId) global.display.disconnect(this._acceleratorId);
      if (this._focusId) global.display.disconnect(this._focusId);
      if (this._sessionId) Main.sessionMode.disconnect(this._sessionId);
      if (this._selectionId) this._selection.disconnect(this._selectionId);
      this._clearTarget();
      this._releaseShortcuts();
      this._clearOwnedSelection();
      this._keyboard = null;
      this._notify("BridgeChanged");
      this._appOwner = null;
      this._appPid = null;
    }

    _export() {
      const methods = {
        ConfirmGtkSelectionAsync: ([marker], call) =>
          this._dispatch(call, "(u)", async () => [
            await this._confirmGtkSelection(marker),
          ]),
        DescribeSelectionAsync: (_args, call) =>
          this._dispatch(call, "(uas)", () => [
            this._generation,
            this._desktopReady()
              ? this._mimes().filter((mime) => !GTK_MARKER.test(mime))
              : [],
          ]),
        ExpectGtkSelectionAsync: ([marker], call) =>
          this._dispatch(call, "(b)", () => [this._expectGtkSelection(marker)]),
        FocusAppWindowAsync: ([title], call) =>
          this._dispatch(call, "(b)", async () => [
            await this._focusAppWindow(title),
          ]),
        GetVersionAsync: (_args, call) =>
          call.return_value(new GLib.Variant("(u)", [1])),
        PasteTargetAsync: ([token, generation], call) =>
          this._dispatch(call, "(b)", async () => [
            await this._pasteTarget(token, generation),
          ]),
        ReadSelectionAsync: ([generation, mime, max, handle], call) =>
          this._dispatch(call, "(b)", async () => [
            await this._readSelection(generation, mime, max, handle, call),
          ]),
        RecallTargetAsync: (_args, call) =>
          this._dispatch(call, "(u)", () => [this._recallTarget()]),
        RememberTargetAsync: (_args, call) =>
          this._dispatch(call, "(u)", () => [this._rememberTarget()]),
        SetShortcutsAsync: ([shortcuts], call) =>
          this._dispatch(call, "(as)", () => [this._setShortcuts(shortcuts)]),
        WriteSelectionAsync: ([offers], call) =>
          this._dispatch(call, "(u)", async () => [
            await this._writeSelection(offers, call),
          ]),
      };
      const exported = Gio.DBusExportedObject.wrapJSObject(INTERFACE, methods);
      exported.export(Gio.DBus.session, BRIDGE_PATH);
      this._exported = exported;
    }

    /** Authenticate the unique bus sender before touching the desktop. */
    async _dispatch(call, signature, execute) {
      try {
        const sender = call.get_sender();
        const owner = await this._queryBus("GetNameOwner", APP_BUS, "(s)");
        if (sender !== owner || owner !== this._appOwner)
          throw new Error("Unauthorized clipboard companion");
        if (owner !== this._verifiedOwner) {
          const pid = await this._queryBus(
            "GetConnectionUnixProcessID",
            owner,
            "(u)",
          );
          if (owner !== this._appOwner)
            throw new Error("Clipboard companion disconnected");
          this._appPid = pid;
          this._verifiedOwner = owner;
        }
        if (this._lifetime.is_cancelled())
          throw new Error("GNOME clipboard companion is disabled");
        const result = await execute();
        call.return_value(new GLib.Variant(signature, result));
      } catch (error) {
        call.return_dbus_error(`${BRIDGE_INTERFACE}.Error`, error.message);
      }
    }

    _queryBus(method, value, signature) {
      return new Promise((resolve, reject) => {
        Gio.DBus.session.call(
          DBUS,
          DBUS_PATH,
          DBUS,
          method,
          new GLib.Variant("(s)", [value]),
          new GLib.VariantType(signature),
          Gio.DBusCallFlags.NO_AUTO_START,
          1000,
          this._lifetime,
          (connection, result) => {
            try {
              resolve(connection.call_finish(result).deep_unpack()[0]);
            } catch (error) {
              reject(error);
            }
          },
        );
      });
    }

    _notify(method, parameters = null) {
      if (!this._appOwner) return;
      Gio.DBus.session.call(
        this._appOwner,
        APP_PATH,
        APP_BUS,
        method,
        parameters,
        null,
        Gio.DBusCallFlags.NO_AUTO_START,
        1000,
        null,
        (connection, result) => {
          try {
            connection.call_finish(result);
          } catch {
            // The app can quit while a notification is queued.
          }
        },
      );
    }

    _appDisappeared() {
      this._appOwner = null;
      this._appPid = null;
      this._verifiedOwner = null;
      this._gtkReservation = null;
      this._cancelReads();
      this._clearTarget();
      this._releaseShortcuts();
    }

    _mimes() {
      return (this._selection.get_mimetypes(clipboard) ?? []).filter(validMime);
    }

    _ownerChanged(type, source) {
      if (type !== clipboard) return;

      this._generation = clipboardSerial = nextSerial(clipboardSerial);
      this._gtkGeneration = 0;
      this._cancelReads();
      if (source && source === this._ownedSelection) return;

      this._ownedSelection = null;
      const reservation = this._gtkReservation;
      if (
        reservation &&
        this._validGtkReservation(reservation) &&
        reservation.generation === 0
      ) {
        // GTK may temporarily release its current selection before offering the new one.
        if (!source) return;
        if (this._mimes().includes(reservation.marker)) {
          reservation.generation = this._generation;
          return;
        }
      }
      this._gtkReservation = null;
      if (this._desktopReady()) this._notify("SelectionChanged");
    }

    _cancelReads() {
      for (const cancellable of this._reads) cancellable.cancel();
    }

    /** Bound requests even when a clipboard owner stops answering. */
    _beginTransfer() {
      const cancellable = new Gio.Cancellable();
      this._reads.add(cancellable);
      let timeout = GLib.timeout_add(
        GLib.PRIORITY_DEFAULT,
        TRANSFER_TIMEOUT_MS,
        () => {
          timeout = 0;
          cancellable.cancel();
          return GLib.SOURCE_REMOVE;
        },
      );
      return {
        cancellable,
        finish: () => {
          this._reads.delete(cancellable);
          if (timeout) GLib.Source.remove(timeout);
        },
      };
    }

    async _readSelection(generation, mime, limit, handle, call) {
      if (
        !this._desktopReady() ||
        this._generation !== generation ||
        !validMime(mime) ||
        !this._mimes().includes(mime)
      )
        return false;

      const max = Number(limit);
      if (
        !Number.isSafeInteger(max) ||
        max < 0 ||
        max === Number.MAX_SAFE_INTEGER
      )
        throw new Error("Invalid clipboard byte limit");

      const fd = checkedFd(call, handle);
      const { cancellable, finish } = this._beginTransfer();
      let stream;
      try {
        stream = new unixOutputStream({ close_fd: true, fd });
        const transferred = await new Promise((resolve, reject) => {
          this._selection.transfer_async(
            clipboard,
            mime,
            max === 0 ? -1 : max + 1,
            stream,
            cancellable,
            (selection, result) => {
              try {
                resolve(selection.transfer_finish(result));
              } catch (error) {
                reject(error);
              }
            },
          );
        });
        return (
          transferred &&
          !cancellable.is_cancelled() &&
          this._desktopReady() &&
          this._generation === generation
        );
      } catch (error) {
        if (cancellable.is_cancelled()) return false;
        throw error;
      } finally {
        finish();
        if (stream) closeStream(stream);
        else GLib.close(fd);
      }
    }

    async _writeSelection(offers, call) {
      if (offers.length !== 1)
        throw new Error("Multiple clipboard formats must be published by GTK");
      const [[mime, handle]] = offers;
      if (!validMime(mime) || GTK_MARKER.test(mime))
        throw new Error("Invalid clipboard format");
      const fd = checkedFd(call, handle);
      const { cancellable, finish } = this._beginTransfer();
      const startGeneration = this._generation;
      const appOwner = this._appOwner;
      try {
        const file = fileForFd(fd);
        const bytes = await new Promise((resolve, reject) => {
          file.load_bytes_async(cancellable, (source, result) => {
            try {
              resolve(source.load_bytes_finish(result)[0]);
            } catch (error) {
              reject(error);
            }
          });
        });
        if (
          cancellable.is_cancelled() ||
          !this._desktopReady() ||
          this._appOwner !== appOwner ||
          this._generation !== startGeneration
        )
          throw new Error("Clipboard changed before publication");

        this._gtkReservation = null;
        const source = Meta.SelectionSourceMemory.new(mime, bytes);
        this._ownedSelection = source;
        this._selection.set_owner(clipboard, source);
        return this._generation;
      } finally {
        finish();
        GLib.close(fd);
      }
    }

    _validGtkReservation(reservation) {
      return (
        this._gtkReservation === reservation &&
        this._desktopReady() &&
        this._appOwner === reservation.owner &&
        now() < reservation.deadline &&
        this._isAppWindow(global.display.focus_window)
      );
    }

    _expectGtkSelection(marker) {
      if (!GTK_MARKER.test(marker))
        throw new Error("Invalid clipboard owner marker");
      if (
        !this._desktopReady() ||
        !this._isAppWindow(global.display.focus_window)
      )
        return false;
      this._gtkReservation = {
        deadline: now() + 1000000,
        generation: 0,
        marker,
        owner: this._appOwner,
      };
      return true;
    }

    async _confirmGtkSelection(marker) {
      const reservation = this._gtkReservation;
      if (!reservation || reservation.marker !== marker) return 0;

      const matches = () =>
        reservation.generation === this._generation &&
        this._mimes().includes(marker);
      const found = await this._waitUntil(
        matches,
        () => this._validGtkReservation(reservation),
        350,
      );
      if (!found || !this._validGtkReservation(reservation) || !matches())
        return 0;

      this._gtkReservation = null;
      this._gtkGeneration = this._generation;
      return this._gtkGeneration;
    }

    _clearOwnedSelection() {
      const source = this._ownedSelection;
      this._ownedSelection = null;
      this._gtkReservation = null;
      this._gtkGeneration = 0;
      if (source) this._selection.unset_owner(clipboard, source);
    }

    _setShortcuts(shortcuts) {
      this._releaseShortcuts();
      const rejected = [];
      for (const [action, accelerator] of shortcuts) {
        if (!ACTIONS.has(action)) {
          rejected.push(action);
          continue;
        }

        const flags =
          (Meta.KeyBindingFlags.IGNORE_AUTOREPEAT ??
            Meta.KeyBindingFlags.NONE) |
          (action === "paste_plain"
            ? (Meta.KeyBindingFlags.TRIGGER_RELEASE ??
              Meta.KeyBindingFlags.NONE)
            : Meta.KeyBindingFlags.NONE);
        const id = global.display.grab_accelerator(accelerator, flags);
        if (id === 0) {
          rejected.push(action);
          continue;
        }
        this._shortcuts.set(id, action);
        Main.wm.allowKeybinding(
          Meta.external_binding_name_for_action(id),
          Shell.ActionMode.NORMAL,
        );
      }
      return rejected;
    }

    _releaseShortcuts() {
      for (const id of this._shortcuts.keys()) {
        Main.wm.allowKeybinding(
          Meta.external_binding_name_for_action(id),
          Shell.ActionMode.NONE,
        );
        global.display.ungrab_accelerator(id);
      }
      this._shortcuts.clear();
    }

    _acceleratorActivated(id) {
      const action = this._shortcuts.get(id);
      if (action && this._desktopReady()) {
        if (action === "open_clipboard") this._rememberTarget();
        const focus = global.display.focus_window;
        const pasteTarget =
          action === "paste_plain" && focus && !this._isAppWindow(focus)
            ? this._rememberTarget()
            : 0;
        this._notify(
          "ShortcutActivated",
          new GLib.Variant("(su)", [action, pasteTarget]),
        );
      }
    }

    _desktopReady() {
      return (
        !this._lifetime.is_cancelled() &&
        !Main.sessionMode.isLocked &&
        !Main.sessionMode.isGreeter &&
        Boolean(this._appOwner)
      );
    }

    _isAppWindow(window) {
      return Boolean(
        window && this._appPid && window.get_pid() === this._appPid,
      );
    }

    _clearTarget() {
      if (this._target) {
        this._target.window.disconnect(this._target.unmanaged);
        this._target = null;
      }
    }

    _focusChanged() {
      const focus = global.display.focus_window;
      if (
        this._target &&
        focus &&
        focus !== this._target.window &&
        !this._isAppWindow(focus)
      )
        this._clearTarget();
    }

    _rememberTarget() {
      if (!this._desktopReady()) return 0;
      const focus = global.display.focus_window;
      if (!focus) return 0;
      if (this._isAppWindow(focus) || focus === this._target?.window)
        return this._target?.token ?? 0;

      this._clearTarget();
      focusSerial = nextSerial(focusSerial);
      this._target = {
        token: focusSerial,
        unmanaged: focus.connect("unmanaged", () => this._clearTarget()),
        window: focus,
      };
      return focusSerial;
    }

    _recallTarget() {
      if (!this._desktopReady() || !this._target) return 0;
      const focus = global.display.focus_window;
      if (focus !== this._target.window && !this._isAppWindow(focus)) return 0;
      return this._target.token;
    }

    async _waitUntil(check, valid, durationMs) {
      const deadline = now() + durationMs * 1000;
      do {
        if (!valid()) return false;
        if (check()) return true;
        await new Promise((resolve) => {
          GLib.timeout_add(GLib.PRIORITY_DEFAULT, 15, () => {
            resolve();
            return GLib.SOURCE_REMOVE;
          });
        });
      } while (now() < deadline);
      return false;
    }

    async _focusAppWindow(title) {
      const startingFocus = global.display.focus_window;
      const valid = () => {
        const focus = global.display.focus_window;
        return (
          this._desktopReady() &&
          (!focus || focus === startingFocus || this._isAppWindow(focus))
        );
      };
      let match;
      if (
        !(await this._waitUntil(
          () => {
            match = global
              .get_window_actors()
              .map((actor) => actor.meta_window)
              .find(
                (window) =>
                  this._isAppWindow(window) && window.get_title() === title,
              );
            return Boolean(match);
          },
          valid,
          300,
        ))
      )
        return false;
      if (match !== global.display.focus_window) Main.activateWindow(match);
      return this._waitUntil(
        () => global.display.focus_window === match,
        valid,
        300,
      );
    }

    async _pasteTarget(token, generation) {
      if (this._pasting || token === 0 || generation === 0) return false;
      const target = this._target;
      const valid = () => {
        const focus = global.display.focus_window;
        return (
          this._desktopReady() &&
          target &&
          target.token === token &&
          this._target === target &&
          this._generation === generation &&
          (this._ownedSelection || this._gtkGeneration === generation) &&
          (focus === target.window || this._isAppWindow(focus))
        );
      };
      const modifiersReleased = () =>
        (global.get_pointer()[2] & MODIFIERS) === 0;

      this._pasting = true;
      try {
        if (!(await this._waitUntil(modifiersReleased, valid, 600)))
          return false;
        if (global.display.focus_window !== target.window)
          Main.activateWindow(target.window);
        if (
          !(await this._waitUntil(
            () => global.display.focus_window === target.window,
            valid,
            350,
          ))
        )
          return false;
        if (
          !valid() ||
          !modifiersReleased() ||
          global.display.focus_window !== target.window
        )
          return false;

        this._pressPaste();
        return true;
      } finally {
        this._pasting = false;
      }
    }

    _pressPaste() {
      if (!this._keyboard) {
        const backend =
          global.stage.context?.get_backend?.() ??
          Clutter.get_default_backend();
        this._keyboard = backend
          .get_default_seat()
          .create_virtual_device(Clutter.InputDeviceType.KEYBOARD_DEVICE);
      }
      const press = Clutter.KeyState.PRESSED;
      const release = Clutter.KeyState.RELEASED;
      const keyboard = this._keyboard;
      keyboard.notify_keyval(now(), Clutter.KEY_Control_L, press);
      try {
        keyboard.notify_keyval(now(), Clutter.KEY_v, press);
        keyboard.notify_keyval(now(), Clutter.KEY_v, release);
      } finally {
        keyboard.notify_keyval(now(), Clutter.KEY_Control_L, release);
      }
    }
  })();
}
