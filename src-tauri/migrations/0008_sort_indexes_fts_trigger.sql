-- P02：排序复合索引 + FTS 更新收敛（方案 §6 P02 / C06、C08）。
--
-- 排序索引：默认（最近使用）与「创建时间 / 使用频率」两种可选排序此前依赖
-- 全表扫描 + 临时 B-tree 排序（5 万条实测首屏 35.9ms）；补齐与 ORDER BY
-- 逐列匹配（含 DESC 方向与 is_pinned 前缀）的复合索引后走索引序扫描。
-- 收藏手动排序（FavoriteOrder）带 CASE 空值沉底子句，暂不加索引（§12.2
-- 先补稳定同值排序规则再评估）。写入成本：三索引每行各一条额外索引项。

CREATE INDEX idx_clipboard_items_sort_updated
    ON clipboard_items (is_pinned DESC, updated_at DESC, created_at DESC);
CREATE INDEX idx_clipboard_items_sort_created
    ON clipboard_items (is_pinned DESC, created_at DESC);
CREATE INDEX idx_clipboard_items_sort_use_count
    ON clipboard_items (is_pinned DESC, use_count DESC, created_at DESC);

-- FTS 收敛：原 AFTER UPDATE 触发器监听所有 UPDATE——收藏、置顶、use_count、
-- sync_rev、拼音回填等元数据变化也会对 FTS 行做一次 delete + insert
-- （隔离实验：一次元数据 UPDATE 的 total_changes 从 1 膨胀到 5）。
-- 收敛为「仅检索列（search_text / note）出现在 SET 且值实际变化」时维护；
-- `IS NOT` 兼容 NULL 比较。正文 / 备注变化仍自动重建该行全文索引。

DROP TRIGGER clipboard_items_au;
CREATE TRIGGER clipboard_items_au AFTER UPDATE OF search_text, note ON clipboard_items
WHEN new.search_text IS NOT old.search_text OR new.note IS NOT old.note
BEGIN
    INSERT INTO clipboard_items_fts(clipboard_items_fts, rowid, search_text, note)
    VALUES ('delete', old.rowid, old.search_text, old.note);
    INSERT INTO clipboard_items_fts(rowid, search_text, note)
    VALUES (new.rowid, new.search_text, new.note);
END;
