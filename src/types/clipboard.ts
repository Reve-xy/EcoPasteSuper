/**
 * 与 Rust `db::models::ClipboardItem` 对应（`serde(rename_all = "camelCase")`）。
 * 列表视图下 text 类型条目的 `content` / `searchText` 由 Rust 端置空，渲染走 `summary`。
 */

export type ClipboardKind = "text" | "image" | "files";

export type ClipboardSubKind =
  | "rtf"
  | "html"
  | "url"
  | "email"
  | "color"
  | "path"
  | "code"
  | "command"
  | "markdown";

/** Exact content categories used by cloud sync and device transfer in Rust. */
export type SyncContentCategory =
  | "plainText"
  | Exclude<ClipboardKind, "text">
  | ClipboardSubKind;

export type ClipboardPlatform = "macos" | "windows" | "linux";

/**
 * 右键菜单可用动作。与 Rust `ClipboardAction` 对应（`serde(rename_all = "camelCase")`）。
 * 顺序由后端给出，前端按此顺序渲染。
 */
export type ClipboardAction =
  | "paste"
  | "pasteAsPlainText"
  | "pasteAsPath"
  | "copy"
  | "sendToDevice"
  | "saveImage"
  | "openLink"
  | "cleanLink"
  | "sendEmail"
  | "revealInFinder"
  | "revealInExplorer"
  | "editContent"
  | "runCommand"
  | "pasteColorHex"
  | "pasteColorRgb"
  | "pasteColorCmyk"
  | "toggleFavorite"
  | "togglePinned"
  | "moveToGroup"
  | "editNote"
  | "editExpiry"
  | "delete";

export interface ClipboardItem {
  id: string;
  kind: ClipboardKind;
  subKind: ClipboardSubKind | null;
  /** 关键词查询且命中在摘要窗口之外时，后端生成的全文命中片段（P04）。 */
  matchSnippet?: string;
  /** subKind 为 code 时的 Shiki 语法名；其余子类型为 null。 */
  codeLanguage: string | null;
  groupId: string | null;
  sourceAppId: string | null;
  content: string;
  contentHash: string;
  searchText: string | null;
  summary: string | null;
  fileTypes: string | null;
  size: number | null;
  width: number | null;
  height: number | null;
  useCount: number;
  favoriteOrder: number | null;
  isFavorite: boolean;
  isPinned: boolean;
  isSensitive: boolean;
  platform: ClipboardPlatform;
  note: string | null;
  createdAt: string;
  updatedAt: string;
  expiresAt?: string;
  /**
   * 后端 LEFT JOIN `clipboard_apps` 顺带返回的来源应用元信息。
   * `sourceAppIconPath` 已由 Rust 命令层用 `AppIconStore` 解析为绝对路径，
   * 前端直接 `convertFileSrc(sourceAppIconPath)` 渲染。
   * `sourceAppIconFile` 是 Rust 内部解析用的原始文件名，前端通常不需要。
   */
  sourceAppName?: string;
  sourceAppIconFile?: string;
  sourceAppIconPath?: string;
  /** image 条目的缩略图绝对路径（后端预处理返回）。 */
  imageThumbnailPath?: string;
  /** files 条目的预处理条目（与 content 中路径顺序一致，数量由 Rust 按设置截断）。 */
  fileEntries?: FileEntry[];
  /** 右键菜单可用动作；顺序由 Rust 给出，前端按序渲染并按 action 查文案/快捷键。 */
  availableActions?: ClipboardAction[];
  /** sub_kind = color 时由 Rust 校验过的 CSS 颜色串（合法才存在）。 */
  colorPreview?: string;
  /** Files 卡片渲染模式，由 Rust 命令层根据 `fileEntries` 计算。 */
  filesPreviewKind?: "imagePreview" | "list";
  /** Rust 按本地时区做三档格式化的 createdAt：HH:mm / MM-DD HH:mm / YYYY-MM-DD HH:mm。 */
  displayCreatedAt?: string;
}

export interface ClipboardApp {
  filterId?: string | null;
  id: string;
  name: string;
  iconFile: string | null;
  iconPath: string | null;
  platform: ClipboardPlatform;
  createdAt: string;
  updatedAt: string;
}

export interface FileEntry {
  path: string;
  name: string;
  isDir: boolean;
  isImage: boolean;
  exists: boolean;
  iconPath?: string;
}

export type ClipboardItemSort =
  | "createdAtDesc"
  | "updatedAtDesc"
  | "favoriteOrder"
  | "useCountDesc";

export type ClipboardGroup = "all" | "text" | "image" | "files" | "favorite";

export type ClipboardRange = "all" | "favorite" | "pinned";

export type ClipboardTextFilter = "link" | "richText";

export type ClipboardCategory = ClipboardKind | ClipboardTextFilter;

export type ClipboardGroupIcon = string;

/** 时间范围筛选预设；`custom` 配合 `timeCustomDays` 使用。 */
export type ClipboardTimeFilter =
  | "all"
  | "today"
  | "last7Days"
  | "last30Days"
  | "custom";

export interface ClipboardGroupRecord {
  id: string;
  name: string;
  icon: ClipboardGroupIcon;
  isHidden: boolean;
  retentionDays: number | null;
  sortOrder: number;
  createdAt: string;
  updatedAt: string;
}

export interface ClipboardGroupInput {
  name: string;
  icon: ClipboardGroupIcon;
  isHidden: boolean;
  retentionDays: number | null;
}

export interface ClipboardItemQuery {
  kind?: ClipboardKind;
  groupId?: string;
  favorite?: boolean;
  pinned?: boolean;
  /** 列表顶部 Tab；Rust 侧翻译成 kind / favorite，前端不再手动映射。 */
  group?: ClipboardGroup;
  keyword?: string;
  sort?: ClipboardItemSort;
  /** 按来源应用过滤，接受原始应用 id 或包系列筛选 id。 */
  sourceAppId?: string;
  /** 按链接或富文本筛选文本条目。 */
  textFilter?: ClipboardTextFilter;
  /** 按采集时间过滤的下界（含），RFC3339 UTC。 */
  createdAfter?: string;
  /** 按采集时间过滤的上界（含），RFC3339 UTC。 */
  createdBefore?: string;
  limit?: number;
  offset?: number;
}

/**
 * 列表查询的一页结果，Rust 直接给出 `total` 与 `hasMore`，
 * 前端无需再用 `length === pageSize` 近似。
 */
export interface ClipboardItemPage {
  list: ClipboardItem[];
  total: number;
  hasMore: boolean;
  /** 服务端查到的条目下标和本页起始位置。 */
  anchor?: { index: number; offset: number };
}

/**
 * 备注更新结果：Rust 归一化后的 note + 是否触发 auto-favorite。
 */
export interface UpdateNoteResult {
  note: string | null;
  autoFavorited: boolean;
}
