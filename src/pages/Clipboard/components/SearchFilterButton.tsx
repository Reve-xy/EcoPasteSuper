import { useMount } from "ahooks";
import { Button, InputNumber, Select } from "antd";
import type { FC, ReactNode } from "react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { useSnapshot } from "valtio";
import { listAllApps } from "@/commands";
import AppIcon from "@/components/AppIcon";
import CustomIconButton from "@/components/CustomIconButton";
import KeyHint from "@/components/KeyHint";
import Popover from "@/components/Popover";
import { clipboardViewState } from "@/stores/clipboardView";
import type { ClipboardApp, ClipboardTimeFilter } from "@/types/clipboard";
import { cn } from "@/utils/cn";

const DEFAULT_CUSTOM_DAYS = 30;
const TIME_FILTER_VALUES = [
  "all",
  "today",
  "last7Days",
  "last30Days",
  "custom",
] as const satisfies readonly ClipboardTimeFilter[];

interface AppOption {
  iconPath?: string | null;
  label: string;
  value: string;
}

/**
 * 搜索栏旁的筛选入口，负责来源应用和时间范围。
 * 筛选值写入 `clipboardViewState`，由 List 合成查询参数驱动 Rust 侧过滤。
 */
const SearchFilterButton: FC = () => {
  const { t } = useTranslation("clipboard");
  const { sourceAppId, timeCustomDays, timeFilter } =
    useSnapshot(clipboardViewState);
  const [apps, setApps] = useState<ClipboardApp[]>([]);
  const [open, setOpen] = useState(false);
  const toggleFilter = () => {
    setOpen((current) => {
      return !current;
    });
  };
  const hasActiveFilter = sourceAppId !== null || timeFilter !== "all";

  const loadApps = async () => {
    setApps(await listAllApps({ groupPackageVersions: true }));
  };

  useMount(() => {
    void loadApps();
  });

  const appOptions: AppOption[] = apps.map((app) => {
    return { iconPath: app.iconPath, label: app.name, value: app.id };
  });

  const timeOptions = TIME_FILTER_VALUES.map((value) => {
    return { label: t(`filters.time.${value}`), value };
  });

  const handleAppChange = (value: string | undefined) => {
    clipboardViewState.sourceAppId = value ?? null;
  };

  const handleTimeChange = (value: ClipboardTimeFilter | undefined) => {
    clipboardViewState.timeFilter = value ?? "all";
  };

  const handleCustomDaysChange = (value: number | null) => {
    clipboardViewState.timeCustomDays = value ?? DEFAULT_CUSTOM_DAYS;
  };

  const handleReset = () => {
    clipboardViewState.sourceAppId = null;
    clipboardViewState.timeFilter = "all";
    clipboardViewState.timeCustomDays = DEFAULT_CUSTOM_DAYS;
  };

  /** 渲染应用名称与已缓存的图标。 */
  const renderAppLabel = (label: ReactNode, iconPath?: string | null) => {
    return (
      <span className="flex min-w-0 items-center gap-1.5">
        <AppIcon src={iconPath} />
        <span className="truncate">{label}</span>
      </span>
    );
  };

  // optionRender 收到的是 antd 展平后的 option，原始字段保存在 data 中。
  const renderAppOption = (option: {
    data: AppOption;
    label?: ReactNode;
  }): ReactNode => {
    return renderAppLabel(option.label, option.data.iconPath);
  };

  const renderSelectedApp = (selected: {
    label: ReactNode;
    value: string | number;
  }): ReactNode => {
    const app = appOptions.find((option) => {
      return option.value === selected.value;
    });

    return renderAppLabel(selected.label, app?.iconPath);
  };

  return (
    <Popover
      content={renderContent()}
      onOpenChange={setOpen}
      open={open}
      title={t("filters.title")}
      trigger="click"
    >
      <CustomIconButton
        aria-label={t("filters.title")}
        aria-pressed={hasActiveFilter}
        icon={
          <KeyHint hintKey="L" onKeyPress={toggleFilter}>
            <i
              aria-hidden
              className={cn("text-sm i-lucide:filter", {
                "text-ant-primary-text": hasActiveFilter,
              })}
            />
          </KeyHint>
        }
        size="small"
        type="text"
      />
    </Popover>
  );

  function renderContent() {
    return (
      <div className="flex w-56 flex-col gap-2">
        <div className="flex flex-col gap-1">
          <span className="text-ant-secondary text-xs">
            {t("filters.sourceApp")}
          </span>
          <Select
            allowClear
            aria-label={t("filters.sourceApp")}
            labelRender={renderSelectedApp}
            onChange={handleAppChange}
            optionFilterProp="label"
            optionRender={renderAppOption}
            options={appOptions}
            placeholder={t("filters.sourceAppAll")}
            showSearch
            size="small"
            value={sourceAppId ?? void 0}
          />
        </div>

        <div className="flex flex-col gap-1">
          <span className="text-ant-secondary text-xs">
            {t("filters.timeRange")}
          </span>
          <Select
            aria-label={t("filters.timeRange")}
            onChange={handleTimeChange}
            options={timeOptions}
            size="small"
            value={timeFilter}
          />
        </div>

        {timeFilter === "custom" ? (
          <div className="flex items-center gap-2">
            <span className="whitespace-nowrap text-ant-secondary text-xs">
              {t("filters.customDays")}
            </span>
            <InputNumber
              className="w-full"
              max={3650}
              min={1}
              onChange={handleCustomDaysChange}
              size="small"
              value={timeCustomDays}
            />
          </div>
        ) : null}

        {hasActiveFilter ? (
          <Button onClick={handleReset} size="small" type="text">
            {t("filters.reset")}
          </Button>
        ) : null}
      </div>
    );
  }
};

export default SearchFilterButton;
