import type { FC } from "react";
import { useTranslation } from "react-i18next";
import { useSnapshot } from "valtio";
import { findPreferenceSectionSettings } from "@/pages/Preference/config/preferenceSchema";
import { commitSettingChange } from "@/pages/Preference/services/preferenceSettings";
import type {
  PreferenceSetting,
  SettingValue,
} from "@/pages/Preference/types/preferences";
import { settingsState } from "@/stores/settings";
import type { Settings } from "@/types/settings";
import OnboardingPreferenceCard from "./OnboardingPreferenceCard";
import OnboardingStepLayout from "./OnboardingStepLayout";

/**
 * 引导里只留首次使用就要知道的快捷键项，保证固定高度的窗口一屏放得下：
 * 纯文本粘贴可以之后再到偏好里配，角标显示是与快捷键无关的显示选项。
 */
const DEFERRED_SHORTCUT_SETTINGS = new Set([
  "shortcuts.pastePlain",
  "shortcuts.showHints",
]);

const SHORTCUT_SETTINGS = findPreferenceSectionSettings(
  "globalShortcuts",
).filter((setting) => {
  return !DEFERRED_SHORTCUT_SETTINGS.has(setting.id);
});

const ShortcutsStep: FC = () => {
  const { t } = useTranslation("onboarding");
  const settings = useSnapshot(settingsState) as Settings;
  const compact = SHORTCUT_SETTINGS.length > 2;

  const handleChange = async (
    setting: PreferenceSetting,
    value: SettingValue,
  ) => {
    return commitSettingChange(setting, value);
  };

  return (
    <OnboardingStepLayout
      contentClassName={compact ? "flex flex-col gap-3" : "flex flex-col gap-4"}
      description={t("shortcuts.description")}
      icon={<i aria-hidden="true" className="i-lucide:keyboard" />}
      title={t("shortcuts.title")}
    >
      {SHORTCUT_SETTINGS.map((setting) => {
        return (
          <OnboardingPreferenceCard
            compact={compact}
            key={setting.id}
            onChange={handleChange}
            setting={setting}
            settings={settings}
          />
        );
      })}
    </OnboardingStepLayout>
  );
};

export default ShortcutsStep;
