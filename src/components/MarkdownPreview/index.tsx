import type { FC } from "react";
import Markdown from "react-markdown";
import { cn } from "@/utils/cn";

interface MarkdownPreviewProps {
  markdown: string;
  /** 最大显示行数；通过最大高度近似裁切（不同块级元素行高不一时足够克制）。 */
  maxLines: number;
  className?: string;
}

/** 紧凑排版下行高约 21px，与代码块裁切口径一致。 */
const LINE_HEIGHT_PX = 21;

/**
 * 列表卡片内的轻量 Markdown 渲染：标题降级、列表收紧、内联代码描边。
 * react-markdown 默认不渲染原始 HTML，无需 DOMPurify。
 */
const MarkdownPreview: FC<MarkdownPreviewProps> = (props) => {
  const { markdown, maxLines, className } = props;

  return (
    <div
      className={cn("markdown-preview overflow-hidden text-sm", className)}
      style={{ maxHeight: maxLines * LINE_HEIGHT_PX }}
    >
      <Markdown
        components={{
          a: ({ children, href }) => (
            <a
              className="text-ant-primary underline underline-offset-2"
              draggable={false}
              href={href}
              rel="noreferrer"
              target="_blank"
            >
              {children}
            </a>
          ),
          code: ({ children }) => (
            <code className="rounded-0.5 bg-ant-fill-quaternary px-1 font-mono text-xs">
              {children}
            </code>
          ),
          h1: ({ children }) => (
            <h3 className="mt-0 mb-1 font-semibold text-sm">{children}</h3>
          ),
          h2: ({ children }) => (
            <h4 className="mt-0 mb-1 font-semibold text-sm">{children}</h4>
          ),
          h3: ({ children }) => (
            <h5 className="mt-0 mb-1 font-semibold text-xs">{children}</h5>
          ),
          li: ({ children }) => (
            <li className="ml-4 list-disc leading-relaxed">{children}</li>
          ),
          ol: ({ children }) => <ol className="my-0 pl-0">{children}</ol>,
          p: ({ children }) => (
            <p className="my-0 leading-relaxed">{children}</p>
          ),
          pre: ({ children }) => (
            <pre className="my-0 overflow-hidden rounded-1 bg-ant-fill-quaternary p-1.5 font-mono text-xs">
              {children}
            </pre>
          ),
          ul: ({ children }) => <ul className="my-0 pl-0">{children}</ul>,
        }}
      >
        {markdown}
      </Markdown>
    </div>
  );
};

export default MarkdownPreview;
