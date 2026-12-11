import { useMount } from "ahooks";
import { Alert, Button, Segmented, Spin, Switch, Tag } from "antd";
import { type FC, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  getS3BackupConfig,
  type S3ConfigView,
  syncClipboardNow,
  updateCloudSync,
} from "@/commands";
import { SYNC_CONTENT_OPTIONS } from "@/constants/clipboardTypeVisuals";
import { TAURI_EVENT } from "@/constants/events";
import { useTauriListen } from "@/hooks/useTauriListen";
import type { SyncContentCategory } from "@/types/clipboard";
import type {
  CloudAutomation,
  CloudProvider,
  CloudRecordRange,
  CloudSyncChange,
  CloudSyncScope,
} from "@/types/cloudSync";
import { cn } from "@/utils/cn";
import { getMessageApi } from "@/utils/feedback";
import CloudAutomationModal from "./CloudAutomationModal";
import CloudConnectionModal from "./CloudConnectionModal";
import CloudPreferenceActions from "./CloudPreferenceActions";
import S3BackupModal from "./S3BackupModal";
import SyncConfigFileActions from "./SyncConfigFileActions";
import SyncScopePanel, { SyncScopeRow } from "./SyncScopePanel";

const PROVIDERS = ["s3", "webdav"] as const;
const RANGES = ["all", "categories", "files"] as const;

/** Main cloud sync surface within the shared preference header and sidebar. */
const CloudSyncSettings: FC = () => {
  const { i18n, t } = useTranslation(["preferences", "common", "clipboard"]);
  const [view, setView] = useState<S3ConfigView | null>(null);
  const [failed, setFailed] = useState(false);
  const [busy, setBusy] = useState(false);
  const [manualSyncing, setManualSyncing] = useState(false);
  const [schedule, setSchedule] = useState<"open" | "closing" | null>(null);
  const [snapshots, setSnapshots] = useState<"open" | "closing" | null>(null);
  const [editor, setEditor] = useState<{
    open: boolean;
    provider: CloudProvider;
  } | null>(null);
  const changing = useRef(false);

  const load = async () => {
    try {
      setView(await getS3BackupConfig());
      setFailed(false);
    } catch {
      setFailed(true);
    }
  };
  useMount(() => {
    void load();
  });
  useTauriListen(TAURI_EVENT.CLOUD_SYNC_UPDATED, () => {
    void load();
  });
  const retry = () => {
    void load();
  };

  if (!view) {
    return failed ? (
      <Alert
        action={
          <Button onClick={retry} size="small">
            {t("cloudSync.retry")}
          </Button>
        }
        showIcon
        title={t("cloudSync.loadFailed")}
        type="error"
      />
    ) : (
      <Spin />
    );
  }

  const scope = view.syncScope;
  const automation = view.automation;
  const summary = view.lastSyncSummary;
  const syncing = manualSyncing || view.syncRunning;
  const locked = busy || syncing;
  const includesFiles =
    scope.range !== "categories" || scope.categories.includes("files");
  const date = new Date(view.lastSyncAttemptAt ?? view.lastSyncAt ?? "");
  const time = Number.isNaN(date.getTime())
    ? ""
    : new Intl.DateTimeFormat(i18n.language, {
        dateStyle: "short",
        timeStyle: "short",
      }).format(date);

  const persist = async (change: CloudSyncChange) => {
    if (changing.current || view.syncRunning) return false;
    changing.current = true;
    setBusy(true);
    try {
      setView(await updateCloudSync(change));
      return true;
    } catch {
      return false;
    } finally {
      changing.current = false;
      setBusy(false);
    }
  };

  const sync = async () => {
    if (changing.current || view.syncRunning) return;
    changing.current = true;
    setManualSyncing(true);
    try {
      const result = await syncClipboardNow();
      if (result.busy) getMessageApi().info(t("cloudSync.running"));
    } catch {
      // IPC displays the error. Reload the persisted result after either outcome.
    } finally {
      await load();
      changing.current = false;
      setManualSyncing(false);
    }
  };

  const changeScope = (patch: Partial<CloudSyncScope>) => {
    void persist({
      action: "saveScope",
      intervalHours: view.syncIntervalHours,
      provider: view.provider,
      scope: { ...scope, ...patch },
    });
  };
  const selectRange = (range: CloudRecordRange) => {
    if (range === "categories" && scope.categories.length === 0) {
      changeScope({
        categories: SYNC_CONTENT_OPTIONS.map((option) => {
          return option.value;
        }),
        range,
      });
      return;
    }
    changeScope({ range });
  };
  const changeCategories = (categories: SyncContentCategory[]) => {
    changeScope({ categories });
  };
  const toggleFavorites = (favoritesOnly: boolean) => {
    changeScope({ favoritesOnly });
  };
  const toggleFileContents = (fileContents: boolean) => {
    changeScope({ fileContents });
  };
  const saveAutomation = (next: CloudAutomation) => {
    return persist({
      action: "saveAutomation",
      automation: next,
      provider: view.provider,
    });
  };
  const openSchedule = () => {
    setSchedule("open");
  };
  const closeSchedule = () => {
    setSchedule("closing");
  };
  const clearSchedule = () => {
    setSchedule(null);
  };
  const openSnapshots = () => {
    setSnapshots("open");
  };
  const closeSnapshots = () => {
    setSnapshots("closing");
  };
  const clearSnapshots = () => {
    setSnapshots(null);
    void load();
  };
  const closeEditor = () => {
    setEditor((current) => {
      return current ? { ...current, open: false } : null;
    });
  };
  const clearEditor = () => {
    setEditor(null);
  };
  const target = t(
    view.provider === "s3" ? "s3.providerS3" : "s3.providerWebdav",
  );
  const showDate = (raw: string) => {
    return new Date(raw).toLocaleString(i18n.language, {
      dateStyle: "short",
      timeStyle: "short",
    });
  };
  const nextSync = automation?.nextSyncAt
    ? t("cloudTasks.nextSync", { time: showDate(automation.nextSyncAt) })
    : "";
  const nextBackup = automation?.nextBackupAt
    ? t("cloudTasks.nextBackup", { time: showDate(automation.nextBackupAt) })
    : "";
  const backupAttempt = view.lastBackupAttemptAt ?? view.lastBackupAt;
  const lastBackup = backupAttempt
    ? t(
        view.lastBackupFailed
          ? "cloudTasks.lastBackupFailed"
          : "cloudTasks.lastBackupOk",
        { time: showDate(backupAttempt) },
      )
    : t("s3.neverBackedUp");
  const rangeOptions = RANGES.map((range) => {
    return { label: t(`cloudSync.ranges.${range}`), value: range };
  });
  const selectedLabels = SYNC_CONTENT_OPTIONS.filter((category) => {
    return scope.categories.includes(category.value);
  }).map((category) => {
    return t(category.labelKey);
  });
  const scopeLabel =
    scope.range === "categories"
      ? selectedLabels.join(" · ")
      : t(`cloudSync.ranges.${scope.range}`);
  const resultLabel = syncing
    ? "cloudSync.running"
    : view.lastSyncFailed
      ? "s3.lastSyncFailed"
      : view.lastSyncAt
        ? "cloudSync.succeeded"
        : "s3.neverSynced";
  const statusIcon = view.lastSyncFailed
    ? "i-lucide:circle-alert text-ant-error"
    : view.lastSyncAt
      ? "i-lucide:circle-check text-ant-success"
      : "i-lucide:cloud text-ant-secondary";
  const stats = summary
    ? [
        { key: "uploaded", value: summary.pushedItems },
        { key: "received", value: summary.pulledItems },
        { key: "deletions", value: summary.appliedTombstones },
        { key: "receivedImages", value: summary.pulledImages },
      ]
    : [];

  return (
    <div className="flex min-w-0 flex-col gap-5">
      <div className="flex flex-col gap-3 rounded-2.5 border border-ant-border-secondary bg-ant-container px-4 py-3">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div
            className="flex flex-wrap items-center gap-x-3 gap-y-1 text-sm"
            role="status"
          >
            <span className="flex items-center gap-2 font-semibold">
              {syncing ? null : (
                <i aria-hidden="true" className={cn(statusIcon, "text-base")} />
              )}
              {t(resultLabel)}
            </span>
            {time && !syncing ? (
              <time
                className="text-ant-secondary text-xs"
                dateTime={date.toISOString()}
              >
                {time}
              </time>
            ) : null}
          </div>
          <Button
            disabled={!view.configured || busy}
            icon={<i aria-hidden="true" className="i-lucide:refresh-cw" />}
            loading={syncing}
            onClick={sync}
            type="primary"
          >
            {t("s3.syncNow")}
          </Button>
        </div>
        {summary && !syncing ? (
          <>
            <dl className="m-0 grid grid-cols-2 gap-2 border-ant-split border-t pt-3 sm:grid-cols-4">
              {stats.map(({ key, value }) => {
                return (
                  <div
                    className="min-w-0 rounded-2 bg-ant-fill-quaternary px-3 py-2"
                    key={key}
                  >
                    <dt className="text-ant-secondary text-xs">
                      {t(`cloudSync.metrics.${key}`)}
                    </dt>
                    <dd className="m-0 mt-1 font-semibold text-lg leading-tight tabular-nums">
                      {value.toLocaleString(i18n.language)}
                    </dd>
                  </div>
                );
              })}
            </dl>
            {summary.pulledFileArchives || summary.pushedFileArchives ? (
              <span className="text-ant-secondary text-xs">
                {t("cloudSync.archives", {
                  downloaded: summary.pulledFileArchives,
                  uploaded: summary.pushedFileArchives,
                })}
              </span>
            ) : null}
            {summary.filesUnavailable > 0 ? (
              <Alert
                showIcon
                title={t("cloudSync.unavailable", {
                  count: summary.filesUnavailable,
                })}
                type="warning"
              />
            ) : null}
          </>
        ) : null}
        {view.lastSyncFailed && view.lastSyncError && !syncing ? (
          <Alert showIcon title={view.lastSyncError} type="error" />
        ) : null}
      </div>

      <section
        className="scroll-mt-5"
        data-preference-setting-id="backup.s3Cloud"
      >
        <div className="mb-2 flex flex-wrap items-baseline justify-between gap-2">
          <h2 className="m-0 font-semibold text-base">
            {t("cloudSync.targets")}
          </h2>
          <span className="text-ant-secondary text-xs">
            {t("cloudSync.targetsHint")}
          </span>
        </div>
        <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
          {PROVIDERS.map((provider) => {
            const isS3 = provider === "s3";
            const ready = isS3 ? view.s3Ready : view.webdavReady;
            const current = provider === view.provider;
            const title = t(isS3 ? "s3.providerS3" : "s3.providerWebdav");
            const url = isS3 ? view.endpoint : view.webdavUrl;
            const account = isS3 ? view.bucket : view.webdavUsername;
            const edit = () => {
              setEditor({ open: true, provider });
            };
            const activate = () => {
              void persist({ action: "selectProvider", provider });
            };
            return (
              <article
                aria-label={title}
                className={cn(
                  "flex min-w-0 flex-col gap-3 rounded-2.5 border bg-ant-container p-3",
                  {
                    "border-ant-border-secondary": !current || !ready,
                    "border-ant-primary": current && ready,
                  },
                )}
                key={provider}
              >
                <div className="flex flex-wrap items-center gap-2">
                  <span className="flex size-8 items-center justify-center rounded-2 bg-ant-fill-quaternary text-ant-primary">
                    <i
                      aria-hidden="true"
                      className={isS3 ? "i-lucide:database" : "i-lucide:folder"}
                    />
                  </span>
                  <h3 className="m-0 font-semibold text-sm">{title}</h3>
                  <Tag
                    className="ml-auto"
                    color={current && ready ? "processing" : void 0}
                  >
                    {t(
                      ready
                        ? current
                          ? "cloudSync.current"
                          : "cloudSync.saved"
                        : "cloudSync.unconfigured",
                    )}
                  </Tag>
                </div>
                <div className="flex min-h-10 flex-1 flex-col gap-0.5 text-ant-secondary text-xs">
                  {url ? (
                    <code className="break-all">{url}</code>
                  ) : (
                    <span>{t("cloudSync.noConnection")}</span>
                  )}
                  {account ? (
                    <span className="break-all">
                      {t(isS3 ? "s3.bucket" : "s3.webdavUsername")} {account}
                    </span>
                  ) : null}
                </div>
                <div className="flex flex-wrap items-center justify-between gap-1 border-ant-split border-t pt-2">
                  <SyncConfigFileActions
                    canExport={ready}
                    defaultRestoreCloudSettings={!ready}
                    disabled={locked}
                    kind={provider}
                    onImported={load}
                    title={title}
                  />
                  <div className="ml-auto flex flex-wrap justify-end gap-1">
                    <Button
                      disabled={locked}
                      onClick={edit}
                      size="small"
                      type="link"
                    >
                      {t("cloudSync.editTitle", { provider: title })}
                    </Button>
                    {!current && ready ? (
                      <Button disabled={locked} onClick={activate} size="small">
                        {t("cloudSync.activate")}
                      </Button>
                    ) : null}
                  </div>
                </div>
              </article>
            );
          })}
        </div>
      </section>

      <SyncScopePanel
        categoryPicker={
          scope.range === "categories"
            ? {
                disabled: locked,
                onChange: changeCategories,
                selected: scope.categories,
              }
            : void 0
        }
        footer={
          <p className="m-0 mt-3 flex items-start gap-2 text-ant-secondary text-xs">
            <i
              aria-hidden="true"
              className="i-lucide:list-filter mt-0.5 shrink-0"
            />
            {t(
              scope.favoritesOnly
                ? "cloudSync.summaryFavorites"
                : "cloudSync.summary",
              { scope: scopeLabel },
            )}
          </p>
        }
        hint={t("cloudSync.scopeHint", {
          provider: t(
            view.provider === "s3" ? "s3.providerS3" : "s3.providerWebdav",
          ),
        })}
        rangeControl={
          <Segmented
            aria-label={t("syncScope.range")}
            className="max-w-full"
            disabled={locked}
            onChange={selectRange}
            options={rangeOptions}
            value={scope.range}
          />
        }
        settingId="cloudSync.scope"
      >
        <SyncScopeRow
          action={
            <Switch
              aria-label={t("cloudSync.favorites")}
              checked={scope.favoritesOnly}
              disabled={locked}
              onChange={toggleFavorites}
            />
          }
          hint={t("cloudSync.favoritesHint")}
          title={t("cloudSync.favorites")}
        />
        {includesFiles ? (
          <SyncScopeRow
            action={
              <Switch
                aria-label={t("cloudSync.fileContents")}
                checked={scope.fileContents}
                disabled={locked}
                onChange={toggleFileContents}
              />
            }
            hint={t(
              scope.fileContents
                ? "cloudSync.fileContentsOn"
                : "cloudSync.fileContentsOff",
            )}
            title={t("cloudSync.fileContents")}
          />
        ) : null}
      </SyncScopePanel>

      <section
        className="scroll-mt-5"
        data-preference-setting-id="cloudSync.tasks"
        id="cloudSync.tasks"
      >
        <h2 className="m-0 mb-2 font-semibold text-base">
          {t("cloudTasks.title")}
        </h2>
        <div className="divide-y divide-ant-split rounded-2.5 border border-ant-border-secondary bg-ant-container">
          <SyncScopeRow
            action={
              <Button
                disabled={!view.configured || locked}
                onClick={openSnapshots}
                size="small"
              >
                {t("cloudTasks.manageSnapshots")}
              </Button>
            }
            hint={lastBackup}
            title={t("s3.snapshots")}
          />
          <SyncScopeRow
            action={
              <Button
                disabled={!view.configured || locked || !automation}
                onClick={openSchedule}
                size="small"
              >
                {t("cloudTasks.editSchedule")}
              </Button>
            }
            hint={
              [nextSync, nextBackup].filter(Boolean).join(" · ") ||
              t("cloudTasks.schedule.manual")
            }
            title={t("cloudTasks.schedules")}
          />
          <SyncScopeRow
            action={
              <CloudPreferenceActions
                disabled={!view.configured || locked}
                key={view.provider}
                provider={view.provider}
                target={target}
              />
            }
            hint={t("cloudTasks.preferencesHint")}
            title={t("cloudTasks.preferences")}
          />
        </div>
      </section>

      {schedule && automation ? (
        <CloudAutomationModal
          afterClose={clearSchedule}
          initial={automation}
          onCancel={closeSchedule}
          onSave={saveAutomation}
          open={schedule === "open"}
          target={target}
        />
      ) : null}
      {snapshots ? (
        <S3BackupModal
          afterClose={clearSnapshots}
          onCancel={closeSnapshots}
          open={snapshots === "open"}
          snapshotsOnly
        />
      ) : null}

      {editor ? (
        <CloudConnectionModal
          afterClose={clearEditor}
          onCancel={closeEditor}
          onSaved={setView}
          open={editor.open}
          provider={editor.provider}
          view={view}
        />
      ) : null}
    </div>
  );
};

export default CloudSyncSettings;
