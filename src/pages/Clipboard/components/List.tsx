import type { DragEndEvent } from "@dnd-kit/core";
import {
  closestCenter,
  DndContext,
  PointerSensor,
  useSensor,
  useSensors,
} from "@dnd-kit/core";
import {
  SortableContext,
  useSortable,
  verticalListSortingStrategy,
} from "@dnd-kit/sortable";
import { CSS } from "@dnd-kit/utilities";
import { useMount } from "ahooks";
import { Button, Empty, Spin } from "antd";
import type { TFunction } from "i18next";
import type {
  FC,
  MouseEvent as ReactMouseEvent,
  ReactNode,
  PointerEvent as ReactPointerEvent,
} from "react";
import {
  lazy,
  Suspense,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { useTranslation } from "react-i18next";
import {
  type TopItemListProps,
  Virtuoso,
  type VirtuosoHandle,
} from "react-virtuoso";
import { useSnapshot } from "valtio";
import {
  type BatchOperationInput,
  cleanClipboardItemLink,
  deleteClipboardItem,
  deleteClipboardItems,
  hideWindow,
  listClipboardGroups,
  openClipboardItemLink,
  pasteClipboardItem,
  prepareClipboardSelection,
  revealClipboardItem,
  runClipboardCommand,
  saveClipboardImageToFile,
  setClipboardItemsFavorite,
  setClipboardItemsGroup,
  setClipboardWindowBatchMode,
  toggleClipboardItemFavorite,
  toggleClipboardItemPinned,
  undoClipboardDelete,
  updateClipboardFavoriteOrder,
  updateClipboardItemGroup,
  writeColorToClipboard,
  writeTextToClipboard,
  writeToClipboard,
} from "@/commands";
import Tooltip from "@/components/Tooltip";
import VirtuosoScroller, {
  type VirtuosoScrollerChildrenProps,
  type VirtuosoScrollerRef,
} from "@/components/VirtuosoScroller";
import { TAURI_EVENT } from "@/constants/events";
import { buildItemActionLabels } from "@/constants/itemActions";
import {
  parseWindowOpenGroupId,
  WINDOW_OPEN_SELECTION_ALL,
  WINDOW_OPEN_SELECTION_PRESERVE,
} from "@/constants/windowOpenSelection";
import { WINDOW_LABEL } from "@/constants/windows";
import { useAppReducedMotion } from "@/hooks/useAppReducedMotion";
import { useClipboardItems } from "@/hooks/useClipboardItems";
import { useKeyboardEvent } from "@/hooks/useKeyboardEvent";
import { useTauriListen } from "@/hooks/useTauriListen";
import { clipboardStatsState } from "@/stores/clipboardStats";
import { clipboardViewState } from "@/stores/clipboardView";
import { extendQueue, pasteQueueNext } from "@/stores/pasteQueue";
import { settingsState } from "@/stores/settings";
import type {
  ClipboardAction,
  ClipboardCategory,
  ClipboardGroupRecord,
  ClipboardItem,
  ClipboardKind,
  ClipboardRange,
  ClipboardTimeFilter,
} from "@/types/clipboard";
import type { ItemAction } from "@/types/settings";
import { cn } from "@/utils/cn";
import { getMessageApi, getModalApi } from "@/utils/feedback";
import { isMac } from "@/utils/is";
import type { WindowVisibilityPayload } from "../hooks/previewController";
import {
  isSpaceKey,
  useClipboardPreviewController,
} from "../hooks/useClipboardPreviewController";
import BatchActionBar, { BatchActionBarSpacer } from "./BatchActionBar";
import ClipboardCard from "./cards/ClipboardCard";
import ExpiryModal from "./ExpiryModal";
import MergeCopyModal from "./MergeCopyModal";
import NoteModal from "./NoteModal";
import SendDeviceModal from "./SendDeviceModal";

/** 前 10 项的快捷键：index 0-8 对应 1-9，index 9 对应 0 */
const KEY_HINTS = ["1", "2", "3", "4", "5", "6", "7", "8", "9", "0"];
const QUICK_PASTE_KEYS = new Set(KEY_HINTS);
const EditModal = lazy(() => {
  return import("./EditModal");
});

interface ActiveSelection {
  id: string;
  viaHover: boolean;
}

/**
 * 多选状态：ids = 手动勾选的显式集合；session = 「全选筛选结果」的后端
 * 会话（总数 + 排除集合，排除外的冻结目标都算选中）。
 */
type BatchSelection =
  | { mode: "ids"; ids: Set<string> }
  | {
      mode: "session";
      sessionId: string;
      total: number;
      excluded: Set<string>;
    };

/** 当前选择的条数（会话模式 = 冻结总数 - 排除数）。 */
function getBatchSelectionCount(selection: BatchSelection | null) {
  if (!selection) return 0;

  if (selection.mode === "ids") return selection.ids.size;

  return Math.max(0, selection.total - selection.excluded.size);
}

/** 卡片勾选态：会话模式下默认选中，除非被显式排除。 */
function isBatchItemSelected(
  selection: BatchSelection | null,
  id: string,
): boolean {
  if (!selection) return false;

  if (selection.mode === "ids") return selection.ids.has(id);

  return !selection.excluded.has(id);
}

/** 查询指纹（N06）：请求与响应各算一次，不一致即丢弃响应。 */
function buildQueryVersion(query: Record<string, unknown>) {
  return JSON.stringify(query);
}

interface ClipboardUpdatedPayload {
  cleanup?: number;
  deduplicated?: boolean;
  id?: string;
  imported?: boolean;
  kind?: ClipboardKind;
}

interface ClipboardMenuActionPayload {
  action: ClipboardAction;
  groupId?: string;
  itemId: string;
}

interface ListProps {
  recycleBinOpen: boolean;
}

/** 滚动超过该像素距离后显示「回到顶部」按钮（约两屏卡片高度）。 */
const BACK_TO_TOP_THRESHOLD = 600;

/**
 * 剪贴板历史列表：虚拟滚动 + 分类型卡片 + 可视范围分页加载，
 * 跟随关键词（Header 已防抖）检索。
 */
const List: FC<ListProps> = (props) => {
  const { recycleBinOpen } = props;
  const { t } = useTranslation("clipboard");
  const shouldReduceMotion = useAppReducedMotion();
  const [activeSelection, setActiveSelection] =
    useState<ActiveSelection | null>(null);
  const selectedId = activeSelection?.id ?? null;
  // 多选模式：null = 未开启；ids = 手动勾选集合；session = 「全选筛选结果」
  // 的后端会话（前端只持有标识 / 总数 / 排除集合，不取回 ID 全集）。
  const [batchSelection, setBatchSelection] = useState<BatchSelection | null>(
    null,
  );
  const [batchMenuOpen, setBatchMenuOpen] = useState(false);
  const [mergeCopyTarget, setMergeCopyTarget] =
    useState<BatchOperationInput | null>(null);
  const [firstVisibleIndex, setFirstVisibleIndex] = useState(0);
  const [isModifierPressed, setIsModifierPressed] = useState(false);
  const [customGroups, setCustomGroups] = useState<ClipboardGroupRecord[]>([]);
  const [noteTarget, setNoteTarget] = useState<ClipboardItem | null>(null);
  const [editTarget, setEditTarget] = useState<{
    item: ClipboardItem;
    readOnly: boolean;
  } | null>(null);
  const [expiryTarget, setExpiryTarget] = useState<ClipboardItem | null>(null);
  const [sendTarget, setSendTarget] = useState<string | null>(null);
  const closeSend = () => {
    setSendTarget(null);
  };
  const [showBackToTop, setShowBackToTop] = useState(false);
  const virtuosoRef = useRef<VirtuosoHandle>(null);
  const bridgeScrollerRef = useRef<
    VirtuosoScrollerChildrenProps["scrollerRef"] | null
  >(null);
  const [listScroller, setListScroller] = useState<HTMLElement | null>(null);
  const [reopenAnchor, setReopenAnchor] = useState<{
    index: number;
    offset: number;
  } | null>(null);
  const isAtTopRef = useRef(true);
  const batchAnchorIndexRef = useRef<number | null>(null);
  // N06：prepare 响应回来时核对「仍在批量模式 + 查询未变」，旧响应直接丢弃。
  const batchModeRef = useRef(false);
  const itemElementMapRef = useRef(new Map<string, HTMLDivElement>());
  const closePreviewRef = useRef<(reason: string) => void>(() => {});
  const displaySettingsMountedRef = useRef(false);
  const keywordRef = useRef("");
  const reloadCurrentRangeRef = useRef<() => void>(() => {});
  const deferredReloadRef = useRef(false);
  const reopenRefreshRef = useRef(false);
  // 剪贴板窗口启动即隐藏，初值取 false；首个 `window://visibility` show 事件会翻正。
  // dormant（隐藏）期间到达的剪贴板更新一律延后，不 reload 隐藏窗口。
  const clipboardWindowVisibleRef = useRef(false);

  const snapshot = useSnapshot(clipboardViewState);
  const settings = useSnapshot(settingsState);
  const isBatchMode = batchSelection !== null;
  const batchCount = getBatchSelectionCount(batchSelection);
  const {
    category,
    keyword,
    groupId,
    range,
    sourceAppId,
    timeCustomDays,
    timeFilter,
  } = snapshot;
  const hasActiveFilters = sourceAppId !== null || timeFilter !== "all";
  // 时间下界按筛选值 memo：每次 render 重算会产生新字符串导致查询 effect 反复触发。
  const createdAfter = useMemo(() => {
    return resolveTimeFilterStart(timeFilter, timeCustomDays);
  }, [timeFilter, timeCustomDays]);
  const autoPaste = settings.clipboard.content.autoPaste;
  const middleClick = settings.clipboard.content.middleClick;
  const display = settings.clipboard.display;
  const favoriteManualSort = settings.clipboard.content.favoriteManualSort;
  const sort =
    range === "favorite" && favoriteManualSort
      ? ("favoriteOrder" as const)
      : settings.clipboard.content.sort;
  const sortableFavorite = range === "favorite" && favoriteManualSort;
  const redactSecrets = settings.clipboard.sensitive.redactSecrets;
  const quickActions = settings.clipboard.content.itemActions;
  const deleteFavoriteItems = settings.clipboard.content.deleteFavoriteItems;
  const deletePinnedItems = settings.clipboard.content.deletePinnedItems;
  const deleteFavoriteItemsOnlyInFavoriteGroup =
    settings.clipboard.content.deleteFavoriteItemsOnlyInFavoriteGroup;
  const { fileMaxCount } = display;
  const showOriginalPreview = settings.clipboard.content.showOriginalPreview;
  const quickActionLabels = buildItemActionLabels(t);
  const currentGroupName = getCurrentGroupName(customGroups, groupId);

  // 列表查询条件：传给 hook,也是「全选筛选结果」冻结给后端的同一份条件。
  const query = useMemo(() => {
    const isTextFilter = category === "link" || category === "richText";

    return {
      createdAfter,
      favorite: range === "favorite" ? true : void 0,
      groupId: groupId ?? void 0,
      keyword,
      kind: isTextFilter ? void 0 : (category ?? void 0),
      pinned: range === "pinned" ? true : void 0,
      sort,
      sourceAppId: sourceAppId ?? void 0,
      textFilter: isTextFilter ? category : void 0,
    };
  }, [createdAfter, range, groupId, keyword, category, sort, sourceAppId]);
  // 异步回调里读取「当前查询」的镜像（N06 丢弃过期响应的核对依据）。
  const queryRef = useRef(query);
  queryRef.current = query;

  /** 退出多选并重置选区与菜单。 */
  const exitBatchMode = useCallback(() => {
    batchModeRef.current = false;
    batchAnchorIndexRef.current = null;
    setBatchSelection(null);
    setBatchMenuOpen(false);
    setMergeCopyTarget(null);
  }, []);

  const {
    findItemById,
    getItem,
    getItemIndexById,
    getLoadedItems,
    initialFailed,
    loadRange,
    loadedInitial,
    loading,
    patchItemById,
    reload,
    reloadAroundItem,
    reloadCurrentRange,
    removeItemById,
    removeItemsByIds,
    total,
  } = useClipboardItems(query);
  // 筛选条件变化后退出批量模式：已选集合是旧查询的产物，跨查询保留不可解释。
  // `query` 按过滤依赖 memo，身份变化即筛选变化。
  const prevQueryRef = useRef(query);
  useEffect(() => {
    if (prevQueryRef.current === query) return;

    prevQueryRef.current = query;
    exitBatchMode();
  }, [query, exitBatchMode]);
  useEffect(() => {
    batchModeRef.current = batchSelection !== null;
    void setClipboardWindowBatchMode(batchSelection !== null);
  }, [batchSelection]);
  const topItemCount = countLeadingPinnedItems(getItem);
  useLayoutEffect(() => {
    if (!reopenAnchor) return;

    if (clipboardWindowVisibleRef.current) {
      virtuosoRef.current?.scrollToIndex({
        align: "start",
        behavior: "auto",
        ...reopenAnchor,
      });
    }
    setReopenAnchor(null);
  }, [reopenAnchor]);
  const selectItem = (id: string | null) => {
    setActiveSelection(id === null ? null : { id, viaHover: false });
  };

  const selectHoveredItem = (id: string) => {
    // 显式选中（点击、键盘）不被鼠标划过覆盖，否则回车粘贴的是鼠标最后扫过的那条。
    if (activeSelection && !activeSelection.viaHover) return;

    setActiveSelection({ id, viaHover: true });
  };

  const {
    closeHoverPreviewForScroll,
    closePreview,
    handleItemPointerEnter,
    handleItemPointerLeave,
    handleItemPointerMove,
    handleKeyboardPreviewMove,
    handlePreviewAreaPointerLeave,
    handlePreviewSpaceDown,
    previewSession,
  } = useClipboardPreviewController({
    getActiveItem,
    itemElementMapRef,
    onHoverSelect: selectHoveredItem,
  });
  closePreviewRef.current = closePreview;

  const dragSensors = useSensors(
    useSensor(PointerSensor, {
      activationConstraint: { distance: 6 },
    }),
  );

  /**
   * 拖拽排序结束：按可视顺序提交全量 id 列表，Rust 重排后整页刷新。
   * 仅覆盖当前已加载页；收藏数超出已加载量时以已加载部分的顺序为准。
   */
  const handleSortDragEnd = async (event: DragEndEvent) => {
    const { active, over } = event;
    if (!over || active.id === over.id) return;

    const ids: string[] = [];
    for (let index = 0; ; index++) {
      const item = getItem(index);
      if (!item) break;

      ids.push(item.id);
    }

    const from = ids.indexOf(String(active.id));
    const to = ids.indexOf(String(over.id));
    if (from === -1 || to === -1 || from === to) return;

    const next = ids.slice();
    const [moved] = next.splice(from, 1);
    next.splice(to, 0, moved);

    await updateClipboardFavoriteOrder(next);
    await reloadCurrentRangeRef.current?.();
  };
  reloadCurrentRangeRef.current = reloadCurrentRange;

  // 把 Rust 返回的同过滤下总数同步给 Footer（共享 store），避免 Footer 单独 IPC 计数。
  useEffect(() => {
    if (loadedInitial) clipboardStatsState.total = total;
  }, [loadedInitial, total]);

  // biome-ignore lint/correctness/useExhaustiveDependencies: snapshot 作触发器，不需在回调内读取
  useEffect(() => {
    setActiveSelection(null);
    exitBatchMode();
    if (keywordRef.current !== keyword) keywordRef.current = keyword;
    deferredReloadRef.current = false;
    closePreview("filterChange");
  }, [snapshot, exitBatchMode]);

  // biome-ignore lint/correctness/useExhaustiveDependencies: 仅按影响列表 payload 的展示设置触发重拉，函数引用用 ref 读取最新值
  useEffect(() => {
    if (!displaySettingsMountedRef.current) {
      displaySettingsMountedRef.current = true;
      return;
    }

    closePreviewRef.current("displaySettingChange");
    reloadCurrentRangeRef.current();
  }, [fileMaxCount, redactSecrets]);

  /**
   * 从 Rust 拉取自定义分组，用于空状态展示当前分组名称。
   */
  const loadGroups = async () => {
    const groups = await listClipboardGroups();

    setCustomGroups(groups);
  };

  /**
   * 首次挂载时拉取分组名称。
   */
  useMount(() => {
    void loadGroups();
  });

  /**
   * 自定义分组变化后同步刷新空状态文案可用的分组名。
   */
  const handleGroupsUpdated = () => {
    void loadGroups();
  };

  useTauriListen(TAURI_EVENT.CLIPBOARD_GROUPS_UPDATED, handleGroupsUpdated);

  /**
   * 收到剪贴板更新：仅在列表位于顶部时刷新；否则延后到用户回到顶部后再刷新，
   * 避免打断当前浏览位置。
   * 用 ref 读取最新滚动位置，规避闭包陷旧值（事件订阅只挂载一次）。
   */
  const handleClipboardUpdated = (payload: ClipboardUpdatedPayload) => {
    // 剪贴板窗口隐藏（冻结态）期间不立即 reload：只记 pending，避免隐藏期间频繁复制触发反复 IPC + 重渲染。
    if (!clipboardWindowVisibleRef.current) {
      deferredReloadRef.current = true;
      return;
    }

    if (payload.cleanup !== void 0) {
      closePreview("cleanup");
      setActiveSelection(null);
      deferredReloadRef.current = false;
      if (clipboardStatsState.total !== null) {
        clipboardStatsState.total = Math.max(
          clipboardStatsState.total - payload.cleanup,
          0,
        );
      }
      requestReloadAtTop();
      return;
    }

    if (payload.imported) {
      closePreview("backupImport");
      setActiveSelection(null);
      requestReloadAtTop();
      return;
    }

    if (payload.deduplicated) {
      if (
        !shouldRefreshCurrentGroup(
          clipboardViewState.range,
          clipboardViewState.category,
          clipboardViewState.groupId,
          payload.kind,
        )
      ) {
        return;
      }

      requestReloadAtTop();
      return;
    }

    if (
      !shouldRefreshCurrentGroup(
        clipboardViewState.range,
        clipboardViewState.category,
        clipboardViewState.groupId,
        payload.kind,
      )
    ) {
      return;
    }

    requestReloadAtTop();
  };

  useTauriListen<ClipboardUpdatedPayload>(
    TAURI_EVENT.CLIPBOARD_UPDATED,
    (event) => {
      handleClipboardUpdated(event.payload);
    },
  );

  /**
   * 剪贴板窗口显隐变化：更新可见性镜像；显示时按偏好重置分组与滚动位置。
   * 可见性 ref 供 `handleClipboardUpdated` 判断是否处于冻结态——隐藏期间只记 pending，不立即 reload。
   */
  const handleWindowVisibility = (event: {
    payload: WindowVisibilityPayload;
  }) => {
    const { label, visible } = event.payload;
    if (label !== WINDOW_LABEL.CLIPBOARD) return;

    clipboardWindowVisibleRef.current = visible;
    if (!visible) {
      setMergeCopyTarget(null);
      return;
    }

    // 关闭「打开时回到顶部」时下面的逻辑会提前返回。列表本来就停在顶部的话，隐藏期间攒下的
    // 刷新请求没有机会消费（「在顶部」状态不会变化），新复制的内容要切分类才出现。
    if (isAtTopRef.current) {
      consumeDeferredReloadAtTop();
    }

    const {
      scrollToTopOnOpen,
      selectCategoryOnOpen,
      selectGroupOnOpen,
      selectRangeOnOpen,
    } = settings.clipboard.window;
    const shouldResetSelection =
      selectRangeOnOpen !== WINDOW_OPEN_SELECTION_PRESERVE ||
      selectCategoryOnOpen !== WINDOW_OPEN_SELECTION_PRESERVE ||
      selectGroupOnOpen !== WINDOW_OPEN_SELECTION_PRESERVE;
    if (!scrollToTopOnOpen && !shouldResetSelection) {
      if (!isAtTopRef.current) void refreshReopenedList();
      return;
    }

    closePreview("windowOpenReset");

    if (selectRangeOnOpen !== WINDOW_OPEN_SELECTION_PRESERVE) {
      clipboardViewState.range = selectRangeOnOpen;
    }

    if (selectCategoryOnOpen === WINDOW_OPEN_SELECTION_ALL) {
      clipboardViewState.category = null;
    } else if (selectCategoryOnOpen !== WINDOW_OPEN_SELECTION_PRESERVE) {
      clipboardViewState.category = selectCategoryOnOpen;
    }

    const openGroupId = parseWindowOpenGroupId(selectGroupOnOpen);
    if (selectGroupOnOpen === WINDOW_OPEN_SELECTION_ALL) {
      clipboardViewState.groupId = null;
    } else if (openGroupId) {
      clipboardViewState.groupId = openGroupId;
    }

    if (!scrollToTopOnOpen) return;

    setActiveSelection(null);
    virtuosoRef.current?.scrollToIndex({ behavior: "auto", index: 0 });
    consumeDeferredReloadAtTop();
  };

  useTauriListen<WindowVisibilityPayload>(
    TAURI_EVENT.WINDOW_VISIBILITY,
    handleWindowVisibility,
  );

  /** 重新打开中段列表时，让当前可见的首条普通卡片在刷新后留在原处。 */
  async function refreshReopenedList() {
    if (
      !listScroller ||
      !deferredReloadRef.current ||
      reopenRefreshRef.current
    ) {
      return;
    }

    const item = getItem(Math.max(firstVisibleIndex, topItemCount));
    const row =
      item && itemElementMapRef.current.get(item.id)?.closest("[data-index]");
    if (!item || !row || listScroller.clientHeight === 0) return;

    const sticky = listScroller.querySelector("[data-clipboard-sticky-items]");
    const top = listScroller.getBoundingClientRect().top;
    const offset =
      (sticky?.getBoundingClientRect().height ?? 0) +
      top -
      row.getBoundingClientRect().top;
    const scrollTop = listScroller.scrollTop;

    reopenRefreshRef.current = true;
    deferredReloadRef.current = false;
    const index = await reloadAroundItem(item.id, () => {
      return (
        clipboardWindowVisibleRef.current &&
        Math.abs(listScroller.scrollTop - scrollTop) < 1
      );
    });
    reopenRefreshRef.current = false;
    if (index === null) {
      deferredReloadRef.current = true;
      return;
    }

    batchAnchorIndexRef.current = null;
    setReopenAnchor({ index, offset });
  }

  /**
   * 删除 / 收藏 / 备注命令均不广播 clipboard://updated，故就地改本地镜像，
   * 避免整页 reload 打断滚动与选中态。
   */
  const removeItem = (id: string) => {
    removeItemById(id);
  };

  const patchItem = (id: string, patch: Partial<ClipboardItem>) => {
    patchItemById(id, patch);
  };

  /**
   * 收藏切换后：favorite 分组下取消收藏的条目应即时移出列表，其余分组仅更新标记。
   */
  const handleFavoriteToggled = (id: string, isFavorite: boolean) => {
    if (range === "favorite" && !isFavorite) {
      removeItem(id);
      return;
    }

    patchItem(id, { isFavorite });
  };

  /**
   * 备注保存后同步本地镜像；后端可能因 autoFavorite 设置联动收藏，故一并回填。
   */
  const handleNoteSaved = (
    id: string,
    note: string | null,
    autoFavorited: boolean,
  ) => {
    patchItem(id, autoFavorited ? { isFavorite: true, note } : { note });
  };

  const handleCloseNote = () => {
    setNoteTarget(null);
  };

  /**
   * 打开条目备注编辑框；若该条正在预览，先关闭预览避免窗口层级互相遮挡。
   */
  const handleOpenNote = (item: ClipboardItem, reason: string) => {
    if (previewSession?.itemId === item.id) closePreview(reason);

    setNoteTarget(item);
  };

  /**
   * 打开二次编辑弹窗。
   */
  const handleOpenEdit = (item: ClipboardItem, reason: string) => {
    if (previewSession?.itemId === item.id) closePreview(reason);

    setEditTarget({ item, readOnly: false });
  };

  /** Opens an interactive full-text view without changing hover preview. */
  const handleViewText = (item: ClipboardItem) => {
    closePreview("viewFullText");
    setEditTarget({ item, readOnly: true });
  };

  /**
   * 编辑保存后同步本地镜像（保留分页位置，整条替换）。
   */
  const handleEditSaved = (updated: ClipboardItem) => {
    patchItemById(updated.id, updated);
    setEditTarget(null);
  };

  const handleCloseEdit = () => {
    setEditTarget(null);
  };

  /**
   * 右键菜单移动分组后同步本地镜像；当前分组视图下移出其它分组时直接移除。
   */
  const handleMoveToGroup = async (
    item: ClipboardItem,
    nextGroupId: string,
  ) => {
    if (previewSession?.itemId === item.id) closePreview("moveToGroup");

    await updateClipboardItemGroup(item.id, nextGroupId);

    if (groupId !== null && groupId !== nextGroupId) {
      removeItem(item.id);
      return;
    }

    patchItem(item.id, { groupId: nextGroupId });
  };

  /**
   * 读取当前选中项。无显式选中时，优先取当前可视范围第一项。
   */
  function getActiveItem() {
    if (total === 0) return null;

    if (selectedId === null) {
      return getItem(firstVisibleIndex) ?? getItem(0);
    }

    return findItemById(selectedId);
  }

  /**
   * 注册虚拟列表项对应的 DOM 节点，预览打开时用它采集 anchor rect。
   */
  const registerItemElement = (id: string) => {
    return (node: HTMLDivElement | null) => {
      if (node) {
        itemElementMapRef.current.set(id, node);
        return;
      }

      itemElementMapRef.current.delete(id);
    };
  };

  /**
   * 快捷键触发的删除：复用 `deleteClipboardItem` 内置的二次确认弹窗，
   * 仅当用户确认且 Rust 删除成功时才同步本地镜像。
   */
  const handleShortcutDelete = async (id: string) => {
    const target = findItemById(id);

    if (!target || !canDeleteItem(target)) return;

    if (previewSession?.itemId === id) closePreview("delete");

    const deleted = await deleteClipboardItem(
      id,
      target.isFavorite,
      target.isPinned,
    );

    if (!deleted) return;
    if (deleted.recoveryId) {
      showUndoToast(deleted.recoveryId, t);
    }

    selectItem(
      getSelectedIdAfterDelete(
        getItem,
        getItemIndexById,
        firstVisibleIndex,
        selectedId,
        id,
      ),
    );
    removeItem(id);
  };

  /**
   * 快捷键触发的收藏切换：读当前项的 isFavorite 计算下一态，
   * Rust 返回真实状态后走统一的 `handleFavoriteToggled`（favorite 分组内取消会移除）。
   */
  const handleShortcutToggleFavorite = async (id: string) => {
    const current = findItemById(id);

    if (!current) return;

    const next = await toggleClipboardItemFavorite(id, !current.isFavorite);

    handleFavoriteToggled(id, next);
  };

  /**
   * 切换条目置顶态；置顶影响排序，成功后刷新当前范围以继续信任后端顺序。
   */
  const handleTogglePinned = async (id: string) => {
    const current = findItemById(id);

    if (!current) return;

    const next = await toggleClipboardItemPinned(id, !current.isPinned);

    patchItem(id, { isPinned: next });
    reloadCurrentRange();
  };

  /**
   * 打开合并选项时冻结本次目标，沿用多选记录原有的合并顺序。
   */
  const openMergeCopy = () => {
    if (batchCount === 0) return;

    const input = buildBatchInput();
    if (!input) return;

    closePreview("mergeCopy");
    setMergeCopyTarget(input);
  };

  const closeMergeCopy = () => {
    setMergeCopyTarget(null);
  };

  /**
   * 加入粘贴队列（F02）：当前选择整体入队；快捷键逐项粘贴。
   * 走 pasteQueue store，顶栏指示器同步刷新。
   */
  const handleBatchQueuePaste = async () => {
    if (batchCount === 0) return;

    const input = buildBatchInput();
    if (!input) return;

    const count = await extendQueue(input);
    getMessageApi().success(t("batch.queued", { count }));
    exitBatchMode();
  };

  /**
   * 多选勾选切换：Ctrl/Cmd+点击进入多选并切换单条；Shift+点击从锚点连选；
   * 多选模式下普通点击也切换勾选（不再触发粘贴 / 复制）。
   * 会话模式下未勾选的卡片进入排除集合——操作只作用于会话冻结的目标减去排除。
   */
  const toggleBatchSelection = (
    item: ClipboardItem,
    index: number,
    extend: boolean,
  ) => {
    setBatchSelection((prev) => {
      if (prev?.mode === "session") {
        const excluded = new Set(prev.excluded);

        if (extend && batchAnchorIndexRef.current !== null) {
          const anchor = batchAnchorIndexRef.current;
          const start = Math.min(anchor, index);
          const end = Math.max(anchor, index);

          for (let i = start; i <= end; i += 1) {
            const target = getItem(i);
            if (target) excluded.delete(target.id);
          }
        } else if (excluded.has(item.id)) {
          excluded.delete(item.id);
        } else {
          excluded.add(item.id);
        }

        return { ...prev, excluded };
      }

      const ids = new Set(prev?.mode === "ids" ? prev.ids : []);

      if (extend && batchAnchorIndexRef.current !== null) {
        const anchor = batchAnchorIndexRef.current;
        const start = Math.min(anchor, index);
        const end = Math.max(anchor, index);

        for (let i = start; i <= end; i += 1) {
          const target = getItem(i);
          if (target) ids.add(target.id);
        }
      } else if (ids.has(item.id)) {
        ids.delete(item.id);
      } else {
        ids.add(item.id);
      }

      return { ids, mode: "ids" };
    });

    batchAnchorIndexRef.current = index;
  };

  /** 当前选择的批量命令目标（显式 ID 或选择会话 + 排除）。 */
  const buildBatchInput = (): BatchOperationInput | null => {
    if (!batchSelection) return null;

    if (batchSelection.mode === "ids") {
      return { ids: [...batchSelection.ids] };
    }

    return {
      excludedIds: [...batchSelection.excluded],
      selectionSessionId: batchSelection.sessionId,
    };
  };

  /**
   * 批量收藏 / 取消收藏；favorite 分组下取消收藏的条目移出当前列表，
   * 其余视图仅更新标记。会话模式下不持有完整 ID，直接刷新当前范围。
   */
  const handleBatchFavorite = async (favorite: boolean) => {
    if (batchCount === 0) return;

    const input = buildBatchInput();
    if (!input) return;

    await setClipboardItemsFavorite(input, favorite);

    if (batchSelection?.mode === "ids") {
      const ids = [...batchSelection.ids];

      if (!favorite && range === "favorite") {
        removeItemsByIds(ids);
        exitBatchMode();
        return;
      }

      for (const id of ids) {
        patchItem(id, { isFavorite: favorite });
      }
    }

    exitBatchMode();
    reloadCurrentRange();
  };

  /**
   * 批量删除：目标为显式 ID 或选择会话，保护规则由后端在最终 DELETE 内校验；
   * 确认弹窗在命令封装内。部分成功时把剩余集合保留为显式选择（重试入口），
   * 已完成部分立即刷新——重试不会重复执行已成功批次。
   */
  const handleBatchDelete = async () => {
    if (batchCount === 0) return;

    const input = buildBatchInput();
    if (!input) return;

    const result = await deleteClipboardItems(input, batchCount);

    if (!result) return;

    if (result.remainingIds.length > 0) {
      setBatchSelection({ ids: new Set(result.remainingIds), mode: "ids" });
    } else {
      exitBatchMode();
    }

    if (result.succeededCount > 0) {
      if (result.recoveryId) {
        showUndoToast(result.recoveryId, t);
      }
      reloadCurrentRange();
    }
  };

  const closeExpiry = () => {
    setExpiryTarget(null);
  };

  const handleExpirySaved = (id: string, expiresAt: string | null) => {
    patchItem(id, { expiresAt: expiresAt ?? void 0 });
    closeExpiry();
  };

  /**
   * 批量移动分组；当前分组视图下移出到其它分组 / 未分组时条目移出当前列表。
   * 会话模式下不持有完整 ID，直接刷新当前范围。
   */
  const handleBatchMoveGroup = async (targetGroupId: string | null) => {
    if (batchCount === 0) return;

    const input = buildBatchInput();
    if (!input) return;

    await setClipboardItemsGroup(input, targetGroupId);

    if (batchSelection?.mode === "ids") {
      const ids = [...batchSelection.ids];

      if (groupId !== null && groupId !== targetGroupId) {
        removeItemsByIds(ids);
        exitBatchMode();
        return;
      }

      for (const id of ids) {
        patchItem(id, { groupId: targetGroupId });
      }
    }

    exitBatchMode();
    reloadCurrentRange();
  };

  /**
   * 全选已加载记录：按缓存里实际持有的条目收集（缓存淘汰留有空洞，
   * 不能从索引 0 连续遍历），已滚出缓存的记录不被纳入。会替换会话模式。
   */
  const handleBatchSelectAllLoaded = () => {
    const ids = new Set<string>();

    for (const item of getLoadedItems()) {
      ids.add(item.id);
    }

    setBatchSelection({ ids, mode: "ids" });
  };

  /**
   * 全选筛选结果：把当前查询条件冻结交给 Rust 创建选择会话（N07，后端持有
   * 有界集合，前端只取标识与计数）。响应回来时核对查询与批量模式（N06），
   * 旧响应直接丢弃，不复活旧集合。
   */
  const handleBatchSelectAllFiltered = async () => {
    const versionAtRequest = buildQueryVersion(queryRef.current);
    const snapshot = await prepareClipboardSelection(
      queryRef.current,
      versionAtRequest,
    );

    if (!batchModeRef.current) return;
    if (buildQueryVersion(queryRef.current) !== versionAtRequest) return;

    setBatchSelection({
      excluded: new Set(),
      mode: "session",
      sessionId: snapshot.sessionId,
      total: snapshot.count,
    });
  };

  /**
   * 按当前条目后端声明的可用动作执行“打开”：链接 / 邮箱 / 定位文件共用 Cmd/Ctrl+O。
   */
  const handleShortcutOpen = async (
    item: ClipboardItem,
    action: ClipboardAction,
  ) => {
    if (previewSession?.itemId === item.id) closePreview("shortcutOpen");

    switch (action) {
      case "openLink":
        await openClipboardItemLink(item.id, false);
        return;
      case "sendEmail":
        await openClipboardItemLink(item.id, true);
        return;
      case "revealInFinder":
      case "revealInExplorer":
        await revealClipboardItem(item.id);
        return;
      default:
        return;
    }
  };

  /**
   * 清理链接跟踪参数（E06）：服务端取完整 URL 清理后弹预览确认，
   * 确认即把清理结果写回剪贴板（由采集监听自然生成新记录）。
   */
  const handleCleanLink = async (target: ClipboardItem) => {
    const view = await cleanClipboardItemLink(target.id);
    const unchanged = view.cleanedUrl === view.originalUrl;

    getModalApi().confirm({
      cancelText: t("common:actions.cancel"),
      centered: true,
      content: (
        <div className="flex flex-col gap-2">
          {view.skippedBySignature ? (
            <p className="text-ant-warning text-xs">{t("cleanLink.skipped")}</p>
          ) : null}

          {unchanged && !view.skippedBySignature ? (
            <p className="text-xs">{t("cleanLink.nothingRemoved")}</p>
          ) : null}

          <div className="flex flex-col gap-1">
            <span className="text-ant-secondary text-xs">
              {t("cleanLink.original")}
            </span>
            <div className="break-all rounded-1 bg-ant-fill-secondary p-1.5 font-mono text-xs">
              {view.originalUrl}
            </div>
          </div>

          {unchanged ? null : (
            <div className="flex flex-col gap-1">
              <span className="text-ant-secondary text-xs">
                {t("cleanLink.cleaned")}
              </span>
              <div className="break-all rounded-1 bg-ant-fill-secondary p-1.5 font-mono text-xs">
                {view.cleanedUrl}
              </div>
            </div>
          )}

          {view.removedParams.length > 0 ? (
            <p className="text-ant-secondary text-xs">
              {t("cleanLink.removed", {
                params: view.removedParams.join(", "),
              })}
            </p>
          ) : null}
        </div>
      ),
      okButtonProps: { disabled: unchanged },
      okText: t("cleanLink.copyCleaned"),
      onOk: async () => {
        await writeTextToClipboard(view.cleanedUrl);
        getMessageApi().success(t("cleanLink.copied"));
      },
      title: t("cleanLink.title"),
    });
  };

  /**
   * Rust 右键菜单点击事件：携带 `{action, itemId}`。
   * 用 ref 持续指向「当前 render 的派发函数」，规避 `useTauriListen` 只在挂载时
   * 抓一次闭包导致的状态过期（同款做法见 `handleClipboardUpdated`）。
   */
  const handleMenuActionRef = useRef<
    (payload: ClipboardMenuActionPayload) => void
  >(() => {});
  handleMenuActionRef.current = (payload) => {
    const { action, groupId: targetGroupId, itemId } = payload;
    const target = findItemById(itemId);

    if (!target) return;

    switch (action) {
      case "paste":
        closePreview("paste");
        pasteClipboardItem(target.id, false);
        return;
      case "pasteAsPlainText":
      case "pasteAsPath":
        closePreview("pastePlain");
        pasteClipboardItem(target.id, true);
        return;
      case "copy":
        if (previewSession?.itemId === target.id) closePreview("copy");
        writeToClipboard(target.id, false);
        return;
      case "saveImage":
        if (previewSession?.itemId === target.id) closePreview("saveImage");
        saveClipboardImageToFile(target.id);
        return;
      case "sendToDevice":
        closePreview("sendToDevice");
        setSendTarget(target.id);
        return;
      case "openLink":
        if (previewSession?.itemId === target.id) closePreview("openLink");
        openClipboardItemLink(target.id, false);
        return;
      case "cleanLink":
        if (previewSession?.itemId === target.id) closePreview("cleanLink");
        void handleCleanLink(target);
        return;
      case "sendEmail":
        if (previewSession?.itemId === target.id) closePreview("sendEmail");
        openClipboardItemLink(target.id, true);
        return;
      case "pasteColorHex":
        writeColorToClipboard(target.id, "hex");
        return;
      case "pasteColorRgb":
        writeColorToClipboard(target.id, "rgb");
        return;
      case "pasteColorCmyk":
        writeColorToClipboard(target.id, "cmyk");
        return;
      case "runCommand":
        runClipboardCommand(target.id);
        return;
      case "revealInFinder":
      case "revealInExplorer":
        if (previewSession?.itemId === target.id) closePreview("reveal");
        revealClipboardItem(target.id);
        return;
      case "toggleFavorite":
        handleShortcutToggleFavorite(target.id);
        return;
      case "togglePinned":
        handleTogglePinned(target.id);
        return;
      case "moveToGroup":
        if (!targetGroupId) return;

        void handleMoveToGroup(target, targetGroupId);
        return;
      case "editContent":
        handleOpenEdit(target, "editContent");
        return;
      case "editNote":
        handleOpenNote(target, "editNote");
        return;
      case "editExpiry":
        closePreview("editExpiry");
        setExpiryTarget(target);
        return;
      case "delete":
        if (!canDeleteItem(target)) return;

        handleShortcutDelete(target.id);
        return;
    }
  };

  const handleMenuActionEvent = (event: { payload: unknown }) => {
    handleMenuActionRef.current(event.payload as ClipboardMenuActionPayload);
  };

  useTauriListen(TAURI_EVENT.CLIPBOARD_MENU_ACTION, handleMenuActionEvent);

  const handleKeyDown = (event: KeyboardEvent) => {
    const eventModifierPressed = isMac ? event.metaKey : event.ctrlKey;

    // URL 进入链接态会替换正文节点，保留已有选区供 Ctrl/Cmd+C 和 V 使用。
    setIsModifierPressed(
      eventModifierPressed && window.getSelection()?.isCollapsed !== false,
    );

    if (expiryTarget || sendTarget || mergeCopyTarget || recycleBinOpen) return;

    // Windows 非聚焦窗口的原生导航事件没有 DOM 目标。菜单打开时不要对背后的列表执行动作。
    if (batchMenuOpen && event.target === null) {
      if (event.key === "Escape") setBatchMenuOpen(false);
      return;
    }

    // 菜单打开时由 Dropdown 处理方向键、确认和 Esc，避免同时触发列表粘贴或退出多选。
    const keyTarget = event.target ?? document.activeElement;
    if (
      (event.key === "Enter" || isSpaceKey(event)) &&
      event.target instanceof Element &&
      event.target.closest('button, [role="menuitem"], [role="combobox"]')
    ) {
      return;
    }

    if (isBatchMode && keyTarget instanceof Element) {
      if (
        keyTarget.closest(
          '[role="menu"], [aria-haspopup="menu"][aria-expanded="true"]',
        ) ||
        (event.key !== "Escape" &&
          keyTarget.closest("[data-clipboard-batch-actions]"))
      ) {
        return;
      }
    }

    if (event.key === "Escape") {
      event.preventDefault();
      closeTopEscapeLayer();

      return;
    }

    if (total === 0) return;

    if (event.key === "Enter") {
      event.preventDefault();

      const activeItem = getActiveItem();

      if (!activeItem) return;

      closePreview("enterPaste");
      pasteClipboardItem(activeItem.id, eventModifierPressed);

      return;
    }

    if (isSpaceKey(event)) {
      handlePreviewSpaceDown(event);
      return;
    }

    if (
      eventModifierPressed &&
      (event.key === "Backspace" || event.key === "Delete")
    ) {
      event.preventDefault();

      const activeItem = getActiveItem();

      if (!activeItem) return;

      handleShortcutDelete(activeItem.id);

      return;
    }

    if (
      eventModifierPressed &&
      event.key.toLowerCase() === "c" &&
      !shouldUseNativeCopy(event)
    ) {
      event.preventDefault();

      const activeItem = getActiveItem();

      if (!activeItem) return;

      if (previewSession?.itemId === activeItem.id)
        closePreview("shortcutCopy");

      writeToClipboard(activeItem.id, false);

      return;
    }

    if (eventModifierPressed && event.key.toLowerCase() === "o") {
      const activeItem = getActiveItem();

      if (!activeItem) return;

      const openAction = getOpenClipboardAction(activeItem.availableActions);

      if (!openAction) return;

      event.preventDefault();
      void handleShortcutOpen(activeItem, openAction);

      return;
    }

    if (eventModifierPressed && event.key.toLowerCase() === "d") {
      event.preventDefault();

      const activeItem = getActiveItem();

      if (!activeItem) return;

      handleShortcutToggleFavorite(activeItem.id);

      return;
    }

    if (eventModifierPressed && event.key.toLowerCase() === "t") {
      event.preventDefault();

      const activeItem = getActiveItem();

      if (!activeItem) return;

      handleTogglePinned(activeItem.id);

      return;
    }

    if (eventModifierPressed && event.key.toLowerCase() === "m") {
      event.preventDefault();

      const activeItem = getActiveItem();

      if (!activeItem) return;

      handleOpenNote(activeItem, "shortcutNote");

      return;
    }

    // Ctrl/Cmd+Shift+V：粘贴队列下一项（F02）。输入框内不拦截。
    if (
      eventModifierPressed &&
      event.shiftKey &&
      event.key.toLowerCase() === "v" &&
      !isEditableEventTarget(event)
    ) {
      event.preventDefault();
      void pasteQueueNext().catch(() => {
        // 队列为空等错误由包装层 toast。
      });
      return;
    }

    // 多选模式下 Ctrl/Cmd+A 全选已加载条目；输入框内的原生全选不受影响。
    if (
      eventModifierPressed &&
      event.key.toLowerCase() === "a" &&
      batchSelection !== null &&
      !isEditableEventTarget(event)
    ) {
      event.preventDefault();
      handleBatchSelectAllLoaded();

      return;
    }

    // Ctrl/Cmd + 数字 0-9：快速粘贴可见区第 N 条（与卡片数字角标对应）。
    if (eventModifierPressed && QUICK_PASTE_KEYS.has(event.key)) {
      event.preventDefault();

      const slot = Number.parseInt(event.key, 10);
      const index = firstVisibleIndex + (slot === 0 ? 9 : slot - 1);
      const target = getItem(index);

      if (!target) return;

      closePreview("quickPaste");
      pasteClipboardItem(target.id, false);
      return;
    }

    if (event.key !== "ArrowUp" && event.key !== "ArrowDown") return;

    event.preventDefault();

    const next = getNextKeyboardTarget(event);

    if (!next) return;

    selectItem(next.item.id);
    // 按住不放时按键连发，每次都重启动画会让选中框永远追不上按键；系统要求减少动态效果时直接到位。
    virtuosoRef.current?.scrollIntoView({
      behavior: shouldReduceMotion || event.repeat ? "auto" : "smooth",
      index: next.index,
    });

    handleKeyboardPreviewMove(next.item);
  };

  useKeyboardEvent("keydown", handleKeyDown);

  const handleKeyUp = (event: KeyboardEvent) => {
    const eventModifierPressed = isMac ? event.metaKey : event.ctrlKey;

    setIsModifierPressed(
      eventModifierPressed && window.getSelection()?.isCollapsed !== false,
    );
  };

  useKeyboardEvent("keyup", handleKeyUp);

  const handleRangeChanged = ({
    endIndex,
    startIndex,
  }: {
    startIndex: number;
    endIndex: number;
  }) => {
    setFirstVisibleIndex(startIndex);

    closeHoverPreviewForScroll();
    loadRange(startIndex, endIndex);
  };

  const handleAtTopStateChange = (atTop: boolean) => {
    isAtTopRef.current = atTop;

    if (!atTop) return;

    consumeDeferredReloadAtTop();
  };

  /**
   * 转发给 OverlayScrollbars 桥接，并登记滚动容器供「回到顶部」使用。
   * 必须保持引用稳定：Virtuoso 把 `scrollerRef` 放进 effect 依赖，身份一变就会
   * 整段重建滚动监听。
   */
  const handleScrollerRef = useCallback((ref: VirtuosoScrollerRef) => {
    bridgeScrollerRef.current?.(ref);
    setListScroller(ref instanceof HTMLElement ? ref : null);
  }, []);

  // 滚动容器就位后挂「回到顶部」可见态监听；容器变化时整体重挂。
  useEffect(() => {
    if (!listScroller) return;

    const handleScroll = () => {
      setShowBackToTop(listScroller.scrollTop > BACK_TO_TOP_THRESHOLD);
    };

    handleScroll();
    listScroller.addEventListener("scroll", handleScroll, { passive: true });

    return () => {
      listScroller.removeEventListener("scroll", handleScroll);
    };
  }, [listScroller]);

  /** 滚动回列表顶部；系统要求减少动态效果时直接到位。 */
  const handleBackToTop = () => {
    virtuosoRef.current?.scrollToIndex({
      behavior: shouldReduceMotion ? "auto" : "smooth",
      index: 0,
    });
  };

  /**
   * 自动刷新请求只在顶部执行；离开顶部时保留 pending，等待回顶后消费。
   */
  function requestReloadAtTop() {
    if (!isAtTopRef.current) {
      deferredReloadRef.current = true;
      return;
    }

    deferredReloadRef.current = false;
    reload();
  }

  /**
   * 消费已有 pending；用于窗口回顶偏好或用户手动回到顶部后的补刷。
   */
  function consumeDeferredReloadAtTop() {
    if (!deferredReloadRef.current) return;

    requestReloadAtTop();
  }

  if (loading && !loadedInitial) {
    return (
      <div className="flex flex-1 items-center justify-center">
        <Spin />
      </div>
    );
  }

  if (initialFailed) {
    return (
      <div
        className="flex flex-1 flex-col items-center justify-center"
        data-tauri-drag-region
      >
        <Empty
          description={t("empty.loadFailed")}
          image={Empty.PRESENTED_IMAGE_SIMPLE}
        >
          <button
            className="cursor-pointer rounded-1 border border-ant-border px-3 py-1 text-xs hover:border-ant-primary"
            onClick={() => {
              reload();
            }}
            type="button"
          >
            {t("empty.retry")}
          </button>
        </Empty>
      </div>
    );
  }

  if (loadedInitial && total === 0) {
    const description = getEmptyDescription(
      t,
      keyword,
      range,
      category,
      groupId,
      currentGroupName,
      hasActiveFilters,
    );

    return (
      <div
        className="flex flex-1 flex-col items-center justify-center"
        data-tauri-drag-region
      >
        <Empty description={description} image={Empty.PRESENTED_IMAGE_SIMPLE} />
      </div>
    );
  }

  return (
    <div
      className="relative flex-1 overflow-hidden bg-ant-layout"
      onPointerLeave={handlePreviewAreaPointerLeave}
    >
      <div
        aria-multiselectable={isBatchMode}
        className="size-full"
        role="listbox"
      >
        <VirtuosoScroller>{renderVirtuoso}</VirtuosoScroller>
      </div>

      {batchSelection === null ? (
        <Tooltip title={t("backToTop")}>
          <button
            aria-label={t("backToTop")}
            className={cn(
              "absolute right-3 bottom-3 z-10 flex size-8 cursor-pointer items-center justify-center rounded-full border border-ant-border-secondary bg-ant-container text-ant-secondary opacity-0 shadow-md transition-all duration-200 hover:text-ant-text",
              {
                "pointer-events-none translate-y-2": !showBackToTop,
                "translate-y-0 opacity-100": showBackToTop,
              },
            )}
            onClick={handleBackToTop}
            type="button"
          >
            <i aria-hidden className="i-lucide:arrow-up-to-line text-base" />
          </button>
        </Tooltip>
      ) : null}

      {batchSelection !== null ? (
        <BatchActionBar
          count={batchCount}
          customGroups={customGroups}
          filteredTotal={total}
          menuOpen={batchMenuOpen}
          onCancel={exitBatchMode}
          onDelete={handleBatchDelete}
          onFavorite={handleBatchFavorite}
          onMenuOpenChange={setBatchMenuOpen}
          onMergeCopy={openMergeCopy}
          onMoveToGroup={handleBatchMoveGroup}
          onQueuePaste={handleBatchQueuePaste}
          onSelectAllFiltered={handleBatchSelectAllFiltered}
          onSelectAllLoaded={handleBatchSelectAllLoaded}
        />
      ) : null}

      <MergeCopyModal
        input={mergeCopyTarget}
        onCancel={closeMergeCopy}
        onCopied={exitBatchMode}
      />
      <NoteModal
        item={noteTarget}
        onClose={handleCloseNote}
        onSaved={handleNoteSaved}
      />
      {editTarget ? (
        <Suspense fallback={<Spin fullscreen />}>
          <EditModal
            item={editTarget.item}
            onCancel={handleCloseEdit}
            onSaved={handleEditSaved}
            readOnly={editTarget.readOnly}
          />
        </Suspense>
      ) : null}
      {sendTarget ? (
        <SendDeviceModal itemId={sendTarget} onClose={closeSend} />
      ) : null}
      {expiryTarget ? (
        <ExpiryModal
          item={expiryTarget}
          onCancel={closeExpiry}
          onSaved={handleExpirySaved}
        />
      ) : null}
    </div>
  );

  function renderVirtuoso(props: VirtuosoScrollerChildrenProps) {
    bridgeScrollerRef.current = props.scrollerRef;

    const virtuoso = (
      <Virtuoso
        atTopStateChange={handleAtTopStateChange}
        components={{
          Footer: isBatchMode ? BatchActionBarSpacer : void 0,
          TopItemList,
        }}
        computeItemKey={computeItemKey}
        itemContent={renderItemContent}
        rangeChanged={handleRangeChanged}
        ref={virtuosoRef}
        scrollerRef={handleScrollerRef}
        topItemCount={topItemCount}
        totalCount={total}
      />
    );

    if (!sortableFavorite) return virtuoso;

    const loadedIds: string[] = [];
    for (let index = 0; ; index++) {
      const item = getItem(index);
      if (!item) break;

      loadedIds.push(item.id);
    }

    return (
      <DndContext
        collisionDetection={closestCenter}
        onDragEnd={handleSortDragEnd}
        sensors={dragSensors}
      >
        <SortableContext
          items={loadedIds}
          strategy={verticalListSortingStrategy}
        >
          {virtuoso}
        </SortableContext>
      </DndContext>
    );
  }

  function renderItemContent(index: number) {
    const item = getItem(index);
    if (!item) return renderPlaceholderItem(index);

    // 多选模式下悬停预览保持关闭，避免勾选时反复弹窗遮挡。
    const handlePointerEnter = (event: ReactPointerEvent<HTMLDivElement>) => {
      if (!isBatchMode) handleItemPointerEnter(item, event);
    };

    const handlePointerMove = (event: ReactPointerEvent<HTMLDivElement>) => {
      if (!isBatchMode) handleItemPointerMove(item, event);
    };

    const relativeIndex = index - firstVisibleIndex;
    const hintKey =
      relativeIndex >= 0 && relativeIndex < 10
        ? KEY_HINTS[relativeIndex]
        : void 0;

    const handleOpenLink = () => {
      closePreview("openLink");
      openClipboardItemLink(item.id, item.subKind === "email");
    };

    const handleEditNote = () => {
      handleOpenNote(item, "editNote");
    };

    const handleQuickAction = async (action: ItemAction) => {
      if (action === "delete" && !canDeleteItem(item)) return;

      switch (action) {
        case "paste":
          closePreview("quickPaste");
          await pasteClipboardItem(item.id, false);
          return;
        case "pastePlain":
          closePreview("quickPastePlain");
          await pasteClipboardItem(item.id, true);
          return;
        case "pastePath":
          closePreview("quickPastePath");
          await pasteClipboardItem(item.id, true);
          return;
        case "copy":
          if (previewSession?.itemId === item.id) closePreview("quickCopy");
          await writeToClipboard(item.id, false);
          return;
        case "copyPlain":
          if (previewSession?.itemId === item.id) {
            closePreview("quickCopyPlain");
          }
          await writeToClipboard(item.id, true);
          return;
        case "openLink":
          if (previewSession?.itemId === item.id) {
            closePreview("quickOpenLink");
          }
          await openClipboardItemLink(item.id, false);
          return;
        case "sendEmail":
          if (previewSession?.itemId === item.id) {
            closePreview("quickSendEmail");
          }
          await openClipboardItemLink(item.id, true);
          return;
        case "reveal":
          if (previewSession?.itemId === item.id) closePreview("quickReveal");
          await revealClipboardItem(item.id);
          return;
        case "note":
          handleEditNote();
          return;
        case "pinItem":
          await handleTogglePinned(item.id);
          return;
        case "star":
          await handleShortcutToggleFavorite(item.id);
          return;
        case "delete":
          await handleShortcutDelete(item.id);
          return;
      }
    };

    const handleMouseDown = (event: ReactMouseEvent<HTMLDivElement>) => {
      if (event.button !== 0) {
        if (event.button !== 1) return;

        event.preventDefault();

        if (middleClick === "singleClickPaste") {
          selectItem(item.id);
          closePreview("middleClickPaste");
          pasteClipboardItem(item.id, false);
          return;
        }

        if (middleClick === "singleClickPastePlain") {
          selectItem(item.id);
          closePreview("middleClickPastePlain");
          pasteClipboardItem(item.id, true);
          return;
        }

        if (middleClick === "singleClickCopy") {
          selectItem(item.id);
          closePreview("middleClickCopy");
          writeToClipboard(item.id, false);
          return;
        }

        if (middleClick === "singleClickCopyPlain") {
          selectItem(item.id);
          closePreview("middleClickCopyPlain");
          writeToClipboard(item.id, true);
        }

        return;
      }
    };

    const handleCardClick = (event: ReactMouseEvent<HTMLDivElement>) => {
      if (event.button !== 0 || event.defaultPrevented || event.detail > 1)
        return;
      if (
        event.target instanceof Element &&
        event.target.closest(
          "button, a, input, textarea, [contenteditable=true]",
        )
      )
        return;

      // 多选模式：普通点击切换勾选；Ctrl/Cmd+点击随时进入多选；Shift 从锚点连选。
      // 之后的选中 / 自动粘贴 / 复制逻辑都不再执行。
      if (isBatchMode) {
        toggleBatchSelection(item, index, event.shiftKey);
        return;
      }

      const modifierPressed = isMac ? event.metaKey : event.ctrlKey;
      if (modifierPressed) {
        toggleBatchSelection(item, index, false);
        return;
      }

      selectItem(item.id);

      if (!window.getSelection()?.isCollapsed) return;

      if (autoPaste === "singleClickPaste") {
        closePreview("singleClickPaste");
        pasteClipboardItem(item.id, false);
        return;
      }

      if (autoPaste === "singleClickCopy") {
        closePreview("singleClickCopy");
        writeToClipboard(item.id, false);
      }
    };

    const handleAuxClick = (event: ReactMouseEvent<HTMLDivElement>) => {
      if (event.button !== 1) return;

      event.preventDefault();
    };

    const viewText = () => {
      handleViewText(item);
    };

    const handleDoubleClick = (event: ReactMouseEvent<HTMLDivElement>) => {
      if (
        isBatchMode ||
        event.button !== 0 ||
        event.defaultPrevented ||
        event.ctrlKey ||
        event.metaKey ||
        event.shiftKey
      )
        return;
      if (
        event.target instanceof Element &&
        event.target.closest(
          "button, a, input, textarea, [contenteditable=true]",
        )
      )
        return;

      if (autoPaste === "doubleClickPaste") {
        closePreview("doubleClickPaste");
        pasteClipboardItem(item.id, false);
        return;
      }

      if (autoPaste === "doubleClickCopy") {
        closePreview("doubleClickCopy");
        writeToClipboard(item.id, false);
      }
    };

    const availableActions = getAllowedClipboardActions(
      item.availableActions,
      item,
      canDeleteItem,
    );
    const visibleQuickActions = getAllowedItemActions(
      quickActions,
      item,
      canDeleteItem,
    );
    const isSelected =
      selectedId === null
        ? index === firstVisibleIndex
        : item.id === selectedId;

    const card = (
      <div
        className={cn("px-3", {
          "pt-1.5": index !== 0 && item.kind === "text",
          "pt-2.5": index !== 0 && item.kind !== "text",
          "pt-3": index === 0,
        })}
      >
        <ClipboardCard
          availableActions={availableActions}
          disableDragOut={sortableFavorite}
          hintKey={hintKey}
          isBatchMode={isBatchMode}
          isBatchSelected={
            isBatchMode ? isBatchItemSelected(batchSelection, item.id) : void 0
          }
          isHoverSelected={isSelected && activeSelection?.viaHover}
          isLinkActive={isModifierPressed}
          isSelected={isSelected}
          item={item}
          onAuxClick={handleAuxClick}
          onClick={handleCardClick}
          onDoubleClick={handleDoubleClick}
          onMouseDown={handleMouseDown}
          onOpenLink={handleOpenLink}
          onPointerEnter={handlePointerEnter}
          onPointerLeave={handleItemPointerLeave}
          onPointerMove={handlePointerMove}
          onQuickAction={handleQuickAction}
          onViewText={viewText}
          quickActionLabels={quickActionLabels}
          quickActions={visibleQuickActions}
          rootRef={registerItemElement(item.id)}
          showOriginalOnHover={showOriginalPreview}
        />
      </div>
    );

    if (!sortableFavorite) return card;

    return <SortableFavoriteRow id={item.id}>{card}</SortableFavoriteRow>;
  }

  function renderPlaceholderItem(index: number) {
    return (
      <div aria-hidden="true" className={cn("px-3", { "pt-3": index !== 0 })}>
        <div className="min-h-24 rounded-2 border border-ant-border-secondary bg-ant-fill-quaternary p-2">
          <div className="flex items-center gap-1 text-ant-secondary text-xs">
            <span className="size-4 rounded-1 bg-ant-fill-secondary" />
            <span className="h-3 w-16 rounded-1 bg-ant-fill-secondary" />
          </div>
          <div className="mt-3 flex flex-col gap-2">
            <span className="h-3 w-9/12 rounded-1 bg-ant-fill-secondary" />
            <span className="h-3 w-6/12 rounded-1 bg-ant-fill-secondary" />
          </div>
        </div>
      </div>
    );
  }

  /**
   * 根据方向键计算下一项。
   */
  function getNextKeyboardTarget(event: KeyboardEvent) {
    const nextIndex = getNextKeyboardIndex(
      getItemIndexById,
      firstVisibleIndex,
      selectedId,
      total,
      event.key,
    );
    const item = getItem(nextIndex);
    if (!item) {
      loadRange(nextIndex, nextIndex);
      return null;
    }

    return { index: nextIndex, item };
  }

  /**
   * 判断当前条目是否允许删除：收藏 / 置顶条目分别受各自保护开关约束。
   */
  function canDeleteItem(item: ClipboardItem) {
    if (item.isPinned && !deletePinnedItems) return false;

    if (!item.isFavorite) return true;

    if (!deleteFavoriteItems) return false;

    if (!deleteFavoriteItemsOnlyInFavoriteGroup) return true;

    return range === "favorite";
  }

  /**
   * ESC 按多选、预览、分组、分类、窗口的顺序逐层退出。
   */
  function closeTopEscapeLayer() {
    if (batchSelection !== null) {
      exitBatchMode();
      return;
    }

    if (previewSession !== null) {
      closePreview("escape");
      return;
    }

    if (clipboardViewState.groupId !== null) {
      clipboardViewState.groupId = null;
      return;
    }

    if (clipboardViewState.category !== null) {
      clipboardViewState.category = null;
      return;
    }

    void hideWindow(WINDOW_LABEL.CLIPBOARD);
  }
};

/**
 * 把时间筛选预设解析为查询下界（RFC3339 UTC）；`all` 返回 undefined。
 * `today` 取本地零点，其余按天数向前推整 24 小时。
 */
function resolveTimeFilterStart(
  filter: ClipboardTimeFilter,
  customDays: number,
): string | undefined {
  const MS_PER_DAY = 86_400_000;

  switch (filter) {
    case "all":
      return void 0;
    case "today":
      return new Date(new Date().setHours(0, 0, 0, 0)).toISOString();
    case "last7Days":
      return new Date(Date.now() - 7 * MS_PER_DAY).toISOString();
    case "last30Days":
      return new Date(Date.now() - 30 * MS_PER_DAY).toISOString();
    case "custom":
      return new Date(Date.now() - customDays * MS_PER_DAY).toISOString();
  }
}

/**
 * 生成空列表文案，按搜索词、范围、分类和自定义分组组合出具体提示。
 */
function getEmptyDescription(
  t: TFunction<"clipboard">,
  keyword: string,
  range: ClipboardRange,
  category: ClipboardCategory | null,
  groupId: string | null,
  groupName: string | null,
  hasFilters = false,
) {
  const isSearching = keyword.length > 0;
  const isFavorite = range === "favorite";
  const hasGroup = groupId !== null;
  const categoryLabel = category ? t(`empty.categories.${category}`) : "";
  const groupLabel = groupName ?? t("empty.groupFallback");

  if (isSearching) {
    return getSearchingEmptyDescription(
      t,
      keyword,
      isFavorite,
      hasGroup,
      groupLabel,
      categoryLabel,
    );
  }

  // 关键词为空但来源应用 / 时间筛选生效时，套用通用筛选文案。
  if (hasFilters) {
    return t("empty.filtered");
  }

  if (hasGroup) {
    if (isFavorite && category) {
      return t("empty.groupFavoriteCategory", {
        category: categoryLabel,
        group: groupLabel,
      });
    }

    if (isFavorite) {
      return t("empty.groupFavorites", { group: groupLabel });
    }

    if (category) {
      return t("empty.groupCategory", {
        category: categoryLabel,
        group: groupLabel,
      });
    }

    return t("empty.group", { group: groupLabel });
  }

  if (isFavorite && category) {
    return t("empty.favoriteCategory", { category: categoryLabel });
  }

  if (category) {
    return t("empty.category", { category: categoryLabel });
  }

  return t(isFavorite ? "empty.favorites" : "empty.history");
}

/**
 * 生成搜索空状态文案，覆盖范围 / 分类 / 分组三种过滤维度。
 */
function getSearchingEmptyDescription(
  t: TFunction<"clipboard">,
  keyword: string,
  isFavorite: boolean,
  hasGroup: boolean,
  groupLabel: string,
  categoryLabel: string,
) {
  const hasCategory = categoryLabel.length > 0;

  if (hasGroup) {
    if (isFavorite && hasCategory) {
      return t("empty.searchGroupFavoriteCategory", {
        category: categoryLabel,
        group: groupLabel,
        keyword,
      });
    }

    if (isFavorite) {
      return t("empty.searchGroupFavorites", {
        group: groupLabel,
        keyword,
      });
    }

    if (hasCategory) {
      return t("empty.searchGroupCategory", {
        category: categoryLabel,
        group: groupLabel,
        keyword,
      });
    }

    return t("empty.searchGroup", { group: groupLabel, keyword });
  }

  if (isFavorite && hasCategory) {
    return t("empty.searchFavoriteCategory", {
      category: categoryLabel,
      keyword,
    });
  }

  if (isFavorite) {
    return t("empty.searchFavorites", { keyword });
  }

  if (hasCategory) {
    return t("empty.searchCategory", { category: categoryLabel, keyword });
  }

  return t("empty.searchHistory", { keyword });
}

/**
 * 从当前已加载分组列表中取出选中分组名称；找不到时交给文案层兜底。
 */
function getCurrentGroupName(
  groups: ClipboardGroupRecord[],
  groupId: string | null,
) {
  if (!groupId) return null;

  const current = groups.find((record) => {
    return record.id === groupId;
  });

  return current?.name ?? null;
}

/**
 * 根据方向键和当前选中 id 计算下一项索引。
 */
function getNextKeyboardIndex(
  getItemIndexById: (id: string) => number | null,
  firstVisibleIndex: number,
  selectedId: string | null,
  total: number,
  key: string,
) {
  const selectedIndex =
    selectedId === null ? null : getItemIndexById(selectedId);
  const currentIndex = selectedIndex ?? firstVisibleIndex;

  if (key === "ArrowUp") {
    return Math.max(0, currentIndex - 1);
  }

  return Math.min(total - 1, currentIndex + 1);
}

/**
 * 按条目保护规则过滤右键菜单动作，避免受保护项出现删除入口。
 */
function getAllowedClipboardActions(
  actions: ClipboardAction[] | undefined,
  item: ClipboardItem,
  canDeleteItem: (item: ClipboardItem) => boolean,
) {
  if (canDeleteItem(item)) return actions;

  return actions?.filter((action) => {
    return action !== "delete";
  });
}

/**
 * 从后端声明的右键动作中取出可由 Cmd/Ctrl+O 触发的“打开”动作。
 */
function getOpenClipboardAction(actions: ClipboardAction[] | undefined) {
  const openActions: ClipboardAction[] = [
    "openLink",
    "sendEmail",
    "revealInFinder",
    "revealInExplorer",
  ];

  return actions?.find((action) => {
    return openActions.includes(action);
  });
}

/**
 * 按条目保护规则过滤悬停快捷动作，避免受保护项出现删除按钮。
 */
function getAllowedItemActions(
  actions: readonly ItemAction[],
  item: ClipboardItem,
  canDeleteItem: (item: ClipboardItem) => boolean,
) {
  if (canDeleteItem(item)) return [...actions];

  return actions.filter((action) => {
    return action !== "delete";
  });
}

/**
 * 删除当前 active 项后优先选后一项；删除末尾时回退到前一项。
 * 右键删除非 active 项时保留当前显式选中，避免意外跳选。
 */
function getSelectedIdAfterDelete(
  getItem: (index: number) => ClipboardItem | null,
  getItemIndexById: (id: string) => number | null,
  activeFallbackIndex: number,
  selectedId: string | null,
  deletedId: string,
) {
  const deletedIndex = getItemIndexById(deletedId);
  if (deletedIndex === null) return selectedId;

  const activeId =
    selectedId ?? getItem(activeFallbackIndex)?.id ?? getItem(0)?.id ?? null;

  if (activeId !== deletedId) return selectedId;

  const nextItem = getItem(deletedIndex + 1) ?? getItem(deletedIndex - 1);

  return nextItem?.id ?? null;
}

/**
 * 判断 Cmd/Ctrl+C 是否应交给浏览器原生复制，避免覆盖输入框或文本选区复制。
 */
function shouldUseNativeCopy(event: KeyboardEvent) {
  const target = event.target;
  if (target instanceof HTMLElement) {
    const tagName = target.tagName.toLowerCase();
    if (target.isContentEditable) return true;
    if (tagName === "input" || tagName === "textarea") return true;
  }

  const selection = window.getSelection();

  return Boolean(selection && !selection.isCollapsed);
}

/**
 * 判断键盘事件目标是否为可编辑元素（输入框 / 文本域 / contentEditable），
 * 是则保留原生行为（如输入框内全选）。
 */
function isEditableEventTarget(event: KeyboardEvent) {
  const target = event.target;
  if (!(target instanceof HTMLElement)) return false;

  const tagName = target.tagName.toLowerCase();

  return (
    target.isContentEditable || tagName === "input" || tagName === "textarea"
  );
}

const computeItemKey = (index: number, item?: ClipboardItem) => {
  return item?.id ?? `placeholder-${index}`;
};

/**
 * Virtuoso 的置顶项会 sticky 覆盖滚动内容；这里补实底色避免下方条目透出。
 */
const TopItemList: FC<TopItemListProps> = (props) => {
  const { children, style } = props;

  return (
    <div
      className="relative z-10 bg-ant-layout"
      data-clipboard-sticky-items
      style={style}
    >
      {children}
    </div>
  );
};

/**
 * 统计当前已加载页开头连续置顶条目数，供 Virtuoso sticky top items 使用。
 */
function countLeadingPinnedItems(
  getItem: (index: number) => ClipboardItem | null,
) {
  let count = 0;

  while (true) {
    const item = getItem(count);
    if (!item?.isPinned) break;

    count += 1;
  }

  return count;
}

/**
 * 判断普通剪贴板更新是否会出现在当前分组列表中。
 */
function shouldRefreshCurrentGroup(
  range: ClipboardRange,
  category: ClipboardCategory | null,
  groupId: string | null,
  kind?: ClipboardKind,
) {
  if (groupId) return false;
  if (range === "favorite") return false;
  if (!category) return true;
  if (kind === void 0) return false;
  if (category === "link" || category === "richText") return kind === "text";

  return category === kind;
}

/**
 * 收藏手动排序模式的行包装：应用 dnd-kit 变换并接管指针拖拽。
 * 6px 激活阈值保证单击 / 双击粘贴与文本选区不受影响。
 */
const SortableFavoriteRow: FC<{ children: ReactNode; id: string }> = (
  props,
) => {
  const {
    attributes,
    isDragging,
    listeners,
    setNodeRef,
    transform,
    transition,
  } = useSortable({ id: props.id });

  return (
    <div
      className={isDragging ? "relative z-10" : void 0}
      ref={setNodeRef}
      style={{
        transform: CSS.Transform.toString(transform),
        transition,
      }}
      {...attributes}
      {...listeners}
    >
      {props.children}
    </div>
  );
};

export default List;

/**
 * 短暂显示撤销入口，关闭提示后仍可在回收站恢复普通记录。
 * `t` 由调用方传入（helper 在组件外，取不到 hook 作用域）。
 */
function showUndoToast(recoveryId: string, tr: (k: string) => string) {
  const key = recoveryId;
  const instance = getMessageApi();
  let undoing = false;

  const handleUndo = async () => {
    if (undoing) return;
    undoing = true;

    try {
      const { failedCount, restoredCount } =
        await undoClipboardDelete(recoveryId);
      instance.destroy(key);
      if (restoredCount > 0 && failedCount === 0) {
        instance.success(tr("batch.deleteUndone"));
      } else {
        instance.warning(
          tr(failedCount > 0 ? "batch.undoFailed" : "batch.undoUnavailable"),
        );
      }
    } catch {
      // 命令包装层已经展示错误，保留提示以便重试。
    } finally {
      undoing = false;
    }
  };

  instance.open({
    content: (
      <span className="inline-flex flex-wrap items-center gap-x-1">
        {tr("batch.deleteDone")}
        <Button onClick={handleUndo} size="small" type="link">
          {tr("batch.undoDelete")}
        </Button>
      </span>
    ),
    key,
    type: "success",
  });
}
