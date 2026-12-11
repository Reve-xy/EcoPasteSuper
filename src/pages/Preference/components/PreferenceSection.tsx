import type { FC } from "react";
import { useTranslation } from "react-i18next";
import type {
  ChangeStorageLocationResult,
  CleanCacheResult,
  ExportHistoryBackupResult,
  StorageLocation,
} from "@/commands";
import type { Settings } from "@/types/settings";
import type {
  PreferenceSection as PreferenceSectionModel,
  PreferenceSetting,
  PreferenceSettingChangeHandler,
} from "../types/preferences";
import { translatePreferenceSection } from "../utils/preferenceI18n";
import CloudSyncSettings from "./CloudSyncSettings";
import DeviceTransferSettings from "./DeviceTransferSettings";
import PreferenceSettingRow from "./PreferenceSettingRow";
import SourceAppsTransfer from "./SourceAppsTransfer";
import StorageDashboard from "./StorageDashboard";

interface PreferenceSectionProps {
  highlightedSettingId: string | null;
  highlightToken: number;
  section: PreferenceSectionModel;
  settings: Settings;
  shouldReduceMotion: boolean;
  storageLocation: StorageLocation | null;
  onActionComplete?: (
    setting: PreferenceSetting,
    result?:
      | ChangeStorageLocationResult
      | CleanCacheResult
      | ExportHistoryBackupResult,
  ) => void;
  onChange: PreferenceSettingChangeHandler;
  onStorageCleaned: () => void;
}

interface SectionVisual {
  icon: string;
}

/**
 * 偏好页主内容里的一个语义分组。
 */
const PreferenceSection: FC<PreferenceSectionProps> = (props) => {
  const { t } = useTranslation(["preferences", "common"]);
  const {
    highlightedSettingId,
    highlightToken,
    section,
    settings,
    shouldReduceMotion,
    storageLocation,
    onActionComplete,
    onChange,
    onStorageCleaned,
  } = props;
  const visual = resolveSectionVisual(section.id);
  const sourceAppsSettings = resolveSourceAppsSettings(section.settings);

  if (section.id === "cloudSync") {
    return <CloudSyncSettings />;
  }

  if (section.id === "deviceTransfer") {
    return (
      <DeviceTransferSettings
        highlightedSettingId={highlightedSettingId}
        highlightToken={highlightToken}
      />
    );
  }

  if (sourceAppsSettings) {
    return (
      <section
        // 等高双栏需要确定高度：flex-1 填满，最矮 18rem，再矮就交给外层滚动
        className="relative flex min-h-72 flex-1 scroll-mt-5 flex-col rounded-2 border border-ant-border-secondary bg-ant-container p-4"
        id={section.id}
      >
        <SourceAppsTransfer
          excludedAppsSetting={sourceAppsSettings.excludedApps}
          onChange={onChange}
          settings={settings}
        />
      </section>
    );
  }

  return (
    <section
      className="relative scroll-mt-5 overflow-hidden rounded-2 border border-ant-border-secondary bg-ant-container"
      id={section.id}
    >
      <div className="relative flex items-center gap-4 border-ant-split border-b bg-ant-container px-4 py-2">
        <div className="flex min-w-0 items-center gap-3">
          <span className="flex size-7 shrink-0 items-center justify-center text-ant-primary-text text-lg">
            <i aria-hidden="true" className={visual.icon} />
          </span>

          <div className="min-w-0">
            <h2 className="m-0 truncate font-semibold text-ant-text text-sm leading-tight">
              {translatePreferenceSection(t, section, "title")}
            </h2>
          </div>
        </div>
      </div>

      {section.id === "localData" ? (
        <StorageDashboard onCleaned={onStorageCleaned} />
      ) : null}

      <div>
        {section.settings.map((setting) => {
          return (
            <PreferenceSettingRow
              highlighted={setting.id === highlightedSettingId}
              highlightToken={highlightToken}
              key={setting.id}
              onActionComplete={onActionComplete}
              onChange={onChange}
              setting={setting}
              settings={settings}
              shouldReduceMotion={shouldReduceMotion}
              storageLocation={storageLocation}
            />
          );
        })}
      </div>
    </section>
  );
};

export default PreferenceSection;

/**
 * 根据分组语义选择小图标，保持区块标题和设置行图标尺寸一致。
 */
function resolveSectionVisual(id: string): SectionVisual {
  const normalizedId = id.toLowerCase();

  if (normalizedId.includes("about")) {
    return {
      icon: "i-lucide:info",
    };
  }

  if (normalizedId.includes("capture")) {
    return {
      icon: "i-lucide:clipboard-plus",
    };
  }

  if (normalizedId.includes("source")) {
    return {
      icon: "i-lucide:panels-top-left",
    };
  }

  if (
    normalizedId.includes("sensitive") ||
    normalizedId.includes("diagnostics") ||
    normalizedId.includes("permissions")
  ) {
    return {
      icon: "i-lucide:shield-check",
    };
  }

  if (normalizedId.includes("history") || normalizedId.includes("localdata")) {
    return {
      icon: "i-lucide:database",
    };
  }

  if (normalizedId.includes("organizing")) {
    return {
      icon: "i-lucide:star",
    };
  }

  if (normalizedId.includes("groups")) {
    return {
      icon: "i-lucide:folder-tree",
    };
  }

  if (normalizedId.includes("search")) {
    return {
      icon: "i-lucide:search",
    };
  }

  if (normalizedId.includes("shortcuts")) {
    return {
      icon: "i-lucide:keyboard",
    };
  }

  if (normalizedId.includes("paste") || normalizedId.includes("actions")) {
    return {
      icon: "i-lucide:mouse-pointer-click",
    };
  }

  if (normalizedId.includes("copy")) {
    return {
      icon: "i-lucide:copy",
    };
  }

  if (normalizedId.includes("window")) {
    return {
      icon: "i-lucide:panel-left",
    };
  }

  if (normalizedId.includes("preview")) {
    return {
      icon: "i-lucide:eye",
    };
  }

  if (normalizedId.includes("appearance")) {
    return {
      icon: "i-lucide:paintbrush",
    };
  }

  if (normalizedId.includes("control")) {
    return {
      icon: "i-lucide:monitor",
    };
  }

  if (normalizedId.includes("backup")) {
    return {
      icon: "i-lucide:refresh-cw",
    };
  }

  if (normalizedId.includes("updates")) {
    return {
      icon: "i-lucide:refresh-cw",
    };
  }

  return {
    icon: "i-lucide:clipboard-list",
  };
}

/**
 * 识别来源应用分组所需的设置项，缺失则退回通用行渲染。
 */
function resolveSourceAppsSettings(settings: PreferenceSetting[]) {
  const excludedApps = settings.find((setting) => {
    return setting.id === "source.excludedApps";
  });

  if (!excludedApps) return null;

  return { excludedApps };
}
