import { Button, type MenuProps } from "antd";
import type { FC } from "react";
import { useRef } from "react";
import { useTranslation } from "react-i18next";
import ClipboardGroupIcon from "@/components/ClipboardGroupIcon";
import CustomIconButton from "@/components/CustomIconButton";
import Dropdown, {
  type AppDropdownProps,
  type DropdownMenuItem,
  type DropdownMenuItems,
} from "@/components/Dropdown";
import type { ClipboardGroupRecord } from "@/types/clipboard";
import "./BatchActionBar.scss";

const NO_GROUP_KEY = "__none__";
const DROPDOWN_TRIGGER: AppDropdownProps["trigger"] = ["click"];

interface BatchActionBarProps {
  count: number;
  customGroups: ClipboardGroupRecord[];
  /** 当前筛选结果总数（Rust 计数），供「全选筛选结果」文案展示。 */
  filteredTotal: number;
  menuOpen: boolean;
  onCancel: () => void;
  onDelete: () => void;
  onFavorite: (favorite: boolean) => void;
  onMergeCopy: () => void;
  onMenuOpenChange: (open: boolean) => void;
  onQueuePaste: () => void;
  onMoveToGroup: (groupId: string | null) => void;
  onSelectAllFiltered: () => void;
  onSelectAllLoaded: () => void;
}

/**
 * 多选模式的底部浮动操作条。窄窗始终可见选中计数、删除、更多与退出。
 * 「全选已加载」只覆盖当前缓存持有的记录；「全选筛选结果」把冻结查询交给
 * Rust 定义完整集合（跨页有效）。保护过滤、确认弹窗与刷新由 List 注入的回调负责。
 */
const BatchActionBar: FC<BatchActionBarProps> = (props) => {
  const {
    count,
    customGroups,
    filteredTotal,
    menuOpen,
    onCancel,
    onDelete,
    onFavorite,
    onMergeCopy,
    onMenuOpenChange,
    onQueuePaste,
    onMoveToGroup,
    onSelectAllFiltered,
    onSelectAllLoaded,
  } = props;
  const { t } = useTranslation("clipboard");
  const moreButtonRef = useRef<HTMLButtonElement>(null);
  const hasSelection = count > 0;

  const handleMenuOpenChange = (open: boolean) => {
    onMenuOpenChange(open);

    if (!open && document.activeElement?.closest('[role="menu"]')) {
      window.requestAnimationFrame(() => {
        moreButtonRef.current?.focus({ preventScroll: true });
      });
    }
  };

  const handleMenuKeyDown: NonNullable<MenuProps["onKeyDown"]> = (event) => {
    // 菜单动作可能立即退出多选，仍要阻止同一次按键落到列表的粘贴或预览快捷键。
    if (event.key === "Enter" || event.key === " ") {
      event.stopPropagation();
    }
  };

  const handleFavoriteClick = () => {
    onFavorite(true);
  };

  const handleUnfavoriteClick = () => {
    onFavorite(false);
  };

  const handleRemoveFromGroup = () => {
    onMoveToGroup(null);
  };

  const groupMenuItems: DropdownMenuItem[] = [
    {
      icon: "i-lucide:folder-minus",
      key: NO_GROUP_KEY,
      label: t("batch.noGroup"),
      onClick: handleRemoveFromGroup,
    },
    ...customGroups.map((group) => {
      const handleMoveToGroup = () => {
        onMoveToGroup(group.id);
      };

      return {
        icon: <ClipboardGroupIcon icon={group.icon} />,
        key: group.id,
        label: <span className="block max-w-40 truncate">{group.name}</span>,
        onClick: handleMoveToGroup,
      };
    }),
  ];

  const menuItems: DropdownMenuItems = [
    {
      disabled: !hasSelection,
      icon: "i-lucide:copy-plus",
      key: "mergeCopy",
      label: t("batch.mergeCopy"),
      onClick: onMergeCopy,
    },
    {
      disabled: !hasSelection,
      icon: "i-lucide:list-ordered",
      key: "queuePaste",
      label: t("batch.queuePaste"),
      onClick: onQueuePaste,
    },
    {
      disabled: !hasSelection,
      icon: "i-lucide:star",
      key: "favorite",
      label: t("batch.favorite"),
      onClick: handleFavoriteClick,
    },
    {
      disabled: !hasSelection,
      icon: "i-lucide:star-off",
      key: "unfavorite",
      label: t("batch.unfavorite"),
      onClick: handleUnfavoriteClick,
    },
    {
      children: groupMenuItems,
      disabled: !hasSelection,
      icon: "i-lucide:folder-input",
      key: "moveToGroup",
      label: t("batch.moveToGroup"),
    },
    { type: "divider" },
    {
      icon: "i-lucide:list-checks",
      key: "selectAllLoaded",
      label: t("batch.selectAllLoaded"),
      onClick: onSelectAllLoaded,
    },
    {
      icon: "i-lucide:check-check",
      key: "selectAllFiltered",
      label: t("batch.selectAllFiltered", { count: filteredTotal }),
      onClick: onSelectAllFiltered,
    },
  ];

  return (
    <section
      aria-label={t("batch.actions")}
      className="clipboard-batch-surface absolute inset-x-3 bottom-2 z-20 flex h-11 items-center gap-1 rounded-2.5 border border-ant-border px-2 shadow-md"
      data-clipboard-batch-actions=""
    >
      <span
        aria-live="polite"
        className="min-w-0 flex-1 truncate px-1 font-medium text-ant-secondary text-xs tabular-nums"
      >
        {t("batch.selected", { count })}
      </span>

      <CustomIconButton
        className="shrink-0 focus-visible:ring-2 focus-visible:ring-ant-primary-text"
        danger
        disabled={!hasSelection}
        icon={<i aria-hidden className="i-lucide:trash-2 text-sm" />}
        onClick={onDelete}
        size="small"
        type="text"
      >
        {t("batch.delete")}
      </CustomIconButton>

      <Dropdown
        autoFocus
        menu={{
          items: menuItems,
          onKeyDown: handleMenuKeyDown,
          triggerSubMenuAction: "click",
        }}
        onOpenChange={handleMenuOpenChange}
        open={menuOpen}
        placement="topRight"
        trigger={DROPDOWN_TRIGGER}
      >
        <Button
          aria-expanded={menuOpen}
          aria-haspopup="menu"
          className="shrink-0 focus-visible:ring-2 focus-visible:ring-ant-primary-text"
          ref={moreButtonRef}
          size="small"
          type="text"
        >
          {t("batch.moreActions")}
        </Button>
      </Dropdown>

      <CustomIconButton
        aria-label={t("batch.exit")}
        className="shrink-0 focus-visible:ring-2 focus-visible:ring-ant-primary-text"
        icon={<i aria-hidden className="i-lucide:x text-sm" />}
        onClick={onCancel}
        size="small"
        title={t("batch.exit")}
        type="text"
      />
    </section>
  );
};

export default BatchActionBar;

/** 为 44px 高的多选栏和上下间距预留滚动空间，让最后一条可以完整露出。 */
export const BatchActionBarSpacer: FC = () => {
  return <div aria-hidden className="h-15" />;
};
