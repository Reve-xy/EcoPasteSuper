import { useMount } from "ahooks";
import {
  Button,
  Checkbox,
  type CheckboxProps,
  Col,
  Form,
  Input,
  InputNumber,
  Modal,
  Popconfirm,
  Progress,
  Row,
  Segmented,
  Table,
  type TableColumnsType,
  Tag,
  Tooltip,
} from "antd";
import type { Rule } from "antd/es/form";
import type { FC } from "react";
import { useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  clearS3BackupConfig,
  deleteS3Backup,
  getS3BackupConfig,
  listS3Backups,
  restoreS3Backup,
  type S3BackupConfigInput,
  type S3ConfigView,
  type S3ProgressPayload,
  type S3RemoteBackup,
  s3BackupNow,
  setS3BackupConfig,
  syncClipboardNow,
  testS3Connection,
} from "@/commands";
import CustomIconButton from "@/components/CustomIconButton";
import ScrollArea from "@/components/ScrollArea";
import { TAURI_EVENT } from "@/constants/events";
import { useTauriListen } from "@/hooks/useTauriListen";
import type { CloudProvider, SnapshotPlan } from "@/types/cloudSync";
import { cn } from "@/utils/cn";
import { getMessageApi } from "@/utils/feedback";
import { formatBytes } from "../utils/storageUsage";
import SnapshotPlanFields from "./SnapshotPlanFields";

type RestoreStrategy = "merge" | "overwrite";

type ConnectionField =
  | "endpoint"
  | "region"
  | "bucket"
  | "accessKeyId"
  | "secretAccessKey"
  | "webdavUrl"
  | "webdavUsername"
  | "webdavPassword";

interface CloudBackupForm {
  provider: CloudProvider;
  endpoint: string;
  region: string;
  bucket: string;
  accessKeyId: string;
  secretAccessKey: string;
  webdavUrl: string;
  webdavUsername: string;
  webdavPassword: string;
  prefix: string;
  backupPassword: string;
  retentionCount: number;
  intervalHours: number;
  syncIntervalHours: number;
}

interface S3BackupModalProps {
  afterClose: () => void;
  onCancel: () => void;
  open: boolean;
  snapshotsOnly?: boolean;
}

interface ConnectionFieldLayout {
  field: ConnectionField;
  span: 12 | 24;
}

const PROGRESS_FINISHED_STAGES = ["done", "error"];
const URL_PATTERN = /^https?:\/\/\S+$/i;
const EMPTY_CREDENTIALS = {
  accessKeyId: "",
  backupPassword: "",
  secretAccessKey: "",
  webdavPassword: "",
};

/** 各服务商的连接字段及栅格占比。 */
const CONNECTION_FIELDS: Record<CloudProvider, ConnectionFieldLayout[]> = {
  s3: [
    { field: "endpoint", span: 24 },
    { field: "bucket", span: 12 },
    { field: "region", span: 12 },
    { field: "accessKeyId", span: 12 },
    { field: "secretAccessKey", span: 12 },
  ],
  webdav: [
    { field: "webdavUrl", span: 24 },
    { field: "webdavUsername", span: 12 },
    { field: "webdavPassword", span: 12 },
  ],
};

/** 保存后不回传、需要密码框显示的字段。 */
const SECRET_FIELDS = new Set<ConnectionField>([
  "secretAccessKey",
  "webdavPassword",
]);

/** 示例占位符，只作格式提示。 */
const FIELD_PLACEHOLDERS: Partial<Record<ConnectionField, string>> = {
  bucket: "ecopaste-backup",
  endpoint: "https://<account>.r2.cloudflarestorage.com",
  region: "auto",
  webdavUrl: "https://dav.jianguoyun.com/dav/",
};

/** 字段标签文案 key。表单字段名与文案 key 并不一致（如 accessKeyId → accessKey），必须显式对应。 */
const FIELD_LABEL_KEYS: Record<ConnectionField, string> = {
  accessKeyId: "s3.accessKey",
  bucket: "s3.bucket",
  endpoint: "s3.endpoint",
  region: "s3.region",
  secretAccessKey: "s3.secretKey",
  webdavPassword: "s3.webdavPassword",
  webdavUrl: "s3.webdavUrl",
  webdavUsername: "s3.webdavUsername",
};

/** 带补充说明的字段。 */
const FIELD_HINTS: Partial<Record<ConnectionField, string>> = {
  region: "s3.regionHint",
};

/**
 * 云端备份与同步：连接信息、自动备份 / 增量同步计划，以及云端快照的备份、恢复、删除。
 * 密钥与备份密码保存进系统凭据库后不再回传，表单里留空表示沿用已存值。
 */
const S3BackupModal: FC<S3BackupModalProps> = (props) => {
  const { afterClose, open, onCancel, snapshotsOnly = false } = props;
  const { t, i18n } = useTranslation(["preferences", "common", "clipboard"]);
  const [form] = Form.useForm<CloudBackupForm>();
  const provider = Form.useWatch("provider", { form, preserve: true }) ?? "s3";
  const [view, setView] = useState<S3ConfigView | null>(null);
  const [editingConnection, setEditingConnection] = useState(true);
  const [backups, setBackups] = useState<S3RemoteBackup[]>([]);
  const [plan, setPlan] = useState<SnapshotPlan | null>(null);
  const [listing, setListing] = useState(false);
  const [saving, setSaving] = useState(false);
  const [testing, setTesting] = useState(false);
  const [backing, setBacking] = useState(false);
  const [syncing, setSyncing] = useState(false);
  /** 正在恢复的文件 + 采用的策略；恢复期间其余恢复按钮全部禁用。 */
  const [restoring, setRestoring] = useState<string | null>(null);
  const [restoreStrategy, setRestoreStrategy] =
    useState<RestoreStrategy | null>(null);
  /** 待选择恢复策略的文件（确认框打开）；null = 关闭。 */
  const [restoreTarget, setRestoreTarget] = useState<string | null>(null);
  const [restoreSettings, setRestoreSettings] = useState(false);
  const [progressStage, setProgressStage] = useState<string | null>(null);
  const [progressValue, setProgressValue] = useState<number | null>(null);
  /** 当前任务 id；进度事件只认它，旧任务或其它任务的事件不影响本弹窗。 */
  const activeOpIdRef = useRef<string | null>(null);

  const savedProviderIsS3 = view?.provider !== "webdav";
  const configured = view?.configured ?? false;
  const showConnectionForm =
    !snapshotsOnly && (editingConnection || !configured);
  const locked = saving || testing || backing || syncing || restoring !== null;
  const snapshotPlan = plan ?? view?.automation?.snapshot ?? { mode: "full" };
  const validPlan =
    snapshotPlan.mode !== "categories" || snapshotPlan.categories.length > 0;
  const restoreMode =
    backups.find((entry) => {
      return entry.fileName === restoreTarget;
    })?.mode ?? "full";
  const fullRestore = restoreMode === "full";
  const providerOptions = view?.targetSettings[provider];

  useTauriListen<S3ProgressPayload>(TAURI_EVENT.S3_PROGRESS, (event) => {
    const { opId, progress, stage } = event.payload;

    if (!activeOpIdRef.current || opId !== activeOpIdRef.current) return;

    if (PROGRESS_FINISHED_STAGES.includes(stage)) {
      setProgressStage(null);
      return;
    }

    setProgressStage(stage);
    setProgressValue(progress);
  });

  /** 刷新已保存的配置及状态。运行云端任务时保留用户未保存的表单改动。 */
  const readConfig = async () => {
    const config = await getS3BackupConfig();

    setView(config);
    return config;
  };

  const refreshStatus = async () => {
    try {
      await readConfig();
    } catch {
      // 命令层已提示读取失败。
    }
  };

  /** 回填两个服务商的非敏感字段，并清空已经交给系统凭据库的输入。 */
  const loadConfig = async () => {
    const config = await readConfig();

    form.setFieldsValue({
      ...EMPTY_CREDENTIALS,
      bucket: config.bucket,
      endpoint: config.endpoint,
      intervalHours: config.intervalHours,
      prefix: config.prefix,
      provider: config.provider === "webdav" ? "webdav" : "s3",
      region: config.region,
      // 尚未配置过时 Rust 侧默认是 0（不限），对新用户容易被读成「一份都不留」，按 5 起步；
      // 配置过之后原样显示，用户显式存的 0 不会被改掉。
      retentionCount: config.configured
        ? config.retentionCount
        : config.retentionCount || 5,
      syncIntervalHours: config.syncIntervalHours,
      webdavUrl: config.webdavUrl,
      webdavUsername: config.webdavUsername,
    });

    return config;
  };

  /** 切换表单所编辑的目标时，使用该目标已保存的云端目录和计划。 */
  const changeProvider = (target: CloudProvider) => {
    const options = view?.targetSettings[target];
    const ready = target === "s3" ? view?.s3Ready : view?.webdavReady;
    form.setFieldsValue({
      backupPassword: "",
      intervalHours: options?.intervalHours ?? 0,
      prefix: options?.prefix ?? "",
      retentionCount: ready ? (options?.retentionCount ?? 0) : 5,
      syncIntervalHours: options?.syncIntervalHours ?? 0,
    });
  };

  /** 读取云端快照列表。 */
  const loadBackups = async () => {
    setListing(true);

    try {
      setBackups(await listS3Backups());
    } catch {
      // 命令层已提示列表读取失败。
    } finally {
      setListing(false);
    }
  };

  useMount(async () => {
    if (!open) return;

    try {
      const config = await loadConfig();

      setEditingConnection(!config.configured);
      if (config.configured) await loadBackups();
    } catch {
      // 命令层已显示失败原因。
    }
  });

  /** 校验当前服务商的连接字段与备份密码，返回整张表单的值。 */
  const collectValues = async () => {
    const fields = CONNECTION_FIELDS[provider].map((item) => {
      return item.field;
    });
    const validated = await form.validateFields([...fields, "backupPassword"]);

    return { ...form.getFieldsValue(true), ...validated };
  };

  /** 把表单值整理成命令入参；两个服务商的字段都带上，Rust 按当前 provider 取用。 */
  const buildInput = (values: CloudBackupForm): S3BackupConfigInput => {
    return {
      accessKeyId: values.accessKeyId ?? "",
      backupPassword: values.backupPassword ?? "",
      bucket: values.bucket ?? "",
      endpoint: values.endpoint ?? "",
      intervalHours:
        view?.targetSettings?.[values.provider]?.intervalHours ?? 0,
      prefix: values.prefix ?? "",
      provider: values.provider,
      region: values.region ?? "",
      retentionCount: values.retentionCount ?? 5,
      secretAccessKey: values.secretAccessKey ?? "",
      syncIntervalHours:
        view?.targetSettings?.[values.provider]?.syncIntervalHours ?? 0,
      webdavPassword: values.webdavPassword ?? "",
      webdavUrl: values.webdavUrl ?? "",
      webdavUsername: values.webdavUsername ?? "",
    };
  };

  /** 保存配置；敏感字段留空表示沿用已存值。 */
  const handleSave = async () => {
    let values: CloudBackupForm;

    try {
      values = await collectValues();
    } catch {
      // 校验失败：错误已显示在对应字段下。
      return;
    }

    setSaving(true);

    try {
      await setS3BackupConfig(buildInput(values));
      form.setFieldsValue(EMPTY_CREDENTIALS);
      getMessageApi().success(t("s3.saved", { ns: "preferences" }));

      const config = await loadConfig();

      setEditingConnection(false);
      setBackups([]);
      if (config.configured) await loadBackups();
    } catch {
      // 命令层已提示保存或读取失败。
    } finally {
      setSaving(false);
    }
  };

  /** 用当前表单值测试连通性；留空的密钥由命令层用已存值补齐。 */
  const handleTest = async () => {
    let values: CloudBackupForm;

    try {
      values = await collectValues();
    } catch {
      return;
    }

    setTesting(true);

    try {
      const latency = await testS3Connection(buildInput(values));

      getMessageApi().success(
        t("s3.testOk", { ms: latency, ns: "preferences" }),
      );
    } catch {
      // 命令层已提示连接失败。
    } finally {
      setTesting(false);
    }
  };

  /** 立即备份：导出加密快照并上传，进度事件以本次任务 id 标记。 */
  const handleBackupNow = async () => {
    if (!validPlan) return;
    const opId = crypto.randomUUID();

    activeOpIdRef.current = opId;
    setBacking(true);

    try {
      await s3BackupNow(opId, snapshotPlan);
      getMessageApi().success(t("s3.backupDone", { ns: "preferences" }));
      await loadBackups();
    } catch {
      // 命令层已提示备份失败。
    } finally {
      await refreshStatus();
      setBacking(false);
      setProgressStage(null);
      activeOpIdRef.current = null;
    }
  };

  /** 立即增量同步：推送本机变更并拉取其它设备的变更。 */
  const handleSyncNow = async () => {
    setSyncing(true);

    try {
      const result = await syncClipboardNow();

      if (result.busy) {
        getMessageApi().info(t("clipboard:sync.busy"));
        return;
      }

      getMessageApi().success(
        t("clipboard:sync.done", {
          deleted: result.summary.appliedTombstones,
          pulled: result.summary.pulledItems,
        }),
      );
    } catch {
      // 错误 toast 由命令包装层统一弹出。
    } finally {
      await refreshStatus();
      setSyncing(false);
    }
  };

  /** 打开恢复确认框；合并与覆盖是两个独立动作，关闭确认框不触发任何恢复。 */
  const handleRestoreClick = (fileName: string) => {
    setRestoreSettings(false);
    setRestoreTarget(fileName);
  };

  const handleRestoreSettingsChange: NonNullable<CheckboxProps["onChange"]> = (
    event,
  ) => {
    setRestoreSettings(event.target.checked);
  };

  /** 执行恢复；失败时命令包装层已 toast 可读错误，这里只复位状态。 */
  const doRestore = async (strategy: RestoreStrategy) => {
    if (!restoreTarget || (strategy === "overwrite" && !fullRestore)) return;

    const opId = crypto.randomUUID();

    activeOpIdRef.current = opId;
    setRestoring(restoreTarget);
    setRestoreStrategy(strategy);
    setRestoreTarget(null);

    try {
      await restoreS3Backup(
        restoreTarget,
        strategy,
        opId,
        strategy === "merge" && restoreSettings,
      );
      getMessageApi().success(t("s3.restoreDone", { ns: "preferences" }));
      await loadBackups();
    } catch {
      // 错误 toast 由命令包装层统一弹出。
    } finally {
      setRestoring(null);
      setRestoreStrategy(null);
      setProgressStage(null);
      activeOpIdRef.current = null;
    }
  };

  /** 删除云端快照；失败时命令包装层已 toast，这里只保证列表回到真实状态。 */
  const handleDeleteConfirm = async (fileName: string) => {
    try {
      await deleteS3Backup(fileName);
    } catch {
      // 错误 toast 由命令包装层统一弹出。
    }

    await loadBackups();
  };

  /** 断开并清空本机保存的连接信息；云端已有快照不受影响。 */
  const handleDisconnect = async () => {
    try {
      await clearS3BackupConfig(view?.provider ?? provider);

      form.resetFields();
      form.setFieldsValue(EMPTY_CREDENTIALS);
      setView(null);
      setBackups([]);
      setEditingConnection(true);
      getMessageApi().success(t("s3.disconnectDone", { ns: "preferences" }));
      await loadConfig();
    } catch {
      // 命令层已提示断开或读取失败。
    }
  };

  /** 关闭并丢弃未保存的修改。 */
  const handleCancel = () => {
    if (locked) return;

    form.resetFields();
    onCancel();
  };

  const handleEditConnectionClick = () => {
    setEditingConnection(true);
  };

  /** 连接字段的校验规则，与 Rust `validate_config` 的要求一致。 */
  const connectionRules = (field: ConnectionField): Rule[] => {
    switch (field) {
      case "endpoint":
      case "webdavUrl":
        return [
          { required: true },
          {
            message: t("s3.invalidUrl", { ns: "preferences" }),
            pattern: URL_PATTERN,
          },
        ];
      case "bucket":
      case "webdavUsername":
        return [{ required: true }];
      case "accessKeyId":
        return [{ required: !view?.hasAccessKey }];
      case "secretAccessKey":
        return [{ required: !view?.hasSecretKey }];
      case "webdavPassword":
        return [{ required: !view?.hasWebdavPassword }];
      default:
        return [];
    }
  };

  /** 连接字段的占位提示：已保存的字段提示留空沿用，其余给格式示例。 */
  const fieldPlaceholder = (field: ConnectionField) => {
    const saved =
      field === "accessKeyId"
        ? view?.hasAccessKey
        : field === "secretAccessKey"
          ? view?.hasSecretKey
          : field === "webdavPassword"
            ? view?.hasWebdavPassword
            : false;

    if (saved) return t("s3.configured", { ns: "preferences" });

    return FIELD_PLACEHOLDERS[field];
  };

  const destination = savedProviderIsS3
    ? [view?.bucket, view?.endpoint].filter(Boolean).join(" · ")
    : (view?.webdavUrl ?? "");

  /** 状态三态：失败（红叉）、已完成（绿勾）、还没发生过（虚线圈，不代表成功）。 */
  const renderStatus = (state: "failed" | "done" | "pending", text: string) => {
    const tone =
      state === "failed"
        ? "text-ant-error"
        : state === "done"
          ? "text-ant-secondary"
          : "text-ant-tertiary";
    const icon =
      state === "failed"
        ? "i-lucide:circle-x"
        : state === "done"
          ? "i-lucide:circle-check text-ant-success"
          : "i-lucide:circle-dashed";

    return (
      <span className={cn("inline-flex items-center gap-1.5", tone)}>
        <i aria-hidden="true" className={cn("text-sm", icon)} />
        {text}
      </span>
    );
  };

  const renderConnectionField = (item: ConnectionFieldLayout) => {
    const isSecret = SECRET_FIELDS.has(item.field);
    const hint = FIELD_HINTS[item.field];
    const inputProps = {
      autoComplete: "new-password",
      placeholder: fieldPlaceholder(item.field),
    };

    return (
      <Col key={item.field} span={item.span}>
        <Form.Item
          className="!mb-2"
          label={t(FIELD_LABEL_KEYS[item.field], { ns: "preferences" })}
          name={item.field}
          rules={connectionRules(item.field)}
          tooltip={hint ? t(hint, { ns: "preferences" }) : void 0}
        >
          {isSecret ? (
            <Input.Password {...inputProps} />
          ) : (
            <Input {...inputProps} />
          )}
        </Form.Item>
      </Col>
    );
  };

  const columns: TableColumnsType<S3RemoteBackup> = [
    {
      dataIndex: "lastModified",
      key: "time",
      render: (value: string, entry: S3RemoteBackup) => {
        return (
          <Tooltip title={entry.fileName.split("/").pop()}>
            <span className="font-mono">{formatLocalTime(value, true)}</span>
          </Tooltip>
        );
      },
      title: t("s3.time", { ns: "preferences" }),
    },
    {
      dataIndex: "device",
      ellipsis: true,
      key: "device",
      render: (value: string | null) => {
        return <span className="text-ant-secondary">{value ?? "--"}</span>;
      },
      title: t("s3.device", { ns: "preferences" }),
      width: 120,
    },
    {
      dataIndex: "mode",
      key: "mode",
      render: (mode: S3RemoteBackup["mode"]) => {
        return t(`cloudTasks.mode.${mode ?? "full"}`);
      },
      title: t("cloudTasks.snapshotMode"),
      width: 108,
    },
    {
      align: "right",
      dataIndex: "size",
      key: "size",
      render: (value: number) => {
        return <span className="font-mono">{formatBytes(value)}</span>;
      },
      title: t("s3.size", { ns: "preferences" }),
      width: 88,
    },
    {
      key: "actions",
      render: (_value: unknown, entry: S3RemoteBackup) => {
        const fileName = entry.fileName;
        const isRestoring = restoring === fileName;

        return (
          <div className="flex items-center justify-end gap-1">
            <Button
              disabled={restoring !== null && !isRestoring}
              loading={isRestoring}
              onClick={() => {
                handleRestoreClick(fileName);
              }}
              size="small"
              type="link"
            >
              {isRestoring && restoreStrategy
                ? t(`s3.restoring_${restoreStrategy}`, { ns: "preferences" })
                : t("s3.restore", { ns: "preferences" })}
            </Button>
            <Popconfirm
              cancelText={t("common:actions.cancel")}
              okButtonProps={{ danger: true }}
              okText={t("common:actions.delete")}
              onConfirm={() => {
                return handleDeleteConfirm(fileName);
              }}
              title={t("s3.deleteConfirm", {
                fileName: fileName.split("/").pop(),
                ns: "preferences",
              })}
            >
              <Button
                aria-label={t("s3.deleteTitle", { ns: "preferences" })}
                danger
                disabled={restoring !== null}
                icon={<i aria-hidden="true" className="i-lucide:trash-2" />}
                size="small"
                type="text"
              />
            </Popconfirm>
          </div>
        );
      },
    },
  ];

  const stageKey = `s3.stage.${progressStage}`;

  return (
    <Modal
      afterClose={afterClose}
      footer={
        <>
          <Button disabled={locked} onClick={handleCancel}>
            {t(snapshotsOnly ? "cloudSync.close" : "common:actions.cancel")}
          </Button>
          {showConnectionForm ? (
            <Button disabled={locked} loading={testing} onClick={handleTest}>
              {t("s3.test", { ns: "preferences" })}
            </Button>
          ) : null}
          {!snapshotsOnly ? (
            <Button
              disabled={locked && !saving}
              loading={saving}
              onClick={handleSave}
              type="primary"
            >
              {t("common:actions.save")}
            </Button>
          ) : null}
        </>
      }
      onCancel={handleCancel}
      open={open}
      title={t(snapshotsOnly ? "s3.snapshots" : "s3.title", {
        ns: "preferences",
      })}
      width={640}
    >
      {/* 栅格的负外边距会超出滚动视口，内容区左右各留 8px 把它收回来，避免出现横向滚动。 */}
      <ScrollArea
        className="max-h-[calc(100vh-9.5rem)]"
        contentClassName="px-2 pb-1"
      >
        <Form<CloudBackupForm>
          form={form}
          initialValues={{ provider: "s3" }}
          layout="vertical"
        >
          {showConnectionForm ? (
            <>
              <Form.Item className="!mb-3" name="provider">
                <Segmented<CloudProvider>
                  block
                  onChange={changeProvider}
                  options={[
                    {
                      label: t("s3.providerS3", { ns: "preferences" }),
                      value: "s3",
                    },
                    {
                      label: t("s3.providerWebdav", { ns: "preferences" }),
                      value: "webdav",
                    },
                  ]}
                />
              </Form.Item>

              <Row gutter={16}>
                {CONNECTION_FIELDS[provider].map(renderConnectionField)}

                <Col span={12}>
                  <Form.Item
                    className="!mb-2"
                    label={t("s3.prefix", { ns: "preferences" })}
                    name="prefix"
                    tooltip={t("s3.prefixHint", { ns: "preferences" })}
                  >
                    <Input allowClear placeholder="ecopaste/" />
                  </Form.Item>
                </Col>
                <Col span={12}>
                  <Form.Item
                    className="!mb-2"
                    label={t("s3.password", { ns: "preferences" })}
                    name="backupPassword"
                    rules={[
                      { required: !providerOptions?.hasPassword },
                      {
                        message: t("s3.passwordMin", { ns: "preferences" }),
                        min: 8,
                      },
                    ]}
                    tooltip={t("s3.passwordHelp", { ns: "preferences" })}
                  >
                    <Input.Password
                      autoComplete="new-password"
                      placeholder={
                        providerOptions?.hasPassword
                          ? t("s3.configured", { ns: "preferences" })
                          : t("s3.passwordPlaceholder", { ns: "preferences" })
                      }
                    />
                  </Form.Item>
                </Col>
              </Row>
            </>
          ) : (
            <div className="mb-4 flex flex-col gap-3 rounded-2 border border-ant-border-secondary bg-ant-container p-3">
              <div className="flex items-center gap-3">
                <span className="flex size-9 shrink-0 items-center justify-center rounded-2 bg-ant-fill-quaternary text-ant-primary">
                  <i aria-hidden="true" className="i-lucide:cloud text-lg" />
                </span>

                <div className="min-w-0 flex-1">
                  <div className="flex min-w-0 items-center gap-2">
                    <span className="truncate font-medium text-ant-text text-sm">
                      {t(
                        savedProviderIsS3
                          ? "s3.providerS3"
                          : "s3.providerWebdav",
                        {
                          ns: "preferences",
                        },
                      )}
                    </span>
                    <Tag color="success">
                      {t("s3.connected", { ns: "preferences" })}
                    </Tag>
                  </div>
                  <div
                    className="mt-0.5 truncate text-ant-secondary text-xs"
                    title={destination}
                  >
                    {destination}
                  </div>
                </div>

                {!snapshotsOnly ? (
                  <Button disabled={locked} onClick={handleEditConnectionClick}>
                    {t("s3.editConnection", { ns: "preferences" })}
                  </Button>
                ) : null}
              </div>

              <div className="flex flex-wrap items-center gap-x-5 gap-y-1 text-xs">
                {renderStatus(
                  view?.lastBackupFailed
                    ? "failed"
                    : view?.lastBackupAt
                      ? "done"
                      : "pending",
                  view?.lastBackupAt
                    ? t("s3.lastBackup", {
                        ns: "preferences",
                        time: formatLocalTime(view.lastBackupAt),
                      })
                    : t("s3.neverBackedUp", { ns: "preferences" }),
                )}
                {renderStatus(
                  view?.lastSyncFailed
                    ? "failed"
                    : view?.lastSyncAt
                      ? "done"
                      : "pending",
                  view?.lastSyncAt
                    ? t("s3.lastSync", {
                        ns: "preferences",
                        time: formatLocalTime(view.lastSyncAt),
                      })
                    : t("s3.neverSynced", { ns: "preferences" }),
                )}
              </div>

              {view?.lastSyncError ? (
                <div className="text-ant-error text-xs">
                  {view.lastSyncError}
                </div>
              ) : null}
            </div>
          )}

          {!snapshotsOnly ? (
            <Row gutter={16}>
              <Col span={8}>
                <Form.Item
                  className="!mb-2"
                  label={t("s3.retention", { ns: "preferences" })}
                  name="retentionCount"
                  tooltip={t("s3.retentionHint", { ns: "preferences" })}
                >
                  <InputNumber className="w-full" min={0} precision={0} />
                </Form.Item>
              </Col>
            </Row>
          ) : null}

          {progressStage && i18n.exists(stageKey, { ns: "preferences" }) ? (
            <div className="mb-3 flex items-center gap-3">
              <Progress
                className="flex-1"
                percent={progressValue ?? void 0}
                size="small"
                status="active"
              />
              <span className="shrink-0 text-ant-secondary text-xs">
                {t(stageKey, { ns: "preferences" })}
              </span>
            </div>
          ) : null}

          {configured && !showConnectionForm ? (
            <div className="flex flex-col gap-2 border-ant-split border-t pt-3">
              <div className="flex flex-wrap items-center justify-between gap-2">
                {snapshotsOnly ? (
                  <p className="m-0 text-ant-secondary text-xs">
                    {t("cloudTasks.snapshotListHint", { ns: "preferences" })}
                  </p>
                ) : (
                  <span className="font-medium text-ant-text text-sm">
                    {t("s3.snapshots", { ns: "preferences" })}
                  </span>
                )}

                <div className="ml-auto flex items-center gap-2">
                  <Tooltip title={t("s3.refresh", { ns: "preferences" })}>
                    <CustomIconButton
                      aria-label={t("s3.refresh", { ns: "preferences" })}
                      disabled={locked}
                      icon={
                        <i aria-hidden="true" className="i-lucide:refresh-cw" />
                      }
                      loading={listing}
                      onClick={loadBackups}
                    />
                  </Tooltip>
                  {snapshotsOnly ? null : (
                    <Button
                      disabled={locked}
                      loading={syncing}
                      onClick={handleSyncNow}
                    >
                      {t("s3.syncNow", { ns: "preferences" })}
                    </Button>
                  )}
                  <Button
                    disabled={locked || !validPlan}
                    loading={backing}
                    onClick={handleBackupNow}
                    type="primary"
                  >
                    {t(
                      snapshotsOnly
                        ? "cloudTasks.createSnapshot"
                        : "s3.backupNow",
                      { ns: "preferences" },
                    )}
                  </Button>
                </div>
              </div>

              <SnapshotPlanFields
                disabled={locked}
                onChange={setPlan}
                value={snapshotPlan}
              />

              <div className="overflow-hidden rounded-2 border border-ant-border-secondary bg-ant-container">
                <Table<S3RemoteBackup>
                  columns={columns}
                  dataSource={backups}
                  loading={listing}
                  locale={{ emptyText: t("s3.empty", { ns: "preferences" }) }}
                  pagination={false}
                  rowKey="fileName"
                  size="small"
                  tableLayout="fixed"
                />
              </div>

              {!snapshotsOnly ? (
                <div className="flex items-center justify-between">
                  <Popconfirm
                    cancelText={t("common:actions.cancel")}
                    okButtonProps={{ danger: true }}
                    okText={t("s3.disconnect", { ns: "preferences" })}
                    onConfirm={handleDisconnect}
                    title={t("s3.disconnectConfirm", { ns: "preferences" })}
                  >
                    <Button danger disabled={locked} type="text">
                      <i aria-hidden="true" className="i-lucide:unlink mr-1" />
                      {t("s3.disconnect", { ns: "preferences" })}
                    </Button>
                  </Popconfirm>

                  <span className="text-ant-quaternary text-xs">
                    {t("s3.e2eHint", { ns: "preferences" })}
                  </span>
                </div>
              ) : null}
            </div>
          ) : null}
        </Form>
      </ScrollArea>

      <Modal
        closable={restoring === null}
        destroyOnHidden
        footer={
          <>
            <Button
              onClick={() => {
                setRestoreTarget(null);
              }}
            >
              {t("common:actions.cancel")}
            </Button>
            <Button
              loading={restoring !== null && restoreStrategy === "merge"}
              onClick={() => {
                void doRestore("merge");
              }}
              type="primary"
            >
              {t("s3.restoreMerge", { ns: "preferences" })}
            </Button>
            {fullRestore ? (
              <Button
                danger
                loading={restoring !== null && restoreStrategy === "overwrite"}
                onClick={() => {
                  void doRestore("overwrite");
                }}
              >
                {t("s3.restoreOverwrite", { ns: "preferences" })}
              </Button>
            ) : null}
          </>
        }
        onCancel={() => {
          if (restoring === null) setRestoreTarget(null);
        }}
        open={restoreTarget !== null}
        title={t("s3.restoreTitle", { ns: "preferences" })}
        width={460}
      >
        <div className="flex flex-col gap-3">
          <p className="m-0 break-all text-ant-secondary text-sm">
            {restoreTarget?.split("/").pop()}
          </p>

          <div className="flex flex-col gap-3 rounded-2 border border-ant-border-secondary bg-ant-container p-3">
            <div>
              <div className="font-medium text-ant-text text-sm">
                {t("s3.restoreMerge", { ns: "preferences" })}
              </div>
              <div className="mt-0.5 text-ant-secondary text-xs">
                {t("s3.restoreMergeHint", { ns: "preferences" })}
              </div>
              {fullRestore ? (
                <>
                  <Checkbox
                    checked={restoreSettings}
                    className="mt-2"
                    onChange={handleRestoreSettingsChange}
                  >
                    {t("backup.import.restoreSettings", { ns: "preferences" })}
                  </Checkbox>
                  <div className="mt-0.5 text-ant-secondary text-xs">
                    {t("backup.import.restoreSettingsHint", {
                      ns: "preferences",
                    })}
                  </div>
                </>
              ) : null}
            </div>
            {fullRestore ? (
              <div>
                <div className="font-medium text-ant-error text-sm">
                  {t("s3.restoreOverwrite", { ns: "preferences" })}
                </div>
                <div className="mt-0.5 text-ant-error text-xs">
                  {t("s3.restoreOverwriteHint", { ns: "preferences" })}
                </div>
              </div>
            ) : null}
          </div>
        </div>
      </Modal>
    </Modal>
  );
};

/**
 * RFC3339（UTC）→ 本地时区的 `MM-DD HH:mm`（`withSeconds` 时带秒）。直接截取 UTC 字符串会把
 * 协调世界时冒充本地时间，这里按浏览器本地时区真实换算。
 */
function formatLocalTime(raw: string, withSeconds = false) {
  const date = new Date(raw);

  if (Number.isNaN(date.getTime())) return raw;

  const pad = (value: number) => {
    return String(value).padStart(2, "0");
  };

  const minute = `${pad(date.getHours())}:${pad(date.getMinutes())}`;

  return `${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${minute}${withSeconds ? `:${pad(date.getSeconds())}` : ""}`;
}

export default S3BackupModal;
