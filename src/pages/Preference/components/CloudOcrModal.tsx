import { useMount } from "ahooks";
import { Alert, Button, Input, Modal, Popconfirm } from "antd";
import type { ChangeEvent, FC } from "react";
import { useId, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  clearBaiduOcrConfig,
  clearZhipuOcrConfig,
  getBaiduOcrConfig,
  getZhipuOcrConfig,
  setBaiduOcrConfig,
  setZhipuOcrConfig,
  testBaiduOcrConnection,
  testZhipuOcrConnection,
} from "@/commands";
import { getMessageApi } from "@/utils/feedback";

interface CloudOcrModalProps {
  afterClose: () => void;
  activating: boolean;
  onActivate: () => Promise<void>;
  onClose: () => void;
  open: boolean;
  provider: "baidu" | "zhipu";
}

type Operation = "idle" | "loading" | "saving" | "testing" | "clearing";

/** 提示图片上传的范围，并在用户确认后保存凭据和启用候选引擎。 */
const CloudOcrModal: FC<CloudOcrModalProps> = (props) => {
  const { afterClose, activating, onActivate, onClose, open, provider } = props;
  const { t } = useTranslation(["preferences", "common"]);
  const inputId = useId();
  const [configured, setConfigured] = useState<boolean | null>(null);
  const [apiKey, setApiKey] = useState("");
  const [secretKey, setSecretKey] = useState("");
  const [operation, setOperation] = useState<Operation>("loading");

  const isBaidu = provider === "baidu";
  const labels = isBaidu ? "baiduOcr" : "zhipuOcr";
  const nextApiKey = apiKey.trim();
  const nextSecretKey = secretKey.trim();
  const hasNewCredentials = Boolean(nextApiKey || nextSecretKey);
  const hasCredentials =
    configured === true ||
    (Boolean(nextApiKey) && (!isBaidu || Boolean(nextSecretKey)));
  const busy = operation !== "idle";
  const locked = operation === "saving" || operation === "clearing";

  /** 读取凭据状态，密钥始终留在系统凭据库。 */
  const loadConfig = async () => {
    setOperation("loading");

    try {
      const config = await (isBaidu
        ? getBaiduOcrConfig()
        : getZhipuOcrConfig());
      setConfigured(config.configured);
    } catch {
      setConfigured(null);
    } finally {
      setOperation("idle");
    }
  };

  useMount(() => {
    void loadConfig();
  });

  const handleApiKeyChange = (event: ChangeEvent<HTMLInputElement>) => {
    setApiKey(event.target.value);
  };

  const handleSecretKeyChange = (event: ChangeEvent<HTMLInputElement>) => {
    setSecretKey(event.target.value);
  };

  const handleCancel = () => {
    if (!locked) onClose();
  };

  /** 保存新填的凭据，再启用云端引擎；设置写入失败时保留弹窗供重试。 */
  const handleSave = async () => {
    if (busy || !hasCredentials || (!activating && !hasNewCredentials)) return;

    setOperation("saving");

    try {
      if (hasNewCredentials) {
        if (isBaidu) {
          await setBaiduOcrConfig(nextApiKey, nextSecretKey);
        } else {
          await setZhipuOcrConfig(nextApiKey);
        }

        setConfigured(true);
        setApiKey("");
        setSecretKey("");
      }

      if (activating) await onActivate();

      getMessageApi().success(
        t(activating ? "cloudOcr.enabled" : `${labels}.saved`),
      );
      onClose();
    } catch {
      // 命令层会显示具体错误，弹窗保留当前状态供重试。
    } finally {
      setOperation("idle");
    }
  };

  /** 测试连接只验证凭据，不处理剪贴板图片或改变引擎设置。 */
  const handleTest = async () => {
    if (busy || !hasCredentials) return;

    setOperation("testing");

    try {
      if (isBaidu) {
        await testBaiduOcrConnection(nextApiKey, nextSecretKey);
      } else {
        await testZhipuOcrConnection(nextApiKey);
      }

      getMessageApi().success(t(`${labels}.testOk`));
    } catch {
      // 错误由命令层提示。
    } finally {
      setOperation("idle");
    }
  };

  /** 仅在管理已启用引擎时提供清除凭据。 */
  const handleClear = async () => {
    if (busy || activating || !configured) return;

    setOperation("clearing");

    try {
      await (isBaidu ? clearBaiduOcrConfig() : clearZhipuOcrConfig());
      setConfigured(false);
      setApiKey("");
      setSecretKey("");
      getMessageApi().success(t(`${labels}.cleared`));
    } catch {
      // 错误由命令层提示。
    } finally {
      setOperation("idle");
    }
  };

  return (
    <Modal
      afterClose={afterClose}
      closable={!locked}
      footer={null}
      keyboard={!locked}
      onCancel={handleCancel}
      open={open}
      title={t(`${labels}.title`)}
      width={480}
    >
      <div className="flex flex-col gap-3">
        <Alert showIcon title={t(`${labels}.privacyHint`)} type="warning" />

        {configured === null && !busy ? (
          <Alert
            action={
              <Button onClick={loadConfig} size="small">
                {t("common:actions.retry")}
              </Button>
            }
            showIcon
            title={t("cloudOcr.loadFailed")}
            type="error"
          />
        ) : null}

        <label className="flex flex-col gap-1" htmlFor={`${inputId}-api`}>
          <span className="text-ant-secondary text-xs">
            {t(`${labels}.apiKey`)}
          </span>
          <Input.Password
            disabled={busy}
            id={`${inputId}-api`}
            onChange={handleApiKeyChange}
            placeholder={t(
              configured
                ? `${labels}.configured`
                : `${labels}.apiKeyPlaceholder`,
            )}
            value={apiKey}
          />
        </label>

        {isBaidu ? (
          <label className="flex flex-col gap-1" htmlFor={`${inputId}-secret`}>
            <span className="text-ant-secondary text-xs">
              {t("baiduOcr.secretKey")}
            </span>
            <Input.Password
              disabled={busy}
              id={`${inputId}-secret`}
              onChange={handleSecretKeyChange}
              placeholder={t(
                configured
                  ? "baiduOcr.configured"
                  : "baiduOcr.secretKeyPlaceholder",
              )}
              value={secretKey}
            />
          </label>
        ) : null}

        <div className="text-ant-secondary text-xs">
          {t(`${labels}.quotaHint`)}
        </div>

        <div className="flex flex-wrap items-center justify-end gap-2">
          {!activating ? (
            <Popconfirm
              cancelText={t("common:actions.cancel")}
              disabled={busy || !configured}
              okButtonProps={{ danger: true }}
              okText={t(`${labels}.disconnect`)}
              onConfirm={handleClear}
              title={t("cloudOcr.disconnectConfirm")}
            >
              <Button
                className="mr-auto"
                danger
                disabled={busy || !configured}
                size="small"
                type="text"
              >
                {t(`${labels}.disconnect`)}
              </Button>
            </Popconfirm>
          ) : null}

          <Button disabled={locked} onClick={handleCancel} size="small">
            {t("common:actions.cancel")}
          </Button>
          <Button
            disabled={busy || !hasCredentials}
            loading={operation === "testing"}
            onClick={handleTest}
            size="small"
          >
            {t(`${labels}.test`)}
          </Button>
          <Button
            disabled={
              busy || !hasCredentials || (!activating && !hasNewCredentials)
            }
            loading={operation === "saving"}
            onClick={handleSave}
            size="small"
            type="primary"
          >
            {t(activating ? "cloudOcr.enable" : "common:actions.save")}
          </Button>
        </div>
      </div>
    </Modal>
  );
};

export default CloudOcrModal;
