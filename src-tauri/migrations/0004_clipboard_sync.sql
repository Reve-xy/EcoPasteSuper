-- 增量同步支持：
-- 1. clipboard_items.sync_rev：变更版本戳。内容或元数据（收藏/置顶/备注/分组）任一变化时由
--    Rust 写路径刷新，同步 push 以它为游标；与 updated_at（内容复用时间）解耦，
--    保证「收藏等元数据变化也能同步」且不污染最近使用排序。可空新增列；
--    NULL = 从未变更（存量行），首次同步按全量基线推送。
ALTER TABLE clipboard_items ADD COLUMN sync_rev TEXT;

-- 2. 同步删除墓碑：本机删除条目时登记，push 时带给其它设备；远端按 deleted_at 与
--    本地 updated_at 比较后删除。同步应用远端墓碑时走专用删除路径，不再回写本地墓碑（防回环）。
CREATE TABLE sync_tombstones (
    id         TEXT PRIMARY KEY,
    deleted_at TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE INDEX idx_sync_tombstones_deleted_at ON sync_tombstones (deleted_at);

-- 同步推送游标查询 ORDER BY sync_rev 用;写入侧保证本地单调(见 db::sync::next_sync_rev)。
CREATE INDEX idx_clipboard_items_sync_rev ON clipboard_items (sync_rev);
