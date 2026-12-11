-- P04：拼音列并入 FTS 索引（方案 §6 P04 / C09）。
--
-- 此前纯字母关键词的检索条件是 `FTS MATCH ... OR pinyin LIKE '%kw%'`，
-- OR 使执行计划退化为全表扫描（基线：拼音计数 5 万条 P50 48ms、10 万条
-- 94ms）。把 pinyin 作为 FTS 的第三列后，拼音匹配进 trigram 子串索引，
-- OR LIKE 子句整体移除，计划回到 FTS 虚表索引扫描。
--
-- 语义保持：检索列上的匹配仍是 token 前缀（`{search_text note} : "kw"*`），
-- 拼音列用 trigram 子串匹配（`{pinyin} : kw`，与原 LIKE %kw% 等价），
-- 仅当关键词全部为 ASCII 字母时附加拼音项（与原 OR 条件一致）。

-- 归一化存量行：NULL → ''（P03 约定），保证 rebuild 时无 NULL 进入索引。
UPDATE clipboard_items SET pinyin = '' WHERE pinyin IS NULL;

DROP TRIGGER clipboard_items_au;
DROP TRIGGER clipboard_items_ad;
DROP TRIGGER clipboard_items_ai;
DROP TABLE clipboard_items_fts;

CREATE VIRTUAL TABLE clipboard_items_fts USING fts5(
    search_text,
    note,
    pinyin,
    content='clipboard_items',
    content_rowid='rowid',
    tokenize='trigram'
);

CREATE TRIGGER clipboard_items_ai AFTER INSERT ON clipboard_items BEGIN
    INSERT INTO clipboard_items_fts(rowid, search_text, note, pinyin)
    VALUES (new.rowid, new.search_text, new.note, new.pinyin);
END;

CREATE TRIGGER clipboard_items_ad AFTER DELETE ON clipboard_items BEGIN
    INSERT INTO clipboard_items_fts(clipboard_items_fts, rowid, search_text, note, pinyin)
    VALUES ('delete', old.rowid, old.search_text, old.note, old.pinyin);
END;

-- 检索列为 search_text / note / pinyin；仅这三列实际变化时维护（承接 0008 的收敛）。
CREATE TRIGGER clipboard_items_au AFTER UPDATE OF search_text, note, pinyin ON clipboard_items
WHEN new.search_text IS NOT old.search_text
  OR new.note IS NOT old.note
  OR new.pinyin IS NOT old.pinyin
BEGIN
    INSERT INTO clipboard_items_fts(clipboard_items_fts, rowid, search_text, note, pinyin)
    VALUES ('delete', old.rowid, old.search_text, old.note, old.pinyin);
    INSERT INTO clipboard_items_fts(rowid, search_text, note, pinyin)
    VALUES (new.rowid, new.search_text, new.note, new.pinyin);
END;

-- 外部内容表的标准重建：按 content 表当前值整体重灌索引。
INSERT INTO clipboard_items_fts(clipboard_items_fts) VALUES ('rebuild');
