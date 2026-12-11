import type { DragEvent, FC, MouseEvent, PointerEvent, Ref } from "react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { useSnapshot } from "valtio";
import { popupClipboardItemMenu, startDragClipboardItem } from "@/commands";
import AppIcon from "@/components/AppIcon";
import KeyHint from "@/components/KeyHint";
import type { ItemActionLabels } from "@/constants/itemActions";
import { demoMaskState } from "@/stores/demoMask";
import type { ClipboardAction, ClipboardItem } from "@/types/clipboard";
import type { ItemAction } from "@/types/settings";
import { cn } from "@/utils/cn";
import { isLinux, isMac } from "@/utils/is";
import ClipboardQuickActions from "./ClipboardQuickActions";
import FilesCard from "./FilesCard";
import ImageCard from "./ImageCard";
import NoteContentSwitcher from "./NoteContentSwitcher";
import TextCard from "./TextCard";

interface ClipboardCardProps {
  item: ClipboardItem;
  isSelected?: boolean;
  isHoverSelected?: boolean;
  /** 多选模式开关：开启时卡片左上角显示勾选徽标。 */
  isBatchMode?: boolean;
  /** 多选模式下该条目是否被勾选。 */
  isBatchSelected?: boolean;
  /**
   * 快捷键提示字符（"1"–"9" / "0"），存在时在 app 图标上叠加 KeyHint。
   * 只做展示：快速粘贴由列表的集中键盘处理器响应，这里不能再挂回调，否则同一次按键会粘贴两次。
   */
  hintKey?: string;
  /**
   * MOD 键按下时，URL / Email 文本以链接态展示。
   */
  isLinkActive?: boolean;
  /**
   * 点击 URL / Email 文本时打开外部链接。
   */
  onOpenLink?: () => void;
  onViewText?: () => void;
  onPointerEnter?: (event: PointerEvent<HTMLDivElement>) => void;
  onPointerLeave?: (event: PointerEvent<HTMLDivElement>) => void;
  onPointerMove?: (event: PointerEvent<HTMLDivElement>) => void;
  onClick?: (event: MouseEvent<HTMLDivElement>) => void;
  onMouseDown?: (event: MouseEvent<HTMLDivElement>) => void;
  onAuxClick?: (event: MouseEvent<HTMLDivElement>) => void;
  onDoubleClick?: (event: MouseEvent<HTMLDivElement>) => void;
  availableActions?: ClipboardAction[];
  quickActions?: ItemAction[];
  quickActionLabels?: ItemActionLabels;
  onQuickAction?: (action: ItemAction) => Promise<void> | void;
  showOriginalOnHover?: boolean;
  /** 收藏手动排序模式下禁用 OS 拖出，避免与 dnd-kit 拖拽排序冲突。 */
  disableDragOut?: boolean;
  rootRef?: Ref<HTMLDivElement>;
}

/**
 * 按 `kind` 分发到具体卡片组件，统一外层 padding / 时间戳 / 来源应用图标。
 * 区分悬停定位、主动选中与多选勾选；指针事件由列表注入用于 hover preview；
 * 右键根节点弹出 Rust 端原生菜单（避免 tauri-apps/tauri#9470 的 muda use-after-free），
 * 点击菜单项后由列表层订阅 `clipboard://menu-action` 派发到实际处理逻辑。
 */
const ClipboardCard: FC<ClipboardCardProps> = (props) => {
  const {
    item,
    isSelected,
    isHoverSelected,
    isBatchMode,
    isBatchSelected,
    hintKey,
    isLinkActive,
    onOpenLink,
    onViewText,
    onPointerEnter,
    onPointerLeave,
    onPointerMove,
    onClick,
    onMouseDown,
    onAuxClick,
    onDoubleClick,
    availableActions,
    quickActions = [],
    quickActionLabels,
    onQuickAction,
    showOriginalOnHover = true,
    disableDragOut = false,
    rootRef,
  } = props;
  const { kind, sourceAppId, subKind, sourceAppIconPath } = item;
  const canDragOut = !disableDragOut && (!isLinux || kind !== "text");
  const canDragOutFromBody = canDragOut && kind !== "text";
  const { i18n, t } = useTranslation("clipboard");
  const { enabled: demoMasked } = useSnapshot(demoMaskState);
  const [hovered, setHovered] = useState(false);
  const isExplicitlySelected = isSelected && !isHoverSelected;
  const isHighlighted = isExplicitlySelected || isBatchSelected;
  const typeKey = subKind ?? kind;
  const typeLabel = t(`types.${typeKey}`);
  // 敏感标识不限文本类：OCR 命中敏感规则的图片同样标记（卡片上的 OCR 摘要已由后端脱敏）。
  const showSensitiveIndicator = item.isSensitive;
  const showStatusIndicators = item.isPinned || showSensitiveIndicator;
  // 来源应用图标缺失 / 加载失败时回退通用应用图标，不留空位。
  const sourceAppIcon = sourceAppId ? (
    <AppIcon className="size-4" src={sourceAppIconPath} />
  ) : (
    <img
      alt="EcoPaste"
      className="pointer-events-none size-4"
      src={isMac ? "/logo-mac.png" : "/logo.png"}
    />
  );

  /**
   * 仅接管明确可拖出的区域，元素里的文字选区保留浏览器默认行为。
   */
  const handleDragStart = async (event: DragEvent) => {
    if (!(event.target instanceof HTMLElement)) return;
    if (event.target.getAttribute("draggable") !== "true") return;

    event.preventDefault();

    await startDragClipboardItem(item.id);
  };

  /**
   * 收藏排序监听外层指针事件，框选文字时保留浏览器的原生行为。
   */
  const handleTextPointerDown = (event: PointerEvent<HTMLDivElement>) => {
    event.stopPropagation();
  };

  const handleContextMenu = async (event: MouseEvent) => {
    event.preventDefault();

    const actions = availableActions ?? item.availableActions ?? [];
    const { isFavorite, isPinned, note } = item;

    if (actions.length === 0) return;

    await popupClipboardItemMenu(
      item.id,
      [...actions],
      item.groupId,
      isFavorite,
      isPinned,
      Boolean(note),
      event.button === 2 ? { x: event.clientX, y: event.clientY } : void 0,
    );
  };

  const handlePointerEnter = (event: PointerEvent<HTMLDivElement>) => {
    setHovered(true);
    onPointerEnter?.(event);
  };

  const handlePointerLeave = (event: PointerEvent<HTMLDivElement>) => {
    setHovered(false);
    onPointerLeave?.(event);
  };

  const body = (
    <div
      className="min-w-0 select-text"
      draggable={canDragOutFromBody}
      onPointerDown={
        disableDragOut && kind === "text" ? handleTextPointerDown : void 0
      }
    >
      {demoMasked
        ? renderMaskedBody(t)
        : renderBody(item, isLinkActive, onOpenLink)}
    </div>
  );

  return (
    // biome-ignore lint/a11y/useKeyWithClickEvents: The virtual list handles keyboard activation for its selected option.
    <div
      aria-selected={isBatchMode ? isBatchSelected : isSelected}
      className={cn(
        "relative flex flex-col gap-1 overflow-hidden rounded-2 border border-ant-border-secondary p-2 transition-colors duration-150 ease-out hover:border-ant-primary hover:bg-ant-primary-bg motion-reduce:transition-none",
        {
          "bg-ant-container": !isHighlighted && !isHoverSelected,
          "bg-ant-primary-bg": isHighlighted,
          "border-ant-primary bg-ant-primary-bg": isHoverSelected,
          "border-ant-primary-text": isExplicitlySelected,
          "py-1.5": kind === "text",
        },
      )}
      onAuxClick={onAuxClick}
      onClick={onClick}
      onContextMenu={handleContextMenu}
      onDoubleClick={onDoubleClick}
      onDragStart={canDragOut ? handleDragStart : void 0}
      onMouseDown={onMouseDown}
      onPointerEnter={handlePointerEnter}
      onPointerLeave={handlePointerLeave}
      onPointerMove={onPointerMove}
      ref={rootRef}
      role="option"
      tabIndex={-1}
    >
      <div className="flex items-center justify-between text-ant-secondary text-xs">
        <div
          className={cn("flex min-w-0 items-center gap-1 overflow-hidden", {
            "cursor-grab active:cursor-grabbing": canDragOut || disableDragOut,
          })}
          draggable={canDragOut}
        >
          {isBatchMode ? renderBatchIndicator(Boolean(isBatchSelected)) : null}

          {hintKey ? (
            <KeyHint hintKey={hintKey}>{sourceAppIcon}</KeyHint>
          ) : (
            sourceAppIcon
          )}

          <span className="truncate">{typeLabel}</span>
        </div>

        <ClipboardQuickActions
          item={item}
          labels={quickActionLabels}
          onQuickAction={onQuickAction}
          onViewText={
            kind === "text" && !demoMasked && !isBatchMode ? onViewText : void 0
          }
          quickActions={quickActions}
          visible={hovered}
        />
      </div>

      <div className="flex min-w-0 items-end gap-1">
        <div
          className={cn("min-w-0 flex-1 overflow-hidden", {
            "break-all": showSensitiveIndicator,
          })}
        >
          {item.note && !demoMasked ? (
            <div
              className="min-w-0 select-text"
              onPointerDown={disableDragOut ? handleTextPointerDown : void 0}
            >
              <NoteContentSwitcher
                note={item.note}
                showOriginal={showOriginalOnHover && hovered}
              >
                {body}
              </NoteContentSwitcher>
            </div>
          ) : (
            body
          )}
          {item.expiresAt ? (
            <time
              className="block text-ant-secondary text-xs"
              dateTime={item.expiresAt}
            >
              {t("expiry.badge", {
                date: new Date(item.expiresAt).toLocaleString(i18n.language),
              })}
            </time>
          ) : null}
        </div>
        {showStatusIndicators
          ? renderStatusIndicators(item.isPinned, showSensitiveIndicator)
          : null}
      </div>
    </div>
  );
};

/**
 * 多选模式的勾选徽标，与来源图标并排，避免遮住数字快捷键。
 */
function renderBatchIndicator(selected: boolean) {
  return (
    <span
      aria-hidden
      className={cn(
        "flex size-4 shrink-0 items-center justify-center rounded-1 border text-xs",
        selected
          ? "border-ant-primary bg-ant-primary text-ant-light-solid"
          : "border-ant-border bg-ant-container text-transparent",
      )}
    >
      <i aria-hidden className="i-lucide:check leading-none" />
    </span>
  );
}

/**
 * 渲染卡片右下角的状态水印；仅表达状态，不参与交互。
 */
function renderStatusIndicators(isPinned: boolean, isSensitive: boolean) {
  return (
    <div className="pointer-events-none flex shrink-0 items-end gap-1 text-ant-tertiary">
      {isPinned ? (
        <i aria-hidden="true" className="i-ph:push-pin-bold size-5" />
      ) : null}
      {isSensitive ? (
        <i aria-hidden="true" className="i-lucide:key-round size-5" />
      ) : null}
    </div>
  );
}

const renderBody = (
  item: ClipboardItem,
  isLinkActive?: boolean,
  onOpenLink?: () => void,
) => {
  if (item.kind === "image") return <ImageCard {...item} />;

  if (item.kind === "files") return <FilesCard {...item} />;

  return (
    <TextCard {...item} isLinkActive={isLinkActive} onOpenLink={onOpenLink} />
  );
};

/**
 * 演示遮挡（E08）开启时的卡片正文：统一占位块，不泄露任何内容形态差异。
 */
function renderMaskedBody(t: (key: string) => string) {
  return (
    <div
      aria-hidden
      className="flex h-12 select-none items-center gap-2 rounded-1 bg-ant-fill-secondary px-2 text-ant-tertiary text-xs"
    >
      <i aria-hidden className="i-lucide:eye-off shrink-0" />
      {t("demoMask.maskedContent")}
    </div>
  );
}

export default ClipboardCard;
