<h1 align="center">
  <img src="./public/logo.png" alt="" width="48" height="48" /> EcoPasteSuper
</h1>

<p align="center">
  <strong>基于 <a href="https://github.com/EcoPasteHub/EcoPaste">EcoPasteHub/EcoPaste</a> 与 <a href="https://github.com/3899/EcoPaste-Pro">3899/EcoPaste-Pro</a> 的 Windows 剪贴板工具个人分支</strong>
</p>

<p align="center">
  <a href="https://github.com/Reve-xy/EcoPasteSuper/releases"><img alt="Windows x64" src="https://img.shields.io/badge/Windows-x64-0078D4" /></a>
  <a href="./LICENSE"><img alt="Apache License 2.0" src="https://img.shields.io/badge/License-Apache--2.0-2EA44F" /></a>
</p>

<p align="center">
  <a href="https://github.com/Reve-xy/EcoPasteSuper/releases">下载安装包</a> ·
  <a href="https://github.com/Reve-xy/EcoPasteSuper/issues">反馈问题</a> ·
  <a href="./CHANGELOG.zh-CN.md">更新日志</a> ·
  <a href="./README.en.md">English</a>
</p>

<p align="center">
  <strong>非官方自用项目</strong><br />
  由 Rêve 为个人日常使用独立维护，与两个上游项目的维护团队无隶属关系，也未获官方背书。
</p>

## 下载与更新

从 [GitHub Releases](https://github.com/Reve-xy/EcoPasteSuper/releases) 下载 Windows x64 的 NSIS 安装包（`.exe`）。已安装的用户可在「偏好设置 → 关于 → 检查更新」查看新版本。

## 本分支的改进

- **云同步与设备直传**。支持 S3 兼容存储和 WebDAV 加密同步，也可在局域网内把选定记录直接发给已配对设备。
- **剪贴板收录和粘贴**。同一次复制的 HTML 和 RTF 可以同时保留。修复 PowerPoint 文本被误收录为图片、粘贴图片后重复生成历史、按一次快捷键粘贴两份的问题。
- **Windows 快捷键和窗口**。修复全局按键拦截影响输入法和文本编辑的问题，支持录制小键盘快捷键，修复不同缩放比例的多屏环境下剪贴板弹错屏的问题。
- **历史浏览和编辑**。修复快速滚动时列表白屏、窗口隐藏期间新增历史没有及时刷新、编辑长文本时只载入截断内容的问题。
- **本地存储**。自定义数据目录暂时不可用时保留原来的路径设置，切换目录时保护目标目录中的已有数据。

## 核心功能

| 功能 | 能做什么 |
| --- | --- |
| 剪贴板历史 | 收录纯文本、HTML、RTF、图片、文件和文件夹。搜索内容与备注，按类型、来源应用和时间筛选。 |
| 分组与整理 | 用收藏、置顶、备注和自定义分组整理内容，从回收站恢复误删记录。 |
| 预览与复用 | 预览和编辑内容，复制为纯文本，批量合并并清理文本，或把条目拖入其他应用。 |
| 快捷键与外观 | 自定义全局快捷键、窗口位置、布局、主题和动效。Windows 可选用 Win+V 唤出历史。 |
| 存储与统计 | 查看各类内容占用、每日采集趋势和来源应用分布，配置历史保留与容量限制。 |
| 备份与云同步 | 创建与恢复本地备份，通过 S3 兼容服务或 WebDAV 加密增量同步，并按计划生成快照。 |
| 设备直传 | 在局域网内配对设备，手动发送条目或按收藏、类别、文件规则自动发送。 |
| 图片文字识别 | 使用本机 OCR，让剪贴板图片里的文字可搜索。 |

## 功能截图

截图使用示例剪贴板数据。

| 剪贴板历史 | 合并复制 |
| :---: | :---: |
| <img src="./assets/readme/clipboard.png" alt="包含内容分类与示例条目的剪贴板主窗口" width="340" /> | <img src="./assets/readme/merge-copy.png" alt="合并复制及文本清理选项" width="340" /> |

### 存储统计

<img src="./assets/readme/storage.png" alt="按内容类型查看剪贴板存储占用" width="800" />

### 采集趋势

<img src="./assets/readme/usage-trends.png" alt="深色模式下的近 30 天分类采集趋势和来源应用分布" width="560" />

## 同步与配置

- **云同步**。在「偏好设置 → 同步 → 云服务」配置 S3 或 WebDAV。同步可按类别或收藏筛选，也可选择是否同步文件原件。自动同步按间隔交换新增和变更的记录，自动备份按计划生成可恢复的快照。还可以上传本机偏好，在另一台设备选择要应用的偏好项。
- **设备直传**。在「偏好设置 → 同步 → 设备直传」配对局域网设备。可从历史记录的右键菜单手动发送，也可按收藏、类别或文件自动发送。
- **配置导入与导出**。S3、WebDAV 和设备直传均可导出为加密的 `.ecopastesync` 文件。另一台设备用导出密码导入。云服务可同时恢复同步范围和自动同步间隔。直传可恢复发送目标与规则，接收开关和令牌由各设备自行管理。

## 隐私与数据

历史内容、资源和设置默认保存在本机。敏感内容保护可跳过能高置信度识别的密钥。启用云备份或同步后，加密历史会发送到你配置的 S3 兼容服务或 WebDAV 服务器。OCR 默认在本机运行。选择并确认启用百度或智谱 OCR 后，新收录的图片会发送给所选服务商识别。

## 开源许可

EcoPasteSuper 由 **Rêve** 维护，采用 [Apache License 2.0](./LICENSE)。

## 致谢

- 感谢 ayangweb 和 EcoPaste 的贡献者提供原始剪贴板管理器与设计基础。 [EcoPasteHub/EcoPaste](https://github.com/EcoPasteHub/EcoPaste)
- 感谢 EcoPaste-Pro 的贡献者实现并分享 Windows 下的功能增强。 [3899/EcoPaste-Pro](https://github.com/3899/EcoPaste-Pro)
