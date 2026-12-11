//! 剪贴板读取：基于 [`clipboard_rs`] 的薄封装，产出带类型标记的 [`ClipboardPayload`]。
//!
//! [`clipboard_rs`] 已内置 macOS（`NSPasteboard`）/ Windows 的平台读取，
//! 这里只负责按用户设置的优先级归类，并过滤掉空内容。
//!
//! 图片读取走「PNG 直通优先」：源本身是 PNG 时直取原始字节、从头部解析尺寸（零解码/编码）；
//! 仅当源是 TIFF/DIB 等非 PNG 时才回退到库的解码 + 重编码 PNG。

use clipboard_rs::common::RustImage;
use clipboard_rs::{Clipboard, ClipboardContext, ContentFormat};

use super::payload::{ClipboardPayload, FilePayload, ImagePayload, TextPayload};
use super::PNG_FORMAT;
use crate::core::{AppError, Result};
use crate::db::items::content_hash;
use crate::db::models::ClipboardKind;
use crate::settings::{Capture, CaptureKind};

/// 读取原生剪贴板句柄或 GNOME Wayland 当前所有者的一致快照。
pub struct ClipboardReader {
    backend: ReadBackend,
}

enum ReadBackend {
    Native(ClipboardContext),
    #[cfg(target_os = "linux")]
    Wayland(WaylandSelection),
}

#[cfg(target_os = "linux")]
struct WaylandSelection {
    generation: u32,
    formats: Vec<String>,
}

impl ClipboardReader {
    pub fn new() -> Result<Self> {
        #[cfg(target_os = "linux")]
        if crate::gnome_wayland::is_wayland() {
            let (generation, formats) = crate::gnome_wayland::describe_selection()?;
            return Ok(Self {
                backend: ReadBackend::Wayland(WaylandSelection {
                    generation,
                    formats,
                }),
            });
        }

        let ctx = ClipboardContext::new().map_err(clip_err)?;
        Ok(Self {
            backend: ReadBackend::Native(ctx),
        })
    }

    /// A Wayland snapshot must never combine data from two clipboard owners.
    fn ensure_current(&self) -> Result<()> {
        #[cfg(target_os = "linux")]
        if let ReadBackend::Wayland(selection) = &self.backend {
            selection.ensure_current()?;
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    pub(super) fn wayland_generation(&self) -> Option<u32> {
        match &self.backend {
            ReadBackend::Native(_) => None,
            ReadBackend::Wayland(selection) => Some(selection.generation),
        }
    }

    fn has(&self, format: ContentFormat) -> bool {
        match &self.backend {
            ReadBackend::Native(ctx) => ctx.has(format),
            #[cfg(target_os = "linux")]
            ReadBackend::Wayland(selection) => selection.format(&format).is_some(),
        }
    }

    /// 读取当前剪贴板可粘贴的纯文本。文件优先转为逐行路径，忽略历史采集开关。
    pub fn read_text_for_plain_paste(&self) -> Result<Option<String>> {
        let files = match self.read_files() {
            Ok(files) => files,
            Err(err) if self.has(ContentFormat::Text) => {
                log::debug!(
                    "global plain paste is falling back to text after file read failed: {err}"
                );
                None
            }
            Err(err) => return Err(err),
        };

        let text = resolve_plain_paste_text(files, || self.read_plain_text())?;
        self.ensure_current()?;
        Ok(text)
    }

    pub(super) fn read_plain_text(&self) -> Result<Option<String>> {
        match &self.backend {
            ReadBackend::Native(ctx) if ctx.has(ContentFormat::Text) => {
                ctx.get_text().map(Some).map_err(clip_err)
            }
            ReadBackend::Native(_) => Ok(None),
            #[cfg(target_os = "linux")]
            ReadBackend::Wayland(selection) => selection.read_text(ContentFormat::Text, None),
        }
    }

    /// 读取当前剪贴板，按用户配置的内容类型顺序归类为单一载荷。
    ///
    /// 同一次复制可能同时存在文件、图片、HTML、RTF、纯文本表示；这里只返回第一个启用且可读取的类型。
    /// 例外是文档选区（见 [`Self::is_document_text_selection`]）：即便图片排在前面，也让给文字。
    pub fn read_with_capture(
        &self,
        capture: &Capture,
        plain_only: bool,
    ) -> Result<Option<ClipboardPayload>> {
        let payload = self.read_capture(capture, plain_only)?;
        self.ensure_current()?;
        Ok(payload)
    }

    fn read_capture(
        &self,
        capture: &Capture,
        plain_only: bool,
    ) -> Result<Option<ClipboardPayload>> {
        let mut text_payload: Option<Option<TextPayload>> = None;
        let mut file_payload = None;
        if capture.files {
            let suffixes = file_exclusion_suffixes(capture);
            let limit = capture.max_file_bytes();
            if !suffixes.is_empty() || limit.is_some() {
                let files = self.read_files()?;
                if let Some(paths) = files.as_ref() {
                    let retained: Vec<&String> = paths
                        .iter()
                        .filter(|path| capture_file(path, &suffixes, limit))
                        .collect();
                    if retained.len() != paths.len() {
                        // 同一份文件拷贝也可能带路径文本或缩略图。只收录过滤后的文件，
                        // 避免被排除的文件通过另一种剪贴板格式重新进入历史。
                        return Ok(Some(ClipboardPayload::Files(FilePayload {
                            paths: retained.into_iter().cloned().collect(),
                            original_content_hash: Some(content_hash(
                                ClipboardKind::Files,
                                &paths.join("\n"),
                            )),
                        })));
                    }
                }
                file_payload = Some(files);
            }
        }

        read_first_available(capture, plain_only, |kind| match kind {
            CaptureKind::Files => {
                let files = match file_payload.take() {
                    Some(files) => files,
                    None => self.read_files()?,
                };
                Ok(files.map(|paths| ClipboardPayload::Files(paths.into())))
            }
            CaptureKind::Image => {
                if !self.has(ContentFormat::Image)
                    || self.is_document_text_selection(capture, plain_only, &mut text_payload)?
                {
                    return Ok(None);
                }
                Ok(self
                    .read_image(capture.max_image_bytes())?
                    .map(ClipboardPayload::Image))
            }
            CaptureKind::Html | CaptureKind::Rtf | CaptureKind::Text => {
                if text_payload.is_none() {
                    text_payload = Some(self.read_text_payload(capture.max_text_bytes())?);
                }
                Ok(text_payload
                    .as_ref()
                    .and_then(Option::as_ref)
                    .filter(|text| text_contains_kind(text, kind))
                    .cloned()
                    .map(ClipboardPayload::Text))
            }
        })
    }

    /// 文档选区带 RTF 时，仅在当前设置能收录其文字表示的情况下让图片让位。
    ///
    /// Office 一类程序复制文字时会附带一份位图，按默认采集顺序图片会先于文字命中，
    /// PowerPoint、WPS 里复制的文字就被存成了图片、再也粘贴不回文字。
    /// 只用 RTF 作信号：文档类程序选中文字时才写它，截图工具和浏览器「复制图片」都不写；
    /// 不能用 HTML 判断，浏览器复制图片同样带 HTML 和图片地址。
    /// 只在 Windows 启用，macOS 上未验证。
    #[cfg(target_os = "windows")]
    fn is_document_text_selection(
        &self,
        capture: &Capture,
        plain_only: bool,
        text_payload: &mut Option<Option<TextPayload>>,
    ) -> Result<bool> {
        // 用户关掉了全部文字类采集时没有文字分支可接手，保持原有图片行为。
        if !capture.text && (plain_only || (!capture.html && !capture.rtf)) {
            return Ok(false);
        }
        if !self.has(ContentFormat::Rtf) || !self.has(ContentFormat::Text) {
            return Ok(false);
        }

        if text_payload.is_none() {
            *text_payload = Some(self.read_text_payload(capture.max_text_bytes())?);
        }
        Ok(text_payload
            .as_ref()
            .and_then(Option::as_ref)
            .is_some_and(|text| can_capture_document_text(capture, text, plain_only)))
    }

    #[cfg(not(target_os = "windows"))]
    fn is_document_text_selection(
        &self,
        _capture: &Capture,
        _plain_only: bool,
        _text_payload: &mut Option<Option<TextPayload>>,
    ) -> Result<bool> {
        Ok(false)
    }

    /// 当前剪贴板上可用的格式名，供读取失败时定位问题。
    pub fn available_formats(&self) -> Vec<String> {
        match &self.backend {
            ReadBackend::Native(ctx) => ctx.available_formats().unwrap_or_default(),
            #[cfg(target_os = "linux")]
            ReadBackend::Wayland(selection) => selection.formats.clone(),
        }
    }

    /// RTF 的原始字节；剪贴板上没有 RTF 或读取失败时为 `None`。
    ///
    /// Windows 剪贴板里的 RTF 常含 ANSI 代码页字节，不是合法 UTF-8。`get_rich_text` 做了有损转换，
    /// 只能用于展示和去重；写回必须用原始字节，否则粘贴出去的中文会乱码。
    #[cfg(target_os = "windows")]
    pub fn read_rtf_raw(&self, _limit: Option<u64>) -> Result<Option<Vec<u8>>> {
        let ReadBackend::Native(ctx) = &self.backend;
        if !ctx.has(ContentFormat::Rtf) {
            return Ok(None);
        }

        match ctx.get_buffer(RTF_FORMAT) {
            Ok(bytes) if bytes.is_empty() => Ok(None),
            Ok(bytes) => Ok(Some(bytes)),
            Err(err) => {
                log::info!("clipboard: RTF is present but its raw bytes are unreadable: {err}");
                Ok(None)
            }
        }
    }

    /// GNOME publishes the exact RTF bytes as a format from the current owner.
    #[cfg(target_os = "linux")]
    pub fn read_rtf_raw(&self, limit: Option<u64>) -> Result<Option<Vec<u8>>> {
        match &self.backend {
            ReadBackend::Native(_) => Ok(None),
            ReadBackend::Wayland(selection) => selection.read(ContentFormat::Rtf, limit),
        }
    }

    /// macOS 暂不采集 RTF 原始字节。
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    pub fn read_rtf_raw(&self, _limit: Option<u64>) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }

    /// 读取剪贴板文件路径列表；空列表视为无可用文件内容。
    fn read_files(&self) -> Result<Option<Vec<String>>> {
        if !self.has(ContentFormat::Files) {
            return Ok(None);
        }

        let files = match &self.backend {
            ReadBackend::Native(ctx) => ctx.get_files().map_err(clip_err)?,
            #[cfg(target_os = "linux")]
            ReadBackend::Wayland(selection) => {
                let uris = selection
                    .read(ContentFormat::Files, None)?
                    .unwrap_or_default();
                return Ok(wayland_file_paths(&uris));
            }
        };
        let paths: Vec<String> = files
            .into_iter()
            .filter_map(|path| {
                #[cfg(target_os = "linux")]
                {
                    local_file_uri(&path)
                }
                #[cfg(not(target_os = "linux"))]
                {
                    (!path.is_empty()).then_some(path)
                }
            })
            .collect();
        Ok((!paths.is_empty()).then_some(paths))
    }

    /// 读取剪贴板中的文本族表示，包含纯文本、HTML 和 RTF。
    fn read_text_payload(&self, _limit: Option<u64>) -> Result<Option<TextPayload>> {
        let ctx = match &self.backend {
            ReadBackend::Native(ctx) => ctx,
            #[cfg(target_os = "linux")]
            ReadBackend::Wayland(selection) => return selection.read_text_payload(_limit),
        };
        let has_text = ctx.has(ContentFormat::Text);
        let has_html = ctx.has(ContentFormat::Html);
        let has_rtf = ctx.has(ContentFormat::Rtf);
        if !has_text && !has_html && !has_rtf {
            return Ok(None);
        }

        let text = if has_text {
            ctx.get_text().map_err(clip_err)?
        } else {
            String::new()
        };
        let html = read_optional(has_html, || ctx.get_html());
        let rtf = read_optional(has_rtf, || ctx.get_rich_text());

        if text.is_empty() && html.is_none() && rtf.is_none() {
            return Ok(None);
        }

        Ok(Some(TextPayload { text, html, rtf }))
    }

    /// 读取图片为 PNG 载荷。
    ///
    /// 快路径：剪贴板原生就带 PNG（浏览器复制图片等）时，直接取原始 PNG 字节，
    /// 宽高从 PNG 头（IHDR）解析——全程零图像解码/编码。
    ///
    /// 慢路径回退：源是 TIFF（macOS 截图/多数 App）/ DIB（Windows）等非 PNG 时，
    /// 交给 [`clipboard_rs`] 解码再编码为 PNG（存储格式恒为 PNG，这次转码无法避免）。
    fn read_image(&self, _limit: Option<u64>) -> Result<Option<ImagePayload>> {
        let ctx = match &self.backend {
            ReadBackend::Native(ctx) => ctx,
            #[cfg(target_os = "linux")]
            ReadBackend::Wayland(selection) => return selection.read_image(_limit),
        };
        if let Ok(bytes) = ctx.get_buffer(PNG_FORMAT) {
            if let Some((width, height)) = png_dimensions(&bytes) {
                return Ok(Some(ImagePayload {
                    bytes,
                    width,
                    height,
                }));
            }
            // 拿到了 PNG 格式字节但解析不出尺寸（异常/截断）：落到下方回退，由库重新解码。
        }

        let image = ctx.get_image().map_err(clip_err)?;
        let (width, height) = image.get_size();
        if width == 0 || height == 0 {
            return Ok(None);
        }

        let bytes = image.to_png().map_err(clip_err)?.get_bytes().to_vec();
        if bytes.is_empty() {
            return Ok(None);
        }

        Ok(Some(ImagePayload {
            bytes,
            width,
            height,
        }))
    }
}

#[cfg(target_os = "linux")]
impl WaylandSelection {
    /// Start with the formats that preserve the original bytes and decoding.
    fn format(&self, format: &ContentFormat) -> Option<&str> {
        let candidates: &[&str] = match format {
            ContentFormat::Text => &["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"],
            ContentFormat::Html => &["text/html"],
            ContentFormat::Rtf => &["text/rtf", "application/rtf", "text/richtext"],
            ContentFormat::Files => &["text/uri-list", "x-special/gnome-copied-files"],
            ContentFormat::Image => &[
                PNG_FORMAT,
                "image/jpeg",
                "image/bmp",
                "image/tiff",
                "image/webp",
                "image/gif",
            ],
            _ => return None,
        };
        candidates
            .iter()
            .find_map(|candidate| {
                self.formats.iter().find(|mime| {
                    mime.eq_ignore_ascii_case(candidate)
                        || (matches!(format, ContentFormat::Text | ContentFormat::Html)
                            && mime.split_once(';').is_some_and(|(base, parameter)| {
                                base.eq_ignore_ascii_case(candidate)
                                    && parameter.trim().eq_ignore_ascii_case("charset=utf-8")
                            }))
                })
            })
            .map(String::as_str)
    }

    fn ensure_current(&self) -> Result<()> {
        let (generation, _) = crate::gnome_wayland::describe_selection()?;
        if generation != self.generation {
            return Err(clip_err("clipboard ownership changed while reading"));
        }
        Ok(())
    }

    fn read(&self, format: ContentFormat, limit: Option<u64>) -> Result<Option<Vec<u8>>> {
        let Some(mime) = self.format(&format) else {
            return Ok(None);
        };
        let bytes = crate::gnome_wayland::read_selection(self.generation, mime, limit)?;
        Ok(
            (!bytes.is_empty() && limit.is_none_or(|limit| bytes.len() as u64 <= limit))
                .then_some(bytes),
        )
    }

    fn read_text(&self, format: ContentFormat, limit: Option<u64>) -> Result<Option<String>> {
        Ok(self
            .read(format, limit)?
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned()))
    }

    fn read_text_payload(&self, limit: Option<u64>) -> Result<Option<TextPayload>> {
        let Some(text) = self.read_text(ContentFormat::Text, limit)? else {
            return Ok(None);
        };
        let optional = |format| {
            self.read_text(format, limit).unwrap_or_else(|err| {
                log::debug!("clipboard: Wayland companion format unavailable: {err}");
                None
            })
        };
        Ok(Some(TextPayload {
            text,
            html: optional(ContentFormat::Html),
            rtf: optional(ContentFormat::Rtf),
        }))
    }

    fn read_image(&self, limit: Option<u64>) -> Result<Option<ImagePayload>> {
        let Some(bytes) = self.read(ContentFormat::Image, limit)? else {
            return Ok(None);
        };
        if let Some((width, height)) = png_dimensions(&bytes) {
            return Ok(Some(ImagePayload {
                bytes,
                width,
                height,
            }));
        }

        let image = clipboard_rs::common::RustImageData::from_bytes(&bytes).map_err(clip_err)?;
        let (width, height) = image.get_size();
        let bytes = image.to_png().map_err(clip_err)?.get_bytes().to_vec();
        Ok(
            (width != 0 && height != 0 && !bytes.is_empty()).then_some(ImagePayload {
                bytes,
                width,
                height,
            }),
        )
    }
}

#[cfg(target_os = "linux")]
fn local_file_uri(uri: &str) -> Option<String> {
    let path = url::Url::parse(uri).ok()?.to_file_path().ok()?;
    path.into_os_string().into_string().ok()
}

/// Shared line handling accepts both URI lists and Nautilus copy/cut headers.
#[cfg(target_os = "linux")]
fn wayland_file_paths(bytes: &[u8]) -> Option<Vec<String>> {
    let uris = std::str::from_utf8(bytes).ok()?;
    let paths = uris
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with('#'))
        .filter_map(local_file_uri)
        .filter(|path| !path.contains(['\0', '\r', '\n']))
        .collect::<Vec<_>>();
    (!paths.is_empty()).then_some(paths)
}

/// Windows 剪贴板上 RTF 的注册格式名。
#[cfg(target_os = "windows")]
const RTF_FORMAT: &str = "Rich Text Format";

/// 从 PNG 字节解析宽高（不解码像素）。
///
/// PNG 布局固定：8 字节签名 + 4 字节 IHDR 长度 + 4 字节 "IHDR" + 宽(大端 u32) + 高(大端 u32)。
/// 宽高位于偏移 16..24。校验签名与 IHDR 标记，任一不符返回 `None`（交回退路径处理）。
fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    if bytes.len() < 24 || bytes[..8] != SIGNATURE || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    if width == 0 || height == 0 {
        return None;
    }
    Some((width, height))
}

/// 仅当 `available` 时读取，读取失败或空串都归并为 `None`，
/// 让「格式存在但内容为空」与「格式不存在」对下游表现一致。
/// 读取失败会降级成纯文本，所以留一条日志，否则富文本莫名丢失时无从排查。
fn read_optional(
    available: bool,
    read: impl FnOnce() -> clipboard_rs::common::Result<String>,
) -> Option<String> {
    if !available {
        return None;
    }

    match read() {
        Ok(value) if !value.is_empty() => Some(value),
        Ok(_) => None,
        Err(err) => {
            log::info!("clipboard: rich text format present but unreadable: {err}");
            None
        }
    }
}

/// 允许输入 `pdf`、`.PDF` 或 `tar.gz`，统一按文件名末尾的点分扩展名匹配。
pub(crate) fn file_exclusion_suffixes(capture: &Capture) -> Vec<String> {
    capture
        .excluded_file_extensions
        .iter()
        .map(|entry| entry.trim().trim_start_matches('.'))
        .filter(|entry| !entry.is_empty())
        .map(|entry| format!(".{}", entry.to_lowercase()))
        .collect()
}

/// 过滤文件时只读取元数据。目录不按扩展名和大小过滤，也不扫描其内容。
fn capture_file(path: &str, suffixes: &[String], limit: Option<u64>) -> bool {
    let path = std::path::Path::new(path);
    let excluded = !suffixes.is_empty()
        && path.file_name().is_some_and(|name| {
            let filename = name.to_string_lossy().to_lowercase();
            suffixes.iter().any(|suffix| filename.ends_with(suffix))
        });
    if !excluded && limit.is_none() {
        return true;
    }

    match path.metadata() {
        Ok(metadata) if metadata.is_dir() => true,
        Ok(metadata) => !excluded && limit.is_none_or(|bytes| metadata.len() <= bytes),
        Err(_) => !excluded && limit.is_none(),
    }
}

/// 与文本采集分支使用同一规则，确认确有启用且可读取的表示。
#[cfg(target_os = "windows")]
fn can_capture_document_text(capture: &Capture, text: &TextPayload, plain_only: bool) -> bool {
    if plain_only {
        return capture.text && text_contains_kind(text, CaptureKind::Text);
    }
    [CaptureKind::Text, CaptureKind::Html, CaptureKind::Rtf]
        .into_iter()
        .any(|kind| capture.is_enabled(kind) && text_contains_kind(text, kind))
}

/// 判断文本载荷中是否实际带有指定文本族表示。
fn text_contains_kind(text: &TextPayload, kind: CaptureKind) -> bool {
    let has_plain = !text.text.trim().is_empty();

    match kind {
        CaptureKind::Text => has_plain,
        CaptureKind::Html => {
            has_plain
                && text
                    .html
                    .as_ref()
                    .is_some_and(|html| !html.trim().is_empty())
        }
        CaptureKind::Rtf => {
            has_plain && text.rtf.as_ref().is_some_and(|rtf| !rtf.trim().is_empty())
        }
        CaptureKind::Files | CaptureKind::Image => false,
    }
}

/// 原样保留非空文本；系统文件列表存在时不读取同一剪贴板附带的文本表示。
fn resolve_plain_paste_text(
    files: Option<Vec<String>>,
    read_text: impl FnOnce() -> Result<Option<String>>,
) -> Result<Option<String>> {
    if let Some(paths) = files {
        return Ok(Some(paths.join("\n")));
    }

    Ok(read_text()?.filter(|text| !text.is_empty()))
}

/// Probe enabled representations lazily. Do not decode a bitmap if an earlier format wins.
fn read_first_available(
    capture: &Capture,
    plain_only: bool,
    mut read: impl FnMut(CaptureKind) -> Result<Option<ClipboardPayload>>,
) -> Result<Option<ClipboardPayload>> {
    for kind in capture.ordered_kinds() {
        if !capture.is_enabled(kind)
            || (plain_only && matches!(kind, CaptureKind::Html | CaptureKind::Rtf))
        {
            continue;
        }
        if let Some(payload) = read(kind)? {
            return Ok(Some(payload));
        }
    }
    Ok(None)
}

fn clip_err<E: std::fmt::Display>(err: E) -> AppError {
    AppError::Clipboard(err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    // 这些测试会触碰真实系统剪贴板，依赖桌面会话，CI 无头环境下会失败，
    // 故默认 ignore；本机验证用 `cargo test -- --ignored`。
    use clipboard_rs::{Clipboard, ClipboardContext};

    #[cfg(target_os = "linux")]
    #[test]
    fn wayland_files_only_accept_local_uris_with_single_line_paths() {
        let raw = b"copy\n# comment\nfile:///tmp/hello%20world.png\r\nfile://localhost/tmp/other.txt\nhttp://example.test/file\nfile://remote/tmp/file\nfile:///tmp/a%0Ab\nnot a uri";
        assert_eq!(
            wayland_file_paths(raw).unwrap(),
            ["/tmp/hello world.png", "/tmp/other.txt"]
        );
        assert_eq!(wayland_file_paths(b"cut\nhttp://example.test/file"), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn wayland_mimes_preserve_exact_spellings_and_prioritize_lossless_formats() {
        let selection = WaylandSelection {
            generation: 1,
            formats: [
                "text/plain",
                "TEXT/HTML; Charset=UTF-8",
                "image/jpeg",
                "image/png",
                "utf8_string",
                "application/rtf",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
        };
        assert_eq!(selection.format(&ContentFormat::Text), Some("utf8_string"));
        assert_eq!(
            selection.format(&ContentFormat::Html),
            Some("TEXT/HTML; Charset=UTF-8")
        );
        assert_eq!(selection.format(&ContentFormat::Image), Some("image/png"));
        assert_eq!(
            selection.format(&ContentFormat::Rtf),
            Some("application/rtf")
        );
        assert_eq!(selection.format(&ContentFormat::Files), None);
    }

    #[test]
    fn file_and_bitmap_representations_follow_enabled_priority() {
        use crate::clipboard::{build_item_with_settings, ImageStore};
        let tmp = tempfile::tempdir().unwrap();
        let store = ImageStore::for_test(tmp.path().join("images"));
        let png = sample_png(3, 2);
        let path = tmp.path().join("sample.png");
        std::fs::write(&path, &png).unwrap();
        for (files, expected) in [(true, ClipboardKind::Files), (false, ClipboardKind::Image)] {
            let capture = Capture {
                files,
                ..Capture::default()
            };
            let mut reads = Vec::new();
            let payload = read_first_available(&capture, false, |kind| {
                reads.push(kind);
                Ok(match kind {
                    CaptureKind::Files => Some(ClipboardPayload::Files(
                        vec![path.to_string_lossy().into_owned()].into(),
                    )),
                    CaptureKind::Image => Some(ClipboardPayload::Image(ImagePayload {
                        bytes: png.clone(),
                        width: 3,
                        height: 2,
                    })),
                    _ => None,
                })
            })
            .unwrap()
            .unwrap();
            assert_eq!(reads.len(), 1);
            let item = build_item_with_settings(
                &store,
                &payload,
                &capture,
                &crate::settings::Sensitive::default(),
                false,
            )
            .unwrap()
            .unwrap();
            assert_eq!(item.kind, expected);
        }
    }

    #[test]
    fn file_capture_rules_keep_directories_and_limit_each_regular_file() {
        let root = tempfile::tempdir().unwrap();
        let plain = root.path().join("pdf-not-an-extension.txt");
        let report = root.path().join("report.PDF");
        let archive = root.path().join("backup.TAR.GZ");
        let large = root.path().join("large.txt");
        let directory = root.path().join("folder.pdf");
        for file in [&plain, &report, &archive] {
            std::fs::write(file, b"ok").unwrap();
        }
        std::fs::write(&large, b"too large").unwrap();
        std::fs::create_dir(&directory).unwrap();

        let capture = Capture {
            excluded_file_extensions: vec![" .PDF ".into(), "tar.gz".into(), ".".into()],
            ..Capture::default()
        };
        let suffixes = file_exclusion_suffixes(&capture);
        assert_eq!(suffixes, [".pdf", ".tar.gz"]);
        assert!(capture_file(plain.to_str().unwrap(), &suffixes, Some(2)));
        assert!(capture_file(
            directory.to_str().unwrap(),
            &suffixes,
            Some(2)
        ));
        assert!(!capture_file(report.to_str().unwrap(), &suffixes, Some(2)));
        assert!(!capture_file(archive.to_str().unwrap(), &suffixes, Some(2)));
        assert!(!capture_file(large.to_str().unwrap(), &suffixes, Some(2)));
        assert!(!capture_file("missing.txt", &suffixes, Some(2)));
        assert!(capture_file("missing.txt", &suffixes, None));
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "uses and changes the real Windows clipboard"]
    fn windows_file_capture_exclusions_do_not_fall_back_to_path_text() {
        use clipboard_rs::ClipboardContent;

        let root = tempfile::tempdir().unwrap();
        let allowed = root.path().join("keep.txt");
        let too_large = root.path().join("large.txt");
        let ignored = root.path().join("exclude.PDF");
        std::fs::write(&allowed, b"small").unwrap();
        std::fs::write(&ignored, b"excluded").unwrap();
        let large_file = std::fs::File::create(&too_large).unwrap();
        large_file.set_len(1024 * 1024 + 1).unwrap();
        let allowed = allowed.to_string_lossy().into_owned();
        let paths = vec![
            allowed.clone(),
            ignored.to_string_lossy().into_owned(),
            too_large.to_string_lossy().into_owned(),
        ];
        let ctx = ClipboardContext::new().unwrap();
        ctx.set(vec![
            ClipboardContent::Files(paths.clone()),
            ClipboardContent::Text(paths.join("\n")),
        ])
        .unwrap();

        let reader = ClipboardReader::new().unwrap();
        let capture = Capture {
            order: vec![CaptureKind::Text, CaptureKind::Files],
            excluded_file_extensions: vec!["pdf".into()],
            max_file_mb: 1,
            ..Capture::default()
        };
        let Some(ClipboardPayload::Files(files)) =
            reader.read_with_capture(&capture, false).unwrap()
        else {
            panic!("expected filtered files instead of the accompanying text");
        };
        assert_eq!(files.paths, [allowed]);
        assert_eq!(
            files.original_content_hash,
            Some(content_hash(ClipboardKind::Files, &paths.join("\n")))
        );

        let all_excluded = Capture {
            excluded_file_extensions: vec!["pdf".into(), "txt".into()],
            ..capture
        };
        let Some(ClipboardPayload::Files(files)) =
            reader.read_with_capture(&all_excluded, false).unwrap()
        else {
            panic!("the known excluded copy must not be mistaken for an empty transient read");
        };
        assert!(files.paths.is_empty());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn document_images_are_preserved_when_no_text_representation_is_capturable() {
        let text = TextPayload {
            text: "PowerPoint selection".to_owned(),
            html: None,
            rtf: Some(r"{\rtf1 PowerPoint selection}".to_owned()),
        };
        let capture = Capture {
            text: false,
            rtf: false,
            ..Capture::default()
        };

        assert!(!can_capture_document_text(&capture, &text, false));
        assert!(can_capture_document_text(&Capture::default(), &text, false));
        let with_html = TextPayload {
            html: Some("<b>PowerPoint selection</b>".to_owned()),
            ..text
        };
        assert!(can_capture_document_text(&capture, &with_html, false));
        assert!(!can_capture_document_text(&capture, &with_html, true));
    }

    #[test]
    fn plain_paste_prefers_file_paths_over_text() {
        let paths = vec!["a folder/one.txt".to_owned(), "two.txt".to_owned()];
        let text = resolve_plain_paste_text(Some(paths), || panic!("text was read")).unwrap();

        assert_eq!(text.as_deref(), Some("a folder/one.txt\ntwo.txt"));
    }

    #[test]
    fn plain_paste_preserves_text_and_whitespace() {
        for text in [" \t文本\n ", " \t\n"] {
            let result = resolve_plain_paste_text(None, || Ok(Some(text.to_owned()))).unwrap();
            assert_eq!(result.as_deref(), Some(text));
        }

        assert_eq!(
            resolve_plain_paste_text(None, || Ok(Some(String::new()))).unwrap(),
            None
        );
        assert_eq!(resolve_plain_paste_text(None, || Ok(None)).unwrap(), None);
    }

    /// 用 image crate 生成一张纯色 PNG，取其真实头部字节验证解析。
    fn sample_png(w: u32, h: u32) -> Vec<u8> {
        use std::io::Cursor;
        let buf = image::RgbaImage::from_pixel(w, h, image::Rgba([1, 2, 3, 255]));
        let mut out = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(buf)
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    #[test]
    fn png_dimensions_reads_real_png_header() {
        assert_eq!(png_dimensions(&sample_png(123, 45)), Some((123, 45)));
    }

    #[test]
    fn png_dimensions_rejects_non_png_and_truncated() {
        // 非 PNG 签名。
        assert_eq!(png_dimensions(b"not a png at all really"), None);
        // 截断到 24 字节以下。
        assert_eq!(png_dimensions(&sample_png(8, 8)[..20]), None);
        // 空。
        assert_eq!(png_dimensions(&[]), None);
    }

    #[test]
    fn rich_text_without_plain_is_not_captureable_text() {
        let text = TextPayload {
            text: String::new(),
            html: Some("<b>only html</b>".to_owned()),
            rtf: Some(r"{\rtf1 only rtf}".to_owned()),
        };

        assert!(!text_contains_kind(&text, CaptureKind::Html));
        assert!(!text_contains_kind(&text, CaptureKind::Rtf));
        assert!(!text_contains_kind(&text, CaptureKind::Text));
    }

    #[test]
    #[ignore = "touches the real system clipboard; run with --ignored on a desktop session"]
    fn round_trip_text() {
        let _guard = crate::clipboard::test_lock::serial();
        let ctx = ClipboardContext::new().unwrap();
        ctx.set_text("hello ecopaste".to_string()).unwrap();

        let payload = ClipboardReader::new()
            .unwrap()
            .read_with_capture(&Capture::default(), false)
            .unwrap()
            .expect("clipboard should contain text");

        match payload {
            ClipboardPayload::Text(text) => assert_eq!(text.text, "hello ecopaste"),
            other => panic!("expected text payload, got {other:?}"),
        }
    }
}
