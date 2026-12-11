/// 所有 WebView2 窗口必须共享的附加浏览器参数。
///
/// WebView2 约束：同一 user-data-dir 在同一进程内只允许一套浏览器参数；任一窗口传入与
/// 其它窗口不一致的参数，后续 webview 环境创建会以 `0x8007139F`（状态无效）失败。新增
/// 窗口一律复用该常量；调整时必须同步 `tauri.conf.json` 中 clipboard 窗口的
/// `additionalBrowserArgs` 字段，两处保持逐字符一致。
///
/// 当前取值即 wry 的默认参数，显式写出仅用于固定全窗口一致性；需要 CDP 调试时临时
/// 追加 `--remote-debugging-port=9222`（测试后必须移除，发布构建绝不能携带）。
pub const ADDITIONAL_BROWSER_ARGS: &str = "--disable-features=msWebOOUI,msPdfOOUI";

/// Quotes one Windows command-line argument when it contains characters that
/// would otherwise split or terminate the argument.
pub fn quote_arg(value: impl AsRef<str>) -> String {
    let value = value.as_ref();
    if value.is_empty() {
        return "\"\"".to_owned();
    }

    if !value
        .bytes()
        .any(|byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | b'"'))
    {
        return value.to_owned();
    }

    let mut result = String::from("\"");
    let mut backslashes = 0;
    for ch in value.chars() {
        if ch == '\\' {
            backslashes += 1;
            continue;
        }

        if ch == '"' {
            result.push_str(&"\\".repeat(backslashes * 2 + 1));
            result.push('"');
            backslashes = 0;
            continue;
        }

        result.push_str(&"\\".repeat(backslashes));
        backslashes = 0;
        result.push(ch);
    }

    result.push_str(&"\\".repeat(backslashes * 2));
    result.push('"');
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quote_arg_keeps_simple_values_plain() {
        assert_eq!(quote_arg("--auto-launch"), "--auto-launch");
    }

    #[test]
    fn quote_arg_wraps_spaces() {
        assert_eq!(
            quote_arg(r"C:\Program Files\EcoPaste\EcoPaste.exe"),
            r#""C:\Program Files\EcoPaste\EcoPaste.exe""#
        );
    }

    #[test]
    fn quote_arg_escapes_quotes() {
        assert_eq!(quote_arg(r#"value"tail"#), r#""value\"tail""#);
    }

    #[test]
    fn quote_arg_escapes_trailing_backslash() {
        assert_eq!(quote_arg(r"C:\Users\A Yan\"), r#""C:\Users\A Yan\\""#);
    }
}
