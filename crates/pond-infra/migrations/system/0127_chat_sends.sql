-- One row per message a phone has sent under its own id, so a repeat never starts a second turn.
-- Ids only, never words. No foreign keys, on purpose: the record outlives its message, its
-- conversation and its member, and a phone can be paired without a devices row.
CREATE TABLE IF NOT EXISTS chat_sends (
    device_id         TEXT NOT NULL,
    client_message_id TEXT NOT NULL,
    session_id        TEXT,
    -- The user row; NULL for an answer to a question, or a message stopped before it was saved.
    message_id        TEXT,
    run_id            TEXT,
    -- Set only when the words answered a waiting question batch.
    batch_id          TEXT,
    created_at        TEXT NOT NULL DEFAULT (datetime('now')),
    -- When its turn ended, for any reason. A turn without it was cut off by a restart.
    ended_at          TEXT,
    PRIMARY KEY (device_id, client_message_id)
);
