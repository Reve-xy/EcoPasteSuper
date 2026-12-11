-- 大批量清理（清空历史 / 按类型清理）的删除改用「清除事件」表达，不再逐条记墓碑：
-- 一次清空上万条时逐条墓碑会让增量包暴涨。事件携带谓词（保留收藏/置顶、类型过滤），
-- 接收端按同一谓词对本机行执行删除（updated_at 早于事件时间的才删）。
CREATE TABLE sync_purge_events (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    deleted_at  TEXT NOT NULL,
    -- PurgePredicate 的 JSON 序列化（见 db::sync）。
    predicate   TEXT NOT NULL,
    created_at  TEXT NOT NULL
);

CREATE INDEX idx_sync_purge_events_deleted_at ON sync_purge_events (deleted_at);
