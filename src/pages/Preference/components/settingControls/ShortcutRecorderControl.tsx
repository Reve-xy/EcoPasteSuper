import { useMount } from "ahooks";
import type { TFunction } from "i18next";
import type { FC } from "react";
import { useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  type GlobalShortcutConflict,
  getGlobalShortcutConflicts,
} from "@/commands";
import ShortcutRecorder, {
  type ShortcutRecorderConflict,
} from "@/components/ShortcutRecorder";
import { TAURI_EVENT } from "@/constants/events";
import { useTauriListen } from "@/hooks/useTauriListen";
import type { Settings } from "@/types/settings";
import { isMac } from "@/utils/is";
import { normalizeShortcutValue } from "@/utils/shortcut";
import type { PreferenceSetting } from "../../types/preferences";
import { translatePreferencePlaceholder } from "../../utils/preferenceI18n";
import type { ControlProps } from "./types";

interface ShortcutRecorderControlProps extends ControlProps {
  setting: PreferenceSetting;
  settings: Settings;
  value: string;
}

const GLOBAL_SHORTCUTS = [
  {
    action: "open_clipboard",
    id: "shortcuts.openClipboard",
    key: "openClipboard",
  },
  {
    action: "open_preference",
    id: "shortcuts.openPreference",
    key: "openPreference",
  },
  { action: "paste_plain", id: "shortcuts.pastePlain", key: "pastePlain" },
] as const;

/**
 * 偏好设置里的全局快捷键录入控件，复用通用 ShortcutRecorder 并在录入完成后持久化设置。
 */
const ShortcutRecorderControl: FC<ShortcutRecorderControlProps> = (props) => {
  const { t } = useTranslation("preferences");
  const { disabled, labelledBy, onChange, setting, settings, value } = props;
  const [systemConflicts, setSystemConflicts] = useState<
    GlobalShortcutConflict[]
  >([]);
  const receivedStatus = useRef(false);

  useTauriListen<GlobalShortcutConflict[]>(
    TAURI_EVENT.SHORTCUT_STATUS,
    (event) => {
      receivedStatus.current = true;
      setSystemConflicts(event.payload);
    },
  );
  useMount(async () => {
    try {
      const conflicts = await getGlobalShortcutConflicts();
      if (!receivedStatus.current) setSystemConflicts(conflicts);
    } catch {
      // 命令层已显示读取错误。
    }
  });

  if (setting.control.type !== "shortcutRecorder") return null;

  const conflicts = resolveGlobalShortcutConflicts(t, setting.id, settings);
  const action = GLOBAL_SHORTCUTS.find((shortcut) => {
    return shortcut.id === setting.id;
  })?.action;
  const failed = systemConflicts.some((conflict) => {
    return (
      conflict.action === action &&
      normalizeShortcutValue(conflict.binding) === normalizeShortcutValue(value)
    );
  });

  /**
   * 录入完成后把快捷键字面量交给偏好设置统一持久化流程。
   */
  const handleChange = async (nextValue: string) => {
    await onChange(setting, nextValue);
  };

  return (
    <div className="flex flex-col items-end gap-1">
      <ShortcutRecorder
        conflicts={conflicts}
        disabled={disabled}
        labelledBy={labelledBy}
        onChange={handleChange}
        placeholder={translatePreferencePlaceholder(t, setting)}
        value={value}
      />
      {failed ? (
        <span
          className="max-w-96 text-right text-ant-error-text text-xs"
          role="alert"
        >
          {t("shortcutUnavailable")}
        </span>
      ) : null}
    </div>
  );
};

export default ShortcutRecorderControl;

/**
 * 当前动作与其它全局快捷键互斥；全局纯文本粘贴还需要保留系统粘贴键。
 */
function resolveGlobalShortcutConflicts(
  t: TFunction<"preferences">,
  settingId: string,
  settings: Settings,
): ShortcutRecorderConflict[] {
  const conflicts = GLOBAL_SHORTCUTS.filter((shortcut) => {
    return shortcut.id !== settingId;
  }).map((shortcut) => {
    return {
      label: t(`schema.settings.${shortcut.id}.title`),
      value: settings.shortcuts[shortcut.key],
    };
  });

  if (settingId === "shortcuts.pastePlain" || settings.shortcuts.pastePlain) {
    conflicts.push({
      label: t("shortcutSystemPaste"),
      value: isMac ? "Command+V" : "Control+V",
    });
  }

  return conflicts;
}
