import Clutter from "gi://Clutter";
import Gio from "gi://Gio";
import GLib from "gi://GLib";
import Meta from "gi://Meta";
import Shell from "gi://Shell";
import { Extension } from "resource:///org/gnome/shell/extensions/extension.js";
import * as Main from "resource:///org/gnome/shell/ui/main.js";

export default class EcoPasteSuperExtension extends Extension {
  enable() {
    this.bridge = createBridge({
      Clutter,
      Gio,
      GLib,
      Main,
      Meta,
      Shell,
    });
    this.bridge.enable();
  }

  disable() {
    this.bridge?.disable();
    this.bridge = null;
  }
}
