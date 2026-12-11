import { useMount, useUnmount } from "ahooks";
import type { FC } from "react";
import { useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  getClipboardSyncStatus,
  openPreferenceWithHighlight,
  type SyncStatusView,
  syncClipboardNow,
} from "@/commands";
import CustomIconButton from "@/components/CustomIconButton";
import KeyHint from "@/components/KeyHint";
import Tooltip from "@/components/Tooltip";
import { TAURI_EVENT } from "@/constants/events";
import { WINDOW_LABEL } from "@/constants/windows";
import { useTauriListen } from "@/hooks/useTauriListen";
import { cn } from "@/utils/cn";
import { getMessageApi } from "@/utils/feedback";

/** 瞬时运行状态：syncing/success/error 在一轮同步后短暂停留；idle 表示回落到后端基态。 */
type TransientStatus = "idle" | "syncing" | "success" | "error";

/** 成败状态停留 4 秒后回到后端基态（未配置 / 持久失败 / 正常）。 */
const RESET_DELAY_MS = 4000;

interface WindowVisibilityPayload {
  label: string;
  visible: boolean;
}

/**
 * 顶栏「立即同步」按钮（U01）：以后端真实状态为基态——未配置时提供引导
 * （点击打开偏好设置而不是触发必然失败的同步），上次失败保留红色标记直到
 * 下一次成功；点击触发的同步显示加载状态，成败状态停留数秒后回落。
 */
const SyncButton: FC = () => {
  const { t } = useTranslation("clipboard");
  const [transient, setTransient] = useState<TransientStatus>("idle");
  const [status, setStatus] = useState<SyncStatusView | null>(null);
  const resetTimerRef = useRef<number | null>(null);
  const clickInFlightRef = useRef(false);

  const clearResetTimer = () => {
    if (resetTimerRef.current === null) return;

    window.clearTimeout(resetTimerRef.current);
    resetTimerRef.current = null;
  };

  useUnmount(clearResetTimer);

  const loadStatus = async () => {
    try {
      const next = await getClipboardSyncStatus();
      setStatus(next);
      return next;
    } catch {
      return null;
    }
  };

  useMount(() => {
    void loadStatus();
  });

  useTauriListen(TAURI_EVENT.CLOUD_SYNC_UPDATED, () => {
    void loadStatus();
  });

  useTauriListen<WindowVisibilityPayload>(
    TAURI_EVENT.WINDOW_VISIBILITY,
    (event) => {
      if (
        event.payload.label === WINDOW_LABEL.CLIPBOARD &&
        event.payload.visible
      ) {
        void loadStatus();
      }
    },
  );

  const scheduleReset = () => {
    clearResetTimer();
    resetTimerRef.current = window.setTimeout(() => {
      setTransient("idle");
      resetTimerRef.current = null;
    }, RESET_DELAY_MS);
  };

  const configured = status?.configured ?? false;

  // 展示状态 = 瞬时状态优先，空闲时回落到后端基态。
  const display =
    transient !== "idle"
      ? transient
      : !configured
        ? "unconfigured"
        : status?.lastSyncFailed
          ? "failed"
          : "idle";

  const handleClick = async () => {
    if (clickInFlightRef.current) return;

    clickInFlightRef.current = true;
    try {
      const current = await loadStatus();
      if (!current) return;

      if (!current.configured) {
        await openPreferenceWithHighlight("backup.s3Cloud");
        return;
      }

      clearResetTimer();
      setTransient("syncing");
      await sync();
    } catch {
      // 命令层已提示设置窗口打开失败。
    } finally {
      clickInFlightRef.current = false;
    }
  };

  const sync = async () => {
    try {
      const result = await syncClipboardNow();

      if (result.busy) {
        // 已有一轮同步在途（手动 / 定时共用互斥）：不算成功也不算失败。
        getMessageApi().info(t("sync.busy"));
        setTransient("idle");
        return;
      }

      getMessageApi().success(
        t("sync.done", {
          deleted: result.summary.appliedTombstones,
          pulled: result.summary.pulledItems,
        }),
      );
      setTransient("success");
    } catch {
      setTransient("error");
    } finally {
      scheduleReset();
      await loadStatus();
    }
  };

  // 失败基态时附带持久化的失败原因，事后悬停仍可见（不再只在失败瞬间 toast）。
  const tooltip =
    display === "failed" && status?.lastSyncError
      ? `${t("sync.status.failed")}：${status.lastSyncError}`
      : t(`sync.status.${display}`);

  return (
    <Tooltip title={tooltip}>
      <CustomIconButton
        aria-busy={display === "syncing"}
        aria-label={
          configured ? t("sync.title") : t("sync.status.unconfigured")
        }
        icon={
          <KeyHint hintKey="U" onKeyPress={handleClick}>
            <i
              aria-hidden
              className={cn(
                "text-sm",
                display === "idle" && "i-lucide:cloud-sync",
                display === "unconfigured" && "i-lucide:cloud-off",
                display === "success" &&
                  "i-lucide:circle-check text-ant-success",
                (display === "error" || display === "failed") &&
                  "i-lucide:cloud-alert text-ant-error",
              )}
            />
          </KeyHint>
        }
        loading={display === "syncing"}
        onClick={handleClick}
        size="small"
        type="text"
      />
    </Tooltip>
  );
};

export default SyncButton;
