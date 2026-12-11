import { useMount } from "ahooks";
import type { FC } from "react";
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { useSnapshot } from "valtio";
import {
  detectLegacyData,
  finishOnboarding,
  type OnboardingLegacyDataDetection,
  setOnboardingStep,
} from "@/commands";
import { settingsState } from "@/stores/settings";
import OnboardingActions from "./components/OnboardingActions";
import OnboardingShell from "./components/OnboardingShell";
import { ONBOARDING_STEPS } from "./steps";
import type { OnboardingStepActions } from "./types";

const LAST_STEP_INDEX = ONBOARDING_STEPS.length - 1;
const LEGACY_STEP_INDEX = ONBOARDING_STEPS.findIndex((step) => {
  return step.id === "legacyImport";
});

const Onboarding: FC = () => {
  const { t } = useTranslation("onboarding");
  const settings = useSnapshot(settingsState);
  const [activeIndex, setActiveIndex] = useState(() => {
    return clampStepIndex(settingsState.onboarding.lastStep);
  });
  const [transitionDirection, setTransitionDirection] = useState<1 | -1>(1);
  const [actionLoading, setActionLoading] = useState(false);
  const [stepActions, setStepActions] = useState<OnboardingStepActions | null>(
    null,
  );
  const [finishLoading, setFinishLoading] = useState(false);
  const [legacyDetection, setLegacyDetection] =
    useState<OnboardingLegacyDataDetection | null>(null);

  useEffect(() => {
    setActiveIndex(clampStepIndex(settings.onboarding.lastStep));
  }, [settings.onboarding.lastStep]);

  /** 检测旧版数据，决定「旧版数据」这一步是否出现在流程里。 */
  const loadLegacyDetection = async () => {
    try {
      setLegacyDetection(await detectLegacyData());
    } catch {
      // 检测失败时保留迁移入口，走到该步骤时会重新检测。
    }
  };

  // 打开引导就检测，而不是走到迁移步骤才检测：没有旧数据时该步骤被跳过、总数少一步，
  // 晚检测会让进度分母在流程中途从 n/6 变成 n/5。
  useMount(() => {
    void loadLegacyDetection();
  });

  const currentStep = ONBOARDING_STEPS[activeIndex] ?? ONBOARDING_STEPS[0];
  const StepComponent = currentStep.component;
  const visibleSteps =
    legacyDetection?.found === false && activeIndex !== LEGACY_STEP_INDEX
      ? ONBOARDING_STEPS.filter((step) => {
          return step.id !== "legacyImport";
        })
      : ONBOARDING_STEPS;
  const isFirstStep = activeIndex === 0;
  const isLastStep = activeIndex === LAST_STEP_INDEX;
  const nextText = isFirstStep
    ? t("actions.start")
    : isLastStep
      ? t("actions.finish")
      : t("actions.next");

  /** 保留已保存的步骤编号，在跨过旧版迁移步骤前按需检查。 */
  const moveToStep = async (nextIndex: number) => {
    let normalizedIndex = clampStepIndex(nextIndex);
    const direction = normalizedIndex >= activeIndex ? 1 : -1;

    setTransitionDirection(direction);

    if (normalizedIndex === LEGACY_STEP_INDEX) {
      let detection = legacyDetection;
      if (!detection) {
        try {
          detection = await detectLegacyData();
          setLegacyDetection(detection);
        } catch {
          // 保留迁移入口，检测失败由命令层提示，用户可重试。
        }
      }

      if (detection?.found === false) normalizedIndex += direction;
    }

    await setOnboardingStep(normalizedIndex);
    setActiveIndex(normalizedIndex);
  };

  const handlePrevious = async () => {
    await moveToStep(activeIndex - 1);
  };

  const handleNextStep = async () => {
    await moveToStep(activeIndex + 1);
  };

  const handleFinish = async () => {
    setFinishLoading(true);

    try {
      await finishOnboarding();
    } finally {
      setFinishLoading(false);
    }
  };

  const handleNext = async () => {
    if (isLastStep) {
      await handleFinish();
      return;
    }

    await handleNextStep();
  };

  const handleStepExtra = async () => {
    await stepActions?.onExtra?.();
  };

  const handleStepNext = async () => {
    if (stepActions?.onNext) {
      await stepActions.onNext();
      return;
    }

    await handleNext();
  };

  return (
    <OnboardingShell
      actions={
        <OnboardingActions
          backText={t("actions.previous")}
          extraText={stepActions?.extraText}
          loading={actionLoading || finishLoading}
          nextDisabled={stepActions?.nextDisabled ?? false}
          nextText={stepActions?.nextText ?? nextText}
          onBack={handlePrevious}
          onExtra={stepActions?.onExtra ? handleStepExtra : void 0}
          onNext={handleStepNext}
          showBack={!isFirstStep}
        />
      }
      activeIndex={visibleSteps.indexOf(currentStep)}
      activeStepId={currentStep.id}
      direction={transitionDirection}
      steps={visibleSteps}
    >
      <StepComponent
        legacyDetection={legacyDetection ?? void 0}
        onActionLoadingChange={setActionLoading}
        onActionsChange={setStepActions}
        requestNext={handleNextStep}
      />
    </OnboardingShell>
  );
};

export default Onboarding;

function clampStepIndex(step: number) {
  return Number.isInteger(step)
    ? Math.max(0, Math.min(step, LAST_STEP_INDEX))
    : 0;
}
