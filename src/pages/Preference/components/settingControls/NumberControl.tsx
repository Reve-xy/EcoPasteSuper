import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";
import { InputNumber, Space } from "antd";
import type { FC, FocusEvent, KeyboardEvent } from "react";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { setWindowDirty } from "@/commands";
import { getMessageApi } from "@/utils/feedback";
import type { PreferenceSetting } from "../../types/preferences";
import { translatePreferenceNumberSuffix } from "../../utils/preferenceI18n";
import type { ControlProps } from "./types";

interface NumberControlProps extends ControlProps {
  setting: PreferenceSetting;
  value: number;
}

/**
 * 数字输入失焦保存，避免连续输入时频繁落盘。
 */
const NumberControl: FC<NumberControlProps> = (props) => {
  const { t } = useTranslation("preferences");
  const { disabled, labelledBy, onChange, setting, value } = props;
  const [draft, setDraft] = useState<number | null>(value);
  const dirtyRef = useRef(false);
  const committingRef = useRef(false);
  const windowLabelRef = useRef(getCurrentWebviewWindow().label);
  const control = setting.control.type === "number" ? setting.control : null;
  const dirtyOwner = `number:${setting.id}`;

  useEffect(() => {
    setDraft(value);
  }, [value]);

  useEffect(() => {
    const dirty = draft !== value;
    if (dirtyRef.current === dirty) return;

    dirtyRef.current = dirty;
    void setWindowDirty(windowLabelRef.current, dirtyOwner, dirty);
  }, [dirtyOwner, draft, value]);

  useEffect(() => {
    return () => {
      if (!dirtyRef.current) return;

      dirtyRef.current = false;
      void setWindowDirty(windowLabelRef.current, dirtyOwner, false);
    };
  }, [dirtyOwner]);

  if (!control) return null;

  const suffix = translatePreferenceNumberSuffix(t, setting);

  const handleChange = (next: number | null) => {
    setDraft(next);
  };

  /**
   * 提交草稿。回车提交途中如果弹出确认框，焦点会被移进弹窗、输入框随即 blur，
   * blur 会再触发一次提交；进行中时直接忽略，否则同一个确认框会弹两份。
   */
  const commit = async (raw: string) => {
    if (committingRef.current) return;

    committingRef.current = true;
    try {
      const min = control.min ?? 0;
      const max = control.max ?? Number.POSITIVE_INFINITY;
      const next = Number(raw.trim());
      if (
        raw.trim() === "" ||
        !Number.isFinite(next) ||
        next < min ||
        next > max ||
        !Number.isInteger(next)
      ) {
        const sizeWarning =
          next > max ? "schema.sizeTooLarge" : "schema.invalidSize";
        getMessageApi().warning(
          t(
            control.suffixKey === "mb" ? sizeWarning : "schema.invalidInteger",
            { max: control.max },
          ),
        );
        setDraft(value);
        return;
      }
      setDraft(next);
      if (next === value) return;
      const applied = await onChange(setting, next);

      // 用户取消了这次变更（例如拒绝立即清理历史的确认）：输入框退回已保存的值
      if (applied === false) setDraft(value);
    } finally {
      committingRef.current = false;
    }
  };

  const handleBlur = async (event: FocusEvent<HTMLInputElement>) => {
    if (event.target instanceof HTMLInputElement)
      await commit(event.target.value);
  };

  const handlePressEnter = async (event: KeyboardEvent<HTMLInputElement>) => {
    event.preventDefault();
    if (event.target instanceof HTMLInputElement)
      await commit(event.target.value);
  };

  if (!suffix) {
    return (
      <InputNumber
        aria-labelledby={labelledBy}
        changeOnBlur={false}
        disabled={disabled}
        max={control.max}
        min={control.min}
        onBlur={handleBlur}
        onChange={handleChange}
        onPressEnter={handlePressEnter}
        value={draft}
      />
    );
  }

  return (
    <Space.Compact>
      <InputNumber
        aria-labelledby={labelledBy}
        changeOnBlur={false}
        disabled={disabled}
        max={control.max}
        min={control.min}
        onBlur={handleBlur}
        onChange={handleChange}
        onPressEnter={handlePressEnter}
        value={draft}
      />
      <Space.Addon>{suffix}</Space.Addon>
    </Space.Compact>
  );
};

export default NumberControl;
