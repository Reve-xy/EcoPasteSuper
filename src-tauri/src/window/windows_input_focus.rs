//! Keep UI Automation elements in the same COM apartment from capture to restore.

use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::OnceLock;
use std::time::Duration;

use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::UI::Accessibility::{CUIAutomation8, IUIAutomation2, IUIAutomationElement};

use super::windows::HistoryPasteTarget;
use crate::core::Result;

const PROVIDER_TIMEOUT_MS: u32 = 150;
const REPLY_TIMEOUT: Duration = Duration::from_millis(350);

enum Request {
    Remember(u64, HistoryPasteTarget, SyncSender<bool>),
    Restore(u64, HistoryPasteTarget, SyncSender<()>),
    Forget(u64),
}

static WORKER: OnceLock<Option<SyncSender<Request>>> = OnceLock::new();

/// Save the focused element before activating the clipboard window.
pub(super) fn remember(id: u64, target: HistoryPasteTarget) -> bool {
    let Some(worker) = WORKER.get_or_init(start_worker).as_ref() else {
        return false;
    };
    let (reply, answer) = mpsc::sync_channel(1);
    if worker
        .try_send(Request::Remember(id, target, reply))
        .is_err()
    {
        return false;
    }

    answer.recv_timeout(REPLY_TIMEOUT).unwrap_or(false)
}

/// Give the saved element a chance to recover keyboard focus before dispatch.
pub(super) fn restore(id: u64, target: HistoryPasteTarget) -> Result<()> {
    let Some(Some(worker)) = WORKER.get() else {
        return Ok(());
    };
    let (reply, answer) = mpsc::sync_channel(1);
    if worker.try_send(Request::Restore(id, target, reply)).is_ok() {
        answer
            .recv_timeout(REPLY_TIMEOUT)
            .map_err(|err| anyhow::anyhow!("UI Automation focus restore did not finish: {err}"))?;
    }

    Ok(())
}

pub(super) fn forget(id: u64) {
    if let Some(Some(worker)) = WORKER.get() {
        let _ = worker.try_send(Request::Forget(id));
    }
}

fn start_worker() -> Option<SyncSender<Request>> {
    let (sender, receiver) = mpsc::sync_channel(4);
    match std::thread::Builder::new()
        .name("clipboard-uia".to_owned())
        .spawn(move || run_worker(receiver))
    {
        Ok(_) => Some(sender),
        Err(err) => {
            log::warn!("failed to start clipboard UI Automation thread: {err}");
            None
        }
    }
}

fn run_worker(receiver: Receiver<Request>) {
    if let Err(err) = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok() } {
        log::warn!("failed to initialize clipboard UI Automation COM: {err}");
        return;
    }

    if let Err(err) = process_requests(receiver) {
        log::warn!("clipboard UI Automation unavailable: {err}");
    }
    unsafe { CoUninitialize() };
}

fn process_requests(receiver: Receiver<Request>) -> windows::core::Result<()> {
    let api: IUIAutomation2 =
        unsafe { CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)? };
    unsafe { api.SetConnectionTimeout(PROVIDER_TIMEOUT_MS)? };
    unsafe { api.SetTransactionTimeout(PROVIDER_TIMEOUT_MS)? };
    let mut remembered = None;

    while let Ok(request) = receiver.recv() {
        match request {
            Request::Remember(id, target, reply) => {
                let element = read_focused_element(&api, target);
                let acknowledged = reply.send(element.is_some()).is_ok();
                remembered = element
                    .filter(|_| acknowledged)
                    .map(|element| (id, element));
            }
            Request::Restore(id, target, reply) => {
                if remembered.as_ref().is_some_and(|(saved, _)| *saved == id) {
                    if let Some((_, element)) = remembered.take() {
                        restore_focused_element(&element, target);
                    }
                }
                let _ = reply.send(());
            }
            Request::Forget(id) => {
                if remembered.as_ref().is_some_and(|(saved, _)| *saved == id) {
                    remembered = None;
                }
            }
        }
    }

    Ok(())
}

fn read_focused_element(
    api: &IUIAutomation2,
    target: HistoryPasteTarget,
) -> Option<IUIAutomationElement> {
    if !target.is_foreground() {
        return None;
    }
    let element = unsafe { api.GetFocusedElement() }.ok()?;
    let pid = unsafe { element.CurrentProcessId() }.ok()?;
    let focusable = unsafe { element.CurrentIsKeyboardFocusable() }.ok()?;

    (target.contains_process(pid) && focusable.as_bool() && target.is_foreground())
        .then_some(element)
}

fn restore_focused_element(element: &IUIAutomationElement, target: HistoryPasteTarget) {
    let Ok(pid) = (unsafe { element.CurrentProcessId() }) else {
        return;
    };
    if !target.contains_process(pid) || !target.is_foreground() {
        return;
    }

    if let Err(err) = unsafe { element.SetFocus() } {
        log::debug!("clipboard UI Automation could not restore input focus: {err}");
    }
}
