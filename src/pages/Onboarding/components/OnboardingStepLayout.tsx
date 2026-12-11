import type { FC, ReactNode } from "react";
import { cn } from "@/utils/cn";
import StepHero from "./StepHero";

interface OnboardingStepLayoutProps {
  children: ReactNode;
  contentClassName?: string;
  description: ReactNode;
  /** 内容撑满标题下方的剩余高度，用于自带内部滚动的组件；默认按内容高度，放得下时整体垂直居中。 */
  fill?: boolean;
  icon: ReactNode;
  iconClassName?: string;
  title: ReactNode;
}

/**
 * 用自动外边距而不是 justify-center 做垂直居中：内容超高时 justify-center 会从上下两端同时溢出，
 * 顶部那一段滚不到；自动外边距在没有剩余空间时归零，内容顶对齐、只从底部溢出。
 */
const OnboardingStepLayout: FC<OnboardingStepLayoutProps> = (props) => {
  const {
    children,
    contentClassName,
    description,
    fill = false,
    icon,
    iconClassName,
    title,
  } = props;

  return (
    <div className="flex min-h-0 flex-1 flex-col px-10">
      <StepHero
        description={description}
        icon={icon}
        iconClassName={iconClassName}
        title={title}
      />

      <div
        className={cn(
          "mx-auto mt-8 w-full",
          fill ? "min-h-0 flex-1" : "shrink-0",
          contentClassName,
        )}
      >
        {children}
      </div>

      {/* 底部按钮区是绝对定位的；这个占位项与它等高，内容滚到底时正好停在按钮区上沿。 */}
      <div aria-hidden="true" className="mt-auto h-18 w-px shrink-0" />
    </div>
  );
};

export default OnboardingStepLayout;
