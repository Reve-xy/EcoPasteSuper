import { InputNumber, Space } from "antd";
import type { FC, KeyboardEvent } from "react";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import type { RetentionUnit } from "@/types/settings";
import type {
  PreferenceSetting,
  RetentionSettingValue,
  SettingValue,
} from "../../types/preferences";
import type { ControlProps } from "./types";

const DEFAULT_RETENTION_UNIT: RetentionUnit = "days";

interface RetentionControlProps extends ControlProps {
  setting: PreferenceSetting;
  value: RetentionSettingValue;
}

/**
 * 将未知设置值归一成保留周期对象，避免空快照或 schema 误配导致控件崩溃。
 */
export function resolveRetentionValue(
  value?: SettingValue,
): RetentionSettingValue {
  if (
    typeof value === "object" &&
    value !== null &&
    !Array.isArray(value) &&
    "unit" in value &&
    "value" in value
  ) {
    return value;
  }

  return { unit: DEFAULT_RETENTION_UNIT, value: 0 };
}

/**
 * 历史保留周期控件。既有的小时、周和月沿用原单位，0 表示不按时间清理。
 */
const RetentionControl: FC<RetentionControlProps> = (props) => {
  const { t } = useTranslation("preferences");
  const { disabled, labelledBy, onChange, setting, value } = props;
  const savedValue = value.unit === "forever" ? 0 : value.value;
  const unit = value.unit === "forever" ? DEFAULT_RETENTION_UNIT : value.unit;
  const [draftValue, setDraftValue] = useState<number | null>(savedValue);
  const committingRef = useRef(false);

  useEffect(() => {
    setDraftValue(savedValue);
  }, [savedValue]);

  /**
   * 提交保留周期。回车提交途中如果弹出确认框，焦点会被移进弹窗、输入框随即 blur，
   * blur 会再触发一次提交；进行中时直接忽略，否则同一个确认框会弹两份。
   */
  const commit = async (nextValue: number | null) => {
    if (committingRef.current) return;

    committingRef.current = true;
    try {
      const normalizedValue = Math.max(0, nextValue ?? 0);
      const next: RetentionSettingValue = {
        unit,
        value: normalizedValue,
      };

      setDraftValue(normalizedValue);
      if (normalizedValue === savedValue) return;

      const applied = await onChange(setting, next);

      // 用户取消了这次变更（拒绝了立即清理历史的确认）：输入框退回已保存的值
      if (applied === false) setDraftValue(savedValue);
    } finally {
      committingRef.current = false;
    }
  };

  const handleValueChange = (next: number | null) => {
    setDraftValue(next);
  };

  const handleBlur = async () => {
    await commit(draftValue);
  };

  const handlePressEnter = async (event: KeyboardEvent<HTMLInputElement>) => {
    event.preventDefault();
    await commit(draftValue);
  };

  return (
    <Space.Compact>
      <InputNumber
        aria-labelledby={labelledBy}
        disabled={disabled}
        min={0}
        onBlur={handleBlur}
        onChange={handleValueChange}
        onPressEnter={handlePressEnter}
        precision={0}
        value={draftValue}
      />
      <Space.Addon>{t(`schema.retentionUnits.${unit}`)}</Space.Addon>
    </Space.Compact>
  );
};

export default RetentionControl;
