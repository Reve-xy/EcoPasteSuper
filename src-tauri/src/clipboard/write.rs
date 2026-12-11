//! 剪贴板写回：把 [`ClipboardItem`] 按类型写回系统剪贴板（text / html / rtf / image / files）。
//!
//! 时序约束：[`ClipboardContext`] 是 `!Send`，调用方需在不跨 await 的同步段内完成调用
//! （命令层照 `read_clipboard` 的写法处理）。
//!
//! 回环抑制：写回前向 [`WritebackGuard`] 登记将写入内容的 `content_hash`，
//! OS 监听重新读到同内容时跳过入库，避免「点击粘贴 → 自动新增一条」回环。
//! 哈希必须与 [`crate::clipboard::ingest::build_item`] 在 watcher 路径上将算出的哈希一致：
//! - text / html / rtf：watcher 拿到的 plain/html/rtf 经 `draft_from_text` 后 `content` 即我们写入的串，
//!   `content_hash(Text, written)` 自然匹配；
//! - files：watcher 把路径列表用 `\n` 连接后哈希，与我们 `item.content` 一致；
//! - image：监听读到的是 PNG 字节，由字节算出文件名，再由文件名算出指纹。所以图片必须原样写回，
//!   不能重新压缩，见 [`write_image`]。
//!
//! Windows 上还有一道按剪贴板序列号的抑制，先于指纹判断，见 [`crate::clipboard::guard`]。
//!
//! 纯文本模式（`plain = true`）：忽略 `sub_kind`，写 `search_text`（OS 提供的纯文本表示），
//! 缺失时退回 `content`。供「纯文本粘贴」快捷路径使用。

use clipboard_rs::{Clipboard, ClipboardContent, ClipboardContext};

#[cfg(target_os = "linux")]
use std::sync::Mutex;
#[cfg(target_os = "windows")]
use std::time::Duration;

use super::guard::WritebackGuard;
use super::storage::ImageStore;
use super::PNG_FORMAT;
use crate::core::{AppError, Result};
use crate::db::formats::{ItemFormat, FORMAT_HTML, FORMAT_RTF};
use crate::db::items::content_hash;
use crate::db::models::{ClipboardItem, ClipboardKind, ClipboardSubKind};
#[cfg(target_os = "windows")]
use crate::i18n::commands::Key;
use crate::settings::Language;
#[cfg(target_os = "windows")]
use windows::core::PCWSTR;
#[cfg(target_os = "windows")]
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
#[cfg(target_os = "windows")]
use windows::Win32::Graphics::Gdi::{BITMAPV5HEADER, BI_BITFIELDS};
#[cfg(target_os = "windows")]
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
#[cfg(target_os = "windows")]
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};

/// Windows 剪贴板上 RTF 的注册格式名。
const RTF_FORMAT: &str = "Rich Text Format";

/// 把 `item` 写回系统剪贴板；`plain = true` 强制只写纯文本（剥离 HTML/RTF）。
/// `formats` 是条目附加的富文本表示（见 `db::formats`），与主内容一并写入，由目标程序自选格式。
/// `lang` 是写图片失败时返回给用户的文案所用语言。
pub fn write_item_to_clipboard(
    store: &ImageStore,
    guard: &WritebackGuard,
    item: &ClipboardItem,
    plain: bool,
    formats: &[ItemFormat],
    lang: Language,
) -> Result<()> {
    let _scope = guard.begin_self_write();

    match item.kind {
        ClipboardKind::Text => {
            with_write_context(|ctx| write_text(ctx, guard, item, plain, formats))
        }
        ClipboardKind::Image => write_image(store, guard, lang, item),
        ClipboardKind::Files if plain => {
            with_write_context(|ctx| write_files_as_text(ctx, guard, item))
        }
        ClipboardKind::Files => with_write_context(|ctx| write_files(ctx, guard, item, lang)),
    }
}

/// 把任意纯文本写回系统剪贴板（选区复制 / 选区粘贴用）。
/// 只写 Text flavor，登记回环抑制避免监听把选中文本再次入库。
pub fn write_raw_text(guard: &WritebackGuard, text: &str) -> Result<()> {
    let _scope = guard.begin_self_write();

    with_write_context(|ctx| {
        guard.suppress(content_hash(ClipboardKind::Text, text));
        ctx.set_text(text.to_owned())
    })
}

enum WriteBackend<'a> {
    Native(&'a ClipboardContext),
    #[cfg(target_os = "linux")]
    Wayland,
}

impl WriteBackend<'_> {
    fn set(&self, contents: Vec<ClipboardContent>) -> Result<()> {
        match self {
            Self::Native(ctx) => ctx.set(contents).map_err(clip_err),
            #[cfg(target_os = "linux")]
            Self::Wayland => {
                crate::gnome_wayland::write_selection(wayland_offers(contents)?).map(|_| ())
            }
        }
    }

    fn set_text(&self, text: String) -> Result<()> {
        match self {
            Self::Native(ctx) => ctx.set_text(text).map_err(clip_err),
            #[cfg(target_os = "linux")]
            Self::Wayland => self.set(vec![ClipboardContent::Text(text)]),
        }
    }

    fn set_files(&self, paths: Vec<String>) -> Result<()> {
        match self {
            Self::Native(ctx) => ctx.set_files(paths).map_err(clip_err),
            #[cfg(target_os = "linux")]
            Self::Wayland => self.set(vec![ClipboardContent::Files(paths)]),
        }
    }
}

/// Native Wayland offers multiple representations under the same selection owner.
#[cfg(target_os = "linux")]
fn wayland_offers(contents: Vec<ClipboardContent>) -> Result<Vec<(String, Vec<u8>)>> {
    let mut offers = Vec::new();
    let has_companion_format = contents.len() > 1;
    for content in contents {
        match content {
            ClipboardContent::Text(text) => {
                let bytes = text.into_bytes();
                if has_companion_format {
                    offers.push(("text/plain".into(), bytes.clone()));
                }
                offers.push(("text/plain;charset=utf-8".into(), bytes));
            }
            ClipboardContent::Html(html) => offers.push(("text/html".into(), html.into_bytes())),
            ClipboardContent::Rtf(rtf) => offers.push(("text/rtf".into(), rtf.into_bytes())),
            ClipboardContent::Files(uris) => {
                let list = format!("{}\r\n", uris.join("\r\n"));
                let copied_files = format!("copy\n{}", uris.join("\n"));
                offers.push(("text/uri-list".into(), list.into_bytes()));
                offers.push((
                    "x-special/gnome-copied-files".into(),
                    copied_files.into_bytes(),
                ));
            }
            ClipboardContent::Other(format, bytes) if format == RTF_FORMAT => {
                offers.push(("text/rtf".into(), bytes));
            }
            ClipboardContent::Other(format, bytes) => offers.push((format, bytes)),
            // 图片写回路径始终提供原始 PNG 字节。
            ClipboardContent::Image(_) => {
                return Err(clip_err("Wayland clipboard images require PNG bytes"));
            }
        }
    }

    Ok(offers)
}

#[cfg(not(target_os = "linux"))]
fn with_write_context<T>(write: impl FnOnce(&WriteBackend<'_>) -> Result<T>) -> Result<T> {
    let ctx = ClipboardContext::new().map_err(clip_err)?;
    write(&WriteBackend::Native(&ctx))
}

/// X11 owns the data through a retained context; GNOME owns the published Wayland formats.
#[cfg(target_os = "linux")]
fn with_write_context<T>(write: impl FnOnce(&WriteBackend<'_>) -> Result<T>) -> Result<T> {
    if crate::gnome_wayland::is_wayland() {
        return write(&WriteBackend::Wayland);
    }

    static OWNER: Mutex<Option<ClipboardContext>> = Mutex::new(None);
    let mut owner = OWNER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(ctx) = owner.as_ref() {
        return write(&WriteBackend::Native(ctx));
    }

    let ctx = ClipboardContext::new().map_err(clip_err)?;
    write(&WriteBackend::Native(owner.insert(ctx)))
}

fn write_text(
    ctx: &WriteBackend<'_>,
    guard: &WritebackGuard,
    item: &ClipboardItem,
    plain: bool,
    formats: &[ItemFormat],
) -> Result<()> {
    // 纯文本模式下，OS 提供的 plain 表示优先；缺失时退回 content（plain 文本场景下 content 即纯文本）。
    let (content, sub_kind) = if plain {
        let text = item
            .search_text
            .clone()
            .unwrap_or_else(|| item.content.clone());
        (text, None)
    } else {
        (item.content.clone(), item.sub_kind)
    };

    guard.suppress(content_hash(ClipboardKind::Text, &content));

    match sub_kind {
        // 纯文本模式必须只写 Text flavor，确保清掉剪贴板中可能残留的 HTML/RTF。
        None if plain => ctx.set(vec![ClipboardContent::Text(content)])?,
        // HTML / RTF 必须同时写入纯文本回退：clipboard-rs 的 set_html / set_rich_text
        // 会先 clearContents，单独写时只剩富格式，多数应用读 plain/text 拿不到就拒绝粘贴。
        // 走 set(Vec<ClipboardContent>) 一次写多格式（内部不再相互清空）。
        Some(ClipboardSubKind::Html) => {
            let plain = item.search_text.clone().unwrap_or_else(|| content.clone());
            guard.suppress(content_hash(ClipboardKind::Text, &plain));
            // 同时采集到的 RTF 一并写回：只认 RTF 的程序才拿得到带格式的内容。
            let mut contents = vec![
                ClipboardContent::Text(plain),
                html_clipboard_content(&content),
            ];
            if let Some(rtf) = find_format(formats, FORMAT_RTF) {
                contents.push(rtf_clipboard_content(rtf));
            }
            ctx.set(contents)?;
        }
        Some(ClipboardSubKind::Rtf) => {
            let plain = item.search_text.clone().unwrap_or_else(|| content.clone());
            guard.suppress(content_hash(ClipboardKind::Text, &plain));
            // 优先写 RTF 的原始字节：content 里的字符串经过有损转换，直接写回可能乱码。
            let rtf = find_format(formats, FORMAT_RTF)
                .map(rtf_clipboard_content)
                .unwrap_or(ClipboardContent::Rtf(content));
            let mut contents = vec![ClipboardContent::Text(plain), rtf];
            if let Some(html) = find_format(formats, FORMAT_HTML) {
                if let Ok(html) = String::from_utf8(html.to_vec()) {
                    contents.push(html_clipboard_content(&html));
                }
            }
            ctx.set(contents)?;
        }
        // url / email / color / path 及无 sub_kind 都走纯文本通道。
        _ => ctx.set_text(content)?,
    }
    Ok(())
}

/// 把存盘的原图写回系统剪贴板：PNG 那一格放原字节，位图那一格放解码后的像素。
///
/// PNG 不能重新压缩。监听读到图片后按 PNG 字节算指纹再查库；重新压缩后像素不变、字节变了，
/// 指纹就成了一个库里没有的新值，这次写回会被当成一次新的复制，多出一条记录。
///
/// 不能交给 `ClipboardContext::set_image`：它只收解码后的图片，内部自己把像素压成 PNG，
/// 压出来的字节和存盘的对不上。所以各平台自己把原字节放进去，见 [`set_image_bytes`]。
fn write_image(
    store: &ImageStore,
    guard: &WritebackGuard,
    lang: Language,
    item: &ClipboardItem,
) -> Result<()> {
    let path = store.origin_path(&item.content);
    let bytes = std::fs::read(&path).map_err(|err| {
        log::error!("read image {path:?} failed: {err}");
        AppError::Clipboard(err.to_string())
    })?;

    guard.suppress(item.content_hash.clone());
    set_image_bytes(&bytes, lang)
}

/// 把图片放进系统剪贴板，两格一起写：`PNG` 格式放 `png` 的原字节，`CF_DIBV5` 放同一张图的位图。
///
/// 剪贴板不负责转换图片格式。只读位图的程序（Word、画图等）取位图那一格，读 `PNG` 格式的程序
/// 取前一格，两格都在，双方才都拿得到。位图只能由解码后的像素生成，这一次解码省不掉。
///
/// 两块内存先分配好，之后才打开并清空剪贴板：分配失败时剪贴板里还是用户原来的内容。
#[cfg(target_os = "windows")]
fn set_image_bytes(png: &[u8], lang: Language) -> Result<()> {
    let image = image::load_from_memory(png).map_err(|err| {
        log::error!("decode image for clipboard failed: {err}");

        AppError::Clipboard(command_label(lang, Key::ClipboardImageUnreadable))
    })?;
    let dib = dib_bytes(&image.to_rgba8(), lang)?;
    let png_format = png_clipboard_format(lang)?;

    let png_block = GlobalBuffer::new(png, lang)?;
    let dib_block = GlobalBuffer::new(&dib, lang)?;

    let _session = ClipboardSession::open(lang)?;

    unsafe { EmptyClipboard() }.map_err(|err| clipboard_failed(lang, "empty clipboard", &err))?;
    // PNG 先放：剪贴板按放入的顺序报出格式，信息最全的格式应该排在最前。
    png_block.set_to(png_format, lang)?;
    dib_block.set_to(CF_DIBV5, lang)?;

    Ok(())
}

/// macOS 和 X11 直接写入原 PNG 字节，不经解码和重新压缩。
/// 不经过 `ClipboardContent::Image`：走那个类型库会先解码，再重新压缩成 PNG。
#[cfg(not(target_os = "windows"))]
fn set_image_bytes(png: &[u8], _lang: Language) -> Result<()> {
    with_write_context(|ctx| {
        ctx.set(vec![ClipboardContent::Other(
            PNG_FORMAT.to_owned(),
            png.to_vec(),
        )])
    })
}

/// 标准剪贴板格式 `CF_DIBV5` 的编号：带颜色掩码和透明通道的位图。
#[cfg(target_os = "windows")]
const CF_DIBV5: u32 = 17;

/// `wingdi.h` 的 `LCS_WINDOWS_COLOR_SPACE`，四个字节正好是 "sRGB"，写进位图头表示像素是 sRGB 色彩空间。
/// 项目用的 windows 绑定没有导出这个常量，按头文件里的值自己定义。
#[cfg(target_os = "windows")]
const LCS_WINDOWS_COLOR_SPACE: u32 = 0x7352_4742;

/// 打开剪贴板的重试次数和间隔。别的程序正在读写剪贴板时 `OpenClipboard` 会失败，通常很快就放开。
#[cfg(target_os = "windows")]
const CLIPBOARD_OPEN_ATTEMPTS: u32 = 10;
#[cfg(target_os = "windows")]
const CLIPBOARD_OPEN_RETRY_DELAY: Duration = Duration::from_millis(10);

/// 写图片失败时返回给用户的根因文案。
#[cfg(target_os = "windows")]
fn command_label(lang: Language, key: Key) -> String {
    crate::i18n::commands::label(lang, key).to_owned()
}

/// 写剪贴板失败：技术细节写进日志，返回给前端的是用户看得懂的根因。
#[cfg(target_os = "windows")]
fn clipboard_failed(lang: Language, action: &str, err: &dyn std::fmt::Display) -> AppError {
    log::error!("{action} failed: {err}");

    AppError::Clipboard(command_label(lang, Key::ClipboardImageWriteFailed))
}

/// `PNG` 这个注册格式在系统里的编号。所有程序用同一个名字登记，拿到的是同一个编号。
#[cfg(target_os = "windows")]
fn png_clipboard_format(lang: Language) -> Result<u32> {
    let name: Vec<u16> = PNG_FORMAT
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    // SAFETY: `name` 以 0 结尾，调用期间一直有效。
    let format = unsafe { RegisterClipboardFormatW(PCWSTR::from_raw(name.as_ptr())) };
    if format == 0 {
        return Err(clipboard_failed(
            lang,
            "register PNG clipboard format",
            &windows::core::Error::from_thread(),
        ));
    }

    Ok(format)
}

/// 生成 `CF_DIBV5` 格式的位图数据。系统拿到后会按需换算出老式的位图格式，只认那些格式的程序也读得到。
///
/// 布局是 124 字节的 `BITMAPV5HEADER` 接像素表：
/// - 每个像素 4 字节，头里的四个颜色掩码规定它们依次是蓝、绿、红、透明度；
/// - 像素按行存放，第一行是图片最底下那一行。
#[cfg(target_os = "windows")]
fn dib_bytes(pixels: &image::RgbaImage, lang: Language) -> Result<Vec<u8>> {
    let (width, height) = pixels.dimensions();
    let stride = width as usize * 4;
    let pixel_bytes = stride * height as usize;
    // 位图头里这个字段只有 32 位，像素表超过 4 GiB 的图放不进去。
    let size_image = u32::try_from(pixel_bytes).map_err(|_| {
        log::error!("image is too large for the clipboard: {pixel_bytes} bytes of pixels");

        AppError::Clipboard(command_label(lang, Key::ClipboardImageWriteFailed))
    })?;

    let header = BITMAPV5HEADER {
        bV5Size: size_of::<BITMAPV5HEADER>() as u32,
        bV5Width: width as i32,
        bV5Height: height as i32,
        bV5Planes: 1,
        bV5BitCount: 32,
        bV5Compression: BI_BITFIELDS,
        bV5SizeImage: size_image,
        bV5RedMask: 0x00FF_0000,
        bV5GreenMask: 0x0000_FF00,
        bV5BlueMask: 0x0000_00FF,
        bV5AlphaMask: 0xFF00_0000,
        bV5CSType: LCS_WINDOWS_COLOR_SPACE,
        ..Default::default()
    };

    let header_len = size_of::<BITMAPV5HEADER>();
    let mut data = vec![0u8; header_len + pixel_bytes];
    // SAFETY: `BITMAPV5HEADER` 是 C 兼容布局，里面只有整数，按字节原样拷出就是系统要的头。
    let header_bytes = unsafe {
        std::slice::from_raw_parts((&header as *const BITMAPV5HEADER).cast::<u8>(), header_len)
    };
    data[..header_len].copy_from_slice(header_bytes);

    // 位图自下而上存放：像素表从最后一行取，放进数据的第一行。
    let rows = &mut data[header_len..];
    for (target_row, source_row) in rows
        .chunks_exact_mut(stride)
        .zip(pixels.as_raw().rchunks_exact(stride))
    {
        for (target, source) in target_row
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(source_row.as_chunks::<4>().0)
        {
            target[0] = source[2];
            target[1] = source[1];
            target[2] = source[0];
            target[3] = source[3];
        }
    }

    Ok(data)
}

/// 准备交给剪贴板的一块全局内存。没交出去，或者交出去失败了，离开作用域时由 `Drop` 释放。
#[cfg(target_os = "windows")]
struct GlobalBuffer(HGLOBAL);

#[cfg(target_os = "windows")]
impl GlobalBuffer {
    /// 分配一块内存，把 `bytes` 拷进去。
    fn new(bytes: &[u8], lang: Language) -> Result<Self> {
        // SAFETY: 普通的全局内存分配，没有前置条件。
        let memory = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) }
            .map_err(|err| clipboard_failed(lang, "allocate clipboard memory", &err))?;

        // SAFETY: `memory` 是刚分配出的可移动全局内存，锁定后才能写入。
        let copied = unsafe {
            let target = GlobalLock(memory).cast::<u8>();

            if target.is_null() {
                false
            } else {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), target, bytes.len());
                // 锁定计数归零时系统返回 0，这是成功，返回值不能当成败看。
                let _ = GlobalUnlock(memory);

                true
            }
        };
        if !copied {
            let err = windows::core::Error::from_thread();
            // 这里的 `Self` 还没构造出来，只能显式释放。
            drop(GlobalBuffer(memory));

            return Err(clipboard_failed(lang, "lock clipboard memory", &err));
        }

        Ok(Self(memory))
    }

    /// 把这块内存交给剪贴板的 `format` 格式。成功后内存归系统所有，不再由我们释放。
    fn set_to(self, format: u32, lang: Language) -> Result<()> {
        let memory = self.0;
        // SAFETY: 调用方已经打开并清空剪贴板；这块内存是 `GlobalAlloc(GMEM_MOVEABLE)` 分配的可移动内存，
        // 正是 `SetClipboardData` 要求的类型。
        let result = unsafe { SetClipboardData(format, Some(HANDLE(memory.0))) };

        if let Err(err) = result {
            drop(self);

            return Err(clipboard_failed(lang, "set clipboard data", &err));
        }
        // 系统接管了这块内存，跳过 `Drop`。
        std::mem::forget(self);

        Ok(())
    }
}

#[cfg(target_os = "windows")]
impl Drop for GlobalBuffer {
    fn drop(&mut self) {
        // 这个版本的 windows 绑定把「成功时返回空句柄」也当成失败，返回值判断不了成败，只能忽略。
        let _ = unsafe { GlobalFree(Some(self.0)) };
    }
}

/// 已经打开的系统剪贴板。离开作用域时自动关闭，中途用 `?` 返回也不会把剪贴板一直锁着。
#[cfg(target_os = "windows")]
struct ClipboardSession;

#[cfg(target_os = "windows")]
impl ClipboardSession {
    /// 打开剪贴板。被别的程序占着时稍等重试，重试完还打不开才报错。
    fn open(lang: Language) -> Result<Self> {
        let mut last_error = None;

        for attempt in 0..CLIPBOARD_OPEN_ATTEMPTS {
            if attempt > 0 {
                std::thread::sleep(CLIPBOARD_OPEN_RETRY_DELAY);
            }

            // SAFETY: 空窗口句柄是系统允许的打开方式，剪贴板归当前任务；clipboard-rs 在 Windows 上也是这样打开的。
            match unsafe { OpenClipboard(None) } {
                Ok(()) => return Ok(Self),
                Err(err) => last_error = Some(err),
            }
        }

        let err = last_error.unwrap_or_else(windows::core::Error::from_thread);
        log::error!("open clipboard failed after {CLIPBOARD_OPEN_ATTEMPTS} attempts: {err}");

        Err(AppError::Clipboard(command_label(lang, Key::ClipboardBusy)))
    }
}

#[cfg(target_os = "windows")]
impl Drop for ClipboardSession {
    fn drop(&mut self) {
        // SAFETY: 这个值只在 `open` 成功后存在，关掉的正是那次打开的剪贴板。
        let _ = unsafe { CloseClipboard() };
    }
}

fn write_files(
    ctx: &WriteBackend<'_>,
    guard: &WritebackGuard,
    item: &ClipboardItem,
    _lang: Language,
) -> Result<()> {
    let paths: Vec<String> = item
        .content
        .split('\n')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    if paths.is_empty() {
        return Err(AppError::Clipboard("no files to write".to_owned()));
    }

    // GTK file managers expect escaped file URIs in the X11 clipboard selection.
    #[cfg(target_os = "linux")]
    let paths = paths
        .into_iter()
        .map(|path| {
            url::Url::from_file_path(path)
                .map(String::from)
                .map_err(|()| {
                    let key = crate::i18n::keys::CommandKey::ClipboardFilePathUnavailable;
                    AppError::Clipboard(crate::i18n::commands::label(_lang, key).to_owned())
                })
        })
        .collect::<Result<Vec<_>>>()?;

    guard.suppress(item.content_hash.clone());
    ctx.set_files(paths)?;
    Ok(())
}

/// 把 files 条目的路径列表当文本写回（换行分隔，多文件按行展开）。
/// 与 `write_files` 共用 `content_hash` 抑制——OS 监听不会拿到与原文本完全一致的回环。
fn write_files_as_text(
    ctx: &WriteBackend<'_>,
    guard: &WritebackGuard,
    item: &ClipboardItem,
) -> Result<()> {
    let text = item.content.clone();

    guard.suppress(content_hash(ClipboardKind::Text, &text));
    ctx.set_text(text)?;
    Ok(())
}

/// 附加格式里名为 `format` 的数据。
fn find_format<'a>(formats: &'a [ItemFormat], format: &str) -> Option<&'a [u8]> {
    formats
        .iter()
        .find(|entry| entry.format == format)
        .map(|entry| entry.data.as_slice())
}

/// RTF 字节转成剪贴板内容：合法 UTF-8 走通用 RTF 类型；否则按 Windows 的 RTF 注册格式原样写入，
/// ANSI 代码页字节只能这样保真。
fn rtf_clipboard_content(bytes: &[u8]) -> ClipboardContent {
    match String::from_utf8(bytes.to_vec()) {
        Ok(text) => ClipboardContent::Rtf(text),
        Err(err) => ClipboardContent::Other(RTF_FORMAT.to_owned(), err.into_bytes()),
    }
}

/// Windows 剪贴板上 HTML 的注册格式名。
#[cfg(target_os = "windows")]
const HTML_FORMAT: &str = "HTML Format";

/// 文档里标记选中片段起止的注释，Word、浏览器往剪贴板写 HTML 时都会带上。
#[cfg(target_os = "windows")]
const FRAGMENT_START_MARKER: &str = "<!--StartFragment-->";
#[cfg(target_os = "windows")]
const FRAGMENT_END_MARKER: &str = "<!--EndFragment-->";

/// CF_HTML 头里每个偏移量固定写成 10 位数字，头部长度因此不随内容变化。
#[cfg(target_os = "windows")]
const CF_HTML_OFFSET_WIDTH: usize = 10;

/// 把存下来的 HTML 作为剪贴板内容。
///
/// 存的是剪贴板上整份 HTML 文档：样式在 `<head>` 里，选中的片段由一对标记注明。
/// 有这对标记时按 Windows 剪贴板 HTML 的规范自己拼，文档原样写入，片段偏移量指向标记，
/// 和 Word 自己写剪贴板的方式一致。
///
/// 不能交给 `ClipboardContent::Html`：它把整段内容当成要粘贴的片段，Word 一类程序优先读 HTML，
/// 整份文档被当成片段后会多粘出一个段落，粘出来的内容也和原文不同。它还会按内容首尾猜测要不要
/// 再包一层 `<html><body>`，Word 的文档首尾各带一个换行，每次写回都会被再包一层，读回来和存的对不上。
///
/// 没有标记的零散 HTML（少数程序只给片段）以及非 Windows 平台保持原行为，交给底层库包装。
fn html_clipboard_content(html: &str) -> ClipboardContent {
    #[cfg(target_os = "windows")]
    if let Some((start, end)) = cf_html_fragment_range(html) {
        return ClipboardContent::Other(HTML_FORMAT.to_owned(), cf_html(html, start, end));
    }

    ClipboardContent::Html(html.to_owned())
}

/// 存下来的文档里选中片段的字节范围：最内层那对标记之间。
///
/// 取最内层，是因为历史上被底层库包过一层的文档里有两对标记，里面那对才属于原文档。
/// 没有标记，或起点之后找不到终点时为 `None`。
#[cfg(target_os = "windows")]
fn cf_html_fragment_range(html: &str) -> Option<(usize, usize)> {
    let start = html.rfind(FRAGMENT_START_MARKER)? + FRAGMENT_START_MARKER.len();
    let end = start + html[start..].find(FRAGMENT_END_MARKER)?;

    Some((start, end))
}

/// 按 Windows 剪贴板 HTML 的规范拼出完整内容：头部四个偏移量，后面紧跟原样的文档。
#[cfg(target_os = "windows")]
fn cf_html(html: &str, fragment_start: usize, fragment_end: usize) -> Vec<u8> {
    let header_len = "Version:0.9\r\n".len()
        + ["StartHTML", "EndHTML", "StartFragment", "EndFragment"]
            .iter()
            .map(|key| key.len() + 1 + CF_HTML_OFFSET_WIDTH + 2)
            .sum::<usize>();
    let start_html = header_len;
    let end_html = start_html + html.len();
    let header = format!(
        "Version:0.9\r\nStartHTML:{start_html:0w$}\r\nEndHTML:{end_html:0w$}\r\nStartFragment:{:0w$}\r\nEndFragment:{:0w$}\r\n",
        start_html + fragment_start,
        start_html + fragment_end,
        w = CF_HTML_OFFSET_WIDTH
    );
    debug_assert_eq!(
        header.len(),
        header_len,
        "CF_HTML header length must stay fixed"
    );

    let mut out = Vec::with_capacity(end_html);
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(html.as_bytes());

    out
}

fn clip_err<E: std::fmt::Display>(err: E) -> AppError {
    AppError::Clipboard(err.to_string())
}

#[cfg(test)]
mod tests {
    use super::super::payload::{ClipboardPayload, ImagePayload};
    use super::super::read::ClipboardReader;
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn wayland_writes_publish_plain_html_and_original_rtf_together() {
        let original_rtf = b"{\\rtf1 \xff}".to_vec();
        let offers = wayland_offers(vec![
            ClipboardContent::Text("plain".into()),
            ClipboardContent::Html("<b>plain</b>".into()),
            ClipboardContent::Other(RTF_FORMAT.into(), original_rtf.clone()),
        ])
        .unwrap();

        assert_eq!(
            offers,
            [
                ("text/plain".into(), b"plain".to_vec()),
                ("text/plain;charset=utf-8".into(), b"plain".to_vec()),
                ("text/html".into(), b"<b>plain</b>".to_vec()),
                ("text/rtf".into(), original_rtf),
            ]
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn wayland_plain_text_and_png_can_be_written_with_single_formats() {
        assert_eq!(
            wayland_offers(vec![ClipboardContent::Text("plain".into())]).unwrap(),
            [("text/plain;charset=utf-8".into(), b"plain".to_vec())]
        );
        let png = vec![1, 2, 3];
        assert_eq!(
            wayland_offers(vec![ClipboardContent::Other(
                PNG_FORMAT.into(),
                png.clone()
            )])
            .unwrap(),
            [(PNG_FORMAT.into(), png)]
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn wayland_file_writes_offer_standard_uris_and_nautilus_copy_header() {
        let offers = wayland_offers(vec![ClipboardContent::Files(vec![
            "file:///tmp/a%20b".into(),
            "file:///tmp/c".into(),
        ])])
        .unwrap();
        assert_eq!(
            offers,
            [
                (
                    "text/uri-list".into(),
                    b"file:///tmp/a%20b\r\nfile:///tmp/c\r\n".to_vec(),
                ),
                (
                    "x-special/gnome-copied-files".into(),
                    b"copy\nfile:///tmp/a%20b\nfile:///tmp/c".to_vec(),
                ),
            ]
        );
    }
    use crate::clipboard::{build_item, ImageStore, WritebackGuard};
    use crate::db::models::Platform;
    use chrono::Utc;

    fn text_item(
        content: &str,
        sub: Option<ClipboardSubKind>,
        search: Option<&str>,
    ) -> ClipboardItem {
        ClipboardItem {
            id: uuid::Uuid::new_v4().to_string(),
            kind: ClipboardKind::Text,
            sub_kind: sub,
            code_language: None,
            group_id: None,
            source_app_id: None,
            content_hash: content_hash(ClipboardKind::Text, content),
            content: content.to_owned(),
            search_text: search.map(str::to_owned),
            summary: None,
            file_types: None,
            size: None,
            width: None,
            height: None,
            use_count: 1,
            favorite_order: None,
            is_favorite: false,
            is_pinned: false,
            is_sensitive: false,
            platform: Platform::Macos,
            note: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            sync_rev: None,
            expires_at: None,
            source_app_name: None,
            source_app_icon_file: None,
            source_app_icon_path: None,
            image_thumbnail_path: None,
            file_entries: None,
            files_preview_kind: None,
            available_actions: Vec::new(),
            color_preview: None,
            display_created_at: String::new(),
        }
    }

    fn temp_store() -> (TempDir, ImageStore) {
        let dir = TempDir::new();
        let store = ImageStore::for_test(dir.path().join("resources").join("clipboard-images"));
        (dir, store)
    }

    // 非 UTF-8 的 RTF（含 ANSI 代码页字节）必须原样写入，不能转成字符串。
    #[test]
    fn rtf_bytes_that_are_not_utf8_are_written_raw() {
        let bytes = b"{\\rtf1 \xd6\xd0\xce\xc4}";

        let ClipboardContent::Other(format, data) = rtf_clipboard_content(bytes) else {
            panic!("expected raw RTF bytes");
        };
        assert_eq!(format, "Rich Text Format");
        assert_eq!(data.as_slice(), &bytes[..]);

        assert!(matches!(
            rtf_clipboard_content(b"{\\rtf1 hi}"),
            ClipboardContent::Rtf(_)
        ));
    }

    // 文档原样写入；片段偏移量指向标记，头部偏移量按字节计，前面有中文也不偏。
    #[cfg(target_os = "windows")]
    #[test]
    fn cf_html_keeps_the_document_and_points_offsets_at_the_markers() {
        let doc = "\r\n<html><head><style>中文</style></head><body>\r\n<!--StartFragment--><p>BOX 智能</p><!--EndFragment-->\r\n</body></html>\r\n";
        let (start, end) = cf_html_fragment_range(doc).expect("markers");

        assert_eq!(&doc[start..end], "<p>BOX 智能</p>");

        let all = String::from_utf8(cf_html(doc, start, end)).unwrap();
        let offset = |key: &str| -> usize {
            let line = all.lines().find(|line| line.starts_with(key)).unwrap();

            line[key.len() + 1..]
                .trim_start_matches('0')
                .parse()
                .unwrap()
        };

        assert!(all.ends_with(doc));
        assert_eq!(&all[offset("StartHTML")..offset("EndHTML")], doc);
        assert_eq!(
            &all[offset("StartFragment")..offset("EndFragment")],
            "<p>BOX 智能</p>"
        );
    }

    // 历史上被底层库包过一层的文档有两对标记，片段要取里面那对。
    #[cfg(target_os = "windows")]
    #[test]
    fn cf_html_fragment_range_takes_the_innermost_pair() {
        let doc = "<html><body><!--StartFragment-->\r\n<html><body><!--StartFragment--><b>x</b><!--EndFragment--></body></html>\r\n<!--EndFragment--></body></html>";
        let (start, end) = cf_html_fragment_range(doc).expect("markers");

        assert_eq!(&doc[start..end], "<b>x</b>");
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn cf_html_fragment_range_needs_both_markers_in_order() {
        assert_eq!(cf_html_fragment_range("<b>no markers</b>"), None);
        assert_eq!(
            cf_html_fragment_range("<!--EndFragment-->x<!--StartFragment-->"),
            None
        );
    }

    // 没有片段标记的零散 HTML 保持原行为，交给底层库包装。
    #[test]
    fn html_without_markers_is_left_to_the_library() {
        assert!(matches!(
            html_clipboard_content("<b>no markers</b>"),
            ClipboardContent::Html(_)
        ));
    }

    // 触碰真实剪贴板：写入纯文本 → 读回应为同串，且 guard 已登记本次哈希。
    #[test]
    #[ignore = "touches the real system clipboard; run with --ignored on a desktop session"]
    fn writes_plain_text_and_arms_guard() {
        let _serial = crate::clipboard::test_lock::serial();
        let (_dir, store) = temp_store();
        let guard = WritebackGuard::new();

        let item = text_item("hello write", None, None);
        write_item_to_clipboard(&store, &guard, &item, false, &[], Language::ZhCN).unwrap();

        let reader = ClipboardReader::new().unwrap();
        let payload = reader
            .read_with_capture(&crate::settings::Capture::default(), false)
            .unwrap()
            .expect("should read");
        let read_item = build_item(&store, &payload).unwrap().unwrap();
        assert_eq!(read_item.content, "hello write");
        assert!(guard.should_skip(&read_item.content_hash));
    }

    // 纯文本模式：强制丢弃 HTML，写 search_text。
    #[test]
    #[ignore = "touches the real system clipboard; run with --ignored on a desktop session"]
    fn plain_mode_strips_html() {
        let _serial = crate::clipboard::test_lock::serial();
        let (_dir, store) = temp_store();
        let guard = WritebackGuard::new();

        let item = text_item(
            "<b>Hello</b> World",
            Some(ClipboardSubKind::Html),
            Some("Hello World"),
        );
        write_item_to_clipboard(&store, &guard, &item, true, &[], Language::ZhCN).unwrap();

        let reader = ClipboardReader::new().unwrap();
        let payload = reader
            .read_with_capture(&crate::settings::Capture::default(), false)
            .unwrap()
            .expect("should read");
        let read_item = build_item(&store, &payload).unwrap().unwrap();
        assert_eq!(read_item.kind, ClipboardKind::Text);
        assert_eq!(read_item.sub_kind, None);
        assert_eq!(read_item.content, "Hello World");
    }

    /// 把 `png` 当作一条历史记录落盘，返回对应的 image 条目。
    fn stored_image_item(
        store: &ImageStore,
        png: Vec<u8>,
        width: u32,
        height: u32,
    ) -> ClipboardItem {
        let stored = store
            .store(&ImagePayload {
                bytes: png,
                width,
                height,
            })
            .unwrap();

        ClipboardItem {
            id: uuid::Uuid::new_v4().to_string(),
            kind: ClipboardKind::Image,
            sub_kind: None,
            code_language: None,
            group_id: None,
            source_app_id: None,
            content_hash: content_hash(ClipboardKind::Image, &stored.file_name),
            content: stored.file_name.clone(),
            search_text: None,
            summary: None,
            file_types: None,
            size: Some(stored.size),
            width: Some(stored.width),
            height: Some(stored.height),
            use_count: 1,
            favorite_order: None,
            is_favorite: false,
            is_pinned: false,
            is_sensitive: false,
            platform: Platform::Macos,
            note: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            sync_rev: None,
            expires_at: None,
            source_app_name: None,
            source_app_icon_file: None,
            source_app_icon_path: None,
            image_thumbnail_path: None,
            file_entries: None,
            files_preview_kind: None,
            available_actions: Vec::new(),
            color_preview: None,
            display_created_at: String::new(),
        }
    }

    /// 读回剪贴板上当前的图片。
    fn read_clipboard_image() -> ImagePayload {
        let reader = ClipboardReader::new().unwrap();
        let payload = reader
            .read_with_capture(&crate::settings::Capture::default(), false)
            .unwrap()
            .expect("should read image");

        match payload {
            ClipboardPayload::Image(image) => image,
            _ => panic!("expected an image on the clipboard"),
        }
    }

    // 图片往返：写盘上的 PNG → 写剪贴板 → 读回 → 落盘的文件名应一致（去重哈希命中）。
    #[test]
    #[ignore = "touches the real system clipboard; run with --ignored on a desktop session"]
    fn round_trip_image_matches_hash() {
        let _serial = crate::clipboard::test_lock::serial();
        let (_dir, store) = temp_store();
        let guard = WritebackGuard::new();

        let item = stored_image_item(&store, sample_png(48, 32), 48, 32);
        write_item_to_clipboard(&store, &guard, &item, false, &[], Language::ZhCN).unwrap();

        let read_item = build_item(&store, &ClipboardPayload::Image(read_clipboard_image()))
            .unwrap()
            .unwrap();
        assert_eq!(read_item.kind, ClipboardKind::Image);
        // 往返期望 PNG 字节哈希一致 → 同 content_hash → guard 抑制。
        assert_eq!(read_item.content_hash, item.content_hash);
        assert!(guard.should_skip(&read_item.content_hash));
    }

    // 存盘的 PNG 是别的方式压出来的（这里是 3 通道）。写回后剪贴板上的 PNG 必须还是这些字节：
    // 以前交给库的 set_image，会被重新压成 4 通道，字节变了，读回来的指纹和登记的对不上。
    // Windows 上顺带确认位图那一格也在，只读位图的程序才拿得到。
    #[test]
    #[ignore = "touches the real system clipboard; run with --ignored on a desktop session"]
    fn round_trip_image_keeps_the_stored_png_bytes() {
        let _serial = crate::clipboard::test_lock::serial();
        let (_dir, store) = temp_store();
        let guard = WritebackGuard::new();

        let png = sample_rgb_png(48, 32);
        let item = stored_image_item(&store, png.clone(), 48, 32);
        write_item_to_clipboard(&store, &guard, &item, false, &[], Language::ZhCN).unwrap();

        #[cfg(target_os = "windows")]
        {
            let formats = ClipboardContext::new()
                .unwrap()
                .available_formats()
                .unwrap();
            assert!(
                formats.iter().any(|format| format == PNG_FORMAT),
                "{formats:?}"
            );
            assert!(
                formats.iter().any(|format| format.contains("DIB")),
                "{formats:?}"
            );
        }

        let image = read_clipboard_image();
        assert_eq!(image.bytes, png);

        let read_item = build_item(&store, &ClipboardPayload::Image(image))
            .unwrap()
            .unwrap();
        assert_eq!(read_item.content_hash, item.content_hash);
        assert!(guard.should_skip(&read_item.content_hash));
    }

    // 位图数据的布局：头 124 字节，像素自下而上存放，按蓝、绿、红、透明度排列。
    #[cfg(target_os = "windows")]
    #[test]
    fn dib_bytes_stores_bottom_up_bgra_pixels() {
        use image::{Rgba, RgbaImage};

        // 2×2，四个像素各不相同，带一个透明像素和一个半透明像素。
        let pixels = RgbaImage::from_fn(2, 2, |x, y| match (x, y) {
            (0, 0) => Rgba([1, 2, 3, 255]),
            (1, 0) => Rgba([4, 5, 6, 128]),
            (0, 1) => Rgba([7, 8, 9, 0]),
            _ => Rgba([10, 11, 12, 255]),
        });

        let dib = dib_bytes(&pixels, Language::ZhCN).unwrap();

        let u32_at =
            |offset: usize| u32::from_le_bytes(dib[offset..offset + 4].try_into().unwrap());
        let u16_at =
            |offset: usize| u16::from_le_bytes(dib[offset..offset + 2].try_into().unwrap());
        assert_eq!(u32_at(0), size_of::<BITMAPV5HEADER>() as u32);
        assert_eq!(u32_at(4), 2);
        assert_eq!(u32_at(8), 2);
        assert_eq!(u16_at(12), 1);
        assert_eq!(u16_at(14), 32);
        assert_eq!(u32_at(16), BI_BITFIELDS.0);
        assert_eq!(u32_at(20), 16);
        assert_eq!(u32_at(40), 0x00FF_0000);
        assert_eq!(u32_at(44), 0x0000_FF00);
        assert_eq!(u32_at(48), 0x0000_00FF);
        assert_eq!(u32_at(52), 0xFF00_0000);
        assert_eq!(u32_at(56), LCS_WINDOWS_COLOR_SPACE);
        assert_eq!(
            &dib[size_of::<BITMAPV5HEADER>()..],
            &[9, 8, 7, 0, 12, 11, 10, 255, 3, 2, 1, 255, 6, 5, 4, 128][..]
        );
    }

    fn sample_png(w: u32, h: u32) -> Vec<u8> {
        use std::io::Cursor;
        let buf = image::RgbaImage::from_pixel(w, h, image::Rgba([4, 5, 6, 255]));
        let mut out = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(buf)
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    // 3 通道的纯色 PNG，编码方式和库压出来的 4 通道不同。
    fn sample_rgb_png(w: u32, h: u32) -> Vec<u8> {
        use std::io::Cursor;
        let buf = image::RgbImage::from_pixel(w, h, image::Rgb([4, 5, 6]));
        let mut out = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(buf)
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    struct TempDir(std::path::PathBuf);
    impl TempDir {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!("ecopaste-write-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
        fn path(&self) -> &std::path::Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }
}
