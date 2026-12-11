import type { FC } from "react";
import { useEffect, useMemo, useState } from "react";
import { useSnapshot } from "valtio";
import { settingsState } from "@/stores/settings";
import { cn } from "@/utils/cn";

interface CodeBlockProps {
  /** Shiki 语法名（json / rust / python 等）；加载失败回退纯文本渲染。 */
  language: string;
  code: string;
  /** 最大显示行数，超出部分裁切；与文本摘要行数语义一致。 */
  maxLines: number;
  className?: string;
}

/** 行高按 0.875rem 字号 × 1.5 行高换算为 21px。 */
const CODE_LINE_HEIGHT_PX = 21;

/**
 * 高亮结果缓存：virtuoso 复用卡片时会反复挂载，同样的 (主题, 语言, 代码)
 * 直接命中。键包含解析后的主题——切主题后不命中旧配色缓存（C12）。
 * 上限 200 条防长会话内存无界增长；超限按插入序淘汰最旧一条，
 * 不整批清空（整批清空会造成周期性的集中重新高亮抖动）。
 */
const HIGHLIGHT_CACHE_LIMIT = 200;
const highlightCache = new Map<string, string>();

/**
 * 代码卡片渲染：Shiki 高亮 + 行数裁切。
 * 高亮是异步的（语法按需加载），首帧先渲染纯文本避免闪烁，结果回来后替换。
 * Shiki 输出对源码做了转义，`dangerouslySetInnerHTML` 仅承接本地生成的标记。
 */
const CodeBlock: FC<CodeBlockProps> = (props) => {
  const { language, code, maxLines, className } = props;
  const { appearance, clipboard } = useSnapshot(settingsState);
  const enabled = clipboard.display.codeHighlight;

  // auto 模式跟随系统偏好：监听变化，切换后按新主题重新高亮。
  const [systemDark, setSystemDark] = useState(() => {
    return window.matchMedia("(prefers-color-scheme: dark)").matches;
  });

  useEffect(() => {
    const query = window.matchMedia("(prefers-color-scheme: dark)");
    const handleChange = (event: MediaQueryListEvent) => {
      setSystemDark(event.matches);
    };

    query.addEventListener("change", handleChange);

    return () => {
      query.removeEventListener("change", handleChange);
    };
  }, []);

  const resolvedTheme =
    appearance.theme === "auto"
      ? systemDark
        ? "dark"
        : "light"
      : appearance.theme;
  const shikiTheme =
    resolvedTheme === "dark" ? "github-dark-default" : "github-light-default";

  const [html, setHtml] = useState<string | null>(null);
  const cacheKey = useMemo(() => {
    return `${shikiTheme}:${language}:${code}`;
  }, [shikiTheme, language, code]);

  useEffect(() => {
    if (!enabled) {
      setHtml(null);
      return;
    }

    const cached = highlightCache.get(cacheKey);
    if (cached) {
      setHtml(cached);
      return;
    }

    let cancelled = false;

    const highlight = async () => {
      try {
        const { codeToHtml } = await import("shiki");
        const rendered = await codeToHtml(code, {
          lang: language,
          theme: shikiTheme,
        });

        if (cancelled) return;

        if (highlightCache.size >= HIGHLIGHT_CACHE_LIMIT) {
          const oldest = highlightCache.keys().next().value;
          if (oldest !== void 0) {
            highlightCache.delete(oldest);
          }
        }
        highlightCache.set(cacheKey, rendered);
        setHtml(rendered);
      } catch {
        // 语法加载失败或语言不支持：保持纯文本渲染。
        if (!cancelled) {
          setHtml(null);
        }
      }
    };

    void highlight();

    return () => {
      cancelled = true;
    };
  }, [cacheKey, code, enabled, language, shikiTheme]);

  const maxHeight = maxLines * CODE_LINE_HEIGHT_PX;

  if (!enabled || !html) {
    return (
      <pre
        className={cn(
          "overflow-hidden whitespace-pre-wrap font-mono text-xs leading-relaxed",
          className,
        )}
        style={{ maxHeight }}
      >
        {code}
      </pre>
    );
  }

  return (
    <div
      className={cn("code-block overflow-hidden rounded-1 text-xs", className)}
      style={{ maxHeight }}
    >
      <div dangerouslySetInnerHTML={{ __html: html }} />
    </div>
  );
};

export default CodeBlock;
