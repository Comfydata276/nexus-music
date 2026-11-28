-- Synthetic data made by the Keeper at 714c8cc. SQLite dump, including rows.
PRAGMA application_id = 1314409811;
PRAGMA user_version = 4;
BEGIN TRANSACTION;
CREATE TABLE accounts (
    number INTEGER PRIMARY KEY CHECK (number > 0),
    email TEXT NOT NULL UNIQUE,
    shown TEXT NOT NULL,
    password BLOB CHECK (password IS NULL OR length(password) = 32),
    password_salt BLOB CHECK (password_salt IS NULL OR length(password_salt) = 16),
    password_memory INTEGER,
    password_passes INTEGER,
    password_lanes INTEGER,
    life INTEGER NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('on', 'off')),
    password_changes INTEGER NOT NULL,
    reset_required INTEGER NOT NULL CHECK (reset_required IN (0, 1)),
    code_number INTEGER CHECK (code_number IS NULL OR code_number >= 0),
    code_used INTEGER NOT NULL CHECK (code_used IN (0, 1)),
    code_expires INTEGER CHECK ((code_number IS NULL) = (code_expires IS NULL)),
    admin INTEGER NOT NULL CHECK (admin IN (0, 1)),
    music_login INTEGER NOT NULL,
    music_managed INTEGER NOT NULL CHECK (music_managed IN (0, 1)),
    music_recovery TEXT CHECK (music_recovery IN ('rotate', 'enter')),
    history_held INTEGER NOT NULL CHECK (history_held IN (0, 1)),
    revision INTEGER NOT NULL,
    CHECK ((password IS NULL) = (password_salt IS NULL))
) STRICT;
INSERT INTO "accounts" VALUES(1,'root@example.org','A made-up name',X'85E7EAC2862F1CBD85BC18769C75172C3FDCD899AB468B9E973D59EC620D9991',X'20202020202020202020202020202020',19456,2,1,0,'on',1,0,0,1,1800604800000,1,0,0,NULL,0,1);
INSERT INTO "accounts" VALUES(2,'alice@example.org','A made-up name',X'308C1CF897A05C3584D7186E30BB80BA686CE171F54CB380B20FAB93799F7341',X'0C0C0C0C0C0C0C0C0C0C0C0C0C0C0C0C',19456,2,1,0,'on',1,0,0,1,1800604800000,0,1,0,NULL,0,1);
INSERT INTO "accounts" VALUES(3,'bob@example.org','A made-up name',X'6F5ECB8FC873D204B6D63341061DA5235D987850A6515827487607E4B3BE2857',X'16161616161616161616161616161616',19456,2,1,0,'on',1,0,0,1,1800604800000,0,1,0,NULL,0,1);
CREATE TABLE codes (
    account INTEGER NOT NULL REFERENCES accounts (number) ON DELETE CASCADE,
    number INTEGER NOT NULL CHECK (number >= 0),
    code BLOB NOT NULL UNIQUE CHECK (length(code) = 32),
    made_at INTEGER NOT NULL,
    until INTEGER NOT NULL,
    PRIMARY KEY (account, number)
) STRICT, WITHOUT ROWID;
CREATE TABLE devices (
    id INTEGER PRIMARY KEY CHECK (id > 0),
    account INTEGER NOT NULL REFERENCES accounts (number) ON DELETE CASCADE,
    secret BLOB NOT NULL CHECK (length(secret) = 32),
    name TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('pc', 'phone')),
    version TEXT NOT NULL,
    first_signed_in INTEGER NOT NULL,
    last_heard INTEGER,
    number INTEGER NOT NULL CHECK (number >= 0),
    UNIQUE (account, secret)
) STRICT;
INSERT INTO "devices" VALUES(1,1,X'BD706ED14485E080F660CA1BC9865CFB7ABCC56B9D16E961A526083D942D6A14','','pc','',1800000000000,NULL,0);
INSERT INTO "devices" VALUES(2,2,X'F0E38B830EBD8A506615ECD154330EC07FF6BF5030447B44E297DB1D4B7514AC','','pc','',1800000000000,NULL,0);
INSERT INTO "devices" VALUES(3,2,X'967EBE35961D9404B393547BC6758397DDF39C46A8BF479CAB1A644F9C9B2560','','pc','',1800000000000,NULL,0);
INSERT INTO "devices" VALUES(4,3,X'C948FAA4D3613332D53BAC5BBBC52558685A4D3CC16FF48B14CB2F1F85A7C94B','','pc','',1800000000000,NULL,0);
CREATE TABLE diagnostic_reports (
    row_id INTEGER PRIMARY KEY AUTOINCREMENT,
    account INTEGER NOT NULL REFERENCES accounts (number) ON DELETE CASCADE,
    device INTEGER NOT NULL REFERENCES devices (id) ON DELETE CASCADE,
    restore INTEGER NOT NULL,
    request_id BLOB NOT NULL CHECK (length(request_id) = 8),
    received_ms INTEGER NOT NULL,
    text TEXT NOT NULL,
    UNIQUE (device, restore, request_id)
) STRICT;
INSERT INTO "diagnostic_reports" VALUES(1,2,2,0,X'0102030405060708',1800000120000,'a made-up report');
CREATE TABLE listening_events (
    row_id INTEGER PRIMARY KEY AUTOINCREMENT,
    account INTEGER NOT NULL REFERENCES accounts (number) ON DELETE CASCADE,
    device INTEGER NOT NULL,
    event_id TEXT NOT NULL CHECK (length(event_id) = 32),
    at_ms INTEGER NOT NULL,
    is_start INTEGER NOT NULL CHECK (is_start IN (0, 1)),
    line TEXT NOT NULL,
    UNIQUE (account, event_id)
) STRICT;
INSERT INTO "listening_events" VALUES(1,2,2,'00000000000000000000000000000000',1800000120000,1,'a made-up track');
INSERT INTO "listening_events" VALUES(2,2,2,'00000000000000000000000000000001',1800000120000,1,'a made-up track');
INSERT INTO "listening_events" VALUES(3,2,2,'00000000000000000000000000000002',1800000120000,1,'a made-up track');
INSERT INTO "listening_events" VALUES(4,3,4,'00000000000000000000000000000003',1800000120000,1,'a made-up track');
CREATE TABLE listening_totals (
    account INTEGER PRIMARY KEY REFERENCES accounts (number) ON DELETE CASCADE,
    starts INTEGER NOT NULL
) STRICT;
INSERT INTO "listening_totals" VALUES(2,3);
INSERT INTO "listening_totals" VALUES(3,1);
CREATE TABLE meta (
    one INTEGER PRIMARY KEY CHECK (one = 1),
    backend BLOB NOT NULL CHECK (length(backend) = 16),
    restore INTEGER NOT NULL CHECK (restore >= 0),
    changes INTEGER NOT NULL CHECK (changes >= 0),
    made_at INTEGER NOT NULL,
    written_at INTEGER NOT NULL,
    restored_at INTEGER,
    restored_from INTEGER,
    music_public TEXT,
    diagnostics_default INTEGER CHECK (diagnostics_default IN (0, 1))
, lidarr_checked_seal BLOB CHECK (length(lidarr_checked_seal) = 32)) STRICT;
INSERT INTO "meta" VALUES(1,X'44C2BC75FAFA10D14B8E8A0EC74D7FB5',0,20,1800000000000,1800000120000,NULL,NULL,NULL,NULL,X'E06C5DB83D1196B47C4F5C153BD3FEA02717C466607A159ED75150796052E570');
CREATE TABLE music_logins (
    account INTEGER PRIMARY KEY REFERENCES accounts (number) ON DELETE CASCADE,
    count INTEGER NOT NULL CHECK (count > 0),
    name TEXT NOT NULL,
    sealed BLOB NOT NULL,
    internal TEXT NOT NULL
) STRICT;
INSERT INTO "music_logins" VALUES(2,1,'alice',X'07070707070707070707070707070707070707070707070707070707070707070707070707070707070707070707070707070707070707070707070707070707','http://navidrome:4533');
INSERT INTO "music_logins" VALUES(3,1,'bob',X'08080808080808080808080808080808080808080808080808080808080808080808080808080808080808080808080808080808080808080808080808080808','http://navidrome:4533');
CREATE TABLE requests_jobs (
    id INTEGER PRIMARY KEY,
    restore INTEGER NOT NULL,
    account INTEGER NOT NULL,
    session INTEGER NOT NULL,
    request BLOB NOT NULL,
    change BLOB NOT NULL,
    work BLOB NOT NULL,
    stage INTEGER NOT NULL DEFAULT 0,
    result TEXT,
    UNIQUE (restore, account, session, request)
) STRICT;
INSERT INTO "requests_jobs" VALUES(1,0,3,5,X'01',X'02',X'03',0,NULL);
CREATE TABLE requests_lines (
    job INTEGER NOT NULL REFERENCES requests_jobs (id) ON DELETE CASCADE,
    line INTEGER NOT NULL,
    progress TEXT NOT NULL,
    PRIMARY KEY (job, line)
) STRICT, WITHOUT ROWID;
INSERT INTO "requests_lines" VALUES(1,0,'asked');
CREATE TABLE requests_owners (
    binding BLOB NOT NULL,
    account INTEGER NOT NULL REFERENCES accounts (number) ON DELETE CASCADE,
    release TEXT NOT NULL,
    asked_ms INTEGER NOT NULL, metadata BLOB NOT NULL DEFAULT x'', placed INTEGER NOT NULL DEFAULT 0 CHECK (placed IN (0, 1)),
    PRIMARY KEY (binding, account, release)
) STRICT, WITHOUT ROWID;
INSERT INTO "requests_owners" VALUES(X'AA',3,'release-1',1,X'01',1);
CREATE TABLE requests_way_back (
    id INTEGER PRIMARY KEY,
    binding BLOB NOT NULL,
    artist INTEGER NOT NULL,
    artist_key TEXT NOT NULL,
    setting TEXT NOT NULL,
    UNIQUE (binding, artist)
) STRICT;
INSERT INTO "requests_way_back" VALUES(1,X'AA',7,'a-musicbrainz-id','monitored');
CREATE TABLE sessions (
    device INTEGER PRIMARY KEY REFERENCES devices (id) ON DELETE CASCADE,
    id INTEGER NOT NULL CHECK (id > 0),
    hash BLOB NOT NULL UNIQUE CHECK (length(hash) = 32),
    last_used INTEGER NOT NULL,
    sign_out BLOB NOT NULL CHECK (length(sign_out) = 32),
    kind TEXT CHECK (kind IN ('app', 'page')),
    leave_for TEXT,
    leave_life INTEGER,
    leave_revision INTEGER,
    leave_admin INTEGER,
    leave_granted INTEGER,
    leave_serial INTEGER,
    leave_hash BLOB CHECK (leave_hash IS NULL OR length(leave_hash) = 32),
    CHECK ((leave_for IS NULL) = (leave_hash IS NULL))
) STRICT;
INSERT INTO "sessions" VALUES(1,1,X'43995242F11CF473C3C02DFD43A9AF02B9E6F7B42F3429BE52DC6508EACCEDF2',1800000120000,X'2DFAF12731A94C197E02A27376182FEDEBA67F476DC1E32F84B95A8657CD4042','page',NULL,NULL,NULL,NULL,NULL,NULL,NULL);
INSERT INTO "sessions" VALUES(2,2,X'72CD6E8422C407FB6D098690F1130B7DED7EC2F7F5E1D30BD9D521F015363793',1800000060000,X'DFB417454D7432715ECFAA33D89ABDABA4457C3B2CBD85A4A20620D0CD806DA6','app',NULL,NULL,NULL,NULL,NULL,NULL,NULL);
INSERT INTO "sessions" VALUES(3,3,X'648AA5C579FB30F38AF744D97D6EC840C7A91277A499A0D780F3E7314ECA090B',1800000060000,X'61A60D172F92E0EF051B89734AC015A4F4DB1301507FC3FD1A0B191E155E4835','app','9/delete-history',0,1,0,1800000120000,1,X'F8261A56BBC8EFC5675429C512D3B14DE7F6A0866C1247FE4865D3968314A1CD');
INSERT INTO "sessions" VALUES(4,4,X'F849D67325FACF04177BC663B2DC544051831C589EF581D412F2EBA44834E77C',1800000060000,X'64C07D635CCAAA06BA7E75596337AB9596E4AF0E72C8540B5D65930CB399A710','app',NULL,NULL,NULL,NULL,NULL,NULL,NULL);
CREATE INDEX devices_by_account ON devices (account);
CREATE INDEX listening_recent ON listening_events (account, at_ms DESC, row_id DESC) WHERE is_start = 1;
CREATE TRIGGER listening_count_start AFTER INSERT ON listening_events
WHEN NEW.is_start = 1 BEGIN
    INSERT INTO listening_totals (account, starts) VALUES (NEW.account, 1)
    ON CONFLICT (account) DO UPDATE SET starts = starts + 1;
END;
CREATE TRIGGER listening_erase_life AFTER UPDATE OF life ON accounts
WHEN NEW.life > OLD.life AND NEW.history_held = 0 BEGIN
    DELETE FROM listening_events WHERE account = NEW.number;
    DELETE FROM listening_totals WHERE account = NEW.number;
END;
CREATE INDEX diagnostics_device ON diagnostic_reports (device, row_id DESC);
CREATE INDEX diagnostics_account ON diagnostic_reports (account, row_id DESC);
CREATE INDEX diagnostics_expiry ON diagnostic_reports (received_ms, row_id);
CREATE INDEX requests_jobs_stage ON requests_jobs (restore, stage, id);
CREATE INDEX requests_owners_release ON requests_owners (binding, release, account);
CREATE TRIGGER requests_owners_placed_stays BEFORE UPDATE OF placed ON requests_owners
WHEN OLD.placed = 1 AND NEW.placed = 0 BEGIN
    SELECT RAISE(ABORT, 'a placement once recorded is never cleared');
END;
CREATE INDEX listening_by_time ON listening_events(at_ms DESC, row_id DESC) WHERE is_start = 1;
DELETE FROM "sqlite_sequence";
INSERT INTO "sqlite_sequence" VALUES('listening_events',4);
INSERT INTO "sqlite_sequence" VALUES('diagnostic_reports',1);
COMMIT;
