DROP TABLE removed_plays;
DROP TABLE removed_listeners;
DROP INDEX listening_stream_received;
ALTER TABLE listening_events DROP COLUMN stream_address_revision;
ALTER TABLE listening_events DROP COLUMN stream_received_ms;
ALTER TABLE meta DROP COLUMN music_apps_revision;
ALTER TABLE meta DROP COLUMN music_apps_since;
