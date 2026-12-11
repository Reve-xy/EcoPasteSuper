import { useMount } from "ahooks";
import { Button, Modal, Pagination, Popconfirm, Spin, Tooltip } from "antd";
import type { FC } from "react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Virtuoso } from "react-virtuoso";
import {
  listRecycleItems,
  purgeRecycleItems,
  type RecycleItemRow,
  restoreRecycleItem,
} from "@/commands";
import {
  isCaptureKind,
  resolveCaptureKindIcon,
} from "@/constants/captureKinds";
import { getMessageApi } from "@/utils/feedback";
import { formatBytes } from "../utils/storageUsage";

const PAGE_SIZE = 20;

interface RecycleBinModalProps {
  afterClose?: () => void;
  onCancel: () => void;
  open: boolean;
}

/**
 * 回收站管理：用可滚动的条目列表浏览已删除记录，并支持恢复或彻底删除。
 */
const RecycleBinModal: FC<RecycleBinModalProps> = (props) => {
  const { afterClose, open, onCancel } = props;
  const { t } = useTranslation(["preferences", "clipboard"]);
  const [loading, setLoading] = useState(false);
  const [rows, setRows] = useState<RecycleItemRow[]>([]);
  const [total, setTotal] = useState(0);
  const [page, setPage] = useState(1);

  const loadPage = async (nextPage: number) => {
    setLoading(true);

    try {
      const result = await listRecycleItems(nextPage - 1, PAGE_SIZE);

      setPage(nextPage);
      setRows(result.rows);
      setTotal(result.total);
    } catch {
      // 命令包装层已 toast；保留当前页数据。
    } finally {
      setLoading(false);
    }
  };

  useMount(() => {
    void loadPage(1);
  });

  const handleRestore = async (id: string) => {
    try {
      const restored = await restoreRecycleItem(id);

      if (restored) {
        getMessageApi().success(t("recycle.restored", { ns: "preferences" }));
      } else {
        getMessageApi().warning(
          t("recycle.restoreMissed", { ns: "preferences" }),
        );
      }

      await loadPage(1);
    } catch {
      // 失败后保留当前条目，命令封装负责展示错误。
    }
  };

  const handlePurge = async (id: string) => {
    await purgeRecycleItems([id], false);
    const lastPage = Math.max(1, Math.ceil((total - 1) / PAGE_SIZE));
    await loadPage(Math.min(page, lastPage));
  };

  const handlePurgeAll = async () => {
    const removed = await purgeRecycleItems([], true);

    getMessageApi().success(
      t("recycle.purged", { count: removed, ns: "preferences" }),
    );
    await loadPage(1);
  };

  const handlePageChange = (nextPage: number) => {
    void loadPage(nextPage);
  };

  const renderRecycleRow = (_index: number, row: RecycleItemRow) => {
    const kind = row.subKind ?? row.kind;
    const kindIcon = isCaptureKind(kind)
      ? resolveCaptureKindIcon(kind)
      : "i-lucide:archive";
    const summary =
      row.summary ?? t("recycle.noSummary", { ns: "preferences" });

    const handleRestoreClick = () => {
      void handleRestore(row.id);
    };
    const handlePurgeClick = () => {
      void handlePurge(row.id);
    };

    return (
      <div className="flex items-center gap-3 border-ant-split border-b px-3 py-2.5 transition-colors last:border-b-0 hover:bg-ant-fill-quaternary">
        <span className="flex size-9 shrink-0 items-center justify-center rounded-2 bg-ant-fill-quaternary text-ant-secondary">
          <i aria-hidden className={kindIcon} />
        </span>
        <div className="min-w-0 flex-1">
          <div className="flex min-w-0 items-center gap-2">
            <span className="shrink-0 rounded-full bg-ant-fill-quaternary px-2 py-0.5 text-ant-secondary text-xs">
              {t(`clipboard:types.${kind}`)}
            </span>
            <span className="min-w-0 flex-1 truncate text-sm" title={summary}>
              {summary}
            </span>
          </div>
          <div className="mt-1 flex items-center gap-3 text-ant-tertiary text-xs">
            <span>{new Date(row.deletedAt).toLocaleString()}</span>
            {row.size !== null ? <span>{formatBytes(row.size)}</span> : null}
          </div>
        </div>
        <div className="flex shrink-0 items-center gap-1">
          <Tooltip title={t("recycle.restore", { ns: "preferences" })}>
            <Button
              aria-label={t("recycle.restore", { ns: "preferences" })}
              icon={<i aria-hidden className="i-lucide:undo-2" />}
              onClick={handleRestoreClick}
              size="small"
              type="text"
            />
          </Tooltip>
          <Popconfirm
            onConfirm={handlePurgeClick}
            title={t("recycle.purgeConfirm", { ns: "preferences" })}
          >
            <Tooltip title={t("recycle.purge", { ns: "preferences" })}>
              <Button
                aria-label={t("recycle.purge", { ns: "preferences" })}
                danger
                icon={<i aria-hidden className="i-lucide:trash-2" />}
                size="small"
                type="text"
              />
            </Tooltip>
          </Popconfirm>
        </div>
      </div>
    );
  };

  return (
    <Modal
      afterClose={afterClose}
      footer={
        <>
          <Popconfirm
            disabled={total === 0}
            onConfirm={handlePurgeAll}
            title={t("recycle.purgeAllConfirm", { ns: "preferences" })}
          >
            <Button danger disabled={total === 0}>
              {t("recycle.purgeAll", { ns: "preferences" })}
            </Button>
          </Popconfirm>
          <Button onClick={onCancel}>
            {t("recycle.close", { ns: "preferences" })}
          </Button>
        </>
      }
      onCancel={onCancel}
      open={open}
      title={t("recycle.title", { ns: "preferences" })}
      width={680}
    >
      <div className="flex flex-col gap-3">
        <div className="flex items-center justify-between text-ant-secondary text-xs">
          <span>
            {t("recycle.totalItems", { count: total, ns: "preferences" })}
          </span>
          <Pagination
            current={page}
            hideOnSinglePage
            onChange={handlePageChange}
            pageSize={PAGE_SIZE}
            showLessItems
            showSizeChanger={false}
            size="small"
            total={total}
          />
        </div>
        <div className="h-96 overflow-hidden rounded-2 border border-ant-border-secondary bg-ant-container">
          {rows.length > 0 ? (
            <Spin className="size-full" spinning={loading}>
              <Virtuoso
                data={rows}
                defaultItemHeight={68}
                itemContent={renderRecycleRow}
                style={{ height: "24rem" }}
              />
            </Spin>
          ) : (
            <div className="flex size-full flex-col items-center justify-center gap-2 text-ant-secondary">
              <span className="flex size-10 items-center justify-center rounded-full bg-ant-fill-quaternary">
                <i aria-hidden className="i-lucide:archive-restore text-xl" />
              </span>
              <span className="text-sm">
                {t("recycle.empty", { ns: "preferences" })}
              </span>
            </div>
          )}
        </div>
      </div>
    </Modal>
  );
};

export default RecycleBinModal;
