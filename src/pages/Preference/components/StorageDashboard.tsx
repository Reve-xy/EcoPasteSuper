import { useMount, useUnmount } from "ahooks";
import {
  Alert,
  Button,
  Input,
  Modal,
  Segmented,
  Select,
  Spin,
  Table,
} from "antd";
import type { ColumnsType } from "antd/es/table";
import type { ChangeEvent, FC, Key } from "react";
import { useId, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  type CleanupPreview,
  deleteClipboardItemsByTypes,
  getStorageTypeStats,
  previewClipboardCleanupByTypes,
  type StatsTimeRange,
  type StorageTypeStat,
  type TypeCleanupFilter,
} from "@/commands";
import {
  isCaptureKind,
  resolveCaptureKindIcon,
} from "@/constants/captureKinds";
import { CLIPBOARD_TYPE_VISUALS } from "@/constants/clipboardTypeVisuals";
import { cn } from "@/utils/cn";
import { getMessageApi } from "@/utils/feedback";
import { formatBytes } from "../utils/storageUsage";

interface StorageDashboardProps {
  /** 清理完成后通知外层刷新存储占用（侧栏）。 */
  onCleaned?: () => void;
}

type StatsScope = "all" | "favorite";
type StatsRangeKey =
  | "all"
  | "today"
  | "thisWeek"
  | "thisMonth"
  | "last7Days"
  | "last30Days"
  | "custom";

/** 与 Rust `STATS_CUSTOM_MAX_DAYS` 一致的自定义跨度上限（天）。 */
const CUSTOM_MAX_DAYS = 3660;
const DAY_MS = 86_400_000;

/**
 * 横轴一列只有几十像素，放不下的类型名改用短标签（完整名称在悬停提示里）。
 * 键为类型 key，值为 preferences 命名空间下的文案 key。
 */
const CHART_SHORT_LABEL_KEYS: Record<string, string> = {
  markdown: "storageStats.markdownShort",
};

interface DashboardRow {
  key: string;
  label: string;
  icon: string;
  count: number;
  totalSize: number;
}

type StatsResult =
  | { status: "idle" | "loading" | "error" }
  | {
      status: "ready";
      scope: StatsScope;
      range: StatsTimeRange;
      rows: StorageTypeStat[];
    };

/**
 * 统计和清理预览使用同一份筛选条件。只有当前查询成功后才允许选择类型，
 * 清理执行只使用后端冻结候选时返回的会话标识。
 */
const StorageDashboard: FC<StorageDashboardProps> = (props) => {
  const { onCleaned } = props;
  const { i18n, t } = useTranslation(["preferences", "clipboard", "common"]);
  const dashboardId = useId();

  const [stats, setStats] = useState<StatsResult>({ status: "loading" });
  const [scope, setScope] = useState<StatsScope>("all");
  const [rangeKey, setRangeKey] = useState<StatsRangeKey>("all");
  const [customStart, setCustomStart] = useState("");
  const [customEnd, setCustomEnd] = useState("");
  const [selectedKeys, setSelectedKeys] = useState<string[]>([]);
  const [cleaning, setCleaning] = useState(false);
  const [previewing, setPreviewing] = useState(false);
  const [confirmPreview, setConfirmPreview] = useState<CleanupPreview | null>(
    null,
  );
  const requestSeqRef = useRef(0);

  const customError = customErrorMessage(rangeKey, customStart, customEnd);
  const busy = cleaning || previewing;

  /** 每次筛选先废弃上一查询结果和选择，包括暂未填完的自定义范围。 */
  const loadStats = async (
    nextScope: StatsScope,
    nextRange: StatsTimeRange | null,
  ) => {
    const seq = ++requestSeqRef.current;
    setSelectedKeys([]);
    setConfirmPreview(null);
    setStats({ status: nextRange ? "loading" : "idle" });

    if (!nextRange) return;

    try {
      const rows = await getStorageTypeStats(
        nextScope === "favorite",
        nextRange,
      );

      if (seq !== requestSeqRef.current) return;

      setStats({ range: nextRange, rows, scope: nextScope, status: "ready" });
    } catch {
      if (seq === requestSeqRef.current) {
        setStats({ status: "error" });
      }
    }
  };

  const handleScopeChange = (value: StatsScope) => {
    setScope(value);
    void loadStats(value, buildRange(rangeKey, customStart, customEnd));
  };

  const handleRangeChange = (value: StatsRangeKey) => {
    setRangeKey(value);
    void loadStats(scope, buildRange(value, customStart, customEnd));
  };

  const handleCustomStartChange = (event: ChangeEvent<HTMLInputElement>) => {
    const start = event.target.value;
    setCustomStart(start);
    void loadStats(scope, buildRange(rangeKey, start, customEnd));
  };

  const handleCustomEndChange = (event: ChangeEvent<HTMLInputElement>) => {
    const end = event.target.value;
    setCustomEnd(end);
    void loadStats(scope, buildRange(rangeKey, customStart, end));
  };

  const retryStats = async () => {
    await loadStats(scope, buildRange(rangeKey, customStart, customEnd));
  };

  const handleSelectionChange = (keys: Key[]) => {
    setSelectedKeys(keys.map(String));
  };

  const closeCleanupPreview = () => {
    if (!cleaning) setConfirmPreview(null);
  };

  useMount(() => {
    void loadStats("all", { type: "all" });
  });

  useUnmount(() => {
    requestSeqRef.current += 1;
  });

  const rows = useMemo<DashboardRow[]>(() => {
    if (stats.status !== "ready") return [];

    const categories = new Map<string, DashboardRow>();
    for (const row of stats.rows) {
      const key = row.subKind ?? row.kind;
      const existing = categories.get(key);
      categories.set(key, {
        count: (existing?.count ?? 0) + row.count,
        icon: resolveCaptureKindIcon(isCaptureKind(key) ? key : row.kind),
        key,
        label: t(`types.${key}`, { ns: "clipboard" }),
        totalSize: (existing?.totalSize ?? 0) + row.totalSize,
      });
    }

    return Array.from(categories.values());
  }, [stats, t]);

  const totalCount = rows.reduce((sum, row) => {
    return sum + row.count;
  }, 0);
  const totalSize = rows.reduce((sum, row) => {
    return sum + row.totalSize;
  }, 0);
  const chartRows = CLIPBOARD_TYPE_VISUALS.map((visual) => {
    const row = rows.find((item) => {
      return item.key === visual.key;
    });
    const label = row?.label ?? t(`types.${visual.key}`, { ns: "clipboard" });
    const shortLabelKey = CHART_SHORT_LABEL_KEYS[visual.key];

    return {
      ...visual,
      count: row?.count ?? 0,
      label,
      shortLabel: shortLabelKey
        ? t(shortLabelKey, { ns: "preferences" })
        : label,
      totalSize: row?.totalSize ?? 0,
    };
  });
  const maxChartSize = Math.max(
    1,
    ...chartRows.map((row) => {
      return row.totalSize;
    }),
  );

  const columns: ColumnsType<DashboardRow> = [
    {
      dataIndex: "label",
      key: "type",
      render: (_, row) => {
        return renderTypeLabel(row);
      },
      showSorterTooltip: false,
      sortDirections: ["ascend", "descend", "ascend"],
      sorter: (a, b) => {
        return a.label.localeCompare(b.label, i18n.language);
      },
      title: t("storageStats.typeColumn", { ns: "preferences" }),
    },
    {
      align: "right",
      className: "pr-6!",
      dataIndex: "count",
      key: "count",
      showSorterTooltip: false,
      sortDirections: ["descend", "ascend", "descend"],
      sorter: (a, b) => {
        return a.count - b.count;
      },
      title: t("storageStats.countColumn", { ns: "preferences" }),
    },
    {
      align: "right",
      className: "pr-6!",
      dataIndex: "totalSize",
      key: "size",
      render: (value: number) => {
        return <span className="font-mono">{formatBytes(value)}</span>;
      },
      showSorterTooltip: false,
      sortDirections: ["descend", "ascend", "descend"],
      sorter: (a, b) => {
        return a.totalSize - b.totalSize;
      },
      title: t("storageStats.sizeColumn", { ns: "preferences" }),
    },
  ];

  /**
   * 清理入口：按当前条件创建预览会话（候选集合后端冻结），再弹独立确认框；
   * 取消 / 关闭 / Esc 均不执行删除。
   */
  const handleClean = async () => {
    if (busy || stats.status !== "ready" || selectedKeys.length === 0) return;

    const seq = requestSeqRef.current;
    setPreviewing(true);

    try {
      const preview = await previewClipboardCleanupByTypes(
        buildFilter(selectedKeys, stats.range, stats.scope === "favorite"),
      );

      if (seq === requestSeqRef.current) setConfirmPreview(preview);
    } catch {
      // 预览失败由命令层提示，可以再次请求。
    } finally {
      setPreviewing(false);
    }
  };

  /** 确认执行清理：只凭预览会话标识；完成后重拉统计。 */
  const handleConfirmClean = async () => {
    if (busy || stats.status !== "ready" || !confirmPreview?.removableCount)
      return;

    const seq = requestSeqRef.current;
    setCleaning(true);

    try {
      const result = await deleteClipboardItemsByTypes(
        confirmPreview.sessionId,
      );
      if (seq !== requestSeqRef.current) return;

      getMessageApi().success(
        t("storageStats.cleaned", {
          count: result.succeededCount,
          ns: "preferences",
        }),
      );
      await loadStats(stats.scope, stats.range);
      onCleaned?.();
    } catch {
      // 会话过期 / 需重新预览等错误由命令包装层 toast；关闭确认框重新预览。
      setConfirmPreview(null);
    } finally {
      setCleaning(false);
    }
  };

  const rangeOptions: { label: string; value: StatsRangeKey }[] = [
    { label: t("storageStats.rangeAll", { ns: "preferences" }), value: "all" },
    { label: t("storageStats.today", { ns: "preferences" }), value: "today" },
    { label: t("storageStats.week", { ns: "preferences" }), value: "thisWeek" },
    {
      label: t("storageStats.month", { ns: "preferences" }),
      value: "thisMonth",
    },
    {
      label: t("storageStats.last7Days", { ns: "preferences" }),
      value: "last7Days",
    },
    {
      label: t("storageStats.last30Days", { ns: "preferences" }),
      value: "last30Days",
    },
    {
      label: t("storageStats.custom", { ns: "preferences" }),
      value: "custom",
    },
  ];

  return (
    <section
      aria-labelledby={dashboardId}
      className="flex flex-col gap-3 px-4 py-3"
    >
      <header className="flex flex-wrap items-center justify-between gap-2">
        <h3 className="m-0 font-semibold text-base" id={dashboardId}>
          {t("storageStats.title")}
        </h3>

        <div className="flex flex-wrap items-center gap-2">
          <Button
            aria-label={t("storageStats.refresh")}
            disabled={busy || !buildRange(rangeKey, customStart, customEnd)}
            icon={<i aria-hidden className="i-lucide:refresh-cw" />}
            loading={stats.status === "loading"}
            onClick={retryStats}
            size="small"
          >
            {t("storageStats.refresh")}
          </Button>
          <Segmented
            aria-label={t("storageStats.scope")}
            disabled={busy}
            onChange={handleScopeChange}
            options={[
              { label: t("storageStats.all"), value: "all" },
              { label: t("storageStats.favorite"), value: "favorite" },
            ]}
            value={scope}
          />
          {/* 时间范围与左侧「全部 / 仅收藏」并排，默认值同样叫「全部」；用日历图标点明这是时间范围。 */}
          <Select
            aria-label={t("storageStats.timeRange")}
            className="min-w-32"
            disabled={busy}
            onChange={handleRangeChange}
            options={rangeOptions}
            popupMatchSelectWidth={false}
            prefix={
              <i
                aria-hidden="true"
                className="i-lucide:calendar text-ant-secondary"
              />
            }
            value={rangeKey}
          />
        </div>
      </header>

      {rangeKey === "custom" ? (
        <div className="flex flex-col gap-1">
          <div className="flex flex-wrap items-center gap-2">
            <label
              className="flex flex-wrap items-center gap-2 text-ant-secondary text-xs"
              htmlFor={`${dashboardId}-start`}
            >
              {t("storageStats.customStart")}
              <Input
                className="w-auto"
                disabled={busy}
                id={`${dashboardId}-start`}
                max={customEnd || void 0}
                onChange={handleCustomStartChange}
                size="small"
                type="date"
                value={customStart}
              />
            </label>
            <label
              className="flex flex-wrap items-center gap-2 text-ant-secondary text-xs"
              htmlFor={`${dashboardId}-end`}
            >
              {t("storageStats.customEnd")}
              <Input
                className="w-auto"
                disabled={busy}
                id={`${dashboardId}-end`}
                min={customStart || void 0}
                onChange={handleCustomEndChange}
                size="small"
                type="date"
                value={customEnd}
              />
            </label>
          </div>
          {customError ? (
            <span className="text-ant-error text-xs">
              {t(`storageStats.custom${customError}`)}
            </span>
          ) : null}
        </div>
      ) : null}

      {stats.status === "loading" ? (
        <div
          aria-busy="true"
          className="flex min-h-28 items-center justify-center"
        >
          <Spin />
        </div>
      ) : null}

      {stats.status === "error" ? (
        <Alert
          action={
            <Button onClick={retryStats} size="small">
              {t("common:actions.retry")}
            </Button>
          }
          showIcon
          title={t("storageStats.loadFailed")}
          type="error"
        />
      ) : null}

      {stats.status === "ready" ? (
        <>
          <div className="flex min-w-0 flex-col gap-3 md:flex-row md:items-stretch">
            <dl className="m-0 grid grid-cols-2 divide-x divide-ant-split rounded-2 border border-ant-border-secondary bg-ant-fill-quaternary md:w-32 md:shrink-0 md:grid-cols-1 md:divide-x-0 md:divide-y">
              <div className="min-w-0 px-3 py-2.5">
                <dt className="text-ant-secondary text-xs">
                  {t("storageStats.occupiedSpace")}
                </dt>
                <dd className="m-0 mt-0.5 font-semibold text-lg tabular-nums">
                  {formatBytes(totalSize)}
                </dd>
              </div>
              <div className="min-w-0 px-3 py-2.5">
                <dt className="text-ant-secondary text-xs">
                  {t("storageStats.recordsCount")}
                </dt>
                <dd className="m-0 mt-0.5 font-semibold text-lg tabular-nums">
                  {totalCount.toLocaleString(i18n.language)}
                </dd>
              </div>
            </dl>

            <div className="min-w-0 flex-1">
              <div className="flex flex-wrap items-baseline gap-x-2 gap-y-1">
                <h4 className="m-0 font-medium text-sm">
                  {t("storageStats.typeDistribution")}
                </h4>
                <span className="text-ant-secondary text-xs">
                  {t("storageStats.chartHint")}
                </span>
              </div>
              <div className="overflow-x-auto">
                <ul
                  aria-label={t("storageStats.typeDistribution")}
                  className="m-0 flex h-40 min-w-80 list-none items-end gap-1 p-0"
                >
                  {chartRows.map((row) => {
                    const details = `${t("storageStats.countColumn")}: ${row.count}\n${t("storageStats.sizeColumn")}: ${formatBytes(row.totalSize)}`;
                    const height = Math.max(
                      3,
                      Math.sqrt(row.totalSize / maxChartSize) * 100,
                    );

                    return (
                      <li
                        className="flex h-full min-w-0 flex-1 flex-col items-center justify-end"
                        key={row.key}
                        title={`${row.label}\n${details}`}
                      >
                        <div className="flex h-28 w-full items-end">
                          <div
                            aria-label={`${row.label}, ${details.replace("\n", ", ")}`}
                            className={cn(
                              "w-full rounded-t bg-current transition-all",
                              row.color,
                              { "opacity-20": row.totalSize === 0 },
                            )}
                            role="img"
                            style={{ height: `${height}%` }}
                            title={`${row.label}\n${details}`}
                          />
                        </div>
                        <div className="mt-2 flex w-full min-w-0 flex-col items-center gap-1">
                          <i
                            aria-hidden
                            className={cn("text-xs", row.icon, row.color)}
                          />
                          <span className="w-full truncate text-center text-ant-secondary text-xs">
                            {row.shortLabel}
                          </span>
                        </div>
                      </li>
                    );
                  })}
                </ul>
              </div>
            </div>
          </div>

          <Table
            columns={columns}
            dataSource={rows}
            locale={{ emptyText: t("storageStats.empty") }}
            pagination={false}
            rowKey="key"
            rowSelection={{
              getCheckboxProps: () => {
                return { disabled: busy };
              },
              onChange: handleSelectionChange,
              selectedRowKeys: selectedKeys,
            }}
            showSorterTooltip={false}
            size="small"
          />
        </>
      ) : null}

      <div className="flex flex-wrap items-center justify-between gap-2 border-ant-split border-t pt-3">
        <div className="min-w-0 flex-1">
          <div className="font-medium text-sm">
            {t("storageStats.cleanByTypeTitle")}
          </div>
          <div className="text-ant-secondary text-xs">
            {t("storageStats.cleanHint")}
          </div>
        </div>
        <Button
          danger
          disabled={
            busy || stats.status !== "ready" || selectedKeys.length === 0
          }
          loading={busy}
          onClick={handleClean}
        >
          {t("storageStats.cleanSelected", { count: selectedKeys.length })}
        </Button>
      </div>

      <Modal
        cancelButtonProps={{ disabled: cleaning }}
        cancelText={t("common:actions.cancel")}
        centered
        closable={!cleaning}
        confirmLoading={cleaning}
        keyboard={!cleaning}
        okButtonProps={{
          danger: true,
          disabled: cleaning || (confirmPreview?.removableCount ?? 0) === 0,
        }}
        okText={t("storageStats.clean", { ns: "preferences" })}
        onCancel={closeCleanupPreview}
        onOk={handleConfirmClean}
        open={confirmPreview !== null}
        title={t("storageStats.confirmTitle", { ns: "preferences" })}
        width={420}
      >
        <div className="flex flex-col gap-2 py-1">
          <p className="m-0 text-ant-secondary text-xs">
            {t("storageStats.confirmSummary", {
              count: selectedKeys.length,
              ns: "preferences",
            })}
          </p>
          <div className="flex flex-col gap-1 rounded-1 bg-ant-fill-quaternary px-3 py-2 text-xs">
            <span>
              {t("storageStats.confirmCount", {
                count: confirmPreview?.removableCount ?? 0,
                ns: "preferences",
              })}
            </span>
            <span>
              {t("storageStats.confirmSize", {
                ns: "preferences",
                size: formatBytes(confirmPreview?.removableSize ?? 0),
              })}
            </span>
            {(confirmPreview?.protectedCount ?? 0) > 0 ? (
              <span className="text-ant-secondary">
                {t("storageStats.confirmProtected", {
                  count: confirmPreview?.protectedCount ?? 0,
                  ns: "preferences",
                })}
              </span>
            ) : null}
          </div>
          <p className="m-0 text-ant-quaternary text-xs">
            {t("storageStats.confirmSizeHint", { ns: "preferences" })}
          </p>
          <p className="m-0 text-ant-quaternary text-xs">
            {t("storageStats.confirmExpiryHint", { ns: "preferences" })}
          </p>
        </div>
      </Modal>
    </section>
  );
};

/** 统计图和明细表使用相同的类型标识。 */
function renderTypeLabel(row: Pick<DashboardRow, "icon" | "label">) {
  return (
    <span className="flex min-w-0 items-center gap-2" title={row.label}>
      <i aria-hidden className={cn("shrink-0 text-ant-secondary", row.icon)} />
      <span className="truncate">{row.label}</span>
    </span>
  );
}

/** 组装与后端预览 / 执行共用的清理条件；收藏与置顶默认保护（N02）。 */
function buildFilter(
  types: string[],
  range: StatsTimeRange,
  favoritesOnly: boolean,
): TypeCleanupFilter {
  return {
    deleteFavorites: false,
    deletePinned: false,
    favoritesOnly,
    range,
    types: types.map((type) => {
      if (type === "text") return "text:plain";
      if (type === "image" || type === "files") return type;
      return `text:${type}`;
    }),
  };
}

/** 由当前筛选条件构造后端时间范围；自定义范围无效时不发起查询。 */
function buildRange(
  key: StatsRangeKey,
  start: string,
  end: string,
): StatsTimeRange | null {
  switch (key) {
    case "all":
      return { type: "all" };
    case "today":
      return { type: "today" };
    case "thisWeek":
      return { type: "thisWeek" };
    case "thisMonth":
      return { type: "thisMonth" };
    case "last7Days":
      return { days: 7, type: "lastDays" };
    case "last30Days":
      return { days: 30, type: "lastDays" };
    case "custom":
      return customErrorMessage(key, start, end)
        ? null
        : { end, start, type: "custom" };
  }
}

/** 校验自定义日期范围，返回错误码或 null。 */
function customErrorMessage(
  rangeKey: StatsRangeKey,
  start: string,
  end: string,
): "Required" | "Order" | "Span" | null {
  if (rangeKey !== "custom") return null;
  if (start === "" || end === "") {
    return "Required";
  }

  const startDate = new Date(start);
  const endDate = new Date(end);
  if (Number.isNaN(startDate.getTime()) || Number.isNaN(endDate.getTime())) {
    return "Required";
  }

  if (endDate < startDate) {
    return "Order";
  }

  const spanDays = (endDate.getTime() - startDate.getTime()) / DAY_MS + 1;
  if (spanDays > CUSTOM_MAX_DAYS) {
    return "Span";
  }

  return null;
}

export default StorageDashboard;
