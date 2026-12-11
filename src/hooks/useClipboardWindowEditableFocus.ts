import { useEffect } from "react";
import { setClipboardWindowEditing } from "@/commands";
import { isWinClipboardWindow } from "@/utils/is";

const EDITABLE_BLUR_RESTORE_DELAY_MS = 80;
export const CLIPBOARD_WINDOW_EDITING_SCOPE_CLASS = "clipboard-window-editing";

export const prepareClipboardWindowEditableFocus = async () => {
  if (!isWinClipboardWindow()) return;

  await setClipboardWindowEditing(true);
};

/**
 * Windows 剪贴板窗口在输入控件或指定表单内临时允许聚焦，离开后恢复不可聚焦。
 */
export const useClipboardWindowEditableFocus = () => {
  useEffect(() => {
    if (!isWinClipboardWindow()) return;

    let editing = false;
    let restoreTimer = 0;

    const clearRestoreTimer = () => {
      if (restoreTimer === 0) return;

      window.clearTimeout(restoreTimer);
      restoreTimer = 0;
    };

    const setEditing = async (nextEditing: boolean) => {
      if (editing === nextEditing) return;

      editing = nextEditing;
      await setClipboardWindowEditing(nextEditing);
    };

    const activateEditableTarget = async (target: HTMLElement) => {
      clearRestoreTimer();
      await setEditing(true);

      if (!document.contains(target)) return;
      if (document.activeElement === target) return;
      if (findEditableElement(document.activeElement)) return;

      target.focus();
    };

    const handlePointerDown = (event: PointerEvent) => {
      if (isClipboardWindowEditingScope(event.target)) {
        clearRestoreTimer();
        void setEditing(true);
        return;
      }

      const target = findEditableElement(event.target);
      if (!target) return;

      void activateEditableTarget(target);
    };

    const handleFocusIn = (event: FocusEvent) => {
      if (!canKeepWindowFocus(event.target)) return;

      clearRestoreTimer();
      void setEditing(true);
    };

    const scheduleRestore = () => {
      clearRestoreTimer();

      restoreTimer = window.setTimeout(() => {
        restoreTimer = 0;
        if (canKeepWindowFocus(document.activeElement)) return;

        void setEditing(false);
      }, EDITABLE_BLUR_RESTORE_DELAY_MS);
    };

    const handleVisibilityChange = () => {
      if (document.visibilityState === "visible") return;

      clearRestoreTimer();
      void setEditing(false);
    };

    window.addEventListener("pointerdown", handlePointerDown, true);
    window.addEventListener("focusin", handleFocusIn, true);
    window.addEventListener("focusout", scheduleRestore, true);
    window.addEventListener("blur", scheduleRestore);
    document.addEventListener("visibilitychange", handleVisibilityChange);

    return () => {
      clearRestoreTimer();
      window.removeEventListener("pointerdown", handlePointerDown, true);
      window.removeEventListener("focusin", handleFocusIn, true);
      window.removeEventListener("focusout", scheduleRestore, true);
      window.removeEventListener("blur", scheduleRestore);
      document.removeEventListener("visibilitychange", handleVisibilityChange);
      void setClipboardWindowEditing(false);
    };
  }, []);
};

export function isClipboardWindowEditingScope(target: EventTarget | null) {
  return (
    target instanceof Element &&
    Boolean(target.closest(`.${CLIPBOARD_WINDOW_EDITING_SCOPE_CLASS}`))
  );
}

function canKeepWindowFocus(target: EventTarget | null) {
  return (
    isClipboardWindowEditingScope(target) ||
    Boolean(findEditableElement(target))
  );
}

function findEditableElement(target: EventTarget | null): HTMLElement | null {
  if (!(target instanceof Element)) return null;

  let element: Element | null = target;
  while (element) {
    if (element instanceof HTMLElement && isEditableElement(element)) {
      return element;
    }

    element = element.parentElement;
  }

  return null;
}

function isEditableElement(element: HTMLElement) {
  if (element.isContentEditable) return true;

  const tagName = element.tagName.toLowerCase();

  return tagName === "input" || tagName === "textarea";
}
