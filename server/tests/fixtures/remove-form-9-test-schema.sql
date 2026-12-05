DROP TRIGGER recap_erase_life;
DROP TABLE listening_device_labels;
ALTER TABLE accounts DROP COLUMN recap_bytes;
ALTER TABLE accounts DROP COLUMN recap_notice_accepted_ms;
ALTER TABLE accounts DROP COLUMN recap_notice_version;
ALTER TABLE listening_events DROP COLUMN received_ms;
ALTER TABLE listening_events DROP COLUMN raw_event;
