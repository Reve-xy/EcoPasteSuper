import { useUnmount } from "ahooks";
import type { FC, MouseEvent, SyntheticEvent } from "react";
import { useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import Tooltip from "@/components/Tooltip";
import {
  filterAvailableItemActions,
  type ItemActionLabels,
  isCopyItemAction,
  resolveItemActionPresentation,
} from "@/constants/itemActions";
import type { ClipboardItem } from "@/types/clipboard";
import type { ItemAction } from "@/types/settings";
import { cn } from "@/utils/cn";

interface ClipboardQuickActionsProps {
  item: ClipboardItem;
  labels?: ItemActionLabels;
  onQuickAction?: (action: ItemAction) => Promise<void> | void;
  onViewText?: () => void;
  quickActions: ItemAction[];
  visible: boolean;
}

interface QuickActionButtonProps {
  action: ItemAction;
  isFavorite: boolean;
  hasNote: boolean;
  isPinned: boolean;
  labels: ItemActionLabels;
  onQuickAction: (action: ItemAction) => Promise<void> | void;
  tabIndex: 0 | -1;
}

const ACTION_BUTTON_CLASS =
  "flex size-5 cursor-pointer items-center justify-center rounded-1.5 border-0 bg-transparent text-ant-secondary transition-colors hover:bg-ant-fill-tertiary hover:text-ant-text motion-reduce:transition-none";

/** 防止卡片处理按钮上的事件并误触发粘贴等动作。 */
const stopQuickActionEvent = (event: SyntheticEvent<HTMLButtonElement>) => {
  event.preventDefault();
  event.stopPropagation();
};

/**
 * 在卡片 meta 右侧展示时间，并在 hover 时替换为当前条目可执行的快捷动作。
 */
const ClipboardQuickActions: FC<ClipboardQuickActionsProps> = (props) => {
  const { item, labels, onQuickAction, onViewText, quickActions, visible } =
    props;
  const { t } = useTranslation("clipboard");
  const availableActions = filterAvailableItemActions(quickActions, item);
  const enabled = Boolean(
    onViewText || (availableActions.length > 0 && labels && onQuickAction),
  );
  const actionsVisible = visible && enabled;
  const tabIndex = actionsVisible ? 0 : -1;
  const handleViewText = (event: MouseEvent<HTMLButtonElement>) => {
    stopQuickActionEvent(event);
    onViewText?.();
  };

  return (
    <div className="grid min-h-6 min-w-0 flex-1 items-center justify-items-end">
      <span
        className={cn(
          "col-start-1 row-start-1 truncate transition-opacity duration-150 ease-out motion-reduce:transition-none",
          {
            "-translate-x-1 opacity-0": actionsVisible,
          },
        )}
      >
        {item.displayCreatedAt ?? item.createdAt}
      </span>

      {enabled ? (
        <div
          aria-hidden={!actionsVisible}
          className={cn(
            "col-start-1 row-start-1 flex max-w-full flex-wrap items-center justify-end gap-0.5 transition-opacity duration-150 ease-out motion-reduce:transition-none",
            {
              "pointer-events-auto opacity-100": actionsVisible,
              "pointer-events-none opacity-0": !actionsVisible,
            },
          )}
        >
          {onViewText ? (
            <Tooltip title={t("edit.viewTitle")}>
              <button
                aria-label={t("edit.viewTitle")}
                className={ACTION_BUTTON_CLASS}
                onAuxClick={stopQuickActionEvent}
                onClick={handleViewText}
                onContextMenu={stopQuickActionEvent}
                onDoubleClick={stopQuickActionEvent}
                onMouseDown={stopQuickActionEvent}
                onPointerDown={stopQuickActionEvent}
                tabIndex={tabIndex}
                type="button"
              >
                <i aria-hidden className="i-lucide:expand text-sm" />
              </button>
            </Tooltip>
          ) : null}

          {labels &&
            onQuickAction &&
            availableActions.map((action) => {
              return (
                <QuickActionButton
                  action={action}
                  hasNote={Boolean(item.note)}
                  isFavorite={item.isFavorite}
                  isPinned={item.isPinned}
                  key={action}
                  labels={labels}
                  onQuickAction={onQuickAction}
                  tabIndex={tabIndex}
                />
              );
            })}
        </div>
      ) : null}
    </div>
  );
};

export default ClipboardQuickActions;

/**
 * 单个 hover 快捷动作按钮；按下时阻止事件冒泡，避免触发卡片点击或自动粘贴。
 */
const QuickActionButton: FC<QuickActionButtonProps> = (props) => {
  const {
    action,
    hasNote,
    isFavorite,
    isPinned,
    labels,
    onQuickAction,
    tabIndex,
  } = props;
  const [copied, setCopied] = useState(false);
  const resetTimerRef = useRef<number | null>(null);
  const activeFavorite = action === "star" && isFavorite;
  const activeNote = action === "note" && hasNote;
  const activePinned = action === "pinItem" && isPinned;
  const activePrimary = activeNote || activePinned;
  const copyAction = isCopyItemAction(action);
  const presentation = resolveItemActionPresentation(action, labels, {
    copied,
    isFavorite: activeFavorite,
    isPinned: activePinned,
  });

  const clearCopiedResetTimer = () => {
    if (resetTimerRef.current === null) return;

    window.clearTimeout(resetTimerRef.current);
    resetTimerRef.current = null;
  };

  const startCopiedFeedback = () => {
    setCopied(true);
    clearCopiedResetTimer();
    resetTimerRef.current = window.setTimeout(() => {
      setCopied(false);
      resetTimerRef.current = null;
    }, 1000);
  };

  useUnmount(() => {
    clearCopiedResetTimer();
  });

  const handleClick = async (event: MouseEvent<HTMLButtonElement>) => {
    stopQuickActionEvent(event);

    if (copyAction && copied) return;

    await onQuickAction(action);

    if (!copyAction) return;

    startCopiedFeedback();
  };

  return (
    <Tooltip title={presentation.label}>
      <button
        aria-label={presentation.label}
        className={cn(ACTION_BUTTON_CLASS, {
          "text-ant-error hover:text-ant-error": presentation.danger,
          "text-ant-primary hover:text-ant-primary": activePrimary,
          "text-ant-success hover:text-ant-success": copied,
          "text-ant-warning hover:text-ant-warning": activeFavorite,
        })}
        onAuxClick={stopQuickActionEvent}
        onClick={handleClick}
        onContextMenu={stopQuickActionEvent}
        onDoubleClick={stopQuickActionEvent}
        onMouseDown={stopQuickActionEvent}
        onPointerDown={stopQuickActionEvent}
        tabIndex={tabIndex}
        type="button"
      >
        <i aria-hidden="true" className={cn(presentation.icon, "text-sm")} />
      </button>
    </Tooltip>
  );
};
