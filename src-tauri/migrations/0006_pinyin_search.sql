-- 拼音检索支持:入库时把中文文本的「全拼 + 首字母缩写」物化到独立列(不污染 search_text,
-- 后者是粘贴与 FTS 的单一来源)。形如 "nanjingchangjiang\nnjcjdq"。
-- 纯字母关键词在原有 FTS/LIKE 之外,额外对本列做 LIKE 匹配。
-- 存量行由启动时的后台任务回填(SQL 无法生成拼音)。
ALTER TABLE clipboard_items ADD COLUMN pinyin TEXT;
