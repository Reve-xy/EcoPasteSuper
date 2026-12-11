import { Button, Input } from "antd";
import type { FC, FocusEvent } from "react";
import { useTranslation } from "react-i18next";
import { useSnapshot } from "valtio";
import { showWindow } from "@/commands";
import { WINDOW_LABEL } from "@/constants/windows";
import { settingsState } from "@/stores/settings";
import { formatShortcutDisplay } from "@/utils/shortcut";
import OnboardingStepLayout from "./OnboardingStepLayout";

const WelcomeStep: FC = () => {
  const { t } = useTranslation("onboarding");
  const { shortcuts } = useSnapshot(settingsState);
  const shortcut = formatShortcutDisplay(shortcuts.openClipboard);

  const handleSelectSample = (event: FocusEvent<HTMLInputElement>) => {
    event.currentTarget.select();
  };

  const handleOpenHistory = async () => {
    try {
      await showWindow(WINDOW_LABEL.CLIPBOARD);
    } catch {
      // 命令层已显示错误。
    }
  };

  return (
    <OnboardingStepLayout
      contentClassName="mx-auto w-full max-w-128"
      description={t("welcome.description")}
      icon={
        <img
          alt={t("welcome.logoAlt")}
          className="size-full rounded-3 object-contain"
          src="/logo.png"
        />
      }
      iconClassName="size-14"
      title={t("welcome.title")}
    >
      <section className="flex flex-col gap-3 rounded-3 border border-ant-border-secondary bg-ant-container p-4">
        <h2 className="m-0 font-semibold text-base">
          {t("welcome.practiceTitle")}
        </h2>
        <p className="m-0 text-ant-secondary text-sm">
          {shortcut
            ? t("welcome.practiceWithShortcut", { shortcut })
            : t("welcome.practiceWithoutShortcut")}
        </p>
        <div className="flex items-center gap-2">
          <Input
            aria-label={t("welcome.practiceTitle")}
            onFocus={handleSelectSample}
            readOnly
            value={t("welcome.practiceSample")}
          />
          <Button onClick={handleOpenHistory}>
            {t("welcome.openHistory")}
          </Button>
        </div>
      </section>
    </OnboardingStepLayout>
  );
};

export default WelcomeStep;
