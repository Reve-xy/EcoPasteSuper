-- 收藏手动排序：拖拽排序后的顺序权重。
-- 可空新增列；NULL = 未手动排过，沿用时间序。按 1024 步长赋值，全量重排简单且无精度损耗。
ALTER TABLE clipboard_items ADD COLUMN favorite_order INTEGER;
