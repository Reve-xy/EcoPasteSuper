import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";
import { open } from "@tauri-apps/plugin-dialog";
import { Button } from "antd";
import type { FC } from "react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { acquireWindowKeepalive, releaseWindowKeepalive } from "@/commands";
import { getMessageApi } from "@/utils/feedback";
import { log } from "@/utils/log";
import type { PreferenceSetting } from "../../types/preferences";
import type { ControlProps } from "./types";

interface DirectoryControlProps extends ControlProps {
  setting: PreferenceSetting;
  value: string;
}

/** 使用原生目录选择器保存目录偏好，空值表示使用默认目录。 */
const DirectoryControl: FC<DirectoryControlProps> = (props) => {
  const { disabled, onChange, setting, value } = props;
  const { t } = useTranslation("preferences");
  const [loading, setLoading] = useState(false);
  const key = `schema.settings.${setting.id}`;
  const displayValue = value || t(`${key}.defaultValue`);

  const chooseDirectory = async () => {
    const label = getCurrentWebviewWindow().label;
    const owner = `directory:${setting.id}`;

    setLoading(true);
    await acquireWindowKeepalive(label, owner, "choose-directory", 120_000);
    try {
      const selected = await open({
        directory: true,
        multiple: false,
        title: t(`${key}.title`),
      });
      if (typeof selected === "string") {
        await onChange(setting, selected);
      }
    } catch (error) {
      log.error("pick preference directory failed", error);
      getMessageApi().error(t(`${key}.pickFailed`));
    } finally {
      await releaseWindowKeepalive(label, owner);
      setLoading(false);
    }
  };

  const resetDirectory = async () => {
    await onChange(setting, "");
  };

  return (
    // 不限最大宽度：英文两个按钮比中文宽，限宽会让按钮向左溢出压住说明文字。
    <div className="flex max-w-full flex-col items-end gap-1">
      <span
        className="max-w-48 truncate text-ant-secondary text-xs"
        title={displayValue}
      >
        {displayValue}
      </span>
      <div className="flex items-center gap-2">
        <Button disabled={disabled} loading={loading} onClick={chooseDirectory}>
          {t(`${key}.controlLabel`)}
        </Button>
        <Button
          disabled={disabled || loading || !value}
          onClick={resetDirectory}
          type="text"
        >
          {t(`${key}.resetLabel`)}
        </Button>
      </div>
    </div>
  );
};

export default DirectoryControl;
