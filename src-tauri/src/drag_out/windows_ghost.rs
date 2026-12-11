//! 让 OLE 拖拽在「我们自己的窗口里」也能显示半透明 ghost 预览图。
//!
//! Win32 OLE 拖拽的 ghost 由**接收方**（光标当前所在窗口注册的 `IDropTarget`）
//! 在每个 `DragEnter` / `DragOver` 回调里转发给 `IDropTargetHelper` 才会绘制。
//! WebView2 自己的 `IDropTarget`（注册在 webview 子窗 HWND 上）**不转发**，
//! 导致从我们窗口拖出去的内容在窗口内没有预览图——必须移到 Explorer / Office 等
//! "正常"窗口才出现 ghost。
//!
//! 解法：把窗口树里所有注册过 `IDropTarget` 的 HWND 上的目标包一层
//! `ForwardingDropTarget`：每个回调先调 `IDropTargetHelper` 再转发回原目标，
//! 既补上 ghost、又不破坏 WebView2 自己的 HTML5 drop 行为。
//!
//! Win32 把原 `IDropTarget` 存在 HWND 的 `OleDropTargetInterface` window prop 上
//! （`RegisterDragDrop` 文档化的内部约定），用 `GetPropW` 即可取回包装。
//!
//! 必须在拥有窗口的线程（= Tauri 主线程）上调用——`RegisterDragDrop` /
//! `RevokeDragDrop` 都有线程亲和性。

use tauri::WebviewWindow;
use windows::core::{implement, w, IUnknown, Interface, Ref, BOOL};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, POINTL};
use windows::Win32::System::Com::{CoCreateInstance, IDataObject, CLSCTX_INPROC_SERVER};
use windows::Win32::System::Ole::{
    IDropTarget, IDropTarget_Impl, RegisterDragDrop, RevokeDragDrop, DROPEFFECT,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Shell::{CLSID_DragDropHelper, IDropTargetHelper};
use windows::Win32::UI::WindowsAndMessaging::{EnumChildWindows, GetPropW, SetPropW};

#[implement(IDropTarget)]
struct ForwardingDropTarget {
    inner: IDropTarget,
    helper: IDropTargetHelper,
    hwnd: HWND,
}

#[allow(non_snake_case)]
impl IDropTarget_Impl for ForwardingDropTarget_Impl {
    fn DragEnter(
        &self,
        pdataobj: Ref<'_, IDataObject>,
        grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        unsafe {
            let p = POINT { x: pt.x, y: pt.y };
            let effect = *pdweffect;
            let _ = self
                .helper
                .DragEnter(self.hwnd, pdataobj.as_ref(), &p, effect);

            self.inner
                .DragEnter(pdataobj.as_ref(), grfkeystate, *pt, pdweffect)
        }
    }

    fn DragOver(
        &self,
        grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        unsafe {
            let p = POINT { x: pt.x, y: pt.y };
            let effect = *pdweffect;
            let _ = self.helper.DragOver(&p, effect);

            self.inner.DragOver(grfkeystate, *pt, pdweffect)
        }
    }

    fn DragLeave(&self) -> windows::core::Result<()> {
        unsafe {
            let _ = self.helper.DragLeave();

            self.inner.DragLeave()
        }
    }

    fn Drop(
        &self,
        pdataobj: Ref<'_, IDataObject>,
        grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        unsafe {
            let p = POINT { x: pt.x, y: pt.y };
            let effect = *pdweffect;
            let _ = self.helper.Drop(pdataobj.as_ref(), &p, effect);

            self.inner
                .Drop(pdataobj.as_ref(), grfkeystate, *pt, pdweffect)
        }
    }
}

/// 给指定 Tauri 窗口的整棵 HWND 树安装 ghost drop target 包装。
/// 幂等、可重复调用；线程要求：拥有窗口的线程（Tauri 主线程）。
pub fn install_for_window(window: &WebviewWindow) {
    let Ok(raw_hwnd) = window.hwnd() else {
        return;
    };
    let hwnd = HWND(raw_hwnd.0);

    unsafe {
        try_wrap_hwnd(hwnd);
        // EnumChildWindows 默认会遍历整棵后代树（不仅是直接子窗）。
        let _ = EnumChildWindows(Some(hwnd), Some(enum_child_proc), LPARAM(0));
    }
}

extern "system" fn enum_child_proc(hwnd: HWND, _lparam: LPARAM) -> BOOL {
    unsafe {
        try_wrap_hwnd(hwnd);
    }
    BOOL(1)
}

/// 取 HWND 上现存的 IDropTarget，包一层 `ForwardingDropTarget` 重新注册。
/// 若该 HWND 没注册过 drop target，或 inner 已经是我们的（避免自嵌套），直接跳过。
unsafe fn try_wrap_hwnd(hwnd: HWND) {
    let target_property = w!("OleDropTargetInterface");
    let wrapper_property = w!("EcoPasteSuper.DragPreviewDropTarget");
    let handle = GetPropW(hwnd, target_property);
    if handle.is_invalid() || handle == GetPropW(hwnd, wrapper_property) {
        return;
    }

    // GetProp 给我们的是借用指针，没 AddRef；用 from_raw_borrowed 借出 IUnknown，
    // 再 cast 到 IDropTarget——cast 内部走 QueryInterface 会 AddRef，得到一份强引用。
    let Some(unk) = IUnknown::from_raw_borrowed(&handle.0) else {
        return;
    };
    let Ok(inner) = unk.cast::<IDropTarget>() else {
        return;
    };

    let helper: IDropTargetHelper =
        match CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER) {
            Ok(h) => h,
            Err(err) => {
                log::warn!("drag ghost: CoCreateInstance(IDropTargetHelper) failed: {err}");
                return;
            }
        };

    let wrapper: IDropTarget = ForwardingDropTarget {
        inner: inner.clone(),
        helper,
        hwnd,
    }
    .into();

    // 先 Revoke 才能 Register 新目标；Revoke 会 Release 原 inner 一次，但我们前面
    // 通过 cast 已经多 AddRef 了一份，余额仍为 +1，inner 不会被释放。
    if let Err(err) = RevokeDragDrop(hwnd) {
        log::debug!("drag ghost: could not replace the current drop target: {err}");
        return;
    }
    if let Err(err) = RegisterDragDrop(hwnd, &wrapper) {
        log::warn!("drag ghost: RegisterDragDrop failed: {err}");
        if let Err(err) = RegisterDragDrop(hwnd, &inner) {
            log::warn!("drag ghost: could not restore the original drop target: {err}");
        }
        return;
    }

    // 注册后窗口属性已指向包装层。按当前 HWND 记录该值，以便 WebView 重建后自然失效。
    let registered = GetPropW(hwnd, target_property);
    if !registered.is_invalid() {
        if let Err(err) = SetPropW(hwnd, wrapper_property, Some(registered)) {
            log::debug!("drag ghost: could not remember the registered drop target: {err}");
        }
    }
}
