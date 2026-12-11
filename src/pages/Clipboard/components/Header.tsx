import { useDebounceFn } from "ahooks";
import type { MenuProps } from "antd";
import type { ChangeEvent, FC } from "react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { useSnapshot } from "valtio";
import {
  clearClipboardItems,
  setClipboardWindowPinned,
  showWindow,
} from "@/commands";
import CustomIconButton from "@/components/CustomIconButton";
import Dropdown, {
  type AppDropdownProps,
  type DropdownMenuItems,
} from "@/components/Dropdown";
import KeyHint from "@/components/KeyHint";
import Tooltip from "@/components/Tooltip";
import { TAURI_EVENT } from "@/constants/events";
import { WINDOW_LABEL } from "@/constants/windows";
import { useKeyboardEvent } from "@/hooks/useKeyboardEvent";
import { useTauriListen } from "@/hooks/useTauriListen";
import { clipboardViewState } from "@/stores/clipboardView";
import { settingsState } from "@/stores/settings";
import { isMac } from "@/utils/is";
import PasteQueueIndicator from "./PasteQueueIndicator";
import SearchFilterButton from "./SearchFilterButton";
import SearchInput from "./SearchInput";
import SyncButton from "./SyncButton";

interface WindowVisibilityPayload {
  label: string;
  visible: boolean;
}

interface HeaderProps {
  onOpenRecycleBin: () => void;
}

const MORE_ACTION_TRIGGER: AppDropdownProps["trigger"] = ["click"];

/**
 * 剪贴板窗口顶部条：左侧 logo，右侧搜索框和常用窗口操作入口。
 */
const Header: FC<HeaderProps> = (props) => {
  const { onOpenRecycleBin } = props;
  const { t } = useTranslation("clipboard");
  const settings = useSnapshot(settingsState);
  const [pinned, setPinned] = useState(false);
  const [searchBlurToken, setSearchBlurToken] = useState(0);
  const [searchClearToken, setSearchClearToken] = useState(0);
  const [searchFocusToken, setSearchFocusToken] = useState(0);

  /**
   * 统一处理偏好设置入口（按钮点击/快捷键）。
   */
  const handleOpenPreference = () => {
    return showWindow(WINDOW_LABEL.PREFERENCE);
  };

  /**
   * 清空剪贴板历史；确认、toast 与后端调用统一收口在命令包装内。
   */
  const handleClearClipboardItems = async () => {
    await clearClipboardItems();
  };

  /**
   * 更多操作菜单分发：清空记录走确认弹窗，回收站在当前窗口打开。
   */
  const handleMoreMenuClick: MenuProps["onClick"] = async (info) => {
    switch (info.key) {
      case "openPreference":
        await handleOpenPreference();
        return;
      case "clear":
        await handleClearClipboardItems();
        return;
      case "recycleBin":
        onOpenRecycleBin();
        return;
    }
  };

  /**
   * 切换剪贴板窗口固定态：Rust 侧立即生效（resign_key / 外部点击钩子读取），本地态仅用于按钮渲染。
   */
  const handleTogglePinned = async () => {
    const next = !pinned;

    await setClipboardWindowPinned(next);
    setPinned(next);
  };

  /**
   * 标题栏的修饰键快捷键：P 固定 / 取消固定窗口，逗号打开偏好设置。
   * Windows 上面板不接收键盘焦点，这两个键由系统钩子转发，名单见 `keyboard/windows.rs` 的 `ctrl_shortcut_key`。
   */
  const handleHeaderShortcut = (event: KeyboardEvent) => {
    if (
      !(isMac ? event.metaKey : event.ctrlKey) ||
      event.repeat ||
      event.shiftKey ||
      event.altKey
    )
      return;

    const key = event.key.toLowerCase();

    if (key === "p") {
      event.preventDefault();
      void handleTogglePinned();

      return;
    }

    if (key === ",") {
      event.preventDefault();
      void handleOpenPreference();
    }
  };

  useKeyboardEvent("keydown", handleHeaderShortcut);

  /**
   * 防抖写入共享 store：连续打字时仅保留最后一次值，下游 List 直接消费 store 触发查询。
   * 搜索框自身不受 store 控制（非受控），避免 IME composition 期回灌导致重复字符。
   */
  const { cancel: cancelKeywordChange, run: handleKeywordChange } =
    useDebounceFn(
      (event: ChangeEvent<HTMLInputElement>) => {
        clipboardViewState.keyword = event.target.value.trim();
      },
      { wait: 200 },
    );

  /**
   * 清空搜索框并恢复完整列表。
   */
  const clearSearch = () => {
    cancelKeywordChange();
    clipboardViewState.keyword = "";

    setSearchClearToken((current) => {
      return current + 1;
    });
  };

  /**
   * 递增 token 让搜索框失焦，避免窗口重新打开时保留上一次 activeElement。
   */
  const blurSearch = () => {
    setSearchBlurToken((current) => {
      return current + 1;
    });
  };

  /**
   * 递增 token 触发搜索框在窗口完成显示后的下一帧聚焦。
   */
  const focusSearch = () => {
    setSearchFocusToken((current) => {
      return current + 1;
    });
  };

  /**
   * 剪贴板窗口显隐变化时执行搜索框偏好：下次显示时清空关键词，显示后按设置自动聚焦。
   */
  const handleWindowVisibility = (event: {
    payload: WindowVisibilityPayload;
  }) => {
    const { label, visible } = event.payload;
    if (label !== WINDOW_LABEL.CLIPBOARD) return;

    if (!visible) {
      blurSearch();

      if (settings.clipboard.search.clearOnHide) {
        clearSearch();
      }

      return;
    }

    if (settings.clipboard.search.clearOnHide) {
      clearSearch();
    }

    if (!settings.clipboard.search.defaultFocus) {
      blurSearch();

      return;
    }

    focusSearch();
  };

  useTauriListen<WindowVisibilityPayload>(
    TAURI_EVENT.WINDOW_VISIBILITY,
    handleWindowVisibility,
  );

  const moreMenuItems: DropdownMenuItems = [
    {
      icon: "i-lucide:settings",
      key: "openPreference",
      label: t("header.openPreference"),
    },
    {
      icon: "i-lucide:archive-restore",
      key: "recycleBin",
      label: t("batch.openRecycleBin"),
    },
    {
      danger: true,
      icon: "i-lucide:trash-2",
      key: "clear",
      label: t("header.clearRecords"),
    },
  ];

  return (
    <div
      className="flex items-center gap-3 px-3 pt-3 pb-2"
      data-tauri-drag-region
    >
      <img
        alt={t("header.logoAlt")}
        className="size-5 shrink-0"
        src="/logo.png"
      />

      <div className="ml-auto flex min-w-0 items-center gap-2">
        <SearchInput
          allowClear
          aria-label={t("header.searchPlaceholder")}
          blurToken={searchBlurToken}
          className="w-40 min-w-0"
          clearToken={searchClearToken}
          focusToken={searchFocusToken}
          onChange={handleKeywordChange}
          placeholder={t("header.searchPlaceholder")}
          size="small"
        />

        <div className="flex shrink-0 items-center gap-1.5">
          <SearchFilterButton />

          <PasteQueueIndicator />

          <SyncButton />

          <Tooltip title={t(pinned ? "header.unpin" : "header.pin")}>
            <CustomIconButton
              aria-label={t(pinned ? "header.unpin" : "header.pin")}
              aria-pressed={pinned}
              icon={<KeyHint hintKey="P" iconName="i-lets-icons:pin" />}
              onClick={handleTogglePinned}
              size="small"
              type={pinned ? "primary" : "text"}
            />
          </Tooltip>

          <Dropdown
            menu={{ items: moreMenuItems, onClick: handleMoreMenuClick }}
            tooltip={t("header.moreActions")}
            trigger={MORE_ACTION_TRIGGER}
          >
            <CustomIconButton
              aria-haspopup="menu"
              aria-label={t("header.moreActions")}
              icon={<i aria-hidden="true" className="i-lucide:ellipsis" />}
              size="small"
              type="text"
            />
          </Dropdown>
        </div>
      </div>
    </div>
  );
};

export default Header;
