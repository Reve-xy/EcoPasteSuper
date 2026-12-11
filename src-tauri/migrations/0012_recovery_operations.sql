-- Existing recycle rows have no operation ID and keep their original image keys.
ALTER TABLE recycle_bin ADD COLUMN recovery_id TEXT;
ALTER TABLE recycle_bin ADD COLUMN expires_at TEXT;
CREATE INDEX idx_recycle_bin_recovery ON recycle_bin (recovery_id, deleted_at);

-- NULL inherits the global policy, zero keeps the group indefinitely.
ALTER TABLE clipboard_groups ADD COLUMN retention_days INTEGER
    CHECK (retention_days >= 0 AND retention_days <= 36500);
