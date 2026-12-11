import { STORAGE_ERROR_BYTES, STORAGE_WARNING_BYTES } from "../constants";

interface StorageToneClass {
  bg: string;
  text: string;
}

/**
 * 把字节数格式化成侧栏里的紧凑存储标签。
 * 对缺失 / 非法的字节数兜底为 0，避免上游字段缺失时整页渲染崩溃。
 */
export function formatBytes(bytes: number) {
  const units = ["B", "KB", "MB", "GB", "TB"];
  let size = Number.isFinite(bytes) ? bytes : 0;
  let unitIndex = 0;

  while (size >= 1024 && unitIndex < units.length - 1) {
    size /= 1024;
    unitIndex += 1;
  }

  const digits = unitIndex === 0 || size >= 10 ? 0 : 1;

  return `${size.toFixed(digits)} ${units[unitIndex]}`;
}

/**
 * 返回当前总量对应的目标档位，用于展示“当前 / 目标”。
 */
export function storageTargetBytes(totalBytes: number) {
  if (totalBytes < STORAGE_WARNING_BYTES) return STORAGE_WARNING_BYTES;

  return STORAGE_ERROR_BYTES;
}

/**
 * 按当前目标容量计算存储进度条宽度；极小占用保留一个细小的可见标记。
 */
export function storageMeterPercent(totalBytes: number) {
  if (!Number.isFinite(totalBytes) || totalBytes <= 0) return 0;

  const percent = (totalBytes / storageTargetBytes(totalBytes)) * 100;

  return Math.min(100, Math.max(0.5, percent));
}

/**
 * 按本地数据总量返回状态色：低占用绿色、中等黄色、高占用红色。
 */
export function storageToneClass(totalBytes: number): StorageToneClass {
  if (totalBytes >= STORAGE_ERROR_BYTES) {
    return { bg: "bg-ant-error", text: "text-ant-error" };
  }

  if (totalBytes >= STORAGE_WARNING_BYTES) {
    return { bg: "bg-ant-warning", text: "text-ant-warning" };
  }

  return { bg: "bg-ant-success", text: "text-ant-success" };
}
