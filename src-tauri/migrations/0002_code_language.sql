-- 代码子类型：sub_kind 新增 'code' 枚举值，语言标识独立成列。
-- 可空新增列，旧行为 NULL，无需回填。
ALTER TABLE clipboard_items ADD COLUMN code_language TEXT;
