import type { CSSProperties, FC, MouseEvent } from "react";
import { useSnapshot } from "valtio";
import CodeBlock from "@/components/CodeBlock";
import Highlight from "@/components/Highlight";
import MarkdownPreview from "@/components/MarkdownPreview";
import { clipboardViewState } from "@/stores/clipboardView";
import { settingsState } from "@/stores/settings";
import type { ClipboardItem } from "@/types/clipboard";
import { cn } from "@/utils/cn";

interface TextCardProps extends ClipboardItem {
  /**
   * MOD 键按下时，URL / Email 以可点击链接样式渲染。
   */
  isLinkActive?: boolean;
  /**
   * 点击 URL / Email 文本时由列表层打开系统浏览器或邮件客户端。
   */
  onOpenLink?: () => void;
}

/**
 * 文本类卡片：渲染 summary（列表视图 content 已置空），按设置限制最大显示行数。
 * 子类型（HTML/RTF/URL/Email/Color/Path）以小 Tag 提示；代码走 Shiki 高亮，
 * Markdown 按轻量富文本渲染，指令以终端样式渲染。
 */
const TextCard: FC<TextCardProps> = (props) => {
  const {
    summary,
    matchSnippet,
    subKind,
    codeLanguage,
    colorPreview,
    isLinkActive,
    onOpenLink,
  } = props;
  const { keyword } = useSnapshot(clipboardViewState);
  const { clipboard } = useSnapshot(settingsState);
  const textMaxLines = clipboard.display.textMaxLines;
  const lineClampClass = textLineClampClass(textMaxLines);
  // 关键词命中在摘要窗口之外时，后端附带的命中片段比截断摘要更能说明命中原因。
  const displayText = matchSnippet ?? summary ?? "";
  const isOpenableLink =
    isLinkActive && (subKind === "url" || subKind === "email");

  if (subKind === "code" && codeLanguage && summary) {
    return (
      <CodeBlock
        className="w-full"
        code={summary}
        language={codeLanguage}
        maxLines={textMaxLines}
      />
    );
  }

  if (subKind === "markdown" && summary) {
    return <MarkdownPreview markdown={summary} maxLines={textMaxLines} />;
  }

  if (subKind === "command" && summary) {
    return (
      <div
        className={cn(
          "flex items-center gap-2 rounded-1 bg-ant-fill-quaternary px-2 py-1 font-mono text-xs",
        )}
      >
        <i aria-hidden className="i-lucide:terminal text-ant-secondary" />
        <span className="text-ant-text">{summary}</span>
      </div>
    );
  }

  if (subKind === "color" && colorPreview) {
    const style: CSSProperties = {
      background: colorPreview,
    };

    return (
      <div className="flex items-center gap-2 text-sm">
        <span
          className="size-4.5 shrink-0 rounded-1 border border-ant-border-secondary"
          style={style}
        />
        <span className="font-mono leading-5">{colorPreview}</span>
      </div>
    );
  }

  const handleLinkMouseDown = (event: MouseEvent<HTMLButtonElement>) => {
    event.preventDefault();
    event.stopPropagation();
  };

  const handleLinkClick = (event: MouseEvent<HTMLButtonElement>) => {
    event.preventDefault();
    event.stopPropagation();

    onOpenLink?.();
  };

  if (isOpenableLink) {
    return (
      <button
        className={cn(
          "block w-full cursor-pointer whitespace-pre-wrap border-0 bg-transparent p-0 text-left text-ant-primary underline underline-offset-2",
          lineClampClass,
        )}
        onClick={handleLinkClick}
        onMouseDown={handleLinkMouseDown}
        type="button"
      >
        <Highlight keyword={keyword} text={summary ?? ""} />
      </button>
    );
  }

  return (
    <div className={cn("whitespace-pre-wrap", lineClampClass)}>
      <Highlight keyword={keyword} text={displayText} />
    </div>
  );
};

export default TextCard;

/**
 * 把用户设置夹到 UnoCSS safelist 覆盖的 line-clamp 类。
 */
function textLineClampClass(lines: number): string {
  if (lines <= 1) return "line-clamp-1";
  if (lines === 2) return "line-clamp-2";
  if (lines === 3) return "line-clamp-3";
  if (lines === 4) return "line-clamp-4";

  return "line-clamp-5";
}
