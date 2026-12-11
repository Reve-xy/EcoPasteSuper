import { useMount } from "ahooks";
import { Button, Modal, Spin } from "antd";
import type { FC } from "react";
import { useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { useSnapshot } from "valtio";
import {
  type ClipboardStatistics,
  clearClipboardStatistics,
  getClipboardStatistics,
  type StatsTimeRange,
} from "@/commands";
import AppIcon from "@/components/AppIcon";
import ScrollArea from "@/components/ScrollArea";
import { settingsState } from "@/stores/settings";
import { reloadSourceApps, sourceAppsState } from "@/stores/sourceApps";
import { cn } from "@/utils/cn";
import { getMessageApi, getModalApi } from "@/utils/feedback";
import UsageTrendChart from "./UsageTrendChart";

interface UsageStatsModalProps {
  afterClose: () => void;
  onCancel: () => void;
  open: boolean;
}

type StatsRangeKey = "thisWeek" | "thisMonth" | "last7Days" | "last30Days";

const RANGE_PAYLOAD: Record<StatsRangeKey, StatsTimeRange> = {
  last7Days: { days: 7, type: "lastDays" },
  last30Days: { days: 30, type: "lastDays" },
  thisMonth: { type: "thisMonth" },
  thisWeek: { type: "thisWeek" },
};

/**
 * 展示当前存量、每日采集趋势、来源分布与常用内容。
 */
const UsageStatsModal: FC<UsageStatsModalProps> = (props) => {
  const { afterClose, open, onCancel } = props;
  const { t } = useTranslation(["preferences", "common"]);
  const { apps: sourceApps } = useSnapshot(sourceAppsState);
  const { clipboard: clipboardSettings } = useSnapshot(settingsState);

  const [loading, setLoading] = useState(false);
  const [stats, setStats] = useState<ClipboardStatistics | null>(null);
  const [rangeKey, setRangeKey] = useState<StatsRangeKey>("last7Days");
  const requestSeqRef = useRef(0);

  const loadStats = async (range: StatsTimeRange) => {
    const seq = requestSeqRef.current + 1;
    requestSeqRef.current = seq;
    setLoading(true);

    try {
      const result = await getClipboardStatistics(range);
      if (seq !== requestSeqRef.current) return;
      setStats(result);
    } finally {
      if (seq === requestSeqRef.current) {
        setLoading(false);
      }
    }
  };

  useMount(() => {
    if (open) {
      void reloadSourceApps();
      void loadStats(RANGE_PAYLOAD[rangeKey]);
    }
  });

  const handleRangeChange = (value: StatsRangeKey) => {
    setRangeKey(value);
    void loadStats(RANGE_PAYLOAD[value]);
  };

  const handleRefresh = () => {
    void loadStats(RANGE_PAYLOAD[rangeKey]);
  };

  const handleClear = () => {
    getModalApi().confirm({
      cancelText: t("common:actions.cancel"),
      centered: true,
      content: t("usageStats.clearConfirm", { ns: "preferences" }),
      okButtonProps: { danger: true },
      okText: t("common:actions.confirm"),
      onOk: async () => {
        await clearClipboardStatistics();
        getMessageApi().success(t("usageStats.cleared", { ns: "preferences" }));
        await loadStats(RANGE_PAYLOAD[rangeKey]);
      },
      title: t("usageStats.clearTitle", { ns: "preferences" }),
    });
  };

  const sourceTotal = (stats?.sources ?? []).reduce((sum, row) => {
    return sum + row.captureEvent;
  }, 0);

  /** 窗口内首个「起点之后」的部分数据日：提示当天数据可能不完整。 */
  const categoryStartPoint = stats?.categorySeries.find((point) => {
    return point.coverage === "partial";
  });

  return (
    <Modal
      afterClose={afterClose}
      cancelText={t("common:actions.close")}
      footer={null}
      onCancel={onCancel}
      open={open}
      title={t("usageStats.title", { ns: "preferences" })}
      width={620}
    >
      {/* 内容比偏好窗口高（趋势图 + 来源列表），限制高度在弹窗内滚动，标题和关闭按钮始终可见 */}
      <ScrollArea
        className="max-h-[calc(100vh-9.5rem)]"
        contentClassName="pr-2"
      >
        <div className="flex flex-col gap-4">
          <fieldset
            aria-label={t("usageStats.rangeLabel", { ns: "preferences" })}
            className="m-0 flex w-fit max-w-full gap-0.5 overflow-x-auto rounded-full border-0 bg-ant-fill-tertiary p-0.5"
          >
            {(Object.keys(RANGE_PAYLOAD) as StatsRangeKey[]).map((key) => {
              const active = key === rangeKey;

              return (
                <button
                  aria-pressed={active}
                  className={cn(
                    "shrink-0 cursor-pointer rounded-full border-0 bg-transparent px-2.5 py-1 text-xs transition-colors focus-visible:outline focus-visible:outline-ant-primary",
                    {
                      "bg-ant-container font-medium text-ant-text shadow-sm":
                        active,
                      "text-ant-secondary hover:text-ant-text": !active,
                    },
                  )}
                  key={key}
                  onClick={() => {
                    handleRangeChange(key);
                  }}
                  type="button"
                >
                  {t(`usageStats.range.${key}`, { ns: "preferences" })}
                </button>
              );
            })}
          </fieldset>

          {stats?.sinceDate ? (
            <span className="text-ant-quaternary text-xs">
              {t("usageStats.since", {
                date: stats.sinceDate,
                ns: "preferences",
              })}
            </span>
          ) : null}

          {stats === null && loading ? (
            <div className="flex h-40 items-center justify-center">
              <Spin />
            </div>
          ) : stats && stats.series.length > 0 ? (
            <div
              className={cn("flex flex-col gap-4 transition-opacity", {
                "pointer-events-none opacity-50": loading,
              })}
            >
              <div className="grid grid-cols-3 gap-2">
                <OverviewCell
                  label={t("usageStats.totalItems", { ns: "preferences" })}
                  value={String(stats.totalItems)}
                />
                <OverviewCell
                  label={t("usageStats.favoriteItems", { ns: "preferences" })}
                  value={String(stats.favoriteItems)}
                />
                <OverviewCell
                  label={t("usageStats.imageItems", { ns: "preferences" })}
                  value={String(stats.imageItems)}
                />
              </div>

              <section className="flex flex-col gap-3 rounded-2 border border-ant-border-secondary bg-ant-container px-3 py-3">
                <SectionTitle
                  hint={t("usageStats.trendHint", { ns: "preferences" })}
                  title={t("usageStats.trend", { ns: "preferences" })}
                />

                <div className="flex flex-col gap-0.5">
                  {!clipboardSettings.stats.enabled ? (
                    <span className="text-ant-secondary text-xs">
                      {t("usageStats.statsDisabled", { ns: "preferences" })}
                    </span>
                  ) : null}
                  {stats.categorySince === null ? (
                    <span className="text-ant-quaternary text-xs">
                      {t("usageStats.noCategoryData", { ns: "preferences" })}
                    </span>
                  ) : categoryStartPoint ? (
                    <span className="text-ant-quaternary text-xs">
                      {t("usageStats.categoryStart", {
                        date: categoryStartPoint.date,
                        ns: "preferences",
                      })}
                    </span>
                  ) : null}
                  {stats.categoryIncomplete ? (
                    <span className="text-ant-warning text-xs">
                      {t("usageStats.incomplete", { ns: "preferences" })}
                    </span>
                  ) : null}
                </div>

                <UsageTrendChart
                  categorySeries={stats.categorySeries}
                  metricLabel={t("usageStats.metric.capture", {
                    ns: "preferences",
                  })}
                  series={stats.series}
                />
              </section>

              <section className="flex flex-col gap-3 rounded-2 border border-ant-border-secondary bg-ant-container px-3 py-3">
                <SectionTitle
                  title={t("usageStats.sources", { ns: "preferences" })}
                />
                {stats.sources.length === 0 ? (
                  <span className="text-ant-quaternary text-xs">
                    {t("usageStats.noSources", { ns: "preferences" })}
                  </span>
                ) : (
                  <div className="flex flex-col gap-3">
                    {stats.sources.map((row) => {
                      const percent =
                        (row.captureEvent / Math.max(1, sourceTotal)) * 100;
                      const sourceApp = sourceApps.find((source) => {
                        return source.id === row.sourceAppId;
                      });

                      return (
                        <div
                          className="flex flex-col gap-1.5 rounded-1 px-1.5 py-1 transition-colors hover:bg-ant-fill-quaternary"
                          key={row.sourceAppId ?? "unknown"}
                        >
                          <div className="flex items-center justify-between gap-3 text-xs">
                            <span className="flex min-w-0 items-center gap-1.5">
                              <AppIcon src={sourceApp?.iconPath} />
                              <span className="truncate">
                                {row.appName ??
                                  t("usageStats.unknownSource", {
                                    ns: "preferences",
                                  })}
                              </span>
                            </span>
                            <span className="shrink-0 font-mono text-ant-secondary">
                              {row.captureEvent}
                            </span>
                          </div>
                          <div className="h-1.5 overflow-hidden rounded-full bg-ant-fill-tertiary">
                            <div
                              className="h-full rounded-full bg-ant-primary"
                              style={{ width: `${percent}%` }}
                            />
                          </div>
                        </div>
                      );
                    })}
                  </div>
                )}
              </section>

              <section className="flex flex-col gap-2 rounded-2 border border-ant-border-secondary bg-ant-container px-3 py-3">
                <SectionTitle
                  title={t("usageStats.topUsed", { ns: "preferences" })}
                />
                {stats.topUsed.length === 0 ? (
                  <span className="text-ant-quaternary text-xs">
                    {t("usageStats.noTopUsed", { ns: "preferences" })}
                  </span>
                ) : (
                  <div className="flex max-h-44 flex-col divide-y divide-ant-split overflow-y-auto">
                    {stats.topUsed.map((row, index) => {
                      return (
                        <div
                          className="flex items-center gap-2 py-2 text-xs"
                          key={row.id}
                        >
                          <span className="flex size-5 shrink-0 items-center justify-center rounded-full bg-ant-fill-quaternary text-ant-secondary tabular-nums">
                            {index + 1}
                          </span>
                          <span className="min-w-0 flex-1 truncate">
                            {row.summary ??
                              t("usageStats.noPreview", { ns: "preferences" })}
                          </span>
                          {row.isSensitive ? (
                            <i
                              aria-hidden
                              className="i-lucide:lock shrink-0 text-ant-secondary"
                            />
                          ) : null}
                          <span className="w-10 shrink-0 text-right font-mono text-ant-secondary">
                            ×{row.useCount}
                          </span>
                        </div>
                      );
                    })}
                  </div>
                )}
              </section>
            </div>
          ) : (
            <div className="flex min-h-40 flex-col items-center justify-center gap-2 rounded-2 border border-ant-border-secondary bg-ant-fill-quaternary px-4 py-6 text-center">
              <span className="flex size-10 items-center justify-center rounded-full bg-ant-container text-ant-secondary">
                <i
                  aria-hidden
                  className="i-lucide:chart-no-axes-column-increasing text-xl"
                />
              </span>
              <span className="font-medium text-sm">
                {t("usageStats.empty", { ns: "preferences" })}
              </span>
            </div>
          )}

          <div className="flex items-center justify-between border-ant-split border-t pt-3">
            <span className="text-ant-quaternary text-xs">
              {t("usageStats.localOnly", { ns: "preferences" })}
            </span>
            <div className="flex gap-2">
              <Button loading={loading} onClick={handleRefresh} size="small">
                {t("usageStats.refresh", { ns: "preferences" })}
              </Button>
              <Button danger onClick={handleClear} size="small">
                {t("usageStats.clear", { ns: "preferences" })}
              </Button>
            </div>
          </div>
        </div>
      </ScrollArea>
    </Modal>
  );
};

const OverviewCell: FC<{ label: string; value: string }> = (props) => {
  const { label, value } = props;

  return (
    <div className="flex flex-col gap-0.5 rounded-1 bg-ant-fill-quaternary px-3 py-2">
      <span className="text-ant-secondary text-xs">{label}</span>
      <span className="font-medium">{value}</span>
    </div>
  );
};

const SectionTitle: FC<{ hint?: string; title: string }> = (props) => {
  const { hint, title } = props;

  return (
    <div className="flex items-baseline gap-2 pt-1">
      <span className="text-ant-text text-xs">{title}</span>
      {hint ? (
        <span className="text-ant-quaternary text-xs">{hint}</span>
      ) : null}
    </div>
  );
};

export default UsageStatsModal;
