# Changelog

## [1.2.0](https://github.com/Reve-xy/EcoPasteSuper/releases/tag/v1.2.0) (2026-12-11)

**EcoPasteSuper** is a personal Windows clipboard manager fork based on EcoPasteHub/EcoPaste and 3899/EcoPaste-Pro, maintained independently by Rêve.

### ✨ Features

- Code snippet detection (JSON / SQL / Rust / Python / JS / TS / Go / Java / C# / C++ / SVG / CSS) with Shiki syntax highlighting in the list.
- Markdown detection with rich-text card rendering.
- CMYK color support and paste color as HEX / RGB / CMYK from the context menu.
- Windows command detection (regedit, gpedit.msc, etc.) with a Run command menu action.
- Text selection toolbar: copy or paste the selected fragment directly.
- Side-navigation layout as an alternative to the classic top bar.
- Manual favorite ordering with drag & drop.
- Storage stats dashboard: per-type size distribution, custom time range, batch cleanup by type with VACUUM.
- Secondary content editor with CodeMirror, sub-type switching and quick actions (Ctrl+E).
- Encrypted incremental sync and cloud backups over S3-compatible storage (Cloudflare R2, Aliyun OSS, or MinIO) or WebDAV. Sync intervals, scheduled backups, and snapshot retention can be configured separately.
- Filter cloud sync by category or favorite status and choose whether to include file contents.
- Upload local preferences to cloud storage and restore selected settings on another device. Export and import S3, WebDAV, and Device Transfer configurations as encrypted `.ecopastesync` files.
- Pair devices on the local network, send items from the clipboard history context menu, or send automatically based on favorites, categories, and file rules. Failed automatic sends can be retried.
- Quick paste with modifier + 1-9 / 0.
- An option to show or hide the quick-paste shortcut badges.

### 🐛 Bug Fixes

- Windows autostart no longer logs access-denied on every startup for non-admin users.
- Preview window self-heals when its native handle becomes unavailable after idle destroy.
- All WebView2 windows now share one browser-arguments set to prevent environment creation failures (0x8007139F).
- Restore external paste after the clipboard panel closes, and prevent a quick-paste shortcut from pasting twice.
- Prevent the app from recording its own paste again. Preserve HTML and RTF when copying and pasting between Windows apps.
- Keep keyboard input in the active app when the clipboard panel is pinned, and support numpad keys in the shortcut recorder.
- Position the panel on the correct monitor in mixed-DPI setups, and preserve your selection as the pointer moves across items.
- Refresh new entries when reopening the panel with “Scroll to top on open” disabled.
- Save S3 and WebDAV credentials separately so updating one connection keeps the other connection's settings intact.
- Preserve both HTML and RTF in mixed-format entries during cloud sync.
- Skip automatic sending when a received Device Transfer entry is marked as a favorite.

### ⚠️ Upgrade Notice

- Windows x64 installer.

## [1.1.0](https://github.com/EcoPasteHub/EcoPaste/compare/v1.0.0...v1.1.0) (2026-07-22)

### ✨ Features

* add image save context menu ([#1353](https://github.com/EcoPasteHub/EcoPaste/issues/1353)) ([746cc05](https://github.com/EcoPasteHub/EcoPaste/commit/746cc0558d656ddb694c47c81a46549b89139c79))
* add nightly update channel support ([#1350](https://github.com/EcoPasteHub/EcoPaste/issues/1350)) ([9544725](https://github.com/EcoPasteHub/EcoPaste/commit/95447258f9e443d5285d46b775c7279d3d14fddc))

### 🐛 Bug Fixes

* correct timezone offset for legacy data import ([#1338](https://github.com/EcoPasteHub/EcoPaste/issues/1338)) ([d6ea9ed](https://github.com/EcoPasteHub/EcoPaste/commit/d6ea9ed4d1ce6af99673a53a3c1ed78068f83d53))
* deduplicate Windows autostart entries ([#1355](https://github.com/EcoPasteHub/EcoPaste/issues/1355)) ([0d87458](https://github.com/EcoPasteHub/EcoPaste/commit/0d87458b70323da27456cfaa16b51dcde9ea220e))
* prevent app freezes that may cause history loss ([#1342](https://github.com/EcoPasteHub/EcoPaste/issues/1342)) ([7a75196](https://github.com/EcoPasteHub/EcoPaste/commit/7a75196e90f4a4abfb49d9f84c591d80c735a468))
* quote windows autostart paths ([#1369](https://github.com/EcoPasteHub/EcoPaste/issues/1369)) ([d9d718e](https://github.com/EcoPasteHub/EcoPaste/commit/d9d718e456173e62f112ebd96609c049a331a1e8))
* retry Windows clipboard reads for screenshot capture ([#1367](https://github.com/EcoPasteHub/EcoPaste/issues/1367)) ([e6f7e80](https://github.com/EcoPasteHub/EcoPaste/commit/e6f7e80e83ae18681a976929d710d99119168866))
* show logo for clipboard items without source app ([#1370](https://github.com/EcoPasteHub/EcoPaste/issues/1370)) ([ad9eee0](https://github.com/EcoPasteHub/EcoPaste/commit/ad9eee0f1b7e3abe6546d4b3ac0fc8d4899bd5cb))
* skip invalid legacy import rows ([#1326](https://github.com/EcoPasteHub/EcoPaste/issues/1326)) ([c0f2d58](https://github.com/EcoPasteHub/EcoPaste/commit/c0f2d587677ab51f9c707f1e50fda6a83ce78a3e))
* update beta preference copy ([#1329](https://github.com/EcoPasteHub/EcoPaste/issues/1329)) ([185bb25](https://github.com/EcoPasteHub/EcoPaste/commit/185bb2520e8ce90da8246c0c73b1ce87e54403e5))

## [1.0.0](https://github.com/EcoPasteHub/EcoPaste/compare/v0.6.0-beta.3...v1.0.0) (2026-07-03)

This is a fully refactored version of EcoPaste. The app is lighter, faster, and more stable overall.

### ✨ Features

- EcoPaste can now open on Windows without taking focus from other windows.
- Added a Windows Win+V toggle, so EcoPaste can replace the system clipboard panel.
- Added first-run onboarding for permissions, shortcuts, ignored apps, and legacy data import.
- Added source app detection and ignored apps, so you can control which apps are excluded from clipboard history.
- Added capture preferences for saved content types, size limits, and priority.
- Added sensitive content protection to automatically skip high-risk content such as private keys, tokens, AWS keys, and JWTs.
- Added full content preview for text, image, and file records.
- Added drag-out support for dragging text, rich text, images, and file records into external apps.
- Added deletion protection for favorites and pinned items.
- Added preference search and preference reset.
- Backup import and export now support encrypted backups and merge import.
- Added a Windows administrator launch setting.
- Moved software updates into a dedicated window for checking, downloading, and installing new versions.
- More new features are ready for you to download, try, and explore.

### 🐛 Bug Fixes

- Fixed autostart not working when EcoPaste runs as administrator on Windows.

### ⚡️ Performance

- Clipboard monitoring, search, list rendering, and content preview are faster and more stable.
- App startup, everyday usage, and background resource usage have been further optimized.
- Image thumbnails, app icons, and file icons now load more efficiently.
- Added lightweight mode to reduce background refresh work and memory usage after the window is hidden.

### ⚠️ Upgrade Notice

- This refactored version only supports macOS and Windows.
- This version supports migrating history data from the legacy app during first-run onboarding.
