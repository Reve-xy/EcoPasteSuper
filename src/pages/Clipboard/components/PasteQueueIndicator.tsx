import { useMount } from "ahooks";
import { Badge, Button, Popover } from "antd";
import type { FC } from "react";
import { useTranslation } from "react-i18next";
import { useSnapshot } from "valtio";
import type { QueueEntry } from "@/commands";
import CustomIconButton from "@/components/CustomIconButton";
import Tooltip from "@/components/Tooltip";
import { TAURI_EVENT } from "@/constants/events";
import { useTauriListen } from "@/hooks/useTauriListen";
import { demoMaskState } from "@/stores/demoMask";
import {
  pasteQueueNext,
  pasteQueueState,
  refreshPasteQueue,
  removeQueueEntries,
  reorderQueue,
} from "@/stores/pasteQueue";

interface QueueRowProps {
  entry: QueueEntry;
  isFirst: boolean;
  isLast: boolean;
  onMoveUp: () => void;
  onMoveDown: () => void;
  onRemove: () => void;
}

/**
 * 队列单行：摘要 + 上移 / 下移 / 移除；演示遮挡开启时摘要不显示。
 */
const QueueRow: FC<QueueRowProps> = (props) => {
  const { entry, isFirst, isLast, onMoveUp, onMoveDown, onRemove } = props;
  const { t } = useTranslation("clipboard");
  const { enabled: demoMasked } = useSnapshot(demoMaskState);

  return (
    <div className="flex items-center gap-1 py-0.5">
      <div className="min-w-0 flex-1">
        <div className="truncate text-sm">
          {demoMasked
            ? t("demoMask.maskedContent")
            : (entry.summary ?? entry.id)}
        </div>
      </div>

      <Tooltip title={t("queue.moveUp")}>
        <Button
          aria-label={t("queue.moveUp")}
          disabled={isFirst}
          onClick={onMoveUp}
          size="small"
          type="text"
        >
          <i aria-hidden className="i-lucide:arrow-up text-xs" />
        </Button>
      </Tooltip>

      <Tooltip title={t("queue.moveDown")}>
        <Button
          aria-label={t("queue.moveDown")}
          disabled={isLast}
          onClick={onMoveDown}
          size="small"
          type="text"
        >
          <i aria-hidden className="i-lucide:arrow-down text-xs" />
        </Button>
      </Tooltip>

      <Tooltip title={t("queue.remove")}>
        <Button
          aria-label={t("queue.remove")}
          onClick={onRemove}
          size="small"
          type="text"
        >
          <i aria-hidden className="i-lucide:x text-xs" />
        </Button>
      </Tooltip>
    </div>
  );
};

/**
 * 顶栏粘贴队列指示器（F02）：队列非空时显示数量徽标，点击展开管理面板——
 * 查看 / 上移下移 / 移除单条 / 清空 / 立即粘贴下一项。
 */
const PasteQueueIndicator: FC = () => {
  const { t } = useTranslation("clipboard");
  const { entries } = useSnapshot(pasteQueueState);

  useMount(() => {
    void refreshPasteQueue();
  });

  const handleQueueUpdated = () => {
    void refreshPasteQueue();
  };

  useTauriListen(TAURI_EVENT.PASTE_QUEUE_UPDATED, handleQueueUpdated);

  const handleMove = async (index: number, delta: -1 | 1) => {
    const next = [...entries];
    const target = index + delta;

    if (target < 0 || target >= next.length) return;

    const [moved] = next.splice(index, 1);
    next.splice(target, 0, moved);

    try {
      await reorderQueue(next.map((entry) => entry.id));
    } catch {
      // 命令包装层已 toast；快照保持上次成功状态。
    }
  };

  const handleRemove = async (id: string) => {
    try {
      await removeQueueEntries([id], false);
    } catch {
      // 命令包装层已 toast。
    }
  };

  const handleClear = async () => {
    try {
      await removeQueueEntries([], true);
    } catch {
      // 命令包装层已 toast。
    }
  };

  const handlePasteNext = async () => {
    try {
      await pasteQueueNext();
    } catch {
      // 命令包装层已 toast（队列为空 / 注入失败等）。
    }
  };

  if (entries.length === 0) return null;

  const content = (
    <div className="flex w-64 flex-col gap-1">
      <div className="flex items-center justify-between px-1">
        <span className="font-medium text-sm">
          {t("queue.title", { count: entries.length })}
        </span>

        <Button danger onClick={handleClear} size="small" type="link">
          {t("queue.clear")}
        </Button>
      </div>

      <div className="max-h-80 overflow-y-auto px-1">
        {entries.map((entry, index) => {
          return (
            <QueueRow
              entry={entry}
              isFirst={index === 0}
              isLast={index === entries.length - 1}
              key={entry.id}
              onMoveDown={() => {
                void handleMove(index, 1);
              }}
              onMoveUp={() => {
                void handleMove(index, -1);
              }}
              onRemove={() => {
                void handleRemove(entry.id);
              }}
            />
          );
        })}
      </div>

      <Button block onClick={handlePasteNext} size="small" type="primary">
        {t("queue.pasteNext")}
      </Button>

      <div className="px-1 text-ant-tertiary text-xs">{t("queue.hint")}</div>
    </div>
  );

  return (
    <Popover content={content} placement="bottomRight" trigger="click">
      <Tooltip title={t("queue.title", { count: entries.length })}>
        <Badge count={entries.length} offset={[-2, 2]} size="small">
          <CustomIconButton
            aria-label={t("queue.title", { count: entries.length })}
            icon={<i aria-hidden className="i-lucide:list-ordered text-sm" />}
            size="small"
            type="text"
          />
        </Badge>
      </Tooltip>
    </Popover>
  );
};

export default PasteQueueIndicator;
