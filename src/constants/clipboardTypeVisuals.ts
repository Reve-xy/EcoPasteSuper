/* @unocss-include */
import type {
  ClipboardKind,
  ClipboardSubKind,
  SyncContentCategory,
} from "@/types/clipboard";

/** 内容类型键：kind 与已知 subKind 的并集（与 Rust 采集分类一致）。 */
export type ClipboardTypeKey = ClipboardKind | ClipboardSubKind;

export interface ClipboardTypeVisual {
  key: ClipboardTypeKey;
  /** UnoCSS 颜色 token 类，折线用 `stroke="currentColor"` 复用。 */
  color: string;
  /** lucide 图标类。 */
  icon: string;
}

/**
 * 12 种内容类型的统一视觉定义（颜色 / 图标 / 顺序）。
 * 存储统计、使用统计与同步范围共用，保证类型口径一致。
 */
export const CLIPBOARD_TYPE_VISUALS: readonly ClipboardTypeVisual[] = [
  { color: "text-ant-blue-6", icon: "i-lucide:type", key: "text" },
  { color: "text-ant-orange-6", icon: "i-lucide:code-xml", key: "html" },
  { color: "text-ant-red-6", icon: "i-lucide:image", key: "image" },
  { color: "text-ant-purple-6", icon: "i-lucide:link", key: "url" },
  { color: "text-ant-gold-6", icon: "i-lucide:folder", key: "path" },
  { color: "text-ant-volcano-6", icon: "i-lucide:palette", key: "color" },
  { color: "text-ant-green-6", icon: "i-lucide:file-text", key: "rtf" },
  {
    color: "text-ant-geekblue-6",
    icon: "i-lucide:case-sensitive",
    key: "markdown",
  },
  { color: "text-ant-magenta-6", icon: "i-lucide:braces", key: "code" },
  { color: "text-ant-cyan-6", icon: "i-lucide:mail", key: "email" },
  { color: "text-ant-lime-6", icon: "i-lucide:terminal", key: "command" },
  { color: "text-ant-secondary", icon: "i-lucide:files", key: "files" },
];

export const SYNC_CONTENT_OPTIONS = CLIPBOARD_TYPE_VISUALS.map((visual) => {
  const value: SyncContentCategory =
    visual.key === "text" ? "plainText" : visual.key;
  return {
    icon: visual.icon,
    labelKey: `clipboard:types.${visual.key}`,
    value,
  };
});

/** 按类型键查找视觉定义；未知类型退回 text 的视觉。 */
export function resolveTypeVisual(key: string): ClipboardTypeVisual {
  return (
    CLIPBOARD_TYPE_VISUALS.find((visual) => {
      return visual.key === key;
    }) ?? CLIPBOARD_TYPE_VISUALS[0]
  );
}
