import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";
import { open, save } from "@tauri-apps/plugin-dialog";
import {
  Button,
  Checkbox,
  Dropdown,
  Form,
  Input,
  type MenuProps,
  Modal,
} from "antd";
import { type FC, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  acquireWindowKeepalive,
  exportSyncConfig,
  importSyncConfig,
  releaseWindowKeepalive,
  type SyncConfigKind,
} from "@/commands";
import { getMessageApi } from "@/utils/feedback";
import { log } from "@/utils/log";

const EXTENSION = "ecopastesync";
const MIN_PASSWORD_CHARS = 12;
const FILE_NAMES: Record<SyncConfigKind, string> = {
  deviceTransfer: "EcoPasteSuper-DeviceTransfer",
  s3: "EcoPasteSuper-S3",
  webdav: "EcoPasteSuper-WebDAV",
};

type Task = { mode: "export" } | { mode: "import"; path: string };

interface Values {
  confirmation?: string;
  password: string;
  restoreCloudSettings: boolean;
}

interface SyncConfigFileActionsProps {
  canExport: boolean;
  defaultRestoreCloudSettings?: boolean;
  disabled: boolean;
  kind: SyncConfigKind;
  onImported: () => Promise<void>;
  title: string;
}

/** 三个同步入口共用文件选择和密码交互，凭据只通过 Rust 读写。 */
const SyncConfigFileActions: FC<SyncConfigFileActionsProps> = (props) => {
  const {
    canExport,
    defaultRestoreCloudSettings,
    disabled,
    kind,
    onImported,
    title,
  } = props;
  const { t } = useTranslation(["preferences", "common"]);
  const [form] = Form.useForm<Values>();
  const [task, setTask] = useState<Task | null>(null);
  const [visible, setVisible] = useState(false);
  const [picking, setPicking] = useState(false);
  const [submitting, setSubmitting] = useState(false);

  const device = kind === "deviceTransfer";
  const isImport = task?.mode === "import";
  const filters = [
    { extensions: [EXTENSION], name: t("syncConfig.fileFilter") },
  ];

  /** 原生文件对话框打开期间保留偏好窗口。 */
  const pickFile = async (picker: () => Promise<string | null>) => {
    const { label } = getCurrentWebviewWindow();
    const owner = `sync-config-file:${kind}`;
    await acquireWindowKeepalive(
      label,
      owner,
      "choose-sync-config-file",
      120_000,
    );
    try {
      return await picker();
    } catch (error) {
      log.warn("could not open the sync configuration file picker", error);
      getMessageApi().error(t("syncConfig.filePickerFailed"));
      return null;
    } finally {
      await releaseWindowKeepalive(label, owner);
    }
  };

  const openImport = async () => {
    setPicking(true);
    try {
      const path = await pickFile(() => {
        return open({
          filters,
          multiple: false,
          title: t("syncConfig.pickImport"),
        });
      });
      if (!path) return;

      setTask({ mode: "import", path });
      setVisible(true);
    } finally {
      setPicking(false);
    }
  };

  const handleMenu: MenuProps["onClick"] = (event) => {
    if (event.key === "import") {
      void openImport();
      return;
    }
    setTask({ mode: "export" });
    setVisible(true);
  };

  const close = () => {
    if (!submitting) setVisible(false);
  };
  const clear = () => {
    setTask(null);
  };
  const submitForm = () => {
    form.submit();
  };

  const transfer = async (values: Values) => {
    if (!task || submitting || disabled) return;

    setSubmitting(true);
    try {
      if (task.mode === "import") {
        await importSyncConfig(
          kind,
          task.path,
          values.password,
          !device && values.restoreCloudSettings,
        );
        await onImported();
        getMessageApi().success(t("syncConfig.imported"));
      } else {
        const path = await pickFile(() => {
          return save({
            defaultPath: `${FILE_NAMES[kind]}.${EXTENSION}`,
            filters,
            title: t("syncConfig.pickExport"),
          });
        });
        if (!path) return;

        await exportSyncConfig(kind, path, values.password);
        getMessageApi().success(t("syncConfig.exported"));
      }
      setVisible(false);
    } catch {
      // 命令包装层已显示具体原因，留在当前表单便于重试。
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <>
      <Dropdown
        menu={{
          items: [
            { key: "import", label: t("syncConfig.importAction") },
            {
              disabled: !canExport,
              key: "export",
              label: t("syncConfig.exportAction"),
            },
          ],
          onClick: handleMenu,
        }}
        trigger={["click"]}
      >
        <Button
          aria-label={t("syncConfig.menuLabel", { target: title })}
          disabled={disabled}
          icon={<i aria-hidden="true" className="i-lucide:file-lock-2" />}
          loading={picking}
          size="small"
          type="text"
        >
          {t("syncConfig.menu")}
        </Button>
      </Dropdown>
      <Modal
        afterClose={clear}
        cancelButtonProps={{ disabled: submitting }}
        cancelText={t("common:actions.cancel")}
        closable={!submitting}
        confirmLoading={submitting}
        destroyOnHidden
        keyboard={!submitting}
        mask={{ closable: false }}
        okButtonProps={{ disabled }}
        okText={t(
          isImport ? "syncConfig.importAction" : "syncConfig.exportAction",
        )}
        onCancel={close}
        onOk={submitForm}
        open={visible}
        title={t(
          isImport ? "syncConfig.importTitle" : "syncConfig.exportTitle",
          { target: title },
        )}
      >
        <Form<Values>
          clearOnDestroy
          disabled={submitting}
          form={form}
          initialValues={{
            restoreCloudSettings: defaultRestoreCloudSettings ?? false,
          }}
          layout="vertical"
          onFinish={transfer}
        >
          {task?.mode === "import" ? (
            <div className="mb-4 rounded-2 bg-ant-fill-quaternary px-3 py-2">
              <div className="break-all font-medium text-sm">
                {task.path.split(/[\\/]/).pop()}
              </div>
              <div className="text-ant-secondary text-xs">
                {t(
                  device
                    ? "syncConfig.replaceDevice"
                    : "syncConfig.replaceConnection",
                )}
              </div>
            </div>
          ) : (
            <p className="mt-0 mb-4 text-ant-secondary text-sm">
              {t("syncConfig.passwordHint")}
            </p>
          )}
          <Form.Item
            label={t("syncConfig.password")}
            name="password"
            rules={[
              {
                message: t("syncConfig.passwordTooShort", {
                  count: MIN_PASSWORD_CHARS,
                }),
                min: MIN_PASSWORD_CHARS,
                required: true,
                whitespace: true,
              },
            ]}
          >
            <Input.Password
              autoComplete={isImport ? "current-password" : "new-password"}
              placeholder={
                isImport
                  ? t("syncConfig.importPasswordPlaceholder")
                  : t("syncConfig.exportPasswordPlaceholder", {
                      min: MIN_PASSWORD_CHARS,
                    })
              }
            />
          </Form.Item>
          {!isImport ? (
            <Form.Item
              className="mb-0"
              dependencies={["password"]}
              label={t("syncConfig.confirmPassword")}
              name="confirmation"
              rules={[
                { message: t("syncConfig.confirmRequired"), required: true },
                {
                  validator(_, value) {
                    return value === form.getFieldValue("password")
                      ? Promise.resolve()
                      : Promise.reject(
                          new Error(t("syncConfig.passwordMismatch")),
                        );
                  },
                },
              ]}
            >
              <Input.Password
                autoComplete="new-password"
                placeholder={t("syncConfig.confirmRequired")}
              />
            </Form.Item>
          ) : device ? null : (
            <Form.Item
              className="mb-0"
              name="restoreCloudSettings"
              valuePropName="checked"
            >
              <Checkbox>{t("syncConfig.restoreCloudSettings")}</Checkbox>
            </Form.Item>
          )}
        </Form>
      </Modal>
    </>
  );
};

export default SyncConfigFileActions;
