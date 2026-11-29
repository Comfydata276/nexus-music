ALTER TABLE music_logins ADD COLUMN navidrome_id TEXT;
ALTER TABLE music_logins ADD COLUMN navidrome_owner BLOB CHECK (length(navidrome_owner) = 32);
CREATE TABLE navidrome_admin (
    revision INTEGER PRIMARY KEY CHECK (revision > 0),
    internal TEXT NOT NULL,
    name TEXT NOT NULL,
    sealed BLOB NOT NULL
) STRICT;
CREATE TABLE navidrome_work_key (
    one INTEGER PRIMARY KEY CHECK (one = 1),
    part BLOB NOT NULL CHECK (length(part) = 32)
) STRICT;
INSERT INTO navidrome_work_key VALUES (1, randomblob(32));
