import { useMount } from "ahooks";
import { Alert, Button, Modal, Radio, type RadioChangeEvent, Spin } from "antd";
import { type FC, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  checkDeviceTransferItem,
  getDeviceTransfer,
  sendDeviceTransfer,
} from "@/commands";
import type { DeviceTransferPeer } from "@/types/deviceTransfer";
import { cn } from "@/utils/cn";
import { getMessageApi } from "@/utils/feedback";

interface SendDeviceModalProps {
  itemId: string;
  onClose: () => void;
}

/** Select the destination explicitly before sending a history entry. */
const SendDeviceModal: FC<SendDeviceModalProps> = (props) => {
  const { itemId, onClose } = props;
  const { t } = useTranslation(["preferences", "common"]);
  const [open, setOpen] = useState(true);
  const [peers, setPeers] = useState<DeviceTransferPeer[]>([]);
  const [target, setTarget] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [sending, setSending] = useState(false);
  const [checkError, setCheckError] = useState<string | null>(null);

  const check = async () => {
    setLoading(true);
    try {
      await checkDeviceTransferItem(itemId);
      setCheckError(null);
    } catch (error) {
      const message =
        error &&
        typeof error === "object" &&
        "message" in error &&
        typeof error.message === "string"
          ? error.message
          : t("deviceTransfer.failed");
      setCheckError(message);
    } finally {
      setLoading(false);
    }
  };

  const load = async () => {
    try {
      const view = await getDeviceTransfer();
      setPeers(view.peers);
      setTarget(view.peers.length === 1 ? (view.peers[0]?.id ?? null) : null);
      await check();
    } catch {
      // IPC reports the reason.
    } finally {
      setLoading(false);
    }
  };

  useMount(() => {
    void load();
  });

  const close = () => {
    setOpen(false);
  };
  const chooseTarget = (event: RadioChangeEvent) => {
    setTarget(event.target.value);
  };
  const send = async () => {
    if (!target || checkError) return;
    setSending(true);
    try {
      const result = await sendDeviceTransfer(target, itemId);
      const message = getMessageApi();
      if (result.clipboardFailed)
        message?.warning(t("deviceTransfer.clipboardFailed"));
      else message?.success(t("deviceTransfer.delivered"));
      close();
    } catch {
      // Retain the selected device for retry.
    } finally {
      setSending(false);
    }
  };

  return (
    <Modal
      afterClose={onClose}
      cancelButtonProps={{ disabled: sending }}
      cancelText={t("common:actions.cancel")}
      closable={!sending}
      confirmLoading={sending}
      keyboard={!sending}
      mask={{ closable: false }}
      okButtonProps={{
        disabled: loading || target === null || checkError !== null,
      }}
      okText={t("deviceTransfer.send")}
      onCancel={close}
      onOk={send}
      open={open}
      title={t("deviceTransfer.sendTo")}
    >
      {peers.length > 0 ? (
        <Radio.Group
          aria-label={t("deviceTransfer.choosePeer")}
          className="grid gap-2"
          disabled={sending}
          onChange={chooseTarget}
          value={target}
        >
          {peers.map((peer) => {
            const selected = target === peer.id;
            const endpoint = peer.address.replace(
              /^https?:\/\/([^/]+)\/.*$/,
              "$1",
            );

            return (
              <Radio
                className={cn(
                  "m-0 flex items-center gap-2 rounded-2 border px-3 py-2.5",
                  {
                    "border-ant-border-secondary": !selected,
                    "border-ant-primary-border bg-ant-primary-bg": selected,
                  },
                )}
                key={peer.id}
                value={peer.id}
              >
                <span className="flex min-w-0 items-center gap-2.5">
                  <span className="flex size-8 shrink-0 items-center justify-center rounded-1.5 bg-ant-fill-quaternary text-ant-secondary">
                    <i aria-hidden="true" className="i-lucide:monitor" />
                  </span>
                  <span className="min-w-0">
                    <span className="block break-all font-medium text-sm">
                      {peer.name}
                    </span>
                    <code
                      className="block break-all text-ant-secondary text-xs"
                      title={peer.address}
                    >
                      {endpoint}
                    </code>
                  </span>
                </span>
              </Radio>
            );
          })}
        </Radio.Group>
      ) : loading ? (
        <Spin className="block py-3" />
      ) : (
        <Alert
          description={t("deviceTransfer.noPeers")}
          showIcon
          title={t("deviceTransfer.emptyPeers")}
          type="info"
        />
      )}
      {checkError ? (
        <Alert
          action={
            <Button loading={loading} onClick={check} size="small">
              {t("deviceTransfer.retry")}
            </Button>
          }
          className="mt-3"
          showIcon
          title={checkError}
          type="error"
        />
      ) : null}
    </Modal>
  );
};

export default SendDeviceModal;
