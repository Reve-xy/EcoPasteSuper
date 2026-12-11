import type { ClipboardCategory, ClipboardGroupIcon } from "@/types/clipboard";

export const CATEGORY_GROUP_OPTIONS = [
  { icon: "i-lets-icons:file-dock", labelKey: "types.text", value: "text" },
  { icon: "i-lets-icons:img-box", labelKey: "types.image", value: "image" },
  { icon: "i-lucide:file-text", labelKey: "types.richText", value: "richText" },
  { icon: "i-lucide:link", labelKey: "types.url", value: "link" },
  {
    icon: "i-lets-icons:folder-file-alt",
    labelKey: "types.files",
    value: "files",
  },
] as const satisfies ReadonlyArray<{
  icon: ClipboardGroupIcon;
  labelKey: string;
  value: ClipboardCategory;
}>;
