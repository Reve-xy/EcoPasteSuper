//! 文本子类型识别与富文本转纯文本（纯逻辑，便于单测）。
//!
//! 判定顺序：`url` > `email` > `color` > `path`。

use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use crate::db::models::ClipboardSubKind;

/// URL：要求带协议头（http/https/ftp/file）或 `www.` 开头的单行串。
/// 规则保持收紧，避免把任意带点的词误判为链接。
static URL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(https?|ftp|file)://[^\s]+$|^www\.[^\s]+\.[^\s]+$")
        .expect("invalid URL regex")
});

/// Email：本地部分允许字母、数字、中文及 `.` `+` `_` `-` `%`（RFC 5321 常见字符）。
static EMAIL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[A-Za-z0-9._%+\-\u{4e00}-\u{9fa5}]+@[a-zA-Z0-9_-]+(\.[a-zA-Z0-9_-]+)+$")
        .expect("invalid email regex")
});

/// Hex 颜色：#RGB / #RGBA / #RRGGBB / #RRGGBBAA。
static HEX_COLOR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^#([0-9a-f]{3}|[0-9a-f]{4}|[0-9a-f]{6}|[0-9a-f]{8})$")
        .expect("invalid hex color regex")
});

/// 颜色函数：覆盖经典 `rgb()/rgba()/hsl()/hsla()`（含逗号 / 空格语法）
/// 以及 CSS Color 4/5：`hwb() / lab() / lch() / oklab() / oklch() / color() / color-mix()`。
/// 括号内不限定（含嵌套函数），由 [`is_safe_css_value`] 做安全 + 括号平衡校验。
static COLOR_FN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(rgba?|hsla?|hwb|lab|lch|oklab|oklch|color|color-mix)\(.+\)$")
        .expect("invalid color fn regex")
});

/// CSS 渐变：`linear-gradient(...)` / `radial-gradient(...)` / `conic-gradient(...)`
/// 及其 `repeating-*` 变体。括号内不限定内容，由 [`is_safe_css_value`] 做安全/平衡校验。
static GRADIENT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(repeating-)?(linear|radial|conic)-gradient\(.+\)$")
        .expect("invalid gradient regex")
});

/// 识别纯文本的子类型。判定顺序：url > email > color > path > command > code > markdown。
/// 均不命中返回 `None`（普通文本）。
///
/// 注意：`path` 分支会触碰文件系统（`exists`），且仅认**绝对路径**——
/// 相对路径的存在性取决于进程 cwd（监听线程下不可控），收紧以避免误判。
pub fn detect_text_sub_kind(text: &str) -> Option<ClipboardSubKind> {
    let value = text.trim();
    if value.is_empty() {
        return None;
    }

    if URL_RE.is_match(value) {
        return Some(ClipboardSubKind::Url);
    }
    if EMAIL_RE.is_match(value) {
        return Some(ClipboardSubKind::Email);
    }
    if is_css_color_value(value) || is_cmyk_color(value) {
        return Some(ClipboardSubKind::Color);
    }
    if is_existing_absolute_path(value) {
        return Some(ClipboardSubKind::Path);
    }
    if detect_command(value) {
        return Some(ClipboardSubKind::Command);
    }
    if detect_code_language(value).is_some() {
        return Some(ClipboardSubKind::Code);
    }
    if looks_like_markdown(value) {
        return Some(ClipboardSubKind::Markdown);
    }
    None
}

/// CMYK 颜色：`cmyk(0%, 100%, 100%, 0%)`，分量 0-100（百分号可省，允许小数）。
/// 设计工具（Figma / Illustrator）复制的专色记法，非合法 CSS，预览时转 RGB。
static CMYK_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^cmyk\(\s*(\s*\d{1,3}(\.\d+)?%?\s*,){3}\s*\d{1,3}(\.\d+)?%?\s*\)$")
        .expect("invalid cmyk regex")
});

fn is_cmyk_color(text: &str) -> bool {
    CMYK_RE.is_match(text)
}

/// Windows 常用系统指令白名单（右键可直接「运行指令」）。
/// 只收无副作用倾向的系统工具单行指令；带参数的（ping / ipconfig）不收，
/// 避免把普通文本误判为指令。
#[cfg(target_os = "windows")]
const COMMAND_WHITELIST: &[&str] = &[
    "regedit",
    "regedit.exe",
    "gpedit.msc",
    "secpol.msc",
    "services.msc",
    "devmgmt.msc",
    "diskmgmt.msc",
    "lusrmgr.msc",
    "eventvwr.msc",
    "msconfig",
    "msinfo32",
    "winver",
    "dxdiag",
    "resmon",
    "taskmgr",
    "mstsc",
    "control",
    "cmd",
    "powershell",
    "pwsh",
    "notepad",
    "calc",
    "charmap",
    "cleanmgr",
    "mspaint",
    "mip",
    "osk",
    "snippingtool",
];

#[cfg(target_os = "windows")]
fn detect_command(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    COMMAND_WHITELIST.contains(&lower.as_str())
}

#[cfg(not(target_os = "windows"))]
fn detect_command(_text: &str) -> bool {
    false
}

/// Windows 指令白名单查询：右键「运行指令」执行前二次校验用。
#[cfg(target_os = "windows")]
pub fn is_whitelisted_command(text: &str) -> bool {
    detect_command(text)
}

/// Markdown 识别：结构特征加权评分（标题 / 列表 / 引用 / 围栏代码 / 链接 / 表格），
/// 达到阈值即认定。标题行（`# ` 开头）与围栏代码块是最强信号。
fn looks_like_markdown(text: &str) -> bool {
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    if lines.len() < 2 {
        return false;
    }

    let mut score = 0u32;
    let mut header_lines = 0;
    let mut list_lines = 0;

    for line in &lines {
        let trimmed = line.trim_start();

        if trimmed.starts_with('#')
            && trimmed.len() > 1
            && trimmed
                .as_bytes()
                .get(1)
                .is_some_and(|c| c.is_ascii_whitespace() || *c == b'#')
        {
            header_lines += 1;
        }
        if trimmed.starts_with("- ") || trimmed.starts_with("* ") || trimmed.starts_with("+ ") {
            list_lines += 1;
        }
        if trimmed.starts_with('>') {
            score += 2;
        }
        if trimmed.starts_with("```") {
            score += 10;
        }
        if trimmed.starts_with('|') && trimmed.ends_with('|') {
            score += 4;
        }
        if trimmed.starts_with("---") || trimmed.starts_with("===") {
            score += 2;
        }
        // [text](url) 链接。
        if trimmed.contains("](") {
            score += 3;
        }
    }

    score += header_lines.min(3) * 4;
    score += list_lines.min(4) * 2;

    // 至少一个标题行或围栏代码块这类强特征，压过「纯列表可能是普通文本」的歧义。
    score >= 10 && (header_lines > 0 || text.contains("```"))
}

/// 识别代码语言，返回 Shiki 语法名。仅对「明显是代码」的文本命中：
/// 结构化格式（JSON/SVG）走严格校验，SQL 走语句前缀，通用语言走关键字评分，
/// 并用自然语言 / 日志格式守卫拦截误判。空串、单行短文本、自然语言一律 `None`。
pub fn detect_code_language(text: &str) -> Option<&'static str> {
    let value = text.trim();
    if value.len() < 24 {
        // 极短的文本几乎无法与普通内容区分，不猜。
        return None;
    }
    if looks_like_natural_language(value) || looks_like_log_output(value) {
        return None;
    }

    // 结构化格式（JSON / SVG / CSS）的校验足够强，单行也认；如从 API 复制的紧凑 JSON。
    if let Some(lang) = detect_structured_language(value) {
        return Some(lang);
    }

    // 通用语言的关键字评分在单行文本上噪声过大，只对多行文本启用。
    if !value.contains('\n') {
        return None;
    }

    score_keyword_language(value)
}

/// 严格校验的结构化格式：JSON 合法性、SVG 根元素、CSS 规则块。
fn detect_structured_language(text: &str) -> Option<&'static str> {
    let first = text.chars().next()?;
    if first == '{' || first == '[' {
        return serde_json::from_str::<serde_json::Value>(text)
            .ok()
            .map(|_| "json");
    }

    let lower = text.to_ascii_lowercase();
    if (lower.starts_with("<?xml") || lower.starts_with("<svg")) && lower.contains("<svg") {
        return Some("xml");
    }

    if is_css_rules(text) {
        return Some("css");
    }

    None
}

/// CSS 判定：多行、括号平衡、且命中多组 `prop: value;` 声明或 `@` 规则。
fn is_css_rules(text: &str) -> bool {
    let braces = text.matches('{').count();
    if braces == 0 || braces != text.matches('}').count() {
        return false;
    }

    let has_selector_like = text.lines().any(|line| {
        let trimmed = line.trim_end();
        trimmed.ends_with('{') && !trimmed.starts_with(' ') && !trimmed.contains("//")
    });
    if !has_selector_like {
        return false;
    }

    let declarations = text.matches(':').count() + text.matches(';').count();
    declarations >= braces * 2
}

/// SQL：首词是语句动词且包含 FROM/INTO/VALUES/SET/TABLE 等结构关键字之一。
fn is_sql_statement(text: &str) -> bool {
    static SQL_HEAD_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(select|insert|update|delete|create|alter|drop|with)\b")
            .expect("invalid sql head regex")
    });
    static SQL_BODY_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(from|into|values|set|table|where|join|group by|order by)\b")
            .expect("invalid sql body regex")
    });

    SQL_HEAD_RE.is_match(text) && SQL_BODY_RE.is_match(text)
}

/// 各语言签名关键字与权重的评分表；总分过线且显著领先才认定。
struct LanguageProfile {
    name: &'static str,
    /// (关键字, 权重)；关键字按单词边界匹配，大小写不敏感。
    keywords: &'static [(&'static str, u8)],
    /// 行首锚定的强信号（如 Rust 的 `fn `/Go 的 `func `）。
    line_anchors: &'static [&'static str],
}

const LANGUAGE_PROFILES: &[LanguageProfile] = &[
    LanguageProfile {
        name: "rust",
        keywords: &[
            ("fn", 3),
            ("let", 2),
            ("mut", 3),
            ("impl", 3),
            ("match", 2),
            ("pub", 2),
            ("enum", 2),
            ("struct", 2),
            ("trait", 2),
            ("use", 1),
            ("Option", 2),
            ("Result", 2),
            ("&self", 3),
            ("->", 2),
        ],
        line_anchors: &["fn ", "let ", "impl ", "pub "],
    },
    LanguageProfile {
        name: "python",
        keywords: &[
            ("def", 3),
            ("self", 2),
            ("import", 2),
            ("elif", 3),
            ("None", 2),
            ("True", 2),
            ("False", 2),
            ("print(", 3),
            ("__init__", 3),
            ("lambda", 2),
        ],
        line_anchors: &["def ", "import ", "class ", "self."],
    },
    LanguageProfile {
        name: "typescript",
        keywords: &[
            ("interface", 3),
            ("type", 1),
            ("enum", 2),
            ("implements", 3),
            ("readonly", 3),
            ("namespace", 3),
            ("string", 1),
            ("number", 2),
            ("boolean", 2),
            ("as ", 1),
            ("=>", 1),
            ("const", 1),
        ],
        line_anchors: &["interface ", "type ", "enum "],
    },
    LanguageProfile {
        name: "javascript",
        keywords: &[
            ("function", 3),
            ("const", 2),
            ("let", 2),
            ("var", 2),
            ("=>", 2),
            ("console.log", 3),
            ("async", 2),
            ("await", 2),
            ("undefined", 2),
            ("document.", 2),
            ("export", 1),
            ("import", 1),
        ],
        line_anchors: &["function ", "const ", "=> "],
    },
    LanguageProfile {
        name: "go",
        keywords: &[
            ("func", 3),
            ("package", 3),
            (":=", 3),
            ("nil", 2),
            ("chan", 3),
            ("defer", 3),
            ("go ", 2),
            ("struct", 1),
            ("error", 1),
        ],
        line_anchors: &["func ", "package "],
    },
    LanguageProfile {
        name: "java",
        keywords: &[
            ("public", 2),
            ("private", 2),
            ("class", 1),
            ("void", 2),
            ("System.out", 3),
            ("new ", 1),
            ("throws", 3),
            ("@Override", 3),
        ],
        line_anchors: &["public class ", "public static ", "private "],
    },
    LanguageProfile {
        name: "csharp",
        keywords: &[
            ("using", 2),
            ("namespace", 2),
            ("Console.", 3),
            ("public", 1),
            ("void", 1),
            ("string", 1),
            ("var", 1),
            ("get;", 3),
            ("set;", 3),
        ],
        line_anchors: &["using System", "namespace "],
    },
    LanguageProfile {
        name: "cpp",
        keywords: &[
            ("#include", 3),
            ("std::", 3),
            ("cout", 3),
            ("cin", 3),
            ("endl", 3),
            ("template", 2),
            ("nullptr", 2),
            ("namespace", 1),
        ],
        line_anchors: &["#include <", "std::"],
    },
];

/// 对通用语言做关键字评分：最高分过阈值且领先第二名足够多才返回。
fn score_keyword_language(text: &str) -> Option<&'static str> {
    if is_sql_statement(text) {
        return Some("sql");
    }

    let mut best: Option<(&'static str, u32)> = None;
    let mut second: u32 = 0;

    for profile in LANGUAGE_PROFILES {
        let mut score = 0u32;
        for (keyword, weight) in profile.keywords {
            if contains_keyword(text, keyword) {
                score += u32::from(*weight);
            }
        }
        if score == 0 {
            continue;
        }
        for anchor in profile.line_anchors {
            if text
                .lines()
                .any(|line| line.trim_start().to_ascii_lowercase().starts_with(anchor))
            {
                score += 4;
            }
        }

        match best {
            Some((_, best_score)) if score <= best_score => {
                second = second.max(score);
            }
            Some(_) => {
                second = best.map(|(_, s)| s).unwrap_or(0);
                best = Some((profile.name, score));
            }
            None => best = Some((profile.name, score)),
        }
    }

    let (name, score) = best?;
    // 阈值 + 领先优势：双保险压制「一段散文碰巧带了 let/import」的误判。
    if score >= 10 && score >= second * 2 {
        return Some(name);
    }
    None
}

/// 单词边界关键字匹配（`go ` 这类带尾空格的除外，按子串）。
fn contains_keyword(text: &str, keyword: &str) -> bool {
    if keyword.ends_with(' ')
        || keyword.starts_with('#')
        || !keyword.chars().all(|c| c.is_ascii_alphanumeric())
    {
        return text.contains(keyword);
    }

    let mut search = 0;
    while let Some(position) = text[search..].find(keyword) {
        let start = search + position;
        let end = start + keyword.len();
        let before_ok = text[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_ascii_alphanumeric());
        let after_ok = text[end..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_ascii_alphanumeric());
        if before_ok && after_ok {
            return true;
        }
        search = end;
    }
    false
}

/// 自然语言守卫：多数行以句读结尾且没有任何代码结构行尾（`; { }`）→ 散文；
/// 或符号密度极低且存在句读行 → 散文（短句列表）。仅符号密度低不足以判定
/// （SQL / 配置段落的符号密度同样低）。
fn looks_like_natural_language(text: &str) -> bool {
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    if lines.is_empty() {
        return false;
    }

    let sentence_lines = lines
        .iter()
        .filter(|line| {
            let trimmed = line.trim_end();
            trimmed.ends_with('.') || trimmed.ends_with('。') || trimmed.ends_with('，')
        })
        .count();
    let has_code_line_endings = lines.iter().any(|line| {
        let t = line.trim_end();
        t.ends_with(';') || t.ends_with('{') || t.ends_with('}')
    });

    if has_code_line_endings {
        return false;
    }

    if sentence_lines * 2 > lines.len() {
        return true;
    }

    let alphabetic = text.chars().filter(|c| c.is_alphabetic()).count();
    let symbols = text
        .chars()
        .filter(|c| matches!(c, '{' | '}' | '(' | ')' | ';' | '[' | ']' | '=' | '<' | '>'))
        .count();

    symbols * 20 < alphabetic && sentence_lines > 0
}

/// 日志格式守卫：多数行以时间戳开头（`2026-10-23 12:00:00` / `[12:00:00]` / `12:00:00.123`）。
fn looks_like_log_output(text: &str) -> bool {
    static TIMESTAMP_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^\s*(\[\d{4}[-/]\d{2}[-/]\d{2}|\d{4}[-/]\d{2}[-/]\d{2}|\[\d{2}:\d{2}|\d{2}:\d{2}:\d{2})",
        )
        .expect("invalid timestamp regex")
    });

    let lines: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    if lines.len() < 2 {
        return false;
    }

    let stamped = lines
        .iter()
        .filter(|line| TIMESTAMP_RE.is_match(line))
        .count();
    stamped * 2 > lines.len()
}

/// 把任意字符串规范化为可信的 CSS 颜色串：trim 后必须命中颜色 / 渐变规则
/// 且通过 [`is_safe_css_value`] 才返回 `Some`。命令层用它给前端 `colorPreview` 兜底，
/// 避免前端把任意文本塞进 CSS `background` 触发样式注入。
pub fn sanitize_css_color(text: &str) -> Option<String> {
    let value = text.trim();

    if value.is_empty() || !is_css_color_value(value) {
        return None;
    }

    Some(value.to_owned())
}

/// 统一判定：hex 直接命中即可（无括号无注入面）；
/// 函数式 / 渐变需要再过 [`is_safe_css_value`] 防注入与括号平衡。
fn is_css_color_value(value: &str) -> bool {
    if HEX_COLOR_RE.is_match(value) {
        return true;
    }

    if (COLOR_FN_RE.is_match(value) || GRADIENT_RE.is_match(value)) && is_safe_css_value(value) {
        return true;
    }

    false
}

/// CSS background 值安全校验：用于 gradient 这类括号内容自由的语法。
/// - 拒绝 `;` / `<` / `>` 等可能跳出声明 / 注入标签的字符；
/// - 拒绝 `url(` / `expression(` / `javascript:` / `@import` 等已知风险 token；
/// - 要求括号平衡，避免半截语法被浏览器宽松解析后吞掉后续 CSS。
fn is_safe_css_value(value: &str) -> bool {
    if value.contains(';') || value.contains('<') || value.contains('>') {
        return false;
    }

    let lower = value.to_ascii_lowercase();
    if lower.contains("url(")
        || lower.contains("expression(")
        || lower.contains("javascript:")
        || lower.contains("@import")
    {
        return false;
    }

    let mut depth: i32 = 0;
    for ch in value.chars() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            _ => {}
        }
    }

    depth == 0
}

fn is_existing_absolute_path(value: &str) -> bool {
    let path = Path::new(value);
    path.is_absolute() && path.exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_code_json() {
        let json = "{\n  \"name\": \"eco\",\n  \"version\": 1,\n  \"list\": [1, 2]\n}";
        assert_eq!(detect_code_language(json), Some("json"));
        assert_eq!(detect_text_sub_kind(json), Some(ClipboardSubKind::Code));
    }

    #[test]
    fn detects_code_svg() {
        let svg = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"10\">\n  <rect/>\n</svg>";
        assert_eq!(detect_code_language(svg), Some("xml"));
    }

    #[test]
    fn detects_code_sql() {
        let sql = "SELECT id, name\nFROM clipboard_items\nWHERE kind = 'text'\nORDER BY created_at";
        assert_eq!(detect_code_language(sql), Some("sql"));
    }

    #[test]
    fn detects_code_css() {
        let css = ".card {\n  color: red;\n  margin: 0 auto;\n}\n\n.list {\n  padding: 4px;\n}";
        assert_eq!(detect_code_language(css), Some("css"));
    }

    #[test]
    fn detects_code_rust() {
        let rust = "fn main() {\n    let mut items = vec![];\n    for i in 0..10 {\n        items.push(i);\n    }\n    println!(\"{:?}\", items);\n}";
        assert_eq!(detect_code_language(rust), Some("rust"));
    }

    #[test]
    fn detects_code_python() {
        let py = "class Foo:\n    def __init__(self):\n        self.items = []\n\n    def add(self, value):\n        self.items.append(value)\n        print(self.items)";
        assert_eq!(detect_code_language(py), Some("python"));
    }

    #[test]
    fn code_detection_rejects_natural_language() {
        let prose = "今天天气不错。\n我们讨论了剪贴板管理器的设计。\n它应该支持搜索、收藏和分组。\n这些功能都很实用。";
        assert_eq!(detect_code_language(prose), None);
        assert_eq!(detect_text_sub_kind(prose), None);
    }

    #[test]
    fn code_detection_rejects_log_output() {
        let log = "2026-10-23 10:00:01 INFO watcher started\n2026-10-23 10:00:05 INFO item saved\n2026-10-23 10:00:09 WARN retry";
        assert_eq!(detect_code_language(log), None);
    }

    #[test]
    fn detects_cmyk_color() {
        assert_eq!(
            detect_text_sub_kind("cmyk(0%, 66%, 80%, 0%)"),
            Some(ClipboardSubKind::Color)
        );
        assert_eq!(
            detect_text_sub_kind("cmyk(0, 66, 80, 0)"),
            Some(ClipboardSubKind::Color)
        );
        assert_eq!(detect_text_sub_kind("cmyk(0, 66)"), None);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn detects_windows_command() {
        assert_eq!(
            detect_text_sub_kind("regedit"),
            Some(ClipboardSubKind::Command)
        );
        assert_eq!(
            detect_text_sub_kind("  gpedit.msc ".trim()),
            Some(ClipboardSubKind::Command)
        );
        assert_eq!(detect_text_sub_kind("notepad++"), None);
        assert_eq!(detect_text_sub_kind("hello"), None);
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn keeps_windows_commands_as_text_on_other_platforms() {
        assert_eq!(detect_text_sub_kind("regedit"), None);
        assert_eq!(detect_text_sub_kind("gpedit.msc"), None);
    }

    #[test]
    fn detects_markdown() {
        let md = "# EcoPasteSuper

- 本地优先
- 开源

> 一款剪贴板管理器";
        assert_eq!(detect_text_sub_kind(md), Some(ClipboardSubKind::Markdown));
    }

    #[test]
    fn markdown_detection_rejects_plain_list() {
        // 无标题 / 围栏等强特征的普通列表不是 markdown。
        assert_eq!(
            detect_text_sub_kind(
                "- 买牛奶
- 买鸡蛋
- 买面包"
            ),
            None
        );
    }

    #[test]
    fn code_detection_rejects_short_single_line() {
        assert_eq!(detect_code_language("let x = 1;"), None);
        assert_eq!(detect_code_language("print('hi')"), None);
    }

    #[test]
    fn detects_url() {
        for s in [
            "https://example.com",
            "http://a.b/c?d=1",
            "ftp://host/file",
            "www.example.com",
            "  https://trimmed.com  ",
        ] {
            assert_eq!(
                detect_text_sub_kind(s),
                Some(ClipboardSubKind::Url),
                "should be url: {s:?}"
            );
        }
        // 不带协议的裸域名/普通词不判 url。
        assert_eq!(detect_text_sub_kind("example.com"), None);
        assert_eq!(detect_text_sub_kind("hello world"), None);
    }

    #[test]
    fn detects_email() {
        assert_eq!(
            detect_text_sub_kind("user@example.com"),
            Some(ClipboardSubKind::Email)
        );
        assert_eq!(
            detect_text_sub_kind("张三@example.com.cn"),
            Some(ClipboardSubKind::Email)
        );
        // 常见但此前被 EMAIL_RE 漏判的本地部分：含 . + _ - %
        assert_eq!(
            detect_text_sub_kind("first.last@example.com"),
            Some(ClipboardSubKind::Email),
            "dotted local part (first.last@)"
        );
        assert_eq!(
            detect_text_sub_kind("user+tag@gmail.com"),
            Some(ClipboardSubKind::Email),
            "plus-tagged local part (user+tag@)"
        );
        assert_eq!(
            detect_text_sub_kind("name_surname@example.com"),
            Some(ClipboardSubKind::Email),
            "underscore local part (name_surname@)"
        );
        assert_eq!(
            detect_text_sub_kind("user-name@example.com"),
            Some(ClipboardSubKind::Email),
            "hyphen local part (user-name@)"
        );
        assert_eq!(
            detect_text_sub_kind("user%tag@example.com"),
            Some(ClipboardSubKind::Email),
            "percent local part (user%tag@)"
        );
        assert_eq!(detect_text_sub_kind("not@an@email"), None);
    }

    #[test]
    fn detects_color() {
        for s in [
            "#fff",
            "#FFFF",
            "#ffffff",
            "#ffffffff",
            "rgb(1,2,3)",
            "rgba(1,2,3,0.5)",
            "hsl(0, 100%, 50%)",
            "hsla(0,100%,50%,.5)",
        ] {
            assert_eq!(
                detect_text_sub_kind(s),
                Some(ClipboardSubKind::Color),
                "should be color: {s:?}"
            );
        }
        // CSS 关键字 / 含 url 的值不判 color。
        assert_eq!(detect_text_sub_kind("inherit"), None);
        assert_eq!(detect_text_sub_kind("url(#abc)"), None);
        assert_eq!(detect_text_sub_kind("#xyz"), None);
    }

    #[test]
    fn detects_modern_color_functions() {
        for s in [
            // rgb() / hsl() 现代空格语法 + slash alpha
            "rgb(255 87 51)",
            "rgb(255 87 51 / 0.5)",
            "hsl(0 100% 50% / 80%)",
            // CSS Color 4 现代色彩空间
            "hwb(120 10% 20%)",
            "lab(50% 40 30)",
            "lch(50% 40 30)",
            "oklab(0.7 0.1 0.05)",
            "oklch(0.7 0.15 30)",
            "color(display-p3 1 0 0)",
            "color(rec2020 0.5 0.2 0.8 / 0.6)",
            // CSS Color 5 color-mix（含嵌套函数）
            "color-mix(in srgb, #fff 50%, #000)",
            "color-mix(in oklch, oklch(0.7 0.15 30), red 20%)",
        ] {
            assert_eq!(
                detect_text_sub_kind(s),
                Some(ClipboardSubKind::Color),
                "should be color (modern fn): {s:?}"
            );
            assert_eq!(sanitize_css_color(s).as_deref(), Some(s));
        }
    }

    #[test]
    fn detects_gradient_as_color() {
        for s in [
            "linear-gradient(to right, #ffdde1, #ee9ca7)",
            "radial-gradient(circle, rgba(0,0,0,0.5) 0%, #fff 100%)",
            "conic-gradient(from 45deg, red, blue)",
            "repeating-linear-gradient(45deg, #000 0 10px, #fff 10px 20px)",
        ] {
            assert_eq!(
                detect_text_sub_kind(s),
                Some(ClipboardSubKind::Color),
                "should be color (gradient): {s:?}"
            );
            assert_eq!(sanitize_css_color(s).as_deref(), Some(s));
        }

        // 含注入风险或括号不平衡的渐变串：识别命中但 sanitize 拒绝。
        for bad in [
            "linear-gradient(to right, url(http://x))",
            "linear-gradient(to right, #fff;color:red)",
            "linear-gradient(to right, #fff",
        ] {
            assert_eq!(sanitize_css_color(bad), None, "should reject: {bad:?}");
        }
    }

    #[test]
    fn detects_existing_absolute_path_only() {
        let dir = std::env::temp_dir();
        let file = dir.join(format!("ecopaste-detect-{}.txt", uuid::Uuid::new_v4()));
        std::fs::write(&file, b"x").unwrap();

        assert_eq!(
            detect_text_sub_kind(file.to_str().unwrap()),
            Some(ClipboardSubKind::Path)
        );
        // 不存在的绝对路径、相对路径都不判 path。
        assert_eq!(detect_text_sub_kind("/nope/does/not/exist/xyz"), None);
        assert_eq!(detect_text_sub_kind("src"), None);

        std::fs::remove_file(&file).ok();
    }
}
