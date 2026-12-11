-- 分类使用趋势：按「本地日期 × 内容类别」记录采集次数。
-- 只存计数，不保存剪贴板正文或新的个人信息；历史分类不从现存记录回补，
-- 首次写入前查询一律返回「无分类数据」。
-- 保留期限与 0010 的日桶一致（365 天，启动时修剪）。

CREATE TABLE clipboard_daily_category_metrics (
    -- 本地日期 YYYY-MM-DD（按本机时区分桶，写入时由 Rust 计算）
    metric_date TEXT NOT NULL,
    -- image / files / text / rtf / html / url / email / color / path / code / command / markdown
    category TEXT NOT NULL,
    capture_count INTEGER NOT NULL DEFAULT 0 CHECK (capture_count >= 0),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (metric_date, category)
);

-- 统计写入失败时记录的缺口日期：该日分类（与总量）计数不可信，
-- 查询返回「不可用」而不是补零。进程内缺口在数据库恢复可写后落库到本表。
CREATE TABLE clipboard_category_metrics_gaps (
    metric_date TEXT PRIMARY KEY NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
