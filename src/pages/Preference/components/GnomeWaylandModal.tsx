import { useMount, useUnmount } from "ahooks";
import { Alert, Button, Modal, Spin } from "antd";
import type { FC } from "react";
import { useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  type GnomeWaylandStatus,
  getGnomeWaylandStatus,
  setupGnomeWayland,
} from "@/commands";

const COPY = "schema.settings.diagnostics.gnomeWayland";

interface GnomeWaylandModalProps {
  afterClose: () => void;
  onCancel: () => void;
  open: boolean;
}

type GnomeWaylandAction = "refresh" | "setup";

/**
 * 展示 GNOME 扩展状态，安装和启用只由用户操作触发。
 */
const GnomeWaylandModal: FC<GnomeWaylandModalProps> = (props) => {
  const { afterClose, onCancel, open } = props;
  const { t } = useTranslation(["preferences", "common"]);

  const [status, setStatus] = useState<GnomeWaylandStatus | null>(null);
  const [pending, setPending] = useState<GnomeWaylandAction | null>("refresh");
  const [failure, setFailure] = useState<GnomeWaylandAction | null>(null);
  const inFlight = useRef(false);
  const mounted = useRef(false);
  const canSetUp = status?.state === "missing" || status?.state === "disabled";

  /** 保持单个状态请求在途，关闭弹窗后丢弃迟到的结果。 */
  const run = async (action: GnomeWaylandAction) => {
    if (inFlight.current) return;

    inFlight.current = true;
    setPending(action);
    setFailure(null);

    try {
      const result =
        action === "setup"
          ? await setupGnomeWayland()
          : await getGnomeWaylandStatus();

      if (mounted.current) setStatus(result);
    } catch {
      if (mounted.current) {
        if (action === "refresh") setStatus(null);
        setFailure(action);
      }
    } finally {
      inFlight.current = false;
      if (mounted.current) setPending(null);
    }
  };

  const refresh = () => {
    void run("refresh");
  };

  const setup = () => {
    if (canSetUp) void run("setup");
  };

  useMount(() => {
    mounted.current = true;
    refresh();
  });

  useUnmount(() => {
    mounted.current = false;
  });

  return (
    <Modal
      afterClose={afterClose}
      footer={
        <>
          <Button
            disabled={pending === "setup"}
            loading={pending === "refresh"}
            onClick={refresh}
          >
            {t(`${COPY}.refresh`)}
          </Button>
          {canSetUp ? (
            <Button
              disabled={pending === "refresh"}
              loading={pending === "setup"}
              onClick={setup}
              type="primary"
            >
              {t(
                `${COPY}.${status?.state === "missing" ? "install" : "enable"}`,
              )}
            </Button>
          ) : null}
          <Button onClick={onCancel}>{t("common:actions.close")}</Button>
        </>
      }
      onCancel={onCancel}
      open={open}
      title={t(`${COPY}.title`)}
    >
      <div aria-live="polite" className="flex flex-col gap-3">
        {status ? (
          <div>
            <div className="font-medium">
              {t(`${COPY}.states.${status.state}`)}
            </div>
            {status.shellVersion ? (
              <div className="text-ant-secondary">
                GNOME Shell {status.shellVersion}
              </div>
            ) : null}
            <p className="mb-0 mt-2 text-ant-secondary">
              {t(`${COPY}.guidance.${status.state}`)}
            </p>
          </div>
        ) : pending ? (
          <div className="flex items-center gap-2">
            <Spin size="small" />
            <span>{t(`${COPY}.checking`)}</span>
          </div>
        ) : null}

        {failure ? (
          <Alert title={t(`${COPY}.failures.${failure}`)} type="error" />
        ) : null}
      </div>
    </Modal>
  );
};

export default GnomeWaylandModal;
