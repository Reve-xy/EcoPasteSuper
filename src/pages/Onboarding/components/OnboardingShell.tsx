import { Progress } from "antd";
import { AnimatePresence, motion } from "motion/react";
import type { FC, ReactNode, RefObject } from "react";
import { useLayoutEffect, useRef } from "react";
import LanguageSwitcher from "@/components/LanguageSwitcher";
import ScrollArea from "@/components/ScrollArea";
import { useAppReducedMotion } from "@/hooks/useAppReducedMotion";
import { cn } from "@/utils/cn";
import { isMac } from "@/utils/is";
import type { OnboardingStepDefinition } from "../types";

interface OnboardingShellProps {
  actions: ReactNode;
  activeIndex: number;
  activeStepId: string;
  children: ReactNode;
  direction: 1 | -1;
  steps: OnboardingStepDefinition[];
}

/**
 * 新步骤内容挂载时把内容区滚回顶部。
 * 滚动容器跨步骤复用，不归零会把上一步滚到的位置带进下一步。
 */
const ResetScrollOnMount: FC<{ scroller: RefObject<HTMLDivElement | null> }> = (
  props,
) => {
  useLayoutEffect(() => {
    props.scroller.current?.scrollTo({ top: 0 });
  }, [props.scroller]);

  return null;
};

const OnboardingShell: FC<OnboardingShellProps> = (props) => {
  const { actions, activeIndex, activeStepId, children, direction, steps } =
    props;
  const reduceMotion = useAppReducedMotion();
  const scrollRef = useRef<HTMLDivElement | null>(null);

  const progress = Math.round(((activeIndex + 1) / steps.length) * 100);
  const contentVariants = reduceMotion
    ? {
        animate: { opacity: 1, scale: 1, x: 0 },
        exit: { opacity: 0, scale: 1, x: 0 },
        initial: { opacity: 0, scale: 1, x: 0 },
      }
    : {
        animate: { opacity: 1, scale: 1, x: 0 },
        exit: { opacity: 0, scale: 0.988, x: direction > 0 ? -28 : 28 },
        initial: { opacity: 0, scale: 0.988, x: direction > 0 ? 28 : -28 },
      };

  return (
    <main
      className={cn("h-screen overflow-hidden text-ant-text", {
        "bg-ant-container": !isMac,
        "bg-transparent": isMac,
      })}
    >
      <section
        className={cn(
          "relative flex h-full min-h-0 flex-col overflow-hidden bg-ant-bg-layout",
          {
            "rounded-4": isMac,
          },
        )}
      >
        <div className="absolute inset-x-0 top-0 h-12" data-tauri-drag-region />

        <div className="relative z-1 flex shrink-0 items-center justify-between px-5 pt-4">
          <div className="flex min-w-0 items-center gap-3">
            <div className="relative overflow-hidden rounded-full">
              <Progress
                className="w-48"
                percent={progress}
                showInfo={false}
                size="small"
              />
            </div>
            <span className="flex items-center whitespace-nowrap font-medium text-ant-text text-sm">
              <AnimatePresence initial={false} mode="popLayout">
                <motion.span
                  animate={{ opacity: 1, y: 0 }}
                  className="inline-block min-w-[1ch]"
                  exit={{ opacity: 0, y: direction > 0 ? -10 : 10 }}
                  initial={{ opacity: 0, y: direction > 0 ? 10 : -10 }}
                  key={`${activeIndex}`}
                  transition={{
                    duration: reduceMotion ? 0 : 0.22,
                    ease: "easeOut",
                  }}
                >
                  {activeIndex + 1}
                </motion.span>
              </AnimatePresence>
              <span>/{steps.length}</span>
            </span>
          </div>

          <LanguageSwitcher />
        </div>

        {/*
          窗口高度固定且不可拉伸：步骤内容超高时必须能滚动，否则靠下的设置项被底部按钮区盖住。
          motion.div 保持确定高度（h-full）：撑满型步骤（内容自带内部滚动）依赖确定高度，
          改成 min-h-full 会让它们按自然高度撑开。溢出与页脚避让由 OnboardingStepLayout 处理。
          overflow-x-clip：进出场位移动画不该让滚动容器出现横向滚动范围。
        */}
        <ScrollArea
          className="relative z-1 min-h-0 flex-1 px-10"
          ref={scrollRef}
        >
          <AnimatePresence initial={false} mode="wait">
            <motion.div
              animate={contentVariants.animate}
              className="flex h-full flex-col overflow-x-clip"
              exit={contentVariants.exit}
              initial={contentVariants.initial}
              key={activeStepId}
              transition={
                reduceMotion
                  ? {
                      duration: 0,
                      ease: "linear",
                    }
                  : {
                      duration: 0.34,
                      ease: [0.22, 1, 0.36, 1],
                    }
              }
            >
              <ResetScrollOnMount scroller={scrollRef} />
              {children}
            </motion.div>
          </AnimatePresence>
        </ScrollArea>

        {actions}
      </section>
    </main>
  );
};

export default OnboardingShell;
