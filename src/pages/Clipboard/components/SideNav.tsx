import { useMount } from "ahooks";
import type { TFunction } from "i18next";
import type { FC, MouseEvent } from "react";
import { useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { useSnapshot } from "valtio";
import {
  createClipboardGroup,
  deleteClipboardGroup,
  listClipboardGroups,
  openPreferenceWithHighlight,
  updateClipboardGroup,
} from "@/commands";
import ClipboardGroupIcon from "@/components/ClipboardGroupIcon";
import ClipboardGroupModal from "@/components/ClipboardGroupModal";
import Dropdown, { type DropdownMenuItems } from "@/components/Dropdown";
import Tooltip from "@/components/Tooltip";
import { TAURI_EVENT } from "@/constants/events";
import { useTauriListen } from "@/hooks/useTauriListen";
import { clipboardViewState } from "@/stores/clipboardView";
import type {
  ClipboardCategory,
  ClipboardGroupIcon as ClipboardGroupIconValue,
  ClipboardGroupInput,
  ClipboardGroupRecord,
  ClipboardRange,
} from "@/types/clipboard";
import { cn } from "@/utils/cn";
import { getModalApi } from "@/utils/feedback";
import { CATEGORY_GROUP_OPTIONS } from "./groupCategories";

type GroupModalMode = "create" | "edit";
type GroupMenuAction = "delete" | "edit" | "hide";
type MoreMenuAction = "manageGroups" | "newGroup";

interface NavOption {
  labelKey: string;
  value: ClipboardCategory | ClipboardRange;
  icon: ClipboardGroupIconValue;
}

interface SideNavProps {
  side: "left" | "right";
}

const CUSTOM_GROUPS_SETTING_ID = "organizing.customGroups";

const NAV_RANGE_OPTIONS: NavOption[] = [
  { icon: "i-lets-icons:widget", labelKey: "groups.all", value: "all" },
  {
    icon: "i-lets-icons:star",
    labelKey: "groups.favorite",
    value: "favorite",
  },
  {
    icon: "i-lets-icons:pin",
    labelKey: "groups.pinned",
    value: "pinned",
  },
];

const GROUP_MENU_ACTION = {
  DELETE: "delete",
  EDIT: "edit",
  HIDE: "hide",
} as const satisfies Record<string, GroupMenuAction>;

const MORE_MENU_ACTION = {
  MANAGE_GROUPS: "manageGroups",
  NEW_GROUP: "newGroup",
} as const satisfies Record<string, MoreMenuAction>;

/**
 * 纵向分组栏：范围、内容类型和自定义分组共享主窗口的筛选状态。
 */
const SideNav: FC<SideNavProps> = (props) => {
  const { side } = props;
  const { t } = useTranslation(["clipboard", "common"]);
  const { category, groupId, range } = useSnapshot(clipboardViewState);
  const inward = side === "left" ? "right" : "left";

  const [customGroups, setCustomGroups] = useState<ClipboardGroupRecord[]>([]);
  const [modalOpen, setModalOpen] = useState(false);
  const [modalMode, setModalMode] = useState<GroupModalMode>("create");
  const [editingGroup, setEditingGroup] = useState<ClipboardGroupRecord | null>(
    null,
  );
  const contextGroupRef = useRef<ClipboardGroupRecord | null>(null);
  const deleteGroupRef = useRef<ClipboardGroupRecord | null>(null);

  const visibleCustomGroups = customGroups.filter((record) => {
    return !record.isHidden;
  });

  /**
   * 从 Rust 拉取自定义分组并校验当前选中分组仍存在。
   */
  const loadGroups = async () => {
    const groups = await listClipboardGroups();

    setCustomGroups(groups);
    ensureSelectedGroupStillExists(groups);
  };

  useMount(() => {
    void loadGroups();
  });

  const handleGroupsUpdated = () => {
    void loadGroups();
  };

  useTauriListen(TAURI_EVENT.CLIPBOARD_GROUPS_UPDATED, handleGroupsUpdated);

  /**
   * 点击范围按钮：范围必须始终保留一个选中项。
   */
  const handleRangeClick = (value: ClipboardRange) => {
    clipboardViewState.range = value;
  };

  /**
   * 点击分类按钮：再次点击当前分类时取消。
   */
  const handleCategoryClick = (value: ClipboardCategory) => {
    clipboardViewState.category =
      clipboardViewState.category === value ? null : value;
  };

  /**
   * 点击自定义分组：再次点击当前分组时取消。
   */
  const handleCustomGroupClick = (id: string) => {
    clipboardViewState.groupId = clipboardViewState.groupId === id ? null : id;
  };

  /**
   * 统一分发导航按钮点击。
   */
  const handleNavClick = (event: MouseEvent<HTMLButtonElement>) => {
    const value = event.currentTarget.dataset.value;
    const nextGroupId = event.currentTarget.dataset.groupId;

    if (nextGroupId) {
      handleCustomGroupClick(nextGroupId);
      return;
    }

    if (NAV_RANGE_OPTIONS.some((option) => option.value === value)) {
      handleRangeClick(value as ClipboardRange);
      return;
    }

    const categoryOption = CATEGORY_GROUP_OPTIONS.find((option) => {
      return option.value === value;
    });

    if (categoryOption) {
      handleCategoryClick(categoryOption.value);
    }
  };

  /**
   * 记录右键菜单所属分组。
   */
  const handleCustomGroupContextMenu = (
    event: MouseEvent<HTMLButtonElement>,
  ) => {
    const nextGroupId = event.currentTarget.dataset.groupId;
    if (!nextGroupId) return;

    contextGroupRef.current =
      customGroups.find((record) => {
        return record.id === nextGroupId;
      }) ?? null;
  };

  /**
   * 打开新增分组弹框。
   */
  const openCreateModal = () => {
    setModalMode("create");
    setEditingGroup(null);
    setModalOpen(true);
  };

  /**
   * 打开编辑分组弹框。
   */
  const openEditModal = (record: ClipboardGroupRecord) => {
    setModalMode("edit");
    setEditingGroup(record);
    setModalOpen(true);
  };

  /**
   * 关闭新增 / 编辑分组弹框。
   */
  const closeModal = () => {
    setModalOpen(false);
    setEditingGroup(null);
  };

  /**
   * 保存分组弹框内容。
   */
  const handleModalSubmit = async (input: ClipboardGroupInput) => {
    if (modalMode === "create") {
      await createClipboardGroup(input);
      closeModal();
      return;
    }

    if (!editingGroup) return;

    await updateClipboardGroup(editingGroup.id, input);
    closeModal();
  };

  /**
   * 执行自定义分组右键菜单动作。
   */
  const handleGroupMenuClick = (info: { key: string }) => {
    const record = contextGroupRef.current;
    if (!record) return;

    if (info.key === GROUP_MENU_ACTION.EDIT) {
      openEditModal(record);
      return;
    }

    if (info.key === GROUP_MENU_ACTION.HIDE) {
      void updateClipboardGroup(record.id, {
        icon: record.icon,
        isHidden: true,
        name: record.name,
        retentionDays: record.retentionDays,
      });
      return;
    }

    if (info.key === GROUP_MENU_ACTION.DELETE) {
      deleteGroupRef.current = record;
      getModalApi().confirm({
        centered: true,
        content: (
          <span className="text-ant-secondary text-sm">
            {t("clipboard:groups.deleteConfirmDescription", {
              group: record.name,
            })}
          </span>
        ),
        okButtonProps: { danger: true },
        okText: t("common:actions.delete"),
        onOk: confirmDeleteGroup,
        title: t("clipboard:groups.delete"),
      });
    }
  };

  /**
   * 确认删除当前待删除分组。
   */
  const confirmDeleteGroup = async () => {
    const record = deleteGroupRef.current;
    if (!record) return;

    await deleteClipboardGroup(record.id);

    if (clipboardViewState.groupId === record.id) {
      clipboardViewState.groupId = null;
    }

    deleteGroupRef.current = null;
  };

  /**
   * 新增按钮右键菜单：打开偏好设置的自定义分组管理项。
   */
  const handleMoreMenuClick = async (info: { key: string }) => {
    if (info.key === MORE_MENU_ACTION.NEW_GROUP) {
      openCreateModal();
      return;
    }

    await openPreferenceWithHighlight(CUSTOM_GROUPS_SETTING_ID);
  };

  const groupMenuItems = buildGroupActionMenuItems(t);
  const createMenuItems = [
    {
      icon: "i-lucide:settings-2",
      key: MORE_MENU_ACTION.MANAGE_GROUPS,
      label: t("clipboard:groups.manage"),
    },
  ];

  /**
   * 渲染范围 / 分类导航按钮。
   */
  const renderNavButton = (option: NavOption) => {
    const selected = range === option.value || category === option.value;

    return (
      <Tooltip
        key={option.value}
        placement={inward}
        title={t(`clipboard:${option.labelKey}`)}
      >
        <button
          aria-label={t(`clipboard:${option.labelKey}`)}
          aria-pressed={selected}
          className={cn(NAV_BUTTON_CLASS, {
            "bg-ant-primary text-ant-light-solid": selected,
            "text-ant-secondary hover:bg-ant-fill-tertiary": !selected,
          })}
          data-value={option.value}
          onClick={handleNavClick}
          type="button"
        >
          <ClipboardGroupIcon icon={option.icon} selected={selected} />
        </button>
      </Tooltip>
    );
  };

  /**
   * 渲染自定义分组导航按钮（带右键管理菜单）。
   */
  const renderCustomGroupButton = (record: ClipboardGroupRecord) => {
    const selected = groupId === record.id;

    return (
      <Dropdown
        key={record.id}
        menu={{ items: groupMenuItems, onClick: handleGroupMenuClick }}
        placement={inward}
        tooltip={{ placement: inward, title: record.name }}
        trigger={["contextMenu"]}
      >
        <button
          aria-label={record.name}
          aria-pressed={selected}
          className={cn(NAV_BUTTON_CLASS, {
            "bg-ant-primary text-ant-light-solid": selected,
            "text-ant-secondary hover:bg-ant-fill-tertiary": !selected,
          })}
          data-group-id={record.id}
          onClick={handleNavClick}
          onContextMenu={handleCustomGroupContextMenu}
          type="button"
        >
          <ClipboardGroupIcon icon={record.icon} selected={selected} />
        </button>
      </Dropdown>
    );
  };

  return (
    <>
      <nav
        aria-label={t("clipboard:groups.bar")}
        className={cn(
          "flex w-12 shrink-0 flex-col items-center gap-1 overflow-y-auto border-ant-split py-2",
          { "border-l": side === "right", "border-r": side === "left" },
        )}
        data-tauri-drag-region
      >
        {NAV_RANGE_OPTIONS.map(renderNavButton)}
        <NavSeparator />
        {CATEGORY_GROUP_OPTIONS.map(renderNavButton)}
        <NavSeparator />

        {visibleCustomGroups.map(renderCustomGroupButton)}

        <Dropdown
          menu={{ items: createMenuItems, onClick: handleMoreMenuClick }}
          placement={inward}
          tooltip={{ placement: inward, title: t("clipboard:groups.add") }}
          trigger={["contextMenu"]}
        >
          <button
            aria-label={t("clipboard:groups.add")}
            className={cn(
              NAV_BUTTON_CLASS,
              "text-ant-secondary hover:bg-ant-fill-tertiary",
            )}
            onClick={openCreateModal}
            type="button"
          >
            <i aria-hidden className="i-lucide:plus text-sm!" />
          </button>
        </Dropdown>
      </nav>

      <ClipboardGroupModal
        group={editingGroup}
        mode={modalMode}
        onCancel={closeModal}
        onSubmit={handleModalSubmit}
        open={modalOpen}
      />
    </>
  );
};

const NAV_BUTTON_CLASS =
  "flex size-8 shrink-0 cursor-pointer items-center justify-center rounded-1.5 border-0 bg-transparent p-0 transition-colors";

/**
 * 导航栏分组之间的细分隔线。
 */
const NavSeparator: FC = () => {
  return <span aria-hidden className="my-1 h-px w-4 shrink-0 bg-ant-split" />;
};

/**
 * 构建自定义分组右键菜单。
 */
function buildGroupActionMenuItems(
  t: TFunction<["clipboard", "common"]>,
): DropdownMenuItems {
  return [
    {
      icon: "i-lucide:pencil",
      key: GROUP_MENU_ACTION.EDIT,
      label: t("clipboard:groups.edit"),
    },
    {
      icon: "i-lucide:eye-off",
      key: GROUP_MENU_ACTION.HIDE,
      label: t("clipboard:groups.hide"),
    },
    { type: "divider" },
    {
      danger: true,
      icon: "i-lucide:trash-2",
      key: GROUP_MENU_ACTION.DELETE,
      label: t("clipboard:groups.delete"),
    },
  ];
}

/**
 * 当前选中分组被删除或不再存在时，回到全部分组。
 */
function ensureSelectedGroupStillExists(groups: ClipboardGroupRecord[]) {
  const selectedGroupId = clipboardViewState.groupId;
  if (!selectedGroupId) return;

  const exists = groups.some((record) => {
    return record.id === selectedGroupId;
  });
  if (exists) return;

  clipboardViewState.groupId = null;
}

export default SideNav;
