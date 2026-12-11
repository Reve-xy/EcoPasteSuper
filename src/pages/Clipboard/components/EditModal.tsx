import { css } from "@codemirror/lang-css";
import { html } from "@codemirror/lang-html";
import { javascript } from "@codemirror/lang-javascript";
import { json } from "@codemirror/lang-json";
import { python } from "@codemirror/lang-python";
import { rust } from "@codemirror/lang-rust";
import { sql } from "@codemirror/lang-sql";
import { xml } from "@codemirror/lang-xml";
import { vsCodeDark } from "@fsegurai/codemirror-theme-vscode-dark";
import { vsCodeLight } from "@fsegurai/codemirror-theme-vscode-light";
import CodeMirror from "@uiw/react-codemirror";
import { useMount, useUnmount } from "ahooks";
import { Alert, Modal, Select, Spin } from "antd";
import type { ChangeEvent, FC, MouseEvent } from "react";
import { useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { useSnapshot } from "valtio";
import {
  getClipboardEditableText,
  getClipboardPreviewPayload,
  updateClipboardItemContent,
  writeTextToClipboard,
} from "@/commands";
import { demoMaskState } from "@/stores/demoMask";
import { settingsState } from "@/stores/settings";
import type { ClipboardItem, ClipboardSubKind } from "@/types/clipboard";
import { getMessageApi } from "@/utils/feedback";

interface EditModalProps {
  item: ClipboardItem;
  onCancel: () => void;
  onSaved: (item: ClipboardItem) => void;
  readOnly: boolean;
}

/** CodeMirror 支持语法高亮编辑的语言子集；其余代码语言按纯文本编辑。 */
const CODEMIRROR_LANGUAGES: Record<string, () => unknown> = {
  css: css,
  html: html,
  javascript: javascript,
  json: json,
  python: python,
  rust: rust,
  sql: sql,
  typescript: javascript,
  xml: xml,
};

const SUB_KIND_OPTIONS: { value: ClipboardSubKind | "text" }[] = [
  { value: "text" },
  { value: "url" },
  { value: "email" },
  { value: "color" },
  { value: "path" },
  { value: "command" },
  { value: "markdown" },
  { value: "code" },
];

const CODE_LANGUAGE_OPTIONS = [
  "json",
  "javascript",
  "typescript",
  "python",
  "rust",
  "go",
  "java",
  "csharp",
  "cpp",
  "sql",
  "html",
  "css",
  "xml",
];

/**
 * 读取单条完整文本，供查看、选区复制或二次编辑使用。
 */
const EditModal: FC<EditModalProps> = (props) => {
  const { item, onCancel, onSaved, readOnly } = props;
  const { t } = useTranslation(["clipboard", "common"]);
  const { appearance } = useSnapshot(settingsState);
  const { enabled: demoMasked } = useSnapshot(demoMaskState);
  const initialKind =
    item.subKind === "html" || item.subKind === "rtf"
      ? "text"
      : (item.subKind ?? "text");

  const [content, setContent] = useState<string | null>(null);
  const [originalText, setOriginalText] = useState<string | null>(null);
  const [subKind, setSubKind] = useState<ClipboardSubKind | "text">(
    initialKind,
  );
  const [codeLanguage, setCodeLanguage] = useState(item.codeLanguage ?? "json");
  const [loadFailed, setLoadFailed] = useState(false);
  const [saving, setSaving] = useState(false);
  const requestId = useRef(0);
  const textareaRef = useRef<HTMLTextAreaElement>(null);

  useMount(() => {
    void loadText();
  });
  useUnmount(() => {
    requestId.current += 1;
  });

  async function loadText() {
    const request = ++requestId.current;
    try {
      const text = readOnly
        ? ((await getClipboardPreviewPayload(item.id))?.text ?? null)
        : await getClipboardEditableText(item.id);

      if (request !== requestId.current) return;

      setOriginalText(text);
      setContent(text);
      setLoadFailed(text === null);
    } catch {
      if (request === requestId.current) setLoadFailed(true);
    }
  }

  const handleChange = (event: ChangeEvent<HTMLTextAreaElement>) => {
    setContent(event.currentTarget.value);
  };

  const preserveSelection = (event: MouseEvent<HTMLButtonElement>) => {
    event.preventDefault();
  };

  const copySelection = async () => {
    const textarea = textareaRef.current;
    if (!textarea) return;
    const { selectionStart, selectionEnd, value } = textarea;
    const selection = value.slice(selectionStart, selectionEnd);
    if (!selection) {
      getMessageApi().info(t("clipboard:selection.selectText"));
      return;
    }

    await writeTextToClipboard(selection);
    getMessageApi().success(t("clipboard:selection.copied"));
  };

  /**
   * 保存完整正文，包括首尾空白。
   */
  const handleSave = async () => {
    if (content === null || readOnly || demoMasked) return;

    setSaving(true);

    try {
      const updated = await updateClipboardItemContent(
        item.id,
        content,
        subKind === "text" ? "" : subKind,
        subKind === "code" ? codeLanguage : "",
      );
      onSaved(updated);
    } finally {
      setSaving(false);
    }
  };

  const isCode = !readOnly && subKind === "code";
  const hasChanges =
    content !== originalText ||
    subKind !== initialKind ||
    (isCode && codeLanguage !== (item.codeLanguage ?? "json"));
  const showActions = !demoMasked && content !== null;
  const codeMirrorTheme =
    appearance.theme === "dark" ? vsCodeDark : vsCodeLight;
  const languageExtension = CODEMIRROR_LANGUAGES[codeLanguage];

  return (
    <Modal
      cancelText={t("common:actions.cancel")}
      closable={!saving}
      footer={null}
      onCancel={onCancel}
      open
      title={t(readOnly ? "clipboard:edit.viewTitle" : "clipboard:edit.title")}
      width={560}
    >
      <div className="flex flex-col gap-3">
        {!readOnly && showActions ? (
          <div className="flex items-center gap-2">
            <Select
              className="w-32"
              onChange={(value) => {
                setSubKind(value as ClipboardSubKind | "text");
              }}
              options={SUB_KIND_OPTIONS.map((option) => {
                return {
                  label: t(
                    `clipboard:types.${option.value === "text" ? "text" : option.value}`,
                  ),
                  value: option.value,
                };
              })}
              size="small"
              value={subKind}
            />
            {isCode ? (
              <Select
                className="w-32"
                onChange={setCodeLanguage}
                options={CODE_LANGUAGE_OPTIONS.map((value) => {
                  return { label: value, value };
                })}
                size="small"
                value={codeLanguage}
              />
            ) : null}
          </div>
        ) : null}

        {demoMasked ? (
          <Alert title={t("clipboard:demoMask.maskedContent")} type="info" />
        ) : loadFailed ? (
          <Alert title={t("clipboard:edit.textUnavailable")} type="error" />
        ) : content === null ? (
          <Spin className="my-8" />
        ) : isCode ? (
          <div className="h-72 overflow-hidden rounded-1 border border-ant-border-secondary">
            <CodeMirror
              editable={!saving}
              extensions={
                languageExtension ? [languageExtension() as never] : []
              }
              height="288px"
              onChange={setContent}
              theme={codeMirrorTheme}
              value={content}
            />
          </div>
        ) : (
          <textarea
            aria-label={t(
              readOnly ? "clipboard:edit.viewTitle" : "clipboard:edit.title",
            )}
            className="h-72 w-full resize-none rounded-1 border border-ant-border bg-ant-container p-2 font-mono text-xs outline-none focus:border-ant-primary"
            disabled={saving}
            onChange={readOnly ? void 0 : handleChange}
            readOnly={readOnly}
            ref={textareaRef}
            value={content}
          />
        )}

        <div className="flex items-center justify-end gap-2 border-ant-split border-t pt-3">
          <button
            className="cursor-pointer rounded-1 border border-ant-border bg-transparent px-3 py-1 text-xs disabled:cursor-not-allowed disabled:opacity-50"
            disabled={saving}
            onClick={onCancel}
            type="button"
          >
            {t("common:actions.cancel")}
          </button>
          {!isCode && showActions ? (
            <button
              className="cursor-pointer rounded-1 border border-ant-border bg-transparent px-3 py-1 text-xs disabled:cursor-not-allowed disabled:opacity-50"
              onClick={copySelection}
              onMouseDown={preserveSelection}
              type="button"
            >
              {t("clipboard:selection.copy")}
            </button>
          ) : null}
          {!readOnly && showActions ? (
            <button
              className="cursor-pointer rounded-1 border-0 bg-ant-primary px-3 py-1 text-ant-light-solid text-xs disabled:cursor-not-allowed disabled:opacity-50"
              disabled={saving || !hasChanges || !content?.trim()}
              onClick={handleSave}
              type="button"
            >
              {saving ? t("clipboard:edit.saving") : t("common:actions.save")}
            </button>
          ) : null}
        </div>
      </div>
    </Modal>
  );
};

export default EditModal;
