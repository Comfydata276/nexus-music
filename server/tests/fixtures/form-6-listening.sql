-- An untagged Start from a form 6 deployment.
INSERT INTO accounts (number, email, shown, life, status, password_changes, reset_required,
    code_used, admin, music_login, music_managed, history_held, revision)
VALUES (1, 'listener@example.test', 'Listener', 0, 'on', 0, 0, 0, 0, 0, 0, 0, 0);
INSERT INTO listening_events (account, device, event_id, at_ms, is_start, line)
VALUES (1, 1, '00000000000000000000000000000001', 1000, 1,
    '{"id":"00000000000000000000000000000001","at_ms":1000,"sequence":1,"event":{"kind":"start","song_id":"lantern","title":"Lantern","artist":"Harbour Trio","album":"Westward Rooms","from":{"kind":"queue"},"began":"pressed_here","sound":"streamed","position_ms":0}}');
