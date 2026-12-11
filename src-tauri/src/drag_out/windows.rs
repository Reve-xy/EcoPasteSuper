//! Windows drag-out 实现。
//!
//! - **文件**（`start_drag_files`）：直接复用 `drag` crate v2.1.1
//!   （`IDataObject(CF_HDROP)` + `DoDragDrop`），稳定且自带 `IDragSourceHelper` 预览。
//! - **文本 / 富文本**（`start_drag_text`）：自实现 `IDataObject`，支持
//!   `CF_UNICODETEXT` + `CF_HTML`（注册名 "HTML Format"）+ `Rich Text Format`，
//!   接收方按偏好选格式（Word 优先 RTF，浏览器优先 HTML，纯文本退回 plain）。
//!
//! `CF_HTML` / `Rich Text Format` 不是系统常量，需 `RegisterClipboardFormatW` 注册
//! 拿 cfid；用 `OnceLock` 进程级缓存。CF_HTML 的 payload 必须带 Microsoft 定义的
//! header（`Version:0.9\r\nStartHTML:...`），否则 Word / Outlook 不识别。
//!
//! 通用约束：所有入口**必须在拥有窗口的线程上调用**（= Tauri 主线程），否则
//! `IDropSource::QueryContinueDrag` 会立刻返回 `DRAGDROP_S_CANCEL`，拖拽秒取消。
//!
//! `OleInitialize` 用进程级 `Once` 兜底，全程不 Uninitialize。

use std::iter::once;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::{Once, OnceLock};

use tauri::WebviewWindow;
use windows::core::{implement, Error as WinError, Ref, BOOL, HRESULT, PCWSTR};
use windows::Win32::Foundation::{
    GlobalFree, DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, DV_E_FORMATETC,
    E_NOTIMPL, OLE_E_ADVISENOTSUPPORTED, S_OK,
};
use windows::Win32::System::Com::{
    IAdviseSink, IDataObject, IDataObject_Impl, IEnumFORMATETC, IEnumSTATDATA, DATADIR_GET,
    DVASPECT_CONTENT, FORMATETC, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
};
use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};
use windows::Win32::System::Ole::{
    DoDragDrop, IDropSource, IDropSource_Impl, OleInitialize, ReleaseStgMedium, CF_UNICODETEXT,
    DROPEFFECT, DROPEFFECT_COPY,
};
use windows::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
use windows::Win32::UI::Shell::SHCreateStdEnumFmtEtc;
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_SWAPBUTTON};

use crate::core::{AppError, Result};

static OLE_INIT: Once = Once::new();
static CF_HTML: OnceLock<u16> = OnceLock::new();
static CF_RTF: OnceLock<u16> = OnceLock::new();

fn ensure_ole_init() {
    OLE_INIT.call_once(|| unsafe {
        // 进程级一次性初始化，全程不 Uninitialize。
        let _ = OleInitialize(None);
    });
}

/// 注册（或返回已缓存的）剪贴板自定义格式 id。同名格式在进程间共享 id。
fn register_format(name: &str, slot: &'static OnceLock<u16>) -> u16 {
    *slot.get_or_init(|| {
        let wide: Vec<u16> = std::ffi::OsStr::new(name)
            .encode_wide()
            .chain(once(0))
            .collect();
        let id = unsafe { RegisterClipboardFormatW(PCWSTR(wide.as_ptr())) };
        // 返回 0 表示注册失败；正常情况下不会发生。
        id as u16
    })
}

fn cf_html() -> u16 {
    register_format("HTML Format", &CF_HTML)
}

fn cf_rtf() -> u16 {
    register_format("Rich Text Format", &CF_RTF)
}

/// 按 Microsoft CF_HTML spec 构造 payload（UTF-8 字节流，含 header + 片段标记）。
///
/// header 字段是 ASCII 十进制偏移、固定 10 位宽，先写占位再回填实际偏移。
/// 包裹 `<!--StartFragment-->` / `<!--EndFragment-->` 注释，让接收方知道粘贴范围。
fn build_cf_html_payload(html: &str) -> Vec<u8> {
    const HEADER_TMPL: &str = "Version:0.9\r\n\
        StartHTML:0000000000\r\n\
        EndHTML:0000000000\r\n\
        StartFragment:0000000000\r\n\
        EndFragment:0000000000\r\n";
    const HTML_PREFIX: &str = "<html><body>\r\n<!--StartFragment-->";
    const HTML_SUFFIX: &str = "<!--EndFragment-->\r\n</body></html>";

    let mut buf = String::with_capacity(
        HEADER_TMPL.len() + HTML_PREFIX.len() + html.len() + HTML_SUFFIX.len(),
    );
    buf.push_str(HEADER_TMPL);
    let start_html = buf.len();
    buf.push_str(HTML_PREFIX);
    let start_fragment = buf.len();
    buf.push_str(html);
    let end_fragment = buf.len();
    buf.push_str(HTML_SUFFIX);
    let end_html = buf.len();

    let patch = |buf: &mut String, label: &str, value: usize| {
        let needle = format!("{label}:0000000000");
        let replacement = format!("{label}:{value:010}");
        if let Some(pos) = buf.find(&needle) {
            buf.replace_range(pos..pos + needle.len(), &replacement);
        }
    };
    patch(&mut buf, "StartHTML", start_html);
    patch(&mut buf, "EndHTML", end_html);
    patch(&mut buf, "StartFragment", start_fragment);
    patch(&mut buf, "EndFragment", end_fragment);

    buf.into_bytes()
}

/// 把字节缓冲拷到新的 HGLOBAL，包装成 STGMEDIUM 返回。
fn bytes_to_stgmedium(bytes: &[u8]) -> windows::core::Result<STGMEDIUM> {
    unsafe {
        let handle = GlobalAlloc(GMEM_MOVEABLE, bytes.len())?;
        let ptr = GlobalLock(handle) as *mut u8;
        if ptr.is_null() {
            let err = WinError::from_thread();
            let _ = GlobalFree(Some(handle));
            return Err(err);
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
        let _ = GlobalUnlock(handle);

        Ok(STGMEDIUM {
            tymed: TYMED_HGLOBAL.0 as u32,
            u: STGMEDIUM_0 { hGlobal: handle },
            pUnkForRelease: std::mem::ManuallyDrop::new(None),
        })
    }
}

/// 深拷贝一份 TYMED_HGLOBAL 的 STGMEDIUM：新建 HGLOBAL 并 memcpy。
/// 调用方拿到独立的句柄，释放它时不会影响我们持有的原始 medium。
unsafe fn clone_hglobal_medium(src: &STGMEDIUM) -> windows::core::Result<STGMEDIUM> {
    let src_handle = src.u.hGlobal;
    let size = GlobalSize(src_handle);
    let src_ptr = GlobalLock(src_handle) as *const u8;
    if src_ptr.is_null() {
        return Err(WinError::new(E_NOTIMPL, ""));
    }

    let result = bytes_to_stgmedium(std::slice::from_raw_parts(src_ptr, size));
    let _ = GlobalUnlock(src_handle);
    result
}

/// `IDragSourceHelper::InitializeFromBitmap` 内部会用 `SetData` 把若干私有格式
/// （`DragImageBits` / `DragWindow` / `IsShowingLayered` 等）塞回 data object，
/// `IDropTargetHelper` 在接收方一侧再 `GetData` 取出来渲染 ghost。所以我们必须
/// 支持任意 `SetData` 并在 `GetData` / `QueryGetData` 时回放——否则光标下没有预览图。
struct StoredEntry {
    format: FORMATETC,
    medium: STGMEDIUM,
}

// COM 单线程公寓里 Shell 同线程回调；这里只是为了让 `Mutex` 满足类型约束。
unsafe impl Send for StoredEntry {}
unsafe impl Sync for StoredEntry {}

impl Drop for StoredEntry {
    fn drop(&mut self) {
        unsafe {
            ReleaseStgMedium(&mut self.medium);
        }
    }
}

#[implement(IDataObject)]
struct RichDataObject {
    /// UTF-16 with trailing NUL，CF_UNICODETEXT 用。
    text_utf16: Vec<u16>,
    /// 已带 Microsoft CF_HTML header 的 UTF-8 字节流，None 表示不提供 HTML。
    html_bytes: Option<Vec<u8>>,
    /// 原样的 RTF 字节流（ASCII），None 表示不提供 RTF。
    rtf_bytes: Option<Vec<u8>>,
    /// Shell `IDragSourceHelper` 通过 `SetData` 注入的私有格式存储。
    extras: std::sync::Mutex<Vec<StoredEntry>>,
}

impl RichDataObject {
    fn new(plain: &str, html: Option<&str>, rtf: Option<&str>) -> Self {
        let text_utf16: Vec<u16> = std::ffi::OsStr::new(plain)
            .encode_wide()
            .chain(once(0))
            .collect();
        Self {
            text_utf16,
            html_bytes: html.map(build_cf_html_payload),
            rtf_bytes: rtf.map(|s| s.as_bytes().to_vec()),
            extras: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// 判定 FORMATETC 是否落在我们支持的某个格式上。
    fn supported_format(&self, format: *const FORMATETC) -> Option<u16> {
        let fmt = unsafe { format.as_ref()? };
        if fmt.tymed & TYMED_HGLOBAL.0 as u32 == 0 || fmt.dwAspect != DVASPECT_CONTENT.0 {
            return None;
        }
        if fmt.cfFormat == CF_UNICODETEXT.0 {
            return Some(CF_UNICODETEXT.0);
        }
        if self.html_bytes.is_some() && fmt.cfFormat == cf_html() {
            return Some(fmt.cfFormat);
        }
        if self.rtf_bytes.is_some() && fmt.cfFormat == cf_rtf() {
            return Some(fmt.cfFormat);
        }
        None
    }

    fn alloc_for(&self, cf: u16) -> windows::core::Result<STGMEDIUM> {
        if cf == CF_UNICODETEXT.0 {
            let bytes = unsafe {
                std::slice::from_raw_parts(
                    self.text_utf16.as_ptr() as *const u8,
                    self.text_utf16.len() * std::mem::size_of::<u16>(),
                )
            };
            return bytes_to_stgmedium(bytes);
        }
        if cf == cf_html() {
            if let Some(b) = &self.html_bytes {
                return bytes_to_stgmedium(b);
            }
        }
        if cf == cf_rtf() {
            if let Some(b) = &self.rtf_bytes {
                return bytes_to_stgmedium(b);
            }
        }
        Err(WinError::new(DV_E_FORMATETC, ""))
    }
}

#[allow(non_snake_case)]
impl IDataObject_Impl for RichDataObject_Impl {
    fn GetData(&self, pformatetc: *const FORMATETC) -> windows::core::Result<STGMEDIUM> {
        if let Some(cf) = self.supported_format(pformatetc) {
            return self.alloc_for(cf);
        }

        // Shell 注入的私有格式（DragImageBits 等）：按 cfFormat + tymed 匹配存储项。
        // 必须**深拷贝** HGLOBAL 后返回：pUnkForRelease=None 时接收方会 GlobalFree 该句柄，
        // 浅拷贝会导致接收方释放后我们 StoredEntry::drop 再 ReleaseStgMedium，堆双重释放 → 崩溃。
        let req = unsafe {
            match pformatetc.as_ref() {
                Some(f) => *f,
                None => return Err(WinError::new(DV_E_FORMATETC, "")),
            }
        };
        let extras = self
            .extras
            .lock()
            .map_err(|_| WinError::new(E_NOTIMPL, ""))?;
        for entry in extras.iter() {
            if entry.format.cfFormat == req.cfFormat
                && (entry.format.tymed & req.tymed) != 0
                && entry.format.dwAspect == req.dwAspect
            {
                if entry.medium.tymed == TYMED_HGLOBAL.0 as u32 {
                    return unsafe { clone_hglobal_medium(&entry.medium) };
                }
                return Err(WinError::new(DV_E_FORMATETC, ""));
            }
        }
        Err(WinError::new(DV_E_FORMATETC, ""))
    }

    fn GetDataHere(
        &self,
        _pformatetc: *const FORMATETC,
        _pmedium: *mut STGMEDIUM,
    ) -> windows::core::Result<()> {
        Err(WinError::new(E_NOTIMPL, ""))
    }

    fn QueryGetData(&self, pformatetc: *const FORMATETC) -> HRESULT {
        if self.supported_format(pformatetc).is_some() {
            return S_OK;
        }
        let Some(req) = (unsafe { pformatetc.as_ref() }) else {
            return DV_E_FORMATETC;
        };
        if let Ok(extras) = self.extras.lock() {
            for entry in extras.iter() {
                if entry.format.cfFormat == req.cfFormat
                    && entry.format.dwAspect == req.dwAspect
                    && (entry.format.tymed & req.tymed) != 0
                    && entry.medium.tymed == TYMED_HGLOBAL.0 as u32
                {
                    return S_OK;
                }
            }
        }
        DV_E_FORMATETC
    }

    fn GetCanonicalFormatEtc(
        &self,
        _pformatectin: *const FORMATETC,
        pformatetcout: *mut FORMATETC,
    ) -> HRESULT {
        unsafe { (*pformatetcout).ptd = std::ptr::null_mut() };
        E_NOTIMPL
    }

    fn SetData(
        &self,
        pformatetc: *const FORMATETC,
        pmedium: *const STGMEDIUM,
        frelease: BOOL,
    ) -> windows::core::Result<()> {
        // Shell helper 总是 fRelease=TRUE：把 medium 所有权转给我们，由 StoredEntry::drop 释放。
        // fRelease=FALSE 极少见，简单起见拒绝（Shell helper 不会走这条）。
        if !frelease.as_bool() {
            return Err(WinError::new(E_NOTIMPL, ""));
        }
        let format = unsafe {
            match pformatetc.as_ref() {
                Some(f) => *f,
                None => return Err(WinError::new(E_NOTIMPL, "")),
            }
        };
        let medium = unsafe {
            match pmedium.as_ref() {
                Some(m) => std::ptr::read(m),
                None => return Err(WinError::new(E_NOTIMPL, "")),
            }
        };
        let mut extras = self
            .extras
            .lock()
            .map_err(|_| WinError::new(E_NOTIMPL, ""))?;
        // 同格式覆盖：先删旧的（Drop 会 ReleaseStgMedium）。
        extras.retain(|e| {
            !(e.format.cfFormat == format.cfFormat && e.format.dwAspect == format.dwAspect)
        });
        extras.push(StoredEntry { format, medium });
        Ok(())
    }

    fn EnumFormatEtc(&self, dwdirection: u32) -> windows::core::Result<IEnumFORMATETC> {
        if dwdirection != DATADIR_GET.0 as u32 {
            return Err(WinError::new(E_NOTIMPL, ""));
        }

        let mut formats: Vec<FORMATETC> = [
            Some(CF_UNICODETEXT.0),
            self.html_bytes.as_ref().map(|_| cf_html()),
            self.rtf_bytes.as_ref().map(|_| cf_rtf()),
        ]
        .into_iter()
        .flatten()
        .filter(|format| *format != 0)
        .map(|cf_format| FORMATETC {
            cfFormat: cf_format,
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
            ..Default::default()
        })
        .collect();

        let extras = self
            .extras
            .lock()
            .map_err(|_| WinError::new(E_NOTIMPL, ""))?;
        formats.extend(
            extras
                .iter()
                .filter(|entry| entry.medium.tymed == TYMED_HGLOBAL.0 as u32)
                .map(|entry| FORMATETC {
                    ptd: std::ptr::null_mut(),
                    tymed: TYMED_HGLOBAL.0 as u32,
                    ..entry.format
                }),
        );

        unsafe { SHCreateStdEnumFmtEtc(&formats) }
    }

    fn DAdvise(
        &self,
        _pformatetc: *const FORMATETC,
        _advf: u32,
        _padvsink: Ref<'_, IAdviseSink>,
    ) -> windows::core::Result<u32> {
        Err(WinError::new(OLE_E_ADVISENOTSUPPORTED, ""))
    }

    fn DUnadvise(&self, _dwconnection: u32) -> windows::core::Result<()> {
        Err(WinError::new(OLE_E_ADVISENOTSUPPORTED, ""))
    }

    fn EnumDAdvise(&self) -> windows::core::Result<IEnumSTATDATA> {
        Err(WinError::new(OLE_E_ADVISENOTSUPPORTED, ""))
    }
}

#[implement(IDropSource)]
struct DropSource;

#[allow(non_snake_case)]
impl IDropSource_Impl for DropSource_Impl {
    fn QueryContinueDrag(&self, fescapepressed: BOOL, grfkeystate: MODIFIERKEYS_FLAGS) -> HRESULT {
        if fescapepressed.as_bool() {
            DRAGDROP_S_CANCEL
        } else if (grfkeystate & MK_LBUTTON) == MODIFIERKEYS_FLAGS(0) {
            DRAGDROP_S_DROP
        } else {
            S_OK
        }
    }

    fn GiveFeedback(&self, _dweffect: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

/// 读主鼠标键的当前状态，包含左右键交换的 Windows 设置。
pub(crate) fn drag_button_is_down() -> bool {
    unsafe {
        let button = if GetSystemMetrics(SM_SWAPBUTTON) == 0 {
            VK_LBUTTON
        } else {
            VK_RBUTTON
        };
        GetAsyncKeyState(i32::from(button.0)) < 0
    }
}

/// 启动一次文本 drag-out（plain + 可选 html / rtf）。阻塞至 drop 完成；
/// 调用方必须在 Tauri 主线程上跑。
pub fn start_drag_text(
    window: &WebviewWindow,
    plain: &str,
    html: Option<&str>,
    rtf: Option<&str>,
    _preview_png: Option<Vec<u8>>,
) -> Result<()> {
    if plain.is_empty() {
        return Err(AppError::Clipboard("drag-out: empty text".to_string()));
    }

    ensure_ole_init();
    super::windows_ghost::install_for_window(window);

    let data_object: IDataObject = RichDataObject::new(plain, html, rtf).into();
    let drop_source: IDropSource = DropSource.into();

    let mut out = DROPEFFECT::default();
    let hr = unsafe { DoDragDrop(&data_object, &drop_source, DROPEFFECT_COPY, &mut out) };
    hr.ok()
        .map_err(|err| AppError::Clipboard(format!("drag-out failed: {err}")))?;

    if hr == DRAGDROP_S_DROP {
        log::debug!("drag-out text finished: Dropped");
    } else {
        log::debug!("drag-out text finished: {hr:?}");
    }

    Ok(())
}

/// 启动一次文件 drag-out。直接转发到 `drag` crate（其 `CF_HDROP` 实现稳定），
/// 仅做参数适配与错误包装。
pub fn start_drag_files(
    window: &WebviewWindow,
    paths: Vec<PathBuf>,
    preview_png: Option<Vec<u8>>,
) -> Result<()> {
    use drag::{DragItem, Image, Options};

    super::windows_ghost::install_for_window(window);

    // Never use the dragged file itself as a preview. It may be large or not an image.
    let image =
        Image::Raw(preview_png.unwrap_or_else(|| include_bytes!("../../icons/64x64.png").to_vec()));

    drag::start_drag(
        window,
        DragItem::Files(paths),
        image,
        |result, _cursor| {
            log::debug!("drag-out files finished: {result:?}");
        },
        Options::default(),
    )
    .map_err(|err| AppError::Clipboard(format!("drag-out failed: {err}")))?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::TYMED_ISTREAM;

    #[test]
    fn rich_drag_data_is_enumerable_and_accepts_multiple_requested_media() {
        let data: IDataObject =
            RichDataObject::new("拖放文本", Some("<b>拖放</b>"), Some(r"{\rtf1 sample}")).into();
        let unicode: Vec<u8> = "拖放文本"
            .encode_utf16()
            .chain(once(0))
            .flat_map(u16::to_le_bytes)
            .collect();
        let html = build_cf_html_payload("<b>拖放</b>");
        unsafe {
            let formats = data.EnumFormatEtc(DATADIR_GET.0 as u32).unwrap();
            let mut actual = [FORMATETC::default(); 3];
            let mut count = 0;
            assert_eq!(formats.Next(&mut actual, Some(&mut count)), S_OK);
            assert_eq!(count, 3);
            assert_eq!(
                actual.map(|entry| entry.cfFormat),
                [CF_UNICODETEXT.0, cf_html(), cf_rtf()]
            );
        }
        for (format, payload) in [
            (CF_UNICODETEXT.0, unicode.as_slice()),
            (cf_html(), html.as_slice()),
            (cf_rtf(), br"{\rtf1 sample}"),
        ] {
            let requested = FORMATETC {
                cfFormat: format,
                dwAspect: DVASPECT_CONTENT.0,
                lindex: -1,
                tymed: (TYMED_HGLOBAL.0 | TYMED_ISTREAM.0) as u32,
                ..Default::default()
            };
            // The receiver can request and release each payload independently.
            unsafe {
                assert_eq!(data.QueryGetData(&requested), S_OK);
                let mut medium = data.GetData(&requested).unwrap();
                let handle = medium.u.hGlobal;
                let ptr = GlobalLock(handle) as *const u8;
                assert!(!ptr.is_null());
                assert!(GlobalSize(handle) >= payload.len());
                assert_eq!(std::slice::from_raw_parts(ptr, payload.len()), payload);
                let _ = GlobalUnlock(handle);
                ReleaseStgMedium(&mut medium);
            }
        }
    }
}
