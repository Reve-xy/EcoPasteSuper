import { useMount } from "ahooks";
import {
  Alert,
  Button,
  Input,
  InputNumber,
  Modal,
  Popconfirm,
  Select,
  Spin,
  Switch,
  Tabs,
  Tag,
} from "antd";
import {
  type ClipboardEvent,
  type FC,
  type ReactNode,
  useEffect,
  useId,
  useState,
} from "react";
import { useTranslation } from "react-i18next";
import {
  copyDeviceTransferDetails,
  getDeviceTransfer,
  openDeviceTransferFiles,
  parseDeviceTransferPairing,
  removeDeviceTransferPeer,
  retryDeviceTransfer,
  saveDeviceTransferPeer,
  saveDeviceTransferPreferences,
  sendDeviceTransfer,
} from "@/commands";
import { TAURI_EVENT } from "@/constants/events";
import { useTauriListen } from "@/hooks/useTauriListen";
import type { SyncContentCategory } from "@/types/clipboard";
import type {
  DevicePushMode,
  DeviceTransferPeer,
  DeviceTransferPeerInput,
  DeviceTransferPreferences,
  DeviceTransferView,
} from "@/types/deviceTransfer";
import { getMessageApi } from "@/utils/feedback";
import SyncConfigFileActions from "./SyncConfigFileActions";
import { SyncCategoryPicker, SyncScopeRow } from "./SyncScopePanel";

const PUSH_MODES = ["manual", "favorites", "categories", "files"] as const;
const RECEIVE_SETTING = "deviceTransfer.receive";
const PEERS_SETTING = "deviceTransfer.peers";
const RULES_SETTING = "deviceTransfer.rules";

interface TransferGroupProps {
  action?: ReactNode;
  children: ReactNode;
  title: string;
}

const TransferGroup: FC<TransferGroupProps> = (props) => {
  const { action, children, title } = props;
  const headingId = useId();

  return (
    <section aria-labelledby={headingId} className="min-w-0">
      <header className="mb-2 flex flex-wrap items-center justify-between gap-2">
        <h2 className="m-0 font-semibold text-base" id={headingId}>
          {title}
        </h2>
        {action}
      </header>
      <div className="rounded-2.5 border border-ant-border-secondary bg-ant-container">
        {children}
      </div>
    </section>
  );
};

interface DeviceTransferSettingsProps {
  highlightedSettingId: string | null;
  highlightToken: number;
}

/** 在发送与接收页管理设备，设置和配对凭据由 Rust 持久化。 */
const DeviceTransferSettings: FC<DeviceTransferSettingsProps> = (props) => {
  const { highlightedSettingId, highlightToken } = props;
  const { t, i18n } = useTranslation(["preferences", "clipboard", "common"]);
  const editorId = useId();
  const [direction, setDirection] = useState(
    highlightedSettingId === RECEIVE_SETTING ? "receive" : "send",
  );
  const [view, setView] = useState<DeviceTransferView | null>(null);
  const [draft, setDraft] = useState<DeviceTransferPreferences | null>(null);
  const [port, setPort] = useState<number | null>(null);
  const [loadFailed, setLoadFailed] = useState(false);
  const [busy, setBusy] = useState<string | null>(null);
  const [editor, setEditor] = useState<DeviceTransferPeerInput | null>(null);
  const [editorOpen, setEditorOpen] = useState(false);

  const load = async (resetDraft = false) => {
    try {
      const next = await getDeviceTransfer();
      setView(next);
      setDraft((current) => {
        return resetDraft ? next.preferences : (current ?? next.preferences);
      });
      setPort((current) => {
        return resetDraft
          ? next.preferences.port
          : (current ?? next.preferences.port);
      });
      setLoadFailed(false);
    } catch {
      setLoadFailed(true);
    }
  };

  useMount(() => {
    void load();
  });
  useTauriListen(TAURI_EVENT.DEVICE_TRANSFER_UPDATED, () => {
    void load();
  });

  useEffect(() => {
    if (!highlightToken) return;

    if (highlightedSettingId === RECEIVE_SETTING) setDirection("receive");
    if (
      highlightedSettingId === PEERS_SETTING ||
      highlightedSettingId === RULES_SETTING
    ) {
      setDirection("send");
    }
  }, [highlightedSettingId, highlightToken]);

  const handleRetry = () => {
    void load();
  };
  const reloadImportedConfig = async () => {
    await load(true);
  };

  if (!view || !draft) {
    return loadFailed ? (
      <Alert
        action={
          <Button onClick={handleRetry} size="small">
            {t("deviceTransfer.retry")}
          </Button>
        }
        showIcon
        title={t("deviceTransfer.loadFailed")}
        type="error"
      />
    ) : (
      <Spin />
    );
  }

  const { preferences, activity, peers, running, address, receiverError } =
    view;
  const localIp = address.replace(/^http:\/\/([^:/]+).*$/, "$1");
  const failures = view.failures ?? [];
  const isBusy = busy !== null;
  const automatic = draft.mode !== "manual";
  const validPort =
    port !== null && Number.isInteger(port) && port >= 1024 && port <= 65535;
  const validRule =
    !automatic ||
    (peers.some((peer) => {
      return peer.id === draft.target;
    }) &&
      (draft.mode !== "categories" || draft.categories.length > 0));
  const ruleChanged =
    draft.mode !== preferences.mode ||
    draft.target !== preferences.target ||
    draft.categories.join(",") !== preferences.categories.join(",");

  const run = async (name: string, action: () => Promise<void>) => {
    setBusy(name);
    try {
      await action();
    } catch {
      // The shared IPC wrapper reports the localized reason.
    } finally {
      setBusy(null);
    }
  };

  const saveReceiver = async (change: Partial<DeviceTransferPreferences>) => {
    await run("receiver", async () => {
      const saved = await saveDeviceTransferPreferences({
        ...preferences,
        ...change,
      });
      setView(saved);
      setPort(saved.preferences.port);
    });
  };
  const toggleReceiver = (enabled: boolean) => {
    void saveReceiver({ receiveEnabled: enabled });
  };
  const toggleAutoCopy = (autoCopy: boolean) => {
    void saveReceiver({ autoCopy });
  };
  const savePort = () => {
    if (validPort && port !== null) void saveReceiver({ port });
  };
  const copyDetails = (token: boolean) => {
    void run("copy", async () => {
      await copyDeviceTransferDetails(token);
      getMessageApi()?.success(
        t(
          token ? "deviceTransfer.tokenCopied" : "deviceTransfer.addressCopied",
        ),
      );
    });
  };
  const copyAddress = () => {
    copyDetails(false);
  };
  const copyToken = () => {
    copyDetails(true);
  };
  const copyPairing = () => {
    void run("copy", async () => {
      await copyDeviceTransferDetails(false, true);
      getMessageApi().success(t("deviceTransfer.pairingCopied"));
    });
  };
  const pastePairing = (event: ClipboardEvent<HTMLTextAreaElement>) => {
    event.preventDefault();
    const text = event.clipboardData.getData("text/plain");
    if (!text.trim() || isBusy) return;
    void run("pairing", async () => {
      const pairing = await parseDeviceTransferPairing(text);
      patchEditor({ ...pairing, name: editor?.name || pairing.name });
    });
  };
  const openReceivedFiles = () => {
    void run("openFiles", openDeviceTransferFiles);
  };
  const retrySend = (id: string) => {
    void run(id, async () => {
      try {
        await retryDeviceTransfer(id);
      } finally {
        await load();
      }
    });
  };

  const openEditor = (peer: DeviceTransferPeer | null) => {
    setEditor({
      address: peer?.address ?? "",
      id: peer?.id ?? null,
      name: peer?.name ?? "",
      token: "",
    });
    setEditorOpen(true);
  };
  const addPeer = () => {
    openEditor(null);
  };
  const closeEditor = () => {
    setEditorOpen(false);
  };
  const clearEditor = () => {
    setEditor(null);
  };
  const patchEditor = (change: Partial<DeviceTransferPeerInput>) => {
    setEditor((previous) => {
      return previous ? { ...previous, ...change } : null;
    });
  };
  const savePeer = () => {
    if (!editor) return;
    void run("savePeer", async () => {
      setView(await saveDeviceTransferPeer(editor));
      closeEditor();
    });
  };
  const removePeer = (id: string) => {
    void run("removePeer", async () => {
      const next = await removeDeviceTransferPeer(id);
      setView(next);
      if (draft.target === id) setDraft(next.preferences);
    });
  };
  const testPeer = (id: string) => {
    void run(id, async () => {
      const result = await sendDeviceTransfer(id);
      setView((previous) => {
        return previous ? { ...previous, activity: result } : previous;
      });
    });
  };

  const changeMode = (mode: DevicePushMode) => {
    setDraft({ ...draft, mode, target: draft.target ?? peers[0]?.id ?? null });
  };
  const changeCategories = (categories: SyncContentCategory[]) => {
    setDraft({ ...draft, categories });
  };
  const changeTarget = (target: string) => {
    setDraft({ ...draft, target });
  };
  const saveRule = () => {
    void run("rule", async () => {
      const saved = await saveDeviceTransferPreferences({
        ...preferences,
        categories: draft.categories,
        mode: draft.mode,
        target: draft.target,
      });
      setView(saved);
      setDraft(saved.preferences);
      getMessageApi()?.success(t("deviceTransfer.ruleSaved"));
    });
  };

  const sending = (
    <div className="divide-y divide-ant-split">
      <section
        aria-label={t("deviceTransfer.pushRules")}
        className="scroll-mt-5 divide-y divide-ant-split"
        data-preference-setting-id={RULES_SETTING}
        id={RULES_SETTING}
      >
        <SyncScopeRow
          action={
            <Select<DevicePushMode>
              aria-label={t("deviceTransfer.pushRules")}
              className="w-44 max-w-full"
              disabled={isBusy}
              onChange={changeMode}
              options={PUSH_MODES.map((mode) => {
                return {
                  label: t(`deviceTransfer.modes.${mode}.title`),
                  value: mode,
                };
              })}
              value={draft.mode}
            />
          }
          hint={t(`deviceTransfer.modes.${draft.mode}.description`)}
          title={t("deviceTransfer.pushRules")}
        />
        {draft.mode === "categories" ? (
          <SyncCategoryPicker
            disabled={isBusy}
            onChange={changeCategories}
            selected={draft.categories}
          />
        ) : null}
        {automatic ? (
          <SyncScopeRow
            action={
              <Select
                aria-label={t("deviceTransfer.autoTarget")}
                className="w-44 max-w-full"
                disabled={isBusy || peers.length === 0}
                onChange={changeTarget}
                options={peers.map((peer) => {
                  return { label: peer.name, value: peer.id };
                })}
                placeholder={t("deviceTransfer.choosePeer")}
                value={draft.target}
              />
            }
            title={t("deviceTransfer.autoTarget")}
          />
        ) : null}
        <div className="flex flex-wrap items-center justify-between gap-2 px-4 py-2.5">
          <span className="text-ant-secondary text-xs">
            {t("deviceTransfer.limits")}
          </span>
          <Button
            className="ml-auto"
            disabled={isBusy || !validRule || !ruleChanged}
            loading={busy === "rule"}
            onClick={saveRule}
            type="primary"
          >
            {t("deviceTransfer.saveRule")}
          </Button>
        </div>
      </section>

      <section
        aria-label={t("deviceTransfer.peers")}
        className="scroll-mt-5 px-4 pt-4 pb-4"
        data-preference-setting-id={PEERS_SETTING}
        id={PEERS_SETTING}
      >
        <div className="mb-2 flex flex-wrap items-center justify-between gap-2">
          <div className="min-w-0">
            <h3 className="m-0 font-semibold text-sm">
              {t("deviceTransfer.peers")}
            </h3>
            {peers.length > 0 ? (
              <p className="m-0 mt-0.5 text-ant-secondary text-xs">
                {t("deviceTransfer.manualHint")}
              </p>
            ) : null}
          </div>
          <Button
            disabled={isBusy}
            icon={<i aria-hidden="true" className="i-lucide:plus" />}
            onClick={addPeer}
          >
            {t("deviceTransfer.addPeer")}
          </Button>
        </div>
        <div className="divide-y divide-ant-split rounded-2 border border-ant-border-secondary">
          {peers.length === 0 ? (
            <div className="px-4 py-3">
              <div className="rounded-2 border border-ant-border-secondary border-dashed p-3">
                <div className="font-medium text-sm">
                  {t("deviceTransfer.emptyPeers")}
                </div>
                <p className="m-0 mt-1 text-ant-secondary text-xs">
                  {t("deviceTransfer.noPeers")}
                </p>
              </div>
            </div>
          ) : null}
          {peers.map((peer) => {
            const edit = () => {
              openEditor(peer);
            };
            const remove = () => {
              removePeer(peer.id);
            };
            const test = () => {
              testPeer(peer.id);
            };
            return (
              <div
                className="flex flex-wrap items-center justify-between gap-2 px-4 py-3"
                key={peer.id}
              >
                <div className="flex min-w-0 items-start gap-2.5">
                  <span className="flex size-8 shrink-0 items-center justify-center rounded-2 bg-ant-fill-quaternary text-ant-secondary">
                    <i aria-hidden="true" className="i-lucide:monitor" />
                  </span>
                  <div className="min-w-0">
                    <div className="break-all font-medium text-sm">
                      {peer.name}
                    </div>
                    <code className="break-all text-ant-secondary text-xs">
                      {peer.address}
                    </code>
                  </div>
                </div>
                <div className="ml-auto flex flex-wrap gap-1">
                  <Button
                    disabled={isBusy && busy !== peer.id}
                    loading={busy === peer.id}
                    onClick={test}
                    size="small"
                  >
                    {t("deviceTransfer.test")}
                  </Button>
                  <Button
                    disabled={isBusy}
                    onClick={edit}
                    size="small"
                    type="text"
                  >
                    {t("deviceTransfer.edit")}
                  </Button>
                  <Popconfirm
                    onConfirm={remove}
                    title={t("deviceTransfer.removeConfirm", {
                      name: peer.name,
                    })}
                  >
                    <Button danger disabled={isBusy} size="small" type="text">
                      {t("deviceTransfer.remove")}
                    </Button>
                  </Popconfirm>
                </div>
              </div>
            );
          })}
          {activity &&
          (activity.success || activity.tested || failures.length === 0) ? (
            <div className="px-4 py-3" role="status">
              <Tag color={activity.success ? "success" : "error"}>
                {t(
                  activity.success
                    ? activity.tested
                      ? "deviceTransfer.tested"
                      : "deviceTransfer.delivered"
                    : "deviceTransfer.failed",
                )}
              </Tag>
              <span className="text-sm">{activity.peer}</span>
              {activity.message ? (
                <p className="m-0 mt-1 text-ant-secondary text-xs">
                  {activity.message}
                </p>
              ) : null}
              {activity.clipboardFailed ? (
                <p className="m-0 mt-1 text-ant-secondary text-xs">
                  {t("deviceTransfer.clipboardFailed")}
                </p>
              ) : null}
            </div>
          ) : null}
          {failures.length > 0 ? (
            <section
              aria-label={t("deviceTransfer.failedSends")}
              className="grid gap-2 px-4 py-3"
            >
              <h3 className="m-0 font-medium text-sm">
                {t("deviceTransfer.failedSends")}
              </h3>
              {failures.map((failure) => {
                const retry = () => {
                  retrySend(failure.id);
                };
                return (
                  <div
                    className="flex flex-wrap items-center justify-between gap-2 rounded-2 border border-ant-border-secondary px-3 py-2"
                    key={failure.id}
                  >
                    <div className="min-w-0 text-sm">
                      <span className="font-medium">{failure.peer}</span>
                      <time
                        className="ml-2 text-ant-secondary text-xs"
                        dateTime={failure.at}
                      >
                        {new Date(failure.at).toLocaleString(i18n.language)}
                      </time>
                      <p className="m-0 break-words text-ant-secondary text-xs">
                        {failure.message}
                      </p>
                    </div>
                    <Button
                      disabled={
                        !failure.retryable || (isBusy && busy !== failure.id)
                      }
                      loading={busy === failure.id}
                      onClick={retry}
                      size="small"
                    >
                      {t("deviceTransfer.retrySend")}
                    </Button>
                  </div>
                );
              })}
            </section>
          ) : null}
        </div>
      </section>
    </div>
  );

  const receiving = (
    <div
      className="scroll-mt-5 divide-y divide-ant-split"
      data-preference-setting-id={RECEIVE_SETTING}
      id={RECEIVE_SETTING}
    >
      <SyncScopeRow
        action={
          <Switch
            aria-label={t("deviceTransfer.service")}
            checked={preferences.receiveEnabled}
            disabled={isBusy}
            loading={busy === "receiver"}
            onChange={toggleReceiver}
          />
        }
        hint={
          preferences.receiveEnabled
            ? void 0
            : t("deviceTransfer.receiverStartHint")
        }
        title={t("deviceTransfer.service")}
      />
      <SyncScopeRow
        action={
          <Switch
            aria-label={t("deviceTransfer.autoCopy")}
            checked={preferences.autoCopy}
            disabled={isBusy}
            onChange={toggleAutoCopy}
          />
        }
        hint={t("deviceTransfer.autoCopyHint")}
        title={t("deviceTransfer.autoCopy")}
      />
      {receiverError ? (
        <div className="px-4 py-3">
          <Alert showIcon title={receiverError} type="warning" />
        </div>
      ) : null}
      {running ? (
        <div className="px-4 py-3">
          <div className="grid gap-3 rounded-2 border border-ant-border-secondary bg-ant-fill-quaternary p-3">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <span className="flex items-center gap-2 font-semibold text-sm">
                <i
                  aria-hidden="true"
                  className="i-lucide:network text-ant-primary-text"
                />
                {t("deviceTransfer.address")}
              </span>
              <Tag className="m-0" color="success">
                {t("deviceTransfer.receiving")}
              </Tag>
            </div>
            <div className="flex flex-wrap items-center justify-between gap-2">
              <code className="min-w-0 select-all break-all text-ant-secondary text-xs">
                {address}
              </code>
              <div className="flex flex-wrap items-center gap-1">
                <Button
                  disabled={isBusy}
                  icon={<i aria-hidden="true" className="i-lucide:copy" />}
                  onClick={copyPairing}
                  size="small"
                  type="primary"
                >
                  {t("deviceTransfer.copyPairing")}
                </Button>
                <Button
                  disabled={isBusy}
                  onClick={copyAddress}
                  size="small"
                  type="text"
                >
                  {t("deviceTransfer.copyAddress")}
                </Button>
                <Button
                  disabled={isBusy}
                  onClick={copyToken}
                  size="small"
                  type="text"
                >
                  {t("deviceTransfer.copyToken")}
                </Button>
              </div>
            </div>
          </div>
        </div>
      ) : null}
      <SyncScopeRow
        action={
          <Button disabled={isBusy} onClick={openReceivedFiles} size="small">
            {t("deviceTransfer.openReceivedFiles")}
          </Button>
        }
        hint={
          view.lastFileReceivedAt
            ? t("deviceTransfer.lastReceivedFiles", {
                time: new Date(view.lastFileReceivedAt).toLocaleString(
                  i18n.language,
                ),
              })
            : t("deviceTransfer.receivedFilesHint")
        }
        title={t("deviceTransfer.receivedFiles")}
      />
    </div>
  );

  return (
    <div className="flex min-w-0 flex-col gap-5">
      <TransferGroup
        action={
          <SyncConfigFileActions
            canExport
            disabled={isBusy}
            kind="deviceTransfer"
            onImported={reloadImportedConfig}
            title={t("schema.sections.deviceTransfer.title")}
          />
        }
        title={t("deviceTransfer.basicSettings")}
      >
        <div className="divide-y divide-ant-split">
          <SyncScopeRow
            action={
              <div className="flex max-w-full flex-wrap items-center gap-2">
                <InputNumber
                  aria-label={t("deviceTransfer.port")}
                  className="w-28"
                  max={65535}
                  min={1024}
                  onChange={setPort}
                  precision={0}
                  value={port}
                />
                <Button
                  disabled={isBusy || !validPort || port === preferences.port}
                  onClick={savePort}
                >
                  {t("common:actions.save")}
                </Button>
              </div>
            }
            title={t("deviceTransfer.port")}
          />
          <SyncScopeRow
            action={
              <code className="select-all break-all rounded-1.5 bg-ant-fill-quaternary px-3 py-1.5 text-sm">
                {localIp}
              </code>
            }
            hint={t("deviceTransfer.receiveHint")}
            title={t("deviceTransfer.lanIp")}
          />
        </div>
      </TransferGroup>

      <TransferGroup title={t("deviceTransfer.transferSettings")}>
        <Tabs
          activeKey={direction}
          classNames={{ header: "mb-0! px-4" }}
          items={[
            {
              children: sending,
              key: "send",
              label: t("deviceTransfer.sendTab"),
            },
            {
              children: receiving,
              key: "receive",
              label: t("deviceTransfer.receive"),
            },
          ]}
          onChange={setDirection}
        />
      </TransferGroup>

      <Modal
        afterClose={clearEditor}
        cancelButtonProps={{
          disabled: busy === "savePeer" || busy === "pairing",
        }}
        cancelText={t("common:actions.cancel")}
        closable={busy !== "savePeer" && busy !== "pairing"}
        confirmLoading={busy === "savePeer"}
        keyboard={busy !== "savePeer" && busy !== "pairing"}
        mask={{ closable: false }}
        okButtonProps={{
          disabled:
            busy === "pairing" ||
            !editor?.name.trim() ||
            !editor?.address.trim() ||
            (!editor.id && !editor.token.trim()),
        }}
        okText={t("common:actions.save")}
        onCancel={closeEditor}
        onOk={savePeer}
        open={editorOpen}
        title={t(
          editor?.id ? "deviceTransfer.editPeer" : "deviceTransfer.addPeer",
        )}
      >
        {editor ? (
          <div className="grid gap-3">
            <div className="rounded-2 bg-ant-fill-quaternary p-3">
              <label htmlFor={`${editorId}-pairing`}>
                <span className="mb-1.5 flex items-center gap-2 font-medium">
                  <i
                    aria-hidden="true"
                    className="i-lucide:clipboard-paste text-ant-secondary"
                  />
                  {t("deviceTransfer.pairing")}
                </span>
                <Input.TextArea
                  autoComplete="off"
                  disabled={isBusy}
                  id={`${editorId}-pairing`}
                  onPaste={pastePairing}
                  placeholder={t("deviceTransfer.pastePairing")}
                  rows={2}
                />
              </label>
            </div>
            <label htmlFor={`${editorId}-name`}>
              <span className="mb-1 block">{t("deviceTransfer.name")}</span>
              <Input
                id={`${editorId}-name`}
                maxLength={32}
                onChange={(event) => {
                  patchEditor({ name: event.target.value });
                }}
                value={editor.name}
              />
            </label>
            <label htmlFor={`${editorId}-address`}>
              <span className="mb-1 block">{t("deviceTransfer.address")}</span>
              <Input
                id={`${editorId}-address`}
                onChange={(event) => {
                  patchEditor({ address: event.target.value });
                }}
                value={editor.address}
              />
            </label>
            <label htmlFor={`${editorId}-token`}>
              <span className="mb-1 block">{t("deviceTransfer.token")}</span>
              <Input.Password
                autoComplete="new-password"
                id={`${editorId}-token`}
                onChange={(event) => {
                  patchEditor({ token: event.target.value });
                }}
                placeholder={editor.id ? t("deviceTransfer.keepToken") : void 0}
                value={editor.token}
              />
            </label>
          </div>
        ) : null}
      </Modal>
    </div>
  );
};

export default DeviceTransferSettings;
