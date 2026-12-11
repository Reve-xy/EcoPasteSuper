import { useDebounceFn } from "ahooks";
import type { FC, MouseEvent } from "react";
import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  pasteText,
  setClipboardWindowTextSelection,
  writeTextToClipboard,
} from "@/commands";
import { TAURI_EVENT } from "@/constants/events";
import { WINDOW_LABEL } from "@/constants/windows";
import { useKeyboardEvent } from "@/hooks/useKeyboardEvent";
import { useTauriListen } from "@/hooks/useTauriListen";
import type { WindowVisibilityPayload } from "@/pages/Clipboard/hooks/previewController";
import { cn } from "@/utils/cn";
import { getMessageApi } from "@/utils/feedback";
import { isMac, isWin } from "@/utils/is";
import { formatShortcutDisplay } from "@/utils/shortcut";

const EDITABLE_SELECTOR = "input, textarea, [contenteditable=true]";
const TOOLBAR_EDGE_GAP = 8;

interface ToolbarPosition {
  left: number;
  top: number;
}

/**
 * 卡片文字选区的浮动工具条。按钮和快捷键共用复制、粘贴操作。
 */
const SelectionToolbar: FC = () => {
  const { t } = useTranslation("clipboard");
  const [position, setPosition] = useState<ToolbarPosition | null>(null);
  const toolbarRef = useRef<HTMLDivElement>(null);
  const selectionStateRef = useRef({ active: false, syncing: false });

  const { run: schedulePosition, cancel: cancelPosition } = useDebounceFn(
    (bounds: DOMRect) => {
      setPosition({ left: bounds.left + bounds.width / 2, top: bounds.top });
    },
    { wait: 150 },
  );

  /**
   * 先更新本地状态，再依序同步 Windows 钩子。提交期间只保留最新状态。
   */
  const setSelectionActive = useCallback(async (active: boolean) => {
    const state = selectionStateRef.current;
    if (state.active === active) return;

    state.active = active;
    if (!isWin || state.syncing) return;

    state.syncing = true;
    try {
      let sent: boolean;
      do {
        sent = state.active;
        await setClipboardWindowTextSelection(sent);
      } while (sent !== state.active);
    } finally {
      state.syncing = false;
    }
  }, []);

  const hideToolbar = useCallback(() => {
    cancelPosition();
    setPosition(null);
  }, [cancelPosition]);

  const dismissSelection = useCallback(() => {
    void setSelectionActive(false);
    hideToolbar();
  }, [hideToolbar, setSelectionActive]);

  useEffect(() => {
    const handleSelectionChange = () => {
      const selection = getCardTextSelection();
      if (!selection) {
        dismissSelection();
        return;
      }

      void setSelectionActive(true);
      schedulePosition(selection.bounds);
    };

    const handleScroll = () => {
      hideToolbar();
      if (!getCardTextSelection()) void setSelectionActive(false);
    };

    const handlePointerDown = (event: PointerEvent) => {
      if (
        event.target instanceof Node &&
        toolbarRef.current?.contains(event.target)
      )
        return;

      dismissSelection();
    };

    const handleFocusIn = (event: FocusEvent) => {
      if (isEditable(event.target)) dismissSelection();
    };

    document.addEventListener("selectionchange", handleSelectionChange);
    document.addEventListener("focusin", handleFocusIn);
    window.addEventListener("pointerdown", handlePointerDown, true);
    window.addEventListener("scroll", handleScroll, true);
    window.addEventListener("resize", handleScroll);

    return () => {
      document.removeEventListener("selectionchange", handleSelectionChange);
      document.removeEventListener("focusin", handleFocusIn);
      window.removeEventListener("pointerdown", handlePointerDown, true);
      window.removeEventListener("scroll", handleScroll, true);
      window.removeEventListener("resize", handleScroll);
      cancelPosition();
      void setSelectionActive(false);
    };
  }, [
    cancelPosition,
    dismissSelection,
    hideToolbar,
    schedulePosition,
    setSelectionActive,
  ]);

  useTauriListen<WindowVisibilityPayload>(
    TAURI_EVENT.WINDOW_VISIBILITY,
    (event) => {
      const { label, visible } = event.payload;
      if (label !== WINDOW_LABEL.CLIPBOARD || visible) return;

      document.getSelection()?.removeAllRanges();
      dismissSelection();
    },
  );

  /**
   * 工具条接收点击时保留原来的文字选区。
   */
  const handleToolbarMouseDown = (event: MouseEvent<HTMLDivElement>) => {
    event.preventDefault();
    event.stopPropagation();
  };

  const runSelectionAction = async (key: "c" | "v", text: string) => {
    hideToolbar();

    try {
      if (key === "c") {
        await writeTextToClipboard(text);
        getMessageApi().success(t("selection.copied"));
        return;
      }

      await pasteText(text);
    } catch {
      // 命令层已显示错误。
    }
  };

  const handleCopySelection = () => {
    const selection = getCardTextSelection();
    if (selection) void runSelectionAction("c", selection.text);
  };

  const handlePasteSelection = () => {
    const selection = getCardTextSelection();
    if (selection) void runSelectionAction("v", selection.text);
  };

  /**
   * 选区内处理复制、粘贴，输入框和其它组合键继续走各自的处理器。
   */
  const handleSelectionShortcut = (event: KeyboardEvent) => {
    const modifierPressed = isMac ? event.metaKey : event.ctrlKey;
    if (
      !modifierPressed ||
      event.altKey ||
      event.shiftKey ||
      event.defaultPrevented ||
      (isMac ? event.ctrlKey : event.metaKey) ||
      isEditable(event.target ?? document.activeElement)
    )
      return;

    const key = event.key.toLowerCase();
    if ((key !== "c" && key !== "v") || !selectionStateRef.current.active)
      return;

    const selection = getCardTextSelection();
    if (!selection) return;

    event.preventDefault();
    if (event.repeat) return;

    void runSelectionAction(key, selection.text);
  };

  useKeyboardEvent("keydown", handleSelectionShortcut);

  /**
   * 靠近面板边缘时按工具条实际宽度平移，避免按钮被裁切。
   */
  const positionToolbar = (toolbar: HTMLDivElement | null) => {
    toolbarRef.current = toolbar;
    if (!toolbar || !position) return;

    const inset = toolbar.offsetWidth / 2 + TOOLBAR_EDGE_GAP;
    const left = Math.max(
      inset,
      Math.min(position.left, window.innerWidth - inset),
    );
    toolbar.style.left = `${left}px`;
  };

  if (!position) return null;

  return (
    <div
      className="fixed z-50 flex w-max -translate-x-1/2 -translate-y-full items-center gap-0.5 whitespace-nowrap rounded-1 border border-ant-border-secondary bg-ant-elevated px-1 py-0.5 shadow-lg"
      onMouseDown={handleToolbarMouseDown}
      ref={positionToolbar}
      role="toolbar"
      style={{ top: position.top - 6 }}
    >
      <ToolbarButton
        icon="i-lucide:copy"
        label={t("selection.copy")}
        onClick={handleCopySelection}
        shortcutKey="C"
      />
      <span className="h-3 w-px bg-ant-split" />
      <ToolbarButton
        icon="i-lucide:clipboard-paste"
        label={t("selection.paste")}
        onClick={handlePasteSelection}
        shortcutKey="V"
      />
    </div>
  );
};

interface ToolbarButtonProps {
  icon: string;
  label: string;
  onClick: () => void;
  shortcutKey: "C" | "V";
}

const ToolbarButton: FC<ToolbarButtonProps> = (props) => {
  const { icon, label, onClick, shortcutKey } = props;

  return (
    <button
      aria-keyshortcuts={`${isMac ? "Meta" : "Control"}+${shortcutKey}`}
      className={cn(
        "flex cursor-pointer items-center gap-1 rounded-0.5 border-0 bg-transparent px-1.5 py-0.5 text-xs transition-colors",
        "text-ant-secondary hover:bg-ant-fill-tertiary hover:text-ant-text",
      )}
      onClick={onClick}
      title={formatShortcutDisplay(`CmdOrCtrl+${shortcutKey}`)}
      type="button"
    >
      <i aria-hidden className={icon} />
      {label}
    </button>
  );
};

/**
 * 只处理同一张卡片内可见的文字选区，输入控件保留原生操作。
 */
function getCardTextSelection() {
  const selection = document.getSelection();
  if (!selection || selection.isCollapsed || selection.rangeCount === 0)
    return null;
  if (isEditable(document.activeElement)) return null;

  const range = selection.getRangeAt(0);
  const node = range.commonAncestorContainer;
  const element = node instanceof Element ? node : node.parentElement;
  if (!element?.closest('[role="option"]') || isEditable(element)) return null;

  const text = selection.toString();
  if (!text.trim()) return null;

  const bounds = range.getBoundingClientRect();
  if (
    bounds.width === 0 ||
    bounds.height === 0 ||
    bounds.bottom <= 0 ||
    bounds.top >= window.innerHeight
  )
    return null;

  return { bounds, text };
}

function isEditable(target: EventTarget | null) {
  return (
    target instanceof Element && Boolean(target.closest(EDITABLE_SELECTOR))
  );
}

export default SelectionToolbar;
