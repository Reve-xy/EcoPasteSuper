-- S01：使用统计的最小本地日聚合（方案 §11.6）。
-- 只存计数与逻辑字节的日桶，不保存任何内容正文；来源维度仅应用身份。
-- 保留期限由启动任务修剪（365 天日桶）；关闭统计后停止新增，清空统计删除全部行。

CREATE TABLE clipboard_daily_metrics (
    -- 本地日期 YYYY-MM-DD（按本机时区分桶，写入时由 Rust 计算）
    metric_date TEXT NOT NULL,
    -- capture_event / new_item / duplicate_capture / in_app_copy / paste_trigger
    metric TEXT NOT NULL,
    -- 来源应用（clipboard_apps.id）；与来源无关的指标为 NULL
    source_app_id TEXT,
    count INTEGER NOT NULL DEFAULT 0,
    -- 逻辑内容字节（采集类指标累计条目 size；其余指标为 0）
    bytes INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (metric_date, metric, source_app_id)
);

CREATE INDEX idx_daily_metrics_date ON clipboard_daily_metrics (metric_date);
