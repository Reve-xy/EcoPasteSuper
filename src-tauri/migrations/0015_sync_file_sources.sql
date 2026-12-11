CREATE TABLE IF NOT EXISTS clipboard_sync_files (
    item_id TEXT PRIMARY KEY NOT NULL REFERENCES clipboard_items(id) ON DELETE CASCADE,
    device_id TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    paths TEXT NOT NULL,
    archive_key TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
