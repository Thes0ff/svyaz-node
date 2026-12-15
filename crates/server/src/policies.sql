-- Stage 5 durable policy metadata (invoked by the migration owner).
CREATE TABLE IF NOT EXISTS federation_rules (
    target TEXT PRIMARY KEY,
    rule_type TEXT NOT NULL CHECK (rule_type IN ('allow', 'block')),
    note TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS admin_audit_log (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    actor_user_id TEXT NOT NULL,
    action TEXT NOT NULL,
    target TEXT NOT NULL,
    details_json TEXT NOT NULL DEFAULT '{}',
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_admin_audit_log_created
    ON admin_audit_log(created_at DESC, id DESC);
