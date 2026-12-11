use crate::i18n::keys::ClipboardMenuKey as Key;

/// 返回美式英文剪贴板列表项右键菜单文案。
pub fn label(key: Key) -> &'static str {
    match key {
        Key::Paste => "Paste",
        Key::PasteAsPlainText => "Paste as Plain Text",
        Key::PasteAsPath => "Paste as Path",
        Key::Copy => "Copy",
        Key::SendToDevice => "Send to Device",
        Key::SaveImage => "Save Image",
        Key::OpenLink => "Open Link",
        Key::CleanLink => "Clean Tracking Params",
        Key::SendEmail => "Send Email",
        Key::RevealInFinder => "Show in Finder",
        Key::RevealInExplorer => "Show in Explorer",
        Key::Favorite => "Favorite",
        Key::Unfavorite => "Unfavorite",
        Key::PinItem => "Pin to Top",
        Key::UnpinItem => "Unpin from Top",
        Key::MoveToGroup => "Move to Group",
        Key::EditContent => "Edit Content",
        Key::AddNote => "Add Note",
        Key::EditNote => "Edit Note",
        Key::EditExpiry => "Expiration…",
        Key::Delete => "Delete",
        Key::RunCommand => "Run command",
        Key::PasteColorAs => "Paste color as",
        Key::PasteColorHex => "HEX",
        Key::PasteColorRgb => "RGB",
        Key::PasteColorCmyk => "CMYK",
    }
}
