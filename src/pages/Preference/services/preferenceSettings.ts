import {
  applyHistoryLimit,
  type HistoryLimitChange,
  previewHistoryCleanup,
  setAutostart,
  showTaskbarIcon,
} from "@/commands";
import i18n from "@/i18n";
import { updateSettings } from "@/stores/settings";
import type { SettingsPatch } from "@/types/settings";
import { getModalApi } from "@/utils/feedback";
import type {
  PreferenceSetting,
  SettingValue,
  SortableCheckboxTreeSettingValue,
} from "../types/preferences";

const HISTORY_RETENTION_SETTING_ID = "history.retention";
const HISTORY_MAX_COUNT_SETTING_ID = "history.maxCount";

/**
 * 提交单个设置变更，同时处理与该设置绑定的系统副作用。
 * 返回是否已保存；用户在确认框里取消时返回 `false`。
 */
export async function commitSettingChange(
  setting: PreferenceSetting,
  value: SettingValue,
): Promise<boolean> {
  if (!setting.path) return false;

  if (setting.id === HISTORY_RETENTION_SETTING_ID) {
    if (typeof value !== "object" || value === null || !("unit" in value)) {
      return false;
    }

    return commitHistoryLimit({ retention: value });
  }

  if (setting.id === HISTORY_MAX_COUNT_SETTING_ID) {
    if (typeof value !== "number") return false;

    return commitHistoryLimit({ maxCount: value });
  }

  await applySideEffects(setting, value);
  await updateSettings(buildSettingPatch(setting, value));

  return true;
}

/**
 * 比较设置值是否真正发生变化，避免无意义保存。
 */
export function settingValuesEqual(left: SettingValue, right: SettingValue) {
  if (Array.isArray(left) || Array.isArray(right)) {
    if (!Array.isArray(left) || !Array.isArray(right)) return false;
    if (left.length !== right.length) return false;

    return left.every((item, index) => {
      return item === right[index];
    });
  }

  if (typeof left === "object" || typeof right === "object") {
    if (typeof left !== "object" || typeof right !== "object") return false;
    if (left === null || right === null) return false;

    return JSON.stringify(left) === JSON.stringify(right);
  }

  return left === right;
}

/**
 * 由 Rust 判断本次改动是否需要清理。用户确认后把同一份预览交回 Rust 核对。
 */
async function commitHistoryLimit(change: HistoryLimitChange) {
  const preview = await previewHistoryCleanup(change);
  const { count } = preview.candidates;

  if (count > 0 && !(await confirmHistoryCleanup(count))) return false;

  await applyHistoryLimit(preview);
  return true;
}

/** 永久清理需要明确确认，键盘焦点默认落到取消。 */
function confirmHistoryCleanup(count: number) {
  return new Promise<boolean>((resolve) => {
    let confirmed = false;

    getModalApi().confirm({
      afterClose: () => {
        resolve(confirmed);
      },
      autoFocusButton: "cancel",
      cancelText: i18n.t("common:actions.cancel"),
      centered: true,
      content: i18n.t(
        "preferences:schema.settings.history.cleanupConfirm.content",
        { count },
      ),
      okButtonProps: { danger: true },
      okText: i18n.t("common:actions.confirm"),
      onOk: () => {
        confirmed = true;
      },
      title: i18n.t("preferences:schema.settings.history.cleanupConfirm.title"),
    });
  });
}

/**
 * 把 schema path 和控件值转换成 Rust `update_settings` 可接收的深层补丁。
 */
function buildPatch(
  path: readonly string[],
  value: SettingValue,
): SettingsPatch {
  const [head, ...rest] = path;
  if (!head) return {};

  return {
    [head]: buildNestedPatch(rest, value),
  } as SettingsPatch;
}

/**
 * 按控件契约构造设置补丁；排序勾选树需要同时保存选择态与完整顺序。
 */
function buildSettingPatch(
  setting: PreferenceSetting,
  value: SettingValue,
): SettingsPatch {
  if (!setting.path) return {};

  if (
    setting.control.type === "sortableCheckboxTree" &&
    isSortableCheckboxTreeValue(value)
  ) {
    return mergeSettingsPatch(
      buildPatch(setting.path, value.selected),
      buildPatch(setting.control.orderPath, value.order),
    );
  }

  return buildPatch(setting.path, value);
}

/**
 * 判断控件提交值是否包含选择态和完整排序。
 */
function isSortableCheckboxTreeValue(
  value: SettingValue,
): value is SortableCheckboxTreeSettingValue {
  if (typeof value !== "object" || value === null) return false;
  if (!("selected" in value) || !("order" in value)) return false;

  return Array.isArray(value.selected) && Array.isArray(value.order);
}

/**
 * 深度合并两个设置补丁，避免同一父路径下的字段互相覆盖。
 */
function mergeSettingsPatch(
  left: SettingsPatch,
  right: SettingsPatch,
): SettingsPatch {
  return mergePatchValue(left, right) as SettingsPatch;
}

/**
 * 递归合并普通对象；数组按设置语义整体替换。
 */
function mergePatchValue(left: unknown, right: unknown): unknown {
  if (!isPlainObject(left) || !isPlainObject(right)) return right;

  const merged: Record<string, unknown> = { ...left };

  for (const [key, value] of Object.entries(right)) {
    merged[key] = mergePatchValue(merged[key], value);
  }

  return merged;
}

/**
 * 判断值是否为可递归合并的普通对象。
 */
function isPlainObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/**
 * 递归构造嵌套补丁，数组字段保持整体替换语义。
 */
function buildNestedPatch(
  path: readonly string[],
  value: SettingValue,
): SettingValue | Record<string, unknown> {
  const [head, ...rest] = path;
  if (!head) return value;

  return {
    [head]: buildNestedPatch(rest, value),
  };
}

/**
 * 对需要立即触达系统层的设置执行配套副作用。
 */
async function applySideEffects(
  setting: PreferenceSetting,
  value: SettingValue,
) {
  if (setting.id === "control.autoStart") {
    await setAutostart(Boolean(value));
    return;
  }

  if (setting.id === "control.dockIcon") {
    await showTaskbarIcon(Boolean(value));
  }
}
