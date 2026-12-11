import { proxy } from "valtio";
import {
  type BatchOperationInput,
  extendPasteQueue,
  getPasteQueue,
  pasteNextFromQueue,
  type QueueSnapshot,
  removePasteQueueEntries,
  reorderPasteQueue,
} from "@/commands";

interface PasteQueueState {
  /** 队列快照；entries 空表示无队列，指示器隐藏。 */
  entries: QueueSnapshot["entries"];
  current: QueueSnapshot["current"];
}

const EMPTY_SNAPSHOT: QueueSnapshot = { current: null, entries: [] };

export const pasteQueueState = proxy<PasteQueueState>({
  current: null,
  entries: [],
});

const applySnapshot = (snapshot: QueueSnapshot) => {
  pasteQueueState.current = snapshot.current;
  pasteQueueState.entries = snapshot.entries;
};

/**
 * 从后端拉一次队列快照（指示器挂载时调用）。
 */
export const refreshPasteQueue = async () => {
  try {
    applySnapshot(await getPasteQueue());
  } catch {
    // 命令包装层已 toast；指示器保持上次状态。
  }
};

/**
 * 批量入队（多选 → 队列）；成功后更新快照并返回条目数。
 */
export const extendQueue = async (input: BatchOperationInput) => {
  const snapshot = await extendPasteQueue(input, false);

  applySnapshot(snapshot);

  return snapshot.entries.length;
};

/**
 * 粘贴队首一项（快捷键入口）；失败上抛给调用方决定是否提示。
 */
export const pasteQueueNext = async () => {
  const snapshot = await pasteNextFromQueue();

  applySnapshot(snapshot);
};

/**
 * 移除指定项 / 清空队列。
 */
export const removeQueueEntries = async (ids: string[], clear: boolean) => {
  applySnapshot(await removePasteQueueEntries(ids, clear));
};

/**
 * 重排（上移 / 下移后由 UI 给出完整顺序）。
 */
export const reorderQueue = async (ids: string[]) => {
  applySnapshot(await reorderPasteQueue(ids));
};

/**
 * 兜底清空本地快照（无后端交互，仅重置 UI）。
 */
export const resetQueueSnapshot = () => {
  applySnapshot(EMPTY_SNAPSHOT);
};
