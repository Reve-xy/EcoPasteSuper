import { useMount } from "ahooks";
import { Button, Modal, Spin } from "antd";
import type { FC } from "react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import {
  cleanResourceCache,
  getStorageBreakdown,
  type StorageBreakdown,
  vacuumDatabase,
} from "@/commands";
import { getMessageApi } from "@/utils/feedback";
import { formatBytes } from "../utils/storageUsage";

interface StorageMaintenanceModalProps {
  afterClose: () => void;
  onCancel: () => void;
  open: boolean;
}

/**
 * 存储与清理（S03）：实际占用分项（数据库 / 原图 / 缩略图 / 图标 / 其它）+
 * 维护动作（清理孤立资源 = 引用校验的缓存清理；数据库收缩 = 独立 VACUUM）。
 * 进入只读不自动扫描删除；清理候选与批量删除走存储统计大盘（R02 会话）。
 */
const StorageMaintenanceModal: FC<StorageMaintenanceModalProps> = (props) => {
  const { afterClose, open, onCancel } = props;
  const { t } = useTranslation(["preferences", "common"]);

  const [loading, setLoading] = useState(true);
  const [breakdown, setBreakdown] = useState<StorageBreakdown | null>(null);
  const [cleaning, setCleaning] = useState(false);
  const [vacuuming, setVacuuming] = useState(false);

  const loadBreakdown = async () => {
    setLoading(true);

    try {
      setBreakdown(await getStorageBreakdown());
    } catch {
      setBreakdown(null);
    } finally {
      setLoading(false);
    }
  };

  useMount(() => {
    void loadBreakdown();
  });

  const handleCleanCache = async () => {
    setCleaning(true);

    try {
      await cleanResourceCache();
      await loadBreakdown();
    } catch {
      // The command reports the operation error; retain the last storage figures.
    } finally {
      setCleaning(false);
    }
  };

  const handleVacuum = async () => {
    setVacuuming(true);

    try {
      await vacuumDatabase();
      getMessageApi().success(t("maintenance.vacuumed", { ns: "preferences" }));
      await loadBreakdown();
    } catch {
      // The command reports the operation error; retain the last storage figures.
    } finally {
      setVacuuming(false);
    }
  };

  const rows: { key: string; label: string; bytes: number }[] = breakdown
    ? [
        {
          bytes: breakdown.databaseBytes,
          key: "database",
          label: t("maintenance.database", { ns: "preferences" }),
        },
        {
          bytes: breakdown.originImagesBytes,
          key: "originImages",
          label: t("maintenance.originImages", { ns: "preferences" }),
        },
        {
          bytes: breakdown.thumbnailBytes,
          key: "thumbnails",
          label: t("maintenance.thumbnails", { ns: "preferences" }),
        },
        {
          bytes: breakdown.appIconsBytes,
          key: "appIcons",
          label: t("maintenance.appIcons", { ns: "preferences" }),
        },
        {
          bytes: breakdown.fileIconsBytes,
          key: "fileIcons",
          label: t("maintenance.fileIcons", { ns: "preferences" }),
        },
        {
          bytes: breakdown.otherResourcesBytes,
          key: "other",
          label: t("maintenance.other", { ns: "preferences" }),
        },
      ]
    : [];

  const total = rows.reduce((sum, row) => {
    return sum + row.bytes;
  }, 0);
  const maxSize = Math.max(
    1,
    ...rows.map((row) => {
      return row.bytes;
    }),
  );

  const busy = cleaning || vacuuming;

  return (
    <Modal
      afterClose={afterClose}
      footer={
        <>
          <Button
            disabled={loading || vacuuming}
            loading={cleaning}
            onClick={handleCleanCache}
          >
            {t("maintenance.cleanCache", { ns: "preferences" })}
          </Button>
          <Button
            disabled={loading || cleaning}
            loading={vacuuming}
            onClick={handleVacuum}
          >
            {t("maintenance.vacuum", { ns: "preferences" })}
          </Button>
          <Button disabled={busy} onClick={onCancel}>
            {t("common:actions.close")}
          </Button>
        </>
      }
      onCancel={onCancel}
      open={open}
      title={t("maintenance.title", { ns: "preferences" })}
      width={520}
    >
      <div className="flex flex-col gap-3">
        {loading ? (
          <div className="flex h-40 items-center justify-center">
            <Spin />
          </div>
        ) : !breakdown ? (
          <div className="flex items-center gap-2" role="alert">
            {t("maintenance.loadFailed")}
            <Button onClick={loadBreakdown} size="small">
              {t("common:actions.retry")}
            </Button>
          </div>
        ) : (
          <>
            <div className="flex items-center justify-between rounded-1 bg-ant-fill-quaternary px-3 py-2 text-xs">
              <span className="text-ant-secondary">
                {t("maintenance.total", { ns: "preferences" })}
              </span>
              <span className="font-medium">{formatBytes(total)}</span>
            </div>

            <div className="flex flex-col gap-1.5">
              {rows.map((row) => {
                const ratio = Math.sqrt(row.bytes / maxSize);

                return (
                  <div className="flex items-center gap-2" key={row.key}>
                    <span className="w-24 shrink-0 truncate text-xs">
                      {row.label}
                    </span>
                    <div className="h-3.5 flex-1 overflow-hidden rounded-0.5 bg-ant-fill-tertiary">
                      <div
                        className="h-full rounded-0.5 bg-ant-primary"
                        style={{ width: `${ratio * 100}%` }}
                      />
                    </div>
                    <span className="w-16 shrink-0 text-right font-mono text-xs">
                      {formatBytes(row.bytes)}
                    </span>
                  </div>
                );
              })}
            </div>

            <p className="m-0 text-ant-quaternary text-xs">
              {t("maintenance.hint", { ns: "preferences" })}
            </p>
          </>
        )}
      </div>
    </Modal>
  );
};

export default StorageMaintenanceModal;
