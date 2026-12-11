import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";
import { type FC, Suspense } from "react";
import ReactDOM from "react-dom/client";
import { WINDOW_LABEL } from "@/constants/windows";
import App from "./App";
import { settingsReady } from "./stores/settings";
import { log } from "./utils/log";
import "./i18n";
import { initDemoMask } from "./stores/demoMask";

import "overlayscrollbars/overlayscrollbars.css";
import "virtual:uno.css";
import "./styles/global.scss";

/**
 * 菜单窗口直接加载菜单组件，启动时不下载历史列表、编辑器和其它页面。
 */
async function loadWindowContent(): Promise<FC> {
  const label = getCurrentWebviewWindow().label;
  if (
    label === WINDOW_LABEL.CONTEXT_MENU ||
    label === WINDOW_LABEL.CONTEXT_SUBMENU
  ) {
    const menu = await import("./pages/ContextMenu");
    return label === WINDOW_LABEL.CONTEXT_MENU
      ? menu.default
      : menu.ContextSubmenu;
  }

  const { default: WindowRouter } = await import("./router");
  return WindowRouter;
}

/**
 * 首次挂载前并行等待组件和设置，菜单首次绘制无需经过 Suspense 的回退过渡。
 */
async function renderWindow() {
  try {
    const [Content] = await Promise.all([loadWindowContent(), settingsReady]);
    ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
      <Suspense fallback={null}>
        <App Content={Content} />
      </Suspense>,
    );
  } catch (error) {
    log.error("window initialization failed", error);
  }
}

void renderWindow();

// 演示遮挡（E08）：每个窗口启动时读一次基态并订阅后续切换。
void initDemoMask();
