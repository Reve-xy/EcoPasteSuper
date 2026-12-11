import { useMount } from "ahooks";
import { Tag } from "antd";
import type { FC } from "react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { useSnapshot } from "valtio";
import { listAllApps, listClipboardGroups } from "@/commands";
import AppIcon from "@/components/AppIcon";
import { clipboardViewState } from "@/stores/clipboardView";
import type {
  ClipboardApp,
  ClipboardGroupRecord,
  ClipboardTimeFilter,
} from "@/types/clipboard";

interface FilterChip {
  iconPath?: string | null;
  key: string;
  label: string;
  onRemove: () => void;
}

/**
 * 显示可移除的来源应用、时间范围和自定义分组标签。内容类型由导航栏显示选中状态。
 */
const FilterChips: FC = () => {
  const { t } = useTranslation("clipboard");
  const { groupId, sourceAppId, timeCustomDays, timeFilter } =
    useSnapshot(clipboardViewState);
  const [apps, setApps] = useState<ClipboardApp[]>([]);
  const [groups, setGroups] = useState<ClipboardGroupRecord[]>([]);

  useMount(async () => {
    const [appResult, groupResult] = await Promise.allSettled([
      listAllApps({ groupPackageVersions: true }),
      listClipboardGroups(),
    ]);
    if (appResult.status === "fulfilled") setApps(appResult.value);
    if (groupResult.status === "fulfilled") setGroups(groupResult.value);
  });

  const chips: FilterChip[] = [];

  if (sourceAppId !== null) {
    const sourceApp = apps.find((app) => {
      return app.id === sourceAppId;
    });

    chips.push({
      iconPath: sourceApp?.iconPath,
      key: "sourceApp",
      label: sourceApp?.name ?? t("filters.sourceApp"),
      onRemove: () => {
        clipboardViewState.sourceAppId = null;
      },
    });
  }

  if (timeFilter !== "all") {
    const label =
      timeFilter === "custom"
        ? t("filters.customDaysChip", { days: timeCustomDays })
        : t(`filters.time.${timeFilter satisfies ClipboardTimeFilter}`);

    chips.push({
      key: "time",
      label,
      onRemove: () => {
        clipboardViewState.timeFilter = "all";
      },
    });
  }

  if (groupId !== null) {
    chips.push({
      key: "group",
      label:
        groups.find((group) => {
          return group.id === groupId;
        })?.name ?? t("filters.groupChip"),
      onRemove: () => {
        clipboardViewState.groupId = null;
      },
    });
  }

  if (chips.length === 0) return null;

  const handleClearAll = () => {
    clipboardViewState.sourceAppId = null;
    clipboardViewState.timeFilter = "all";
    clipboardViewState.groupId = null;
  };

  return (
    <div
      className="flex flex-wrap items-center gap-1 px-3 pb-2"
      data-tauri-drag-region
    >
      {chips.map((chip) => {
        return (
          <Tag
            closable
            key={chip.key}
            onClose={(event) => {
              event.stopPropagation();
              chip.onRemove();
            }}
          >
            {chip.key === "sourceApp" ? (
              <span className="inline-flex items-center gap-1">
                <AppIcon src={chip.iconPath} />
                {chip.label}
              </span>
            ) : (
              chip.label
            )}
          </Tag>
        );
      })}

      <button
        className="cursor-pointer border-0 bg-transparent p-0 text-ant-secondary text-xs hover:text-ant-text"
        onClick={handleClearAll}
        type="button"
      >
        {t("filters.clearAll")}
      </button>
    </div>
  );
};

export default FilterChips;
