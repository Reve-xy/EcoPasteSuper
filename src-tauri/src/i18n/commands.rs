pub use crate::i18n::keys::CommandKey as Key;

use crate::core::AppError;
use crate::settings::Language;

/// 返回 Tauri 命令错误中会展示给用户的根因文案。
pub fn label(lang: Language, key: Key) -> &'static str {
    match lang {
        Language::ZhCN => crate::i18n::zh_cn::commands::label(key),
        Language::EnUS => crate::i18n::en_us::commands::label(key),
    }
}

/// 深层函数产出的用户可见错误：只带文案键向上传递，到模块边界再由 [`localize`]
/// 按当前语言换成文字，内部函数不必层层透传语言参数。
#[derive(Debug, thiserror::Error)]
#[error("{}", self.render(Language::default()))]
pub struct Message {
    key: Key,
    detail: Option<String>,
}

impl Message {
    pub fn new(key: Key) -> Self {
        Self { key, detail: None }
    }

    /// 带底层原因的失败（如网络错误）：原因接在文案之后。
    pub fn with_detail(key: Key, detail: impl std::fmt::Display) -> Self {
        Self {
            key,
            detail: Some(detail.to_string()),
        }
    }

    /// 中文用全角冒号，英文用半角冒号加空格。
    fn render(&self, lang: Language) -> String {
        let text = label(lang, self.key);

        match (&self.detail, lang) {
            (None, _) => text.to_owned(),
            (Some(detail), Language::ZhCN) => format!("{text}：{detail}"),
            (Some(detail), Language::EnUS) => format!("{text}: {detail}"),
        }
    }
}

/// 把模块边界上的错误按当前语言换成用户文案；不携带文案键的错误原样返回。
pub fn localize(error: AppError, lang: Language) -> AppError {
    match error {
        AppError::Other(inner) => match inner.downcast::<Message>() {
            Ok(message) => AppError::Clipboard(message.render(lang)),
            Err(inner) => AppError::Other(inner),
        },
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::{localize, Key, Message};
    use crate::core::AppError;
    use crate::settings::Language;

    #[test]
    fn message_localizes_at_boundary_with_language_specific_separator() {
        let error = AppError::Other(anyhow::Error::new(Message::with_detail(
            Key::SyncListFailed,
            "timeout",
        )));
        let plain = AppError::Other(anyhow::Error::new(Message::new(
            Key::BackupPasswordRequired,
        )));

        assert_eq!(
            localize(error, Language::ZhCN).to_string(),
            "列出同步增量失败：timeout"
        );
        assert_eq!(
            localize(plain, Language::EnUS).to_string(),
            "Enter the backup password"
        );
    }

    #[test]
    fn unlocalized_message_falls_back_to_default_language() {
        let error = AppError::Other(anyhow::Error::new(Message::new(Key::BackupFileInvalid)));

        assert_eq!(error.to_string(), "不是有效的 EcoPaste 备份文件");
    }

    #[test]
    fn localize_leaves_other_errors_untouched() {
        let error = AppError::Other(anyhow::anyhow!("failed to open backup"));

        assert_eq!(
            localize(error, Language::EnUS).to_string(),
            "failed to open backup"
        );
    }
}
