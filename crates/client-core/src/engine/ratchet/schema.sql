CREATE TABLE IF NOT EXISTS crypto_vault (
    scope TEXT PRIMARY KEY, salt BLOB NOT NULL, wrapped BLOB NOT NULL, fence TEXT NOT NULL
);
-- Survives local chat eviction, a replaced legacy login and device generation changes.
CREATE TABLE IF NOT EXISTS crypto_floor (
    chat TEXT PRIMARY KEY, epoch INTEGER NOT NULL, hash TEXT NOT NULL, cutover INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS crypto_generation (
    device TEXT PRIMARY KEY, minimum INTEGER NOT NULL, scope TEXT
);
CREATE TABLE IF NOT EXISTS crypto_state (
    scope TEXT NOT NULL, kind TEXT NOT NULL, id TEXT NOT NULL,
    revision INTEGER NOT NULL, sealed BLOB NOT NULL, PRIMARY KEY(scope,kind,id)
);
CREATE TABLE IF NOT EXISTS crypto_outbox (
    scope TEXT NOT NULL, chat TEXT NOT NULL, event_id TEXT NOT NULL, epoch INTEGER NOT NULL,
    packet BLOB NOT NULL, status TEXT NOT NULL DEFAULT 'pending', PRIMARY KEY(scope,event_id)
);
CREATE TABLE IF NOT EXISTS crypto_inbox (
    scope TEXT NOT NULL, chat TEXT NOT NULL, event_id TEXT NOT NULL, seq INTEGER NOT NULL,
    packet BLOB NOT NULL, status TEXT NOT NULL DEFAULT 'pending', PRIMARY KEY(scope,event_id),
    UNIQUE(scope,chat,seq)
);
CREATE INDEX IF NOT EXISTS crypto_pending ON crypto_inbox(scope,chat,status,seq);
CREATE TABLE IF NOT EXISTS crypto_seen (
    scope TEXT NOT NULL, sender TEXT NOT NULL, session TEXT NOT NULL, idx INTEGER NOT NULL,
    digest BLOB NOT NULL, PRIMARY KEY(scope,sender,session,idx)
);
