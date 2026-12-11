import { listen } from "@tauri-apps/api/event";
import { proxy } from "valtio";
import { getDemoMaskState, setDemoMaskState } from "@/commands";
import { TAURI_EVENT } from "@/constants/events";
import { log } from "@/utils/log";

interface DemoMaskState {
  /** 演示遮挡是否开启：列表卡片与预览正文统一以该状态遮挡。 */
  enabled: boolean;
}

export const demoMaskState = proxy<DemoMaskState>({ enabled: false });

/**
 * 切换演示遮挡：成功后以命令回读为准（事件订阅之外的兜底同步）。
 */
export const toggleDemoMask = async () => {
  try {
    await setDemoMaskState(!demoMaskState.enabled);
    demoMaskState.enabled = await getDemoMaskState();
  } catch {
    // 命令包装层已 toast 错误；状态保持不变。
  }
};

/**
 * 各窗口启动时初始化演示遮挡状态：先读一次后端基态（窗口重建场景），
 * 再订阅 `demo://mask` 事件保持跨窗口同步。幂等，可重复调用。
 */
export const initDemoMask = async () => {
  try {
    demoMaskState.enabled = await getDemoMaskState();
  } catch (error) {
    log.error("Failed to read demo mask state", error);
  }

  try {
    await listen<boolean>(TAURI_EVENT.DEMO_MASK_UPDATED, (event) => {
      demoMaskState.enabled = event.payload;
    });
  } catch (error) {
    log.error("Failed to listen demo mask event", error);
  }
};
