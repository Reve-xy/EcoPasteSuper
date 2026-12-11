-- 条目的附加富文本表示。
-- 一次复制可能同时带 HTML 和 RTF，而主内容（clipboard_items.content）只存采集顺序选中的那一种；
-- 其余表示存到这里，写回时一并写入剪贴板，由目标程序自选格式。
-- 主内容是 RTF 时另存一份原始字节：Windows 剪贴板里的 RTF 常含 ANSI 代码页字节，不是合法 UTF-8，
-- content 列里的字符串经过了有损转换，写回必须用原始字节。
-- 条目删除时级联删除；去重命中已有条目时不改动这里的内容。
-- 备份导入与 S3 / WebDAV 同步不带本表数据，经由它们恢复的条目只有主内容。

CREATE TABLE clipboard_item_formats (
    item_id TEXT NOT NULL REFERENCES clipboard_items(id) ON DELETE CASCADE,
    -- html：HTML 片段原文（UTF-8）；rtf：RTF 原始字节
    format TEXT NOT NULL,
    data BLOB NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (item_id, format)
);
