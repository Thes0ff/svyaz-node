CREATE TABLE IF NOT EXISTS lan_pairs (
    id TEXT PRIMARY KEY, node TEXT NOT NULL, digest TEXT UNIQUE NOT NULL,
    expires INTEGER NOT NULL, status TEXT NOT NULL DEFAULT 'open',
    nonce TEXT, user_id TEXT, pubkey TEXT, sas TEXT, last_poll INTEGER DEFAULT 0
);
CREATE UNIQUE INDEX IF NOT EXISTS lan_user ON lan_pairs(node,user_id) WHERE status='approved';
CREATE UNIQUE INDEX IF NOT EXISTS lan_key ON lan_pairs(node,pubkey) WHERE status='approved';
