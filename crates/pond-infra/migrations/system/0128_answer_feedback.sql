-- What each member thought of an answer, and whether each tool call behind it worked. Collected
-- only: nothing trains on either, and no prompt is built from them.
--
-- Tables of their own, not columns on session_messages: a conversation that is nobody's is read by
-- every member, so one `liked` per message showed one member's vote to the rest and let them change
-- it. Rows go with the message, and so with its conversation, and with the member.

CREATE TABLE IF NOT EXISTS answer_votes (
    message_id TEXT NOT NULL REFERENCES session_messages(id) ON DELETE CASCADE,
    profile_id TEXT NOT NULL REFERENCES profiles(id) ON DELETE CASCADE,
    liked      INTEGER NOT NULL CHECK (liked IN (0, 1)),
    created_at TEXT NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (message_id, profile_id)
);

CREATE INDEX IF NOT EXISTS idx_answer_votes_profile ON answer_votes(profile_id);

-- The tool's name and whether it worked, never what it was asked or what it said. `profile_id` is
-- copied from the conversation by the insert; one that is nobody's records none, since nobody
-- could find or delete them.
CREATE TABLE IF NOT EXISTS tool_outcomes (
    message_id TEXT NOT NULL REFERENCES session_messages(id) ON DELETE CASCADE,
    call_id    TEXT NOT NULL,
    profile_id TEXT NOT NULL REFERENCES profiles(id) ON DELETE CASCADE,
    tool       TEXT NOT NULL,
    worked     INTEGER NOT NULL CHECK (worked IN (0, 1)),
    created_at TEXT NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (message_id, call_id)
);

CREATE INDEX IF NOT EXISTS idx_tool_outcomes_profile ON tool_outcomes(profile_id);

-- An old vote is taken for its conversation's member. One in a conversation that is nobody's could
-- be anyone's, so it is dropped, as is one on anything but a finished answer. The join to `profiles`
-- keeps a conversation still naming a member who is gone from failing the whole migration. When a
-- vote was cast was never kept, so it takes its message's time.
INSERT INTO answer_votes (message_id, profile_id, liked, created_at)
SELECT m.id, p.id, m.liked <> 0, m.created_at
  FROM session_messages m
  JOIN sessions s ON s.id = m.session_id
  JOIN profiles p ON p.id = s.profile_id
 WHERE m.liked IS NOT NULL
   AND m.role = 'assistant'
   AND (CASE WHEN json_valid(m.note_json)
             THEN json_extract(m.note_json, '$.interrupted') END) IS NOT 1;

ALTER TABLE session_messages DROP COLUMN liked;
