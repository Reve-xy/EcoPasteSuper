import type { FC } from "react";
import { useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import type { CategoryDailyPoint, DailyMetricPoint } from "@/commands";
import Tooltip from "@/components/Tooltip";
import {
  CLIPBOARD_TYPE_VISUALS,
  type ClipboardTypeVisual,
  resolveTypeVisual,
} from "@/constants/clipboardTypeVisuals";
import { cn } from "@/utils/cn";

/** 图例项的数据点按钮总数上限：超出时只为总采集线渲染交互点。 */
const MAX_POINT_BUTTONS = 150;

/** 单条趋势线的取值来源：总采集线或某个分类。 */
interface TrendLine {
  color: string;
  icon: string;
  key: string;
  label: string;
  /** 每个日期的已记录值；null = 该日无可靠数据，须断线。 */
  values: (number | null)[];
}

interface UsageTrendChartProps {
  categorySeries: CategoryDailyPoint[];
  /** 总采集线的图例名称。 */
  metricLabel: string;
  series: DailyMetricPoint[];
}

/**
 * 多类别采集趋势图：总采集线 + 12 类分类折线，共享日期横轴。
 * 图例可逐条显示 / 隐藏；未知日期断线不画成零；纵轴跟随可见数据。
 */
const UsageTrendChart: FC<UsageTrendChartProps> = (props) => {
  const { categorySeries, metricLabel, series } = props;
  const { t } = useTranslation(["preferences", "clipboard"]);

  const dates = useMemo(() => {
    return series.map((point) => {
      return point.date;
    });
  }, [series]);

  const lines = useMemo<TrendLine[]>(() => {
    const categoryLines: TrendLine[] = CLIPBOARD_TYPE_VISUALS.map(
      (visual: ClipboardTypeVisual) => {
        return buildCategoryLine(visual, categorySeries, (key) => {
          return t(`types.${key}`, { ns: "clipboard" });
        });
      },
    );

    return [
      {
        color: "text-ant-primary",
        icon: "i-lucide:chart-line",
        key: "total",
        label: metricLabel,
        values: series.map((point) => {
          return point.coverage === "unavailable" ? null : point.captureEvent;
        }),
      },
      ...categoryLines,
    ];
  }, [categorySeries, metricLabel, series, t]);

  // 范围 / 数据刷新后恢复默认可见集（总采集 + 范围内有记录的分类）。
  // 渲染期对比数据签名直接复位，避免额外的副作用依赖。
  const [overrides, setOverrides] = useState<Record<string, boolean>>({});
  const dataSignature = `${series.length}:${series[0]?.date ?? ""}:${categorySeries.length}`;
  const [appliedSignature, setAppliedSignature] = useState(dataSignature);
  if (appliedSignature !== dataSignature) {
    setAppliedSignature(dataSignature);
    setOverrides({});
  }

  const isVisible = (line: TrendLine) => {
    const override = overrides[line.key];

    if (typeof override === "boolean") return override;

    if (line.key === "total") return true;

    return line.values.some((value) => {
      return (value ?? 0) > 0;
    });
  };

  const visibleLines = lines.filter(isVisible);

  const toggleLine = (key: string) => {
    const line = lines.find((item) => {
      return item.key === key;
    });
    if (!line) return;

    const next = !isVisible(line);
    setOverrides((prev) => {
      return { ...prev, [key]: next };
    });
  };

  const definedValues = visibleLines.flatMap((line) => {
    return line.values.filter((value): value is number => {
      return value !== null;
    });
  });
  const max = Math.max(1, ...definedValues);
  const step = Math.max(1, Math.ceil(max / 4));
  const axisMax = step * 4;
  const xAt = (index: number) => {
    return dates.length === 1 ? 50 : (index / (dates.length - 1)) * 100;
  };
  const yAt = (value: number) => {
    return 100 - (value / axisMax) * 100;
  };

  // 交互点只覆盖会承载数据的线；长范围下退化为仅总采集线，避免上千按钮。
  const pointLines =
    visibleLines.length * dates.length > MAX_POINT_BUTTONS
      ? visibleLines.filter((line) => {
          return line.key === "total";
        })
      : visibleLines;

  const firstDate = dates[0];
  const lastDate = dates[dates.length - 1];
  const middleDate =
    dates.length > 2 ? dates[Math.floor((dates.length - 1) / 2)] : void 0;

  return (
    <div className="flex flex-col gap-2">
      <div className="flex gap-2">
        <div className="flex h-44 shrink-0 flex-col justify-between py-1 text-right text-ant-secondary text-xs tabular-nums">
          {[4, 3, 2, 1, 0].map((tick) => {
            return <span key={tick}>{(tick * step).toLocaleString()}</span>;
          })}
        </div>

        <div className="min-w-0 flex-1">
          <div className="relative h-44">
            <div className="pointer-events-none absolute inset-x-2 inset-y-2 flex flex-col justify-between">
              {[4, 3, 2, 1, 0].map((tick) => {
                return <div className="border-ant-split border-t" key={tick} />;
              })}
            </div>

            <div className="absolute inset-x-2 inset-y-2">
              <svg
                aria-label={t("usageStats.trend", { ns: "preferences" })}
                className="size-full overflow-visible"
                preserveAspectRatio="none"
                role="img"
                viewBox="0 0 1000 100"
              >
                {visibleLines.map((line) => {
                  return (
                    <TrendPolyline
                      color={line.color}
                      key={line.key}
                      singlePoint={dates.length === 1}
                      values={line.values}
                      xAt={xAt}
                      yAt={yAt}
                    />
                  );
                })}
              </svg>

              {pointLines.map((line) => {
                return line.values.map((value, index) => {
                  if (value === null) return null;

                  const pointLabel = `${dates[index]} · ${line.label} ${value}`;

                  return (
                    <Tooltip
                      key={`${line.key}-${dates[index]}`}
                      title={pointLabel}
                      trigger={["hover", "focus", "click"]}
                    >
                      <button
                        aria-label={pointLabel}
                        className={cn(
                          "absolute size-3 -translate-x-1/2 -translate-y-1/2 rounded-full border-2 bg-ant-container p-0 focus-visible:outline focus-visible:outline-ant-primary",
                          line.color,
                        )}
                        style={{
                          left: `${xAt(index)}%`,
                          top: `${yAt(value)}%`,
                        }}
                        type="button"
                      />
                    </Tooltip>
                  );
                });
              })}
            </div>
          </div>

          <div className="grid grid-cols-3 gap-2 px-2 text-ant-secondary text-xs tabular-nums">
            {dates.length === 1 ? (
              <span className="col-start-2 text-center">{firstDate}</span>
            ) : (
              <>
                <span>{firstDate}</span>
                <span className="text-center">{middleDate}</span>
                <span className="text-right">{lastDate}</span>
              </>
            )}
          </div>
        </div>
      </div>

      <fieldset
        aria-label={t("usageStats.legend", { ns: "preferences" })}
        className="m-0 flex flex-wrap gap-x-3 gap-y-1 border-0 p-0"
      >
        {lines.map((line) => {
          const active = isVisible(line);

          return (
            <button
              aria-pressed={active}
              className={cn(
                "flex cursor-pointer items-center gap-1 border-0 bg-transparent p-0 text-xs focus-visible:outline focus-visible:outline-ant-primary",
                active ? "text-ant-text" : "text-ant-quaternary",
              )}
              key={line.key}
              onClick={() => {
                toggleLine(line.key);
              }}
              type="button"
            >
              <i aria-hidden className={cn("text-xs", line.icon, line.color)} />
              <span
                aria-hidden
                className={cn(
                  "size-2 shrink-0 rounded-full bg-current",
                  line.color,
                )}
              />
              <span className={cn({ "line-through": !active })}>
                {line.label}
              </span>
            </button>
          );
        })}
      </fieldset>
    </div>
  );
};

/** 把分类视觉定义映射为一条趋势线；缺键按 0，counts 为 null 断线。 */
function buildCategoryLine(
  visual: ClipboardTypeVisual,
  categorySeries: CategoryDailyPoint[],
  labelOf: (key: string) => string,
): TrendLine {
  const resolved = resolveTypeVisual(visual.key);

  return {
    color: resolved.color,
    icon: resolved.icon,
    key: visual.key,
    label: labelOf(visual.key),
    values: categorySeries.map((point) => {
      if (point.counts === null) return null;

      return point.counts[visual.key] ?? 0;
    }),
  };
}

/** 单条折线：按可靠数据分段绘制，未知区间断线；孤立点画圆点；悬停加粗。 */
const TrendPolyline: FC<{
  color: string;
  singlePoint: boolean;
  values: (number | null)[];
  xAt: (index: number) => number;
  yAt: (value: number) => number;
}> = (props) => {
  const { color, singlePoint, values, xAt, yAt } = props;

  const segments: number[][] = [];
  let current: number[] = [];
  values.forEach((value, index) => {
    if (value === null) {
      if (current.length > 0) segments.push(current);

      current = [];
      return;
    }

    current.push(xAt(index) * 10, yAt(value));
  });
  if (current.length > 0) segments.push(current);

  return (
    <g className="group">
      {segments.map((segment) => {
        const points = segment.join(" ");

        if (segment.length === 2) {
          return (
            <circle
              className={color}
              cx={segment[0]}
              cy={segment[1]}
              fill="currentColor"
              key={points}
              r={singlePoint ? 6 : 4}
            />
          );
        }

        return (
          <g key={points}>
            <polyline
              className={cn(color, "group-hover:[stroke-width:4]")}
              fill="none"
              points={points}
              stroke="currentColor"
              strokeLinecap="round"
              strokeLinejoin="round"
              strokeWidth={2.5}
              vectorEffect="non-scaling-stroke"
            />
            {/* 透明加粗命中区：让 2.5px 折线可被鼠标悬停。 */}
            <polyline
              className="trend-hit cursor-pointer stroke-transparent"
              fill="none"
              pointerEvents="stroke"
              points={points}
              stroke="transparent"
              strokeWidth={14}
            />
          </g>
        );
      })}
    </g>
  );
};

export default UsageTrendChart;
