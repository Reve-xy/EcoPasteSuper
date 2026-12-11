import { useEventListener } from "ahooks";
import {
  Checkbox,
  type CheckboxChangeEvent,
  Modal,
  Radio,
  type RadioChangeEvent,
} from "antd";
import { type FC, useId, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  type BatchOperationInput,
  mergeClipboardItemsToText,
  type TextCleanup,
} from "@/commands";
import {
  CLIPBOARD_WINDOW_EDITING_SCOPE_CLASS,
  isClipboardWindowEditingScope,
} from "@/hooks/useClipboardWindowEditableFocus";
import { getMessageApi } from "@/utils/feedback";

type CleanupFlag = Exclude<keyof TextCleanup, "case">;
type CaseChoice = NonNullable<TextCleanup["case"]> | "unchanged";
const CLEANUP_FLAGS = [
  "trim",
  "dropBlankLines",
  "dedupLines",
  "formatJson",
] satisfies CleanupFlag[];

interface MergeCopyModalProps {
  input: BatchOperationInput | null;
  onCancel: () => void;
  onCopied: () => void;
}

/** Choose text transforms for this batch copy. */
const MergeCopyModal: FC<MergeCopyModalProps> = (props) => {
  const { input, onCancel, onCopied } = props;
  const { t } = useTranslation(["clipboard", "common"]);
  const caseLabelId = useId();
  const flagsRef = useRef<HTMLDivElement>(null);
  const [cleanupFlags, setCleanupFlags] = useState<CleanupFlag[]>([]);
  const [textCase, setTextCase] = useState<CaseChoice>("unchanged");
  const [copying, setCopying] = useState(false);

  const handleEscape = (event: KeyboardEvent) => {
    if (event.key !== "Escape" || event.isComposing || !input || copying) {
      return;
    }

    event.preventDefault();
    event.stopPropagation();
    onCancel();
  };

  // Escape may arrive before the opening transition moves focus into the dialog.
  useEventListener("keydown", handleEscape, { capture: true });

  const handleFlagChange = (event: CheckboxChangeEvent) => {
    const { checked, value } = event.target;
    const flag = CLEANUP_FLAGS.find((item) => {
      return item === value;
    });
    if (!flag) return;

    setCleanupFlags((current) => {
      if (checked) return [...current, flag];

      return current.filter((item) => item !== flag);
    });
  };

  const handleCaseChange = (event: RadioChangeEvent) => {
    setTextCase(event.target.value);
  };

  const handleOpenChange = (open: boolean) => {
    if (open) {
      flagsRef.current?.querySelector("input")?.focus({ preventScroll: true });
      return;
    }

    const active = document.activeElement;
    // The batch menu can unmount before the dialog restores focus to its trigger.
    if (
      active instanceof HTMLElement &&
      isClipboardWindowEditingScope(active)
    ) {
      active.blur();
    }

    setCleanupFlags([]);
    setTextCase("unchanged");
  };

  const handleCopy = async () => {
    if (!input || copying) return;

    setCopying(true);

    try {
      const result = await mergeClipboardItemsToText(input, void 0, {
        case: textCase === "unchanged" ? null : textCase,
        dedupLines: cleanupFlags.includes("dedupLines"),
        dropBlankLines: cleanupFlags.includes("dropBlankLines"),
        formatJson: cleanupFlags.includes("formatJson"),
        trim: cleanupFlags.includes("trim"),
      });

      if (result.jsonFormatFailed) {
        getMessageApi().warning(t("clipboard:batch.mergeJsonFailed"));
      } else {
        getMessageApi().success(
          t("clipboard:batch.mergeDone", {
            count: result.mergedCount,
            skipped: result.skippedCount,
          }),
        );
      }
      onCopied();
    } catch {
      // The command wrapper reports the error and leaves the options available for retry.
    } finally {
      setCopying(false);
    }
  };

  return (
    <Modal
      afterOpenChange={handleOpenChange}
      cancelButtonProps={{ disabled: copying }}
      cancelText={t("common:actions.cancel")}
      classNames={{ container: CLIPBOARD_WINDOW_EDITING_SCOPE_CLASS }}
      closable={!copying}
      confirmLoading={copying}
      keyboard={false}
      mask={{ closable: false }}
      okText={t("clipboard:batch.mergeCopy")}
      onCancel={onCancel}
      onOk={handleCopy}
      open={input !== null}
      title={t("clipboard:batch.mergeCopy")}
    >
      <div className="flex flex-col gap-3 text-sm">
        <div className="flex flex-col gap-2" ref={flagsRef}>
          {CLEANUP_FLAGS.map((flag) => {
            return (
              <Checkbox
                checked={cleanupFlags.includes(flag)}
                disabled={copying}
                key={flag}
                onChange={handleFlagChange}
                value={flag}
              >
                {t(`clipboard:mergeOptions.${flag}`)}
              </Checkbox>
            );
          })}
        </div>
        <div className="flex flex-col gap-1">
          <span id={caseLabelId}>{t("clipboard:mergeOptions.case")}</span>
          <Radio.Group
            aria-labelledby={caseLabelId}
            className="flex flex-wrap gap-y-1"
            disabled={copying}
            onChange={handleCaseChange}
            options={[
              {
                label: t("clipboard:mergeOptions.unchanged"),
                value: "unchanged",
              },
              { label: t("clipboard:mergeOptions.lower"), value: "lower" },
              { label: t("clipboard:mergeOptions.upper"), value: "upper" },
            ]}
            value={textCase}
          />
        </div>
      </div>
    </Modal>
  );
};

export default MergeCopyModal;
