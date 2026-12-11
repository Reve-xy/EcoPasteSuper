-- F04 误删撤销 + F07 单条到期（方案 §9）。
--
-- 回收站：普通删除的行进入 recycle_bin（含元数据与图片文件名），
-- 敏感清除与「彻底清空」不进回收。默认 30 秒撤销窗口内可直接还原；
-- 可选回收（开启后 7 天 / 200MB 有界保留）由设置控制，首版交付 30 秒撤销
-- + 有界回收表（过期/超容量由启动任务清理）。
--
-- 单条到期：expires_at 写在 clipboard_items 上（NULL = 不过期），
-- Rust 调度按 UTC 到期时刻补处理（含睡眠唤醒与重启后）。

CREATE TABLE recycle_bin (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    sub_kind TEXT,
    code_language TEXT,
    group_id TEXT,
    source_app_id TEXT,
    content TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    search_text TEXT,
    summary TEXT,
    file_types TEXT,
    size INTEGER,
    width INTEGER,
    height INTEGER,
    use_count INTEGER NOT NULL DEFAULT 1,
    favorite_order INTEGER,
    is_favorite INTEGER NOT NULL DEFAULT 0,
    is_pinned INTEGER NOT NULL DEFAULT 0,
    is_sensitive INTEGER NOT NULL DEFAULT 0,
    platform TEXT NOT NULL,
    note TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    sync_rev TEXT,
    pinyin TEXT NOT NULL DEFAULT '',
    deleted_at TEXT NOT NULL
);

CREATE INDEX idx_recycle_bin_deleted_at ON recycle_bin (deleted_at);

ALTER TABLE clipboard_items ADD COLUMN expires_at TEXT;
CREATE INDEX idx_clipboard_items_expires ON clipboard_items (expires_at);
