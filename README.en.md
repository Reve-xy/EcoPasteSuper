<h1 align="center">
  <img src="./public/logo.png" alt="" width="48" height="48" /> EcoPasteSuper
</h1>

<p align="center">
  <strong>A personal Windows clipboard manager fork based on <a href="https://github.com/EcoPasteHub/EcoPaste">EcoPasteHub/EcoPaste</a> and <a href="https://github.com/3899/EcoPaste-Pro">3899/EcoPaste-Pro</a>.</strong>
</p>

<p align="center">
  <a href="https://github.com/Reve-xy/EcoPasteSuper/releases"><img alt="Windows x64" src="https://img.shields.io/badge/Windows-x64-0078D4" /></a>
  <a href="./LICENSE"><img alt="Apache License 2.0" src="https://img.shields.io/badge/License-Apache--2.0-2EA44F" /></a>
</p>

<p align="center">
  <a href="https://github.com/Reve-xy/EcoPasteSuper/releases">Download</a> ·
  <a href="https://github.com/Reve-xy/EcoPasteSuper/issues">Report an issue</a> ·
  <a href="./CHANGELOG.md">Changelog</a> ·
  <a href="./README.md">简体中文</a>
</p>

<p align="center">
  <strong>Unofficial personal project</strong><br />
  Rêve maintains this fork independently for personal use. It is unaffiliated with and unendorsed by either upstream project.
</p>

## Download and updates

Download the Windows x64 NSIS installer (`.exe`) from [GitHub Releases](https://github.com/Reve-xy/EcoPasteSuper/releases). To check from the app, open **Preferences → About → Check for updates**.

## Changes in this fork

- **Cloud sync and device transfer.** Sync encrypted history over S3-compatible storage or WebDAV, or send selected entries directly to a paired device on the local network.
- **Clipboard capture and paste.** Preserve HTML and RTF when both are available, recognize text copied from PowerPoint, prevent duplicate image history entries after pasting, and prevent one quick-paste keypress from pasting twice.
- **Windows shortcuts and windows.** Preserve input method and text editing shortcuts, support numpad keys in shortcut recording, and open the clipboard on the monitor under the pointer when displays use different scaling.
- **History and editing.** Fix blank rows during fast scrolling, refresh history captured while the window is hidden, and load full text when editing long entries.
- **Local storage.** Preserve the configured data directory when it is temporarily unavailable and protect existing data when changing directories.

## Features

| Feature | What you can do |
| --- | --- |
| Clipboard history | Capture text, HTML, RTF, images, files, and folders. Search content and notes, and filter by type, source app, or time range. |
| Organization | Pin and favorite items, add notes, organize items with custom groups, and restore deleted history from the recycle bin. |
| Preview and reuse | Preview and edit content, copy as plain text, merge multiple items with optional cleanup, and drag items into other apps. |
| Shortcuts and appearance | Customize global shortcuts, window placement, layout, theme, and motion. Windows supports optional Win+V integration. |
| Storage and statistics | See space use by content type, review capture trends and source apps, and set limits and retention rules. |
| Backup and sync | Create or restore local backups. Use S3-compatible storage or WebDAV for encrypted incremental sync and scheduled snapshots. |
| Device transfer | Pair devices on the local network and send items manually or automatically based on favorites, categories, or files. |
| Image text recognition | Use on-device OCR to make text in copied images searchable. |

## Screenshots

Screenshots use sample clipboard data.

| Clipboard history | Merge copy |
| :---: | :---: |
| <img src="./assets/readme/clipboard.png" alt="Clipboard history with categories and sample entries" width="340" /> | <img src="./assets/readme/merge-copy.png" alt="Merge copy dialog with text cleanup options" width="340" /> |

### Storage statistics

<img src="./assets/readme/storage.png" alt="Storage usage broken down by clipboard content type" width="800" />

### Capture trends

<img src="./assets/readme/usage-trends.png" alt="Dark-mode usage statistics showing 30-day capture trends and source apps" width="560" />

## Sync and configuration

- **Cloud sync.** Configure S3 or WebDAV in **Preferences → Sync → Cloud services**. Filter by category or favorite status and choose whether to include file contents. Automatic sync exchanges new and changed entries at intervals. Scheduled backup creates restorable snapshots. You can also upload local preferences and choose which settings to apply on another device.
- **Device transfer.** Pair devices under **Preferences → Sync → Device Transfer**. Send an entry from its context menu or set an automatic rule based on favorites, categories, or files.
- **Configuration files.** Export each service's settings as an encrypted `.ecopastesync` file and use the export password to import it on another device. Cloud imports can restore the sync scope and interval. Device Transfer imports restore saved destinations and rules. Each device manages its own receiving toggle and token.

## Privacy

EcoPasteSuper stores history, resources, and settings locally by default. It can skip high-confidence secrets. With optional cloud backup or sync, encrypted history goes to the S3-compatible service or WebDAV server you configure. On-device OCR runs locally. If you opt in to Baidu or Zhipu OCR, newly captured images go to the selected provider for recognition.

## License

EcoPasteSuper is maintained by **Rêve** and released under the [Apache License 2.0](./LICENSE).

## Acknowledgments

- Thanks to ayangweb and the EcoPaste contributors for the original clipboard manager and its design. [EcoPasteHub/EcoPaste](https://github.com/EcoPasteHub/EcoPaste)
- Thanks to the EcoPaste-Pro contributors for their work on Windows enhancements and for sharing their approach. [3899/EcoPaste-Pro](https://github.com/3899/EcoPaste-Pro)
