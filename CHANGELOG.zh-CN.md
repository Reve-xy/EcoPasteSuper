# 更新日志

## [1.2.0](https://github.com/Reve-xy/EcoPasteSuper/releases/tag/v1.2.0) (2026-12-11)

**EcoPasteSuper** 是基于 EcoPasteHub/EcoPaste 与 3899/EcoPaste-Pro 的 Windows 剪贴板工具个人分支，由 Rêve 独立维护。

### ✨ 新功能

- 代码片段识别（JSON / SQL / Rust / Python / JS / TS / Go / Java / C# / C++ / SVG / CSS），列表卡片内 Shiki 语法高亮渲染。
- Markdown 识别与富文本卡片渲染。
- CMYK 颜色支持，右键可按 HEX / RGB / CMYK 三种格式粘贴颜色。
- Windows 指令识别（regedit、gpedit.msc 等），右键「运行指令」直达。
- 选中文本浮动工具条：卡片内选中一段文字可直接复制或粘贴。
- 侧边导航布局：主窗口可在经典顶栏与图标侧栏间切换。
- 收藏分组拖拽手动排序。
- 存储统计大盘：按类型体积分布、自定义时间范围、按类型批量清理并 VACUUM 收缩。
- 二次编辑：CodeMirror 代码编辑、子类型切换、Ctrl+E 直达。
- 支持通过 S3 兼容服务（Cloudflare R2、阿里云 OSS、MinIO 等）或 WebDAV 加密增量同步和云备份。可分别设置同步间隔、备份计划和快照保留策略。
- 云同步可按类别或收藏筛选记录，并可选择是否同步文件原件。
- 可上传本机偏好到云端，在另一台设备选择要恢复的设置。S3、WebDAV 和设备直传支持导入和导出加密的 `.ecopastesync` 配置文件。
- 局域网设备配对后，可从剪贴板历史右键发送，也可按收藏、类别和文件规则自动发送。自动发送失败后可重试。
- 修饰键 + 数字 1-9 / 0 快速粘贴对应条目。
- 新增「显示快捷键角标」开关。

### 🐛 问题修复

- 修复 Windows 非管理员启动时 autostart 每次报「拒绝访问」的问题。
- 修复预览窗口空闲销毁后句柄失效导致弹「the underlying handle is not available」的问题。
- 统一全部 WebView2 窗口的浏览器参数，避免环境创建失败（0x8007139F）。
- 修复收起剪贴板面板后无法粘贴到外部程序的问题，并避免快速粘贴快捷键触发两次粘贴。
- 避免把程序自己粘贴的内容再次记录，并在 Windows 应用间复制粘贴时保留 HTML 和 RTF 格式。
- 修复固定剪贴板面板后截走前台应用按键的问题，快捷键录入支持数字小键盘。
- 修复不同缩放比例的多屏环境下窗口弹错屏的问题，并避免鼠标经过列表项时改变当前选中项。
- 关闭「打开时回到顶部」后，重新打开面板也会刷新新条目。
- 分开保存 S3 和 WebDAV 的凭据，修改一项服务的连接时保留另一项服务的配置。
- 云同步会同时保留混合格式记录中的 HTML 和 RTF。
- 收藏通过设备直传接收的记录时，自动发送规则会跳过这条记录，避免回传。

### ⚠️ 升级说明

- 提供 Windows x64 安装包。

## [1.1.0](https://github.com/EcoPasteHub/EcoPaste/compare/v1.0.0...v1.1.0) (2026-07-22)

### ✨ 新功能

* 新增保存图片右键菜单 ([#1353](https://github.com/EcoPasteHub/EcoPaste/issues/1353)) ([746cc05](https://github.com/EcoPasteHub/EcoPaste/commit/746cc0558d656ddb694c47c81a46549b89139c79))
* 新增每日构建更新通道支持 ([#1350](https://github.com/EcoPasteHub/EcoPaste/issues/1350)) ([9544725](https://github.com/EcoPasteHub/EcoPaste/commit/95447258f9e443d5285d46b775c7279d3d14fddc))

### 🐛 问题修复

* 修正旧版数据导入的时区偏移 ([#1338](https://github.com/EcoPasteHub/EcoPaste/issues/1338)) ([d6ea9ed](https://github.com/EcoPasteHub/EcoPaste/commit/d6ea9ed4d1ce6af99673a53a3c1ed78068f83d53))
* 去除重复的 Windows 开机启动项 ([#1355](https://github.com/EcoPasteHub/EcoPaste/issues/1355)) ([0d87458](https://github.com/EcoPasteHub/EcoPaste/commit/0d87458b70323da27456cfaa16b51dcde9ea220e))
* 防止应用卡死导致历史记录丢失 ([#1342](https://github.com/EcoPasteHub/EcoPaste/issues/1342)) ([7a75196](https://github.com/EcoPasteHub/EcoPaste/commit/7a75196e90f4a4abfb49d9f84c591d80c735a468))
* 为 Windows 开机启动路径添加引号 ([#1369](https://github.com/EcoPasteHub/EcoPaste/issues/1369)) ([d9d718e](https://github.com/EcoPasteHub/EcoPaste/commit/d9d718e456173e62f112ebd96609c049a331a1e8))
* 截图采集时重试读取 Windows 剪贴板 ([#1367](https://github.com/EcoPasteHub/EcoPaste/issues/1367)) ([e6f7e80](https://github.com/EcoPasteHub/EcoPaste/commit/e6f7e80e83ae18681a976929d710d99119168866))
* 没有来源应用的剪贴板记录显示 Logo ([#1370](https://github.com/EcoPasteHub/EcoPaste/issues/1370)) ([ad9eee0](https://github.com/EcoPasteHub/EcoPaste/commit/ad9eee0f1b7e3abe6546d4b3ac0fc8d4899bd5cb))
* 跳过旧版数据导入中的无效记录 ([#1326](https://github.com/EcoPasteHub/EcoPaste/issues/1326)) ([c0f2d58](https://github.com/EcoPasteHub/EcoPaste/commit/c0f2d587677ab51f9c707f1e50fda6a83ce78a3e))
* 更新测试版偏好设置文案 ([#1329](https://github.com/EcoPasteHub/EcoPaste/issues/1329)) ([185bb25](https://github.com/EcoPasteHub/EcoPaste/commit/185bb2520e8ce90da8246c0c73b1ce87e54403e5))

## [1.0.0](https://github.com/EcoPasteHub/EcoPaste/compare/v0.6.0-beta.3...v1.0.0) (2026-07-03)

这是 EcoPaste 的全新重构版本，应用整体更轻、更快，也更稳定。

### ✨ 新功能

- Windows 打开 EcoPaste 时支持不抢占其他窗口焦点。
- 新增 Windows Win+V 唤起开关，可用 EcoPaste 替代系统剪贴板面板。
- 新增首次启动引导，帮助完成权限、快捷键、忽略应用和旧版数据导入设置。
- 新增来源应用识别与忽略应用，可按应用控制哪些内容不保存到历史记录。
- 新增采集偏好，可控制保存的内容类型、大小限制和优先顺序。
- 新增敏感内容保护，自动跳过私钥、Token、AWS Key、JWT 等高风险内容。
- 新增完整内容预览，支持预览文本、图片和文件记录。
- 新增拖出能力，可将文本、富文本、图片和文件记录拖到外部应用。
- 新增收藏项与置顶项删除保护。
- 新增偏好设置搜索和重置偏好设置。
- 备份导入导出新增加密备份和合并导入支持。
- 新增 Windows 管理员权限启动设置。
- 软件更新改为独立窗口，可检查、下载并安装新版本。
- 更多新功能，等你下载体验与探索。

### 🐛 问题修复

- 修复 Windows 以管理员权限运行时开机自启动失效的问题。

### ⚡️ 性能优化

- 剪贴板监听、搜索、列表展示和内容预览更快更稳定。
- 应用启动、日常使用和后台资源占用进一步优化。
- 图片缩略图、应用图标和文件图标加载更高效。
- 新增轻量模式，窗口隐藏后减少后台刷新与内存占用。

### ⚠️ 升级说明

- 本重构版仅支持 macOS 和 Windows。
- 本版本支持迁移旧版历史数据，可在首次启动引导中完成导入。
