import { Alert, Button, Form, Input, Modal } from "antd";
import { type FC, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  type S3ConfigView,
  testCloudSyncConnection,
  updateCloudSync,
} from "@/commands";
import type { CloudConnection, CloudProvider } from "@/types/cloudSync";

interface CloudTargetFields {
  address: string;
  account?: string;
  backupPassword?: string;
  bucket?: string;
  prefix?: string;
  region?: string;
  secret?: string;
}

interface CloudConnectionModalProps {
  afterClose: () => void;
  onCancel: () => void;
  onSaved: (view: S3ConfigView) => void;
  open: boolean;
  provider: CloudProvider;
  view: S3ConfigView;
}

interface CloudCredentialFieldProps {
  label: string;
  name: "account" | "backupPassword" | "secret";
  saved: boolean;
}

/**
 * 凭据输入框默认留空，保存时可以沿用现有凭据。
 */
const CloudCredentialField: FC<CloudCredentialFieldProps> = (props) => {
  const { label, name, saved } = props;
  const { t } = useTranslation("preferences");
  const isEncryptionPassword = name === "backupPassword";

  return (
    <Form.Item
      label={label}
      name={name}
      rules={
        isEncryptionPassword
          ? [{ message: t("cloudSync.passwordMin"), min: 8, required: !saved }]
          : [{ required: !saved }]
      }
    >
      <Input.Password
        autoComplete="new-password"
        placeholder={
          saved
            ? t("s3.configured")
            : isEncryptionPassword
              ? t("s3.passwordPlaceholder")
              : void 0
        }
      />
    </Form.Item>
  );
};

/**
 * 在同一张表单配置云服务的登录凭据、存放路径和加密密码。
 */
const CloudConnectionModal: FC<CloudConnectionModalProps> = (props) => {
  const { afterClose, onCancel, onSaved, open, provider, view } = props;
  const { t } = useTranslation(["preferences", "common"]);
  const [form] = Form.useForm<CloudTargetFields>();
  const [operation, setOperation] = useState<"save" | "test" | null>(null);
  const [latency, setLatency] = useState<number | null>(null);
  const isS3 = provider === "s3";
  const storage = view.targetSettings[provider];
  const providerTitle = t(isS3 ? "s3.providerS3" : "s3.providerWebdav");
  const hasSecret = isS3 ? view.hasSecretKey : view.hasWebdavPassword;
  const initialValues: CloudTargetFields = {
    prefix: storage.prefix,
    ...(isS3
      ? { address: view.endpoint, bucket: view.bucket, region: view.region }
      : { account: view.webdavUsername, address: view.webdavUrl }),
  };

  /**
   * 测试只验证登录字段。保存时一次校验并写入整张表单。
   */
  const submit = async (action: "save" | "test") => {
    setOperation(action);
    setLatency(null);

    try {
      const connectionFields: (keyof CloudTargetFields)[] = [
        "address",
        "account",
        "secret",
      ];
      if (isS3) connectionFields.push("bucket", "region");

      const fields =
        action === "test"
          ? await form.validateFields(connectionFields)
          : await form.validateFields();
      const connection: CloudConnection = isS3
        ? {
            accessKeyId: fields.account ?? "",
            bucket: fields.bucket ?? "",
            endpoint: fields.address.trim(),
            provider,
            region: fields.region ?? "",
            secretAccessKey: fields.secret ?? "",
          }
        : {
            password: fields.secret ?? "",
            provider,
            url: fields.address.trim(),
            username: fields.account ?? "",
          };

      if (action === "test") {
        setLatency(await testCloudSyncConnection(connection));
        return;
      }

      const next = await updateCloudSync({
        action: "saveTarget",
        backupPassword: fields.backupPassword ?? "",
        connection,
        prefix: fields.prefix ?? "",
      });
      onSaved(next);
      onCancel();
    } catch {
      // 表单和 IPC 分别显示校验和后端错误。
    } finally {
      setOperation(null);
    }
  };

  const test = () => {
    void submit("test");
  };

  const save = () => {
    void submit("save");
  };

  const resetLatency = () => {
    setLatency(null);
  };

  return (
    <Modal
      afterClose={afterClose}
      closable={operation === null}
      footer={
        <>
          <Button disabled={operation !== null} onClick={onCancel}>
            {t("common:actions.cancel")}
          </Button>
          <Button
            disabled={operation === "save"}
            loading={operation === "test"}
            onClick={test}
          >
            {t("s3.test")}
          </Button>
          <Button
            disabled={operation === "test" || view.syncRunning}
            loading={operation === "save"}
            onClick={save}
            type="primary"
          >
            {t("common:actions.save")}
          </Button>
        </>
      }
      keyboard={operation === null}
      mask={{ closable: false }}
      onCancel={onCancel}
      open={open}
      title={t("cloudSync.editTitle", { provider: providerTitle })}
      width={560}
    >
      <Form
        disabled={operation !== null}
        form={form}
        initialValues={initialValues}
        layout="vertical"
        name="cloud-connection"
        onValuesChange={resetLatency}
      >
        <Form.Item
          label={t(isS3 ? "s3.endpoint" : "s3.webdavUrl")}
          name="address"
          rules={[
            {
              message: t("s3.invalidUrl"),
              pattern: /^https?:\/\/\S+$/i,
              required: true,
              whitespace: true,
            },
          ]}
        >
          <Input autoComplete="off" />
        </Form.Item>

        {isS3 ? (
          <div className="grid grid-cols-1 gap-x-3 sm:grid-cols-2">
            <Form.Item
              label={t("s3.bucket")}
              name="bucket"
              rules={[{ required: true, whitespace: true }]}
            >
              <Input autoComplete="off" />
            </Form.Item>
            <Form.Item label={t("s3.region")} name="region">
              <Input autoComplete="off" placeholder={t("s3.regionHint")} />
            </Form.Item>
          </div>
        ) : null}

        <div className="grid grid-cols-1 gap-x-3 sm:grid-cols-2">
          {isS3 ? (
            <CloudCredentialField
              label={t("cloudSync.accessKeyId")}
              name="account"
              saved={view.hasAccessKey}
            />
          ) : (
            <Form.Item
              label={t("s3.webdavUsername")}
              name="account"
              rules={[{ required: true }]}
            >
              <Input autoComplete="off" />
            </Form.Item>
          )}
          <CloudCredentialField
            label={t(isS3 ? "s3.secretKey" : "cloudSync.loginPassword")}
            name="secret"
            saved={hasSecret}
          />
        </div>

        <div className="grid grid-cols-1 gap-x-3 sm:grid-cols-2">
          <Form.Item label={t("cloudSync.syncDirectory")} name="prefix">
            <Input autoComplete="off" placeholder={t("cloudSync.root")} />
          </Form.Item>
          <CloudCredentialField
            label={t("cloudSync.password")}
            name="backupPassword"
            saved={storage.hasPassword}
          />
        </div>

        <p className="mt-0 mb-3 text-ant-secondary text-xs">
          {t("cloudSync.storageHint")}
        </p>
      </Form>

      {latency === null ? null : (
        <Alert
          showIcon
          title={t("s3.testOk", { ms: latency })}
          type="success"
        />
      )}
    </Modal>
  );
};

export default CloudConnectionModal;
