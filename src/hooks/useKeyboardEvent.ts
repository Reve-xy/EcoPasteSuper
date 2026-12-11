import { useEventListener, useLatest } from "ahooks";
import { TAURI_EVENT } from "@/constants/events";
import { isWinClipboardWindow } from "@/utils/is";
import { useTauriListen } from "./useTauriListen";

type KeyboardEventType = "keydown" | "keyup";

const EDITABLE_GLOBAL_KEYBOARD_ATTRIBUTE = "data-allow-global-keyboard";
const EDITABLE_GLOBAL_KEYBOARD_SELECTOR = `[${EDITABLE_GLOBAL_KEYBOARD_ATTRIBUTE}="true"]`;
const EDITABLE_GLOBAL_HANDOFF_KEYS = new Set([
  "ArrowDown",
  "ArrowLeft",
  "ArrowRight",
  "ArrowUp",
  "Enter",
  "Escape",
  "Tab",
]);

/**
 * 输入框里带 Ctrl 时不交接的键：它们是文本编辑的原生命令，必须留给输入框自己。
 * 把 `Control` 本身或这些键交给全局处理器，会让输入框在按下 Ctrl 的瞬间失焦，
 * 结果 Ctrl+A、Ctrl+C、Ctrl+V 用不了，Ctrl+Space 也切不了输入法。
 */
const EDITABLE_NATIVE_CTRL_KEYS = new Set(["a", "c", "v", "x", "y", "z"]);

/**
 * 输入框里的 Ctrl 组合键是否应该交给全局处理器：单个字母或数字、不带 Alt、且不是原生命令。
 */
function shouldHandoffEditableCtrlKey(event: KeyboardEvent) {
  if (!event.ctrlKey || event.altKey) return false;

  const key = event.key.toLowerCase();
  if (EDITABLE_NATIVE_CTRL_KEYS.has(key)) return false;

  return /^[a-z0-9]$/.test(key);
}

interface NavEventPayload {
  code?: string;
  type: KeyboardEventType;
  key: string;
  ctrlKey?: boolean;
  shiftKey?: boolean;
}

/**
 * 跨平台键盘事件监听 hook。
 *
 * macOS 与可聚焦窗口直接监听浏览器键盘事件；Windows 剪贴板窗口默认不可聚焦，
 * 导航键通常来自 Rust 低级钩子，但输入控件仍保留浏览器原生输入行为。
 */
export const useKeyboardEvent = (
  type: KeyboardEventType,
  handler: (event: KeyboardEvent) => void,
) => {
  const isWindowsClipboardWindow = isWinClipboardWindow();
  const handlerRef = useLatest(handler);

  const handleBrowserEvent = (event: KeyboardEvent) => {
    // 输入法合成期间的按键（选词回车等）属于输入过程，不是对列表的操作。
    if (event.isComposing || event.keyCode === 229) return;

    if (isWindowsClipboardWindow) {
      const editableTarget = findEditableElement(event.target);
      if (editableTarget && event.key !== "Control" && event.key !== "Meta") {
        if (!shouldHandoffEditableKeyboard(editableTarget, event)) return;

        editableTarget.blur();
      }
    }

    handlerRef.current(event);
  };

  useEventListener(type, handleBrowserEvent);

  useTauriListen<NavEventPayload>(TAURI_EVENT.KEYBOARD_NAV, (event) => {
    if (!isWindowsClipboardWindow) return;
    if (shouldUseNativeEditableKeyboard(document.activeElement)) return;

    const { type: payloadType, ...rest } = event.payload;

    if (payloadType !== type || !rest.key) return;

    handlerRef.current(
      new KeyboardEvent(payloadType, { cancelable: true, ...rest }),
    );
  });
};

function findEditableElement(target: EventTarget | null): HTMLElement | null {
  if (!(target instanceof Element)) return null;

  let element: Element | null = target;
  while (element) {
    if (element instanceof HTMLElement) {
      if (element.isContentEditable) return element;

      const tagName = element.tagName.toLowerCase();
      if (tagName === "input" || tagName === "textarea") return element;
    }

    element = element.parentElement;
  }

  return null;
}

function shouldUseNativeEditableKeyboard(target: EventTarget | null) {
  return findEditableElement(target) !== null;
}

function shouldHandoffEditableKeyboard(
  target: HTMLElement,
  event: KeyboardEvent,
) {
  if (event.type !== "keydown") return false;
  if (!target.closest(EDITABLE_GLOBAL_KEYBOARD_SELECTOR)) return false;

  return (
    EDITABLE_GLOBAL_HANDOFF_KEYS.has(event.key) ||
    shouldHandoffEditableCtrlKey(event)
  );
}
