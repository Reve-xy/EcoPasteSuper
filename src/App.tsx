import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";
import { useEventListener, useMount } from "ahooks";
import type { ConfigProviderProps } from "antd";
import { App as AntdApp, ConfigProvider } from "antd";
import enUS from "antd/locale/en_US";
import zhCN from "antd/locale/zh_CN";
import { MotionConfig } from "motion/react";
import type { FC } from "react";
import { useEffect } from "react";
import { useTranslation } from "react-i18next";
import { useSnapshot } from "valtio";
import { notifyWindowReady } from "@/commands";
import { WINDOW_LABEL } from "@/constants/windows";
import {
  ReducedMotionContext,
  useSystemReducedMotion,
} from "@/hooks/useAppReducedMotion";
import { useAppTheme } from "@/hooks/useAppTheme";
import { settingsState } from "./stores/settings";
import "./stores/windowLifecycle";
import type { Language } from "./types/settings";
import { setMessageApi, setModalApi } from "./utils/feedback";
import { log } from "./utils/log";

const ANTD_MODAL_CONFIG = {
  centered: true,
} satisfies ConfigProviderProps["modal"];

const PREFERENCE_MODAL_CONFIG = {
  ...ANTD_MODAL_CONFIG,
  cancelButtonProps: { className: "min-w-18" },
  classNames: { footer: "[&_.ant-btn]:min-w-18" },
  okButtonProps: { className: "min-w-18" },
} satisfies ConfigProviderProps["modal"];

/**
 * 把设置语言映射到 Ant Design 内置 locale。
 */
const resolveAntdLocale = (language: Language) => {
  if (language === "en-US") return enUS;

  return zhCN;
};

interface AppProps {
  Content: FC;
}

const AppContent: FC<AppProps> = (props) => {
  const { Content } = props;
  const { message, modal } = AntdApp.useApp();

  useEffect(() => {
    setMessageApi(message);
    setModalApi(modal);
  }, [message, modal]);

  return <Content />;
};

const App: FC<AppProps> = (props) => {
  const { Content } = props;
  const { i18n } = useTranslation();
  const settings = useSnapshot(settingsState);
  const windowLabel = getCurrentWebviewWindow().label;
  const mode =
    windowLabel === WINDOW_LABEL.ONBOARDING
      ? "dark"
      : settings.appearance.theme;
  const language = settings.appearance.language;
  const antdTheme = useAppTheme(mode);
  const systemReducedMotion = useSystemReducedMotion();
  const reduceMotion = settings.appearance.reduceMotion || systemReducedMotion;
  const locale = resolveAntdLocale(language);

  useEffect(() => {
    document.documentElement.classList.toggle("reduce-motion", reduceMotion);
  }, [reduceMotion]);

  useEffect(() => {
    document.documentElement.lang = language;

    if (i18n.language === language) return;

    void i18n.changeLanguage(language);
  }, [i18n, language]);

  // 首屏设置与当前窗口组件已就绪，回报 Rust 推进窗口到 ready 阶段。
  // notifyWindowReady 内部已吞掉并记录失败，这里无需再 try/catch。
  useMount(async () => {
    await notifyWindowReady(getCurrentWebviewWindow().label);
  });

  // 兜底未捕获的 Promise rejection：统一进日志通道，避免只在 devtools 红字闪过、生产环境完全无痕。
  useEventListener("unhandledrejection", (event) => {
    const { reason } = event;

    log.error(
      "unhandled promise rejection",
      reason instanceof Error ? reason : { reason },
    );
  });

  // 兜底未捕获的同步异常（含资源加载错误）。React 渲染错误由 ErrorBoundary 接，不会走到这里。
  useEventListener("error", (event) => {
    const { error, ...rest } = event;

    log.error("uncaught error", error instanceof Error ? error : rest);
  });

  return (
    <ConfigProvider
      locale={locale}
      modal={
        windowLabel === WINDOW_LABEL.PREFERENCE
          ? PREFERENCE_MODAL_CONFIG
          : ANTD_MODAL_CONFIG
      }
      theme={antdTheme}
    >
      <ReducedMotionContext.Provider value={reduceMotion}>
        <MotionConfig reducedMotion={reduceMotion ? "always" : "never"}>
          <AntdApp>
            <AppContent Content={Content} />
          </AntdApp>
        </MotionConfig>
      </ReducedMotionContext.Provider>
    </ConfigProvider>
  );
};

export default App;
