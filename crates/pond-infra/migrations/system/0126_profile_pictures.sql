-- One square picture per household member, as the JPEG every screen draws. `version` names the
-- bytes, so a screen that has them does not fetch them again. A member without a row has none.
CREATE TABLE IF NOT EXISTS profile_pictures (
    profile_id TEXT PRIMARY KEY REFERENCES profiles(id) ON DELETE CASCADE,
    jpeg       BLOB NOT NULL,
    version    TEXT NOT NULL,
    updated_at TEXT NOT NULL DEFAULT (datetime('now'))
);
