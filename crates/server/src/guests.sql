CREATE TABLE IF NOT EXISTS call_guest_links (
    id TEXT PRIMARY KEY,
    token_hash TEXT NOT NULL UNIQUE,
    room_id TEXT NOT NULL,
    call_instance TEXT,
    created_by TEXT NOT NULL,
    label TEXT,
    expires_at INTEGER NOT NULL,
    max_uses INTEGER,
    use_count INTEGER NOT NULL DEFAULT 0,
    revoked_at INTEGER,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS guest_links_room ON call_guest_links(room_id, expires_at);
