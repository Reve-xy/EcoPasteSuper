-- 操作会话：清理预览与「全选筛选结果」共用的有限期集合快照（方案 §11.4）。
-- 会话保存冻结后的目标记录身份与指纹；确认执行只依据会话内容，
-- 预览之后新增 / 导入 / 回填的记录不会进入已确认的删除集合。

CREATE TABLE operation_sessions (
    id TEXT PRIMARY KEY,
    -- cleanup = 存储大盘按类型清理；selection = 全选筛选结果
    kind TEXT NOT NULL,
    -- 冻结的过滤条件 JSON（清理：类型 + 时间范围 + 收藏范围 + 保护策略；选择：列表查询）
    filter_json TEXT NOT NULL,
    -- 创建会话时的数据目录身份；目录切换 / 覆盖恢复后旧会话拒绝执行
    data_root TEXT NOT NULL,
    -- prepared / running / completed / partial / failed / cancelled
    status TEXT NOT NULL DEFAULT 'prepared',
    requested_count INTEGER NOT NULL DEFAULT 0,
    succeeded_count INTEGER NOT NULL DEFAULT 0,
    skipped_protected_count INTEGER NOT NULL DEFAULT 0,
    missing_count INTEGER NOT NULL DEFAULT 0,
    failed_count INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    expires_at TEXT NOT NULL
);

CREATE INDEX idx_operation_sessions_expires ON operation_sessions(expires_at);

CREATE TABLE operation_targets (
    session_id TEXT NOT NULL REFERENCES operation_sessions(id) ON DELETE CASCADE,
    item_id TEXT NOT NULL,
    -- content_hash + 分组指纹；执行时校验，正文 / 分组变化要求重新预览
    fingerprint TEXT NOT NULL,
    -- 批次提交后置 1，用于中断续跑（只处理未完成目标）
    processed INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (session_id, item_id)
);

CREATE INDEX idx_operation_targets_pending ON operation_targets(session_id, processed);
