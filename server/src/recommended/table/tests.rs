use super::*;

struct Dir(std::path::PathBuf);

impl Dir {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("nexus-recommended-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn table(&self) -> Table { Table::open(&self.0).unwrap() }
}

impl Drop for Dir {
    fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
}

const NOW: u64 = 1_800_000_000_000;

fn made(made_ms: u64) -> Set {
    Set { songs: vec!["song:recording:a".into(), "song:4".into()], spare: vec!["song:5".into()], basis: vec![0, 7, u64::MAX], made_ms }
}

/// Its fields, one by one: what the owner was told is kept, and nothing more.
#[test]
fn a_row_is_a_persons_a_playlists_the_songs_the_spare_ones_the_basis_and_when() {
    let dir = Dir::new("fields");
    let mut table = dir.table();
    table.put(1, "41", &made(NOW), NOW).unwrap();
    assert_eq!(table.get(1, "41").unwrap(), Some(made(NOW)));
    assert_eq!((table.get(2, "41").unwrap(), table.get(1, "42").unwrap()), (None, None));
    let names = |of: &str| -> Vec<String> {
        table.0.prepare(of).unwrap().query_map([], |row| row.get(0)).unwrap().collect::<Result<_>>().unwrap()
    };
    assert_eq!(names("SELECT name FROM sqlite_schema WHERE type='table'"), ["sets"]);
    assert_eq!(names("SELECT name FROM pragma_table_info('sets')"), ["account", "playlist", "songs", "spare", "basis", "made"]);
}

#[test]
fn rows_go_with_their_playlist_their_person_and_after_ninety_days() {
    let dir = Dir::new("go");
    let mut table = dir.table();
    for (account, playlist) in [(1, "41"), (1, "42"), (2, "41"), (3, "43")] { table.put(account, playlist, &made(NOW), NOW).unwrap(); }
    let there = |table: &Table| [(1, "41"), (1, "42"), (2, "41"), (3, "43")].map(|(account, playlist)| table.get(account, playlist).unwrap().is_some());
    // The first has only 42 now. 41 of the second is another's row.
    table.playlists(1, &["42".into(), "50".into()]).unwrap();
    assert_eq!(there(&table), [false, true, true, true]);
    table.people(&[1, 3], NOW).unwrap();
    assert_eq!(there(&table), [false, true, false, true]);
    table.forget(3, "43").unwrap();
    assert_eq!(there(&table), [false, true, false, false]);
    // Whether by the round that is made anyway, or when another is kept.
    table.people(&[1, 3], NOW + KEPT_MS).unwrap();
    assert_eq!(there(&table), [false, true, false, false]);
    table.put(3, "43", &made(NOW + KEPT_MS + 1), NOW + KEPT_MS + 1).unwrap();
    assert_eq!(there(&table), [false, false, false, true]);
    table.people(&[], NOW).unwrap();
    assert_eq!(there(&table), [false; 4]);
}

#[test]
fn a_file_of_another_version_is_begun_anew_and_one_that_is_something_else_is_left_alone() {
    let dir = Dir::new("version");
    for other in [0, VERSION + 1] {
        dir.table().put(1, "41", &made(NOW), NOW).unwrap();
        assert!(dir.table().get(1, "41").unwrap().is_some(), "it is there after a restart");
        dir.table().0.execute_batch(&format!("ALTER TABLE sets ADD COLUMN more TEXT; PRAGMA user_version={other};")).unwrap();
        let mut table = dir.table();
        assert_eq!(table.get(1, "41").unwrap(), None);
        table.put(1, "41", &made(NOW), NOW).unwrap();
    }
    let file = dir.0.join(FILE);
    std::fs::remove_file(&file).unwrap();
    for end in ["-wal", "-shm"] { let _ = std::fs::remove_file(dir.0.join(format!("{FILE}{end}"))); }
    Connection::open(&file).unwrap().execute_batch("CREATE TABLE other(a); INSERT INTO other VALUES(1);").unwrap();
    assert!(Table::open(&dir.0).is_err());
    let kept: i64 = Connection::open(&file).unwrap().query_row("SELECT a FROM other", [], |row| row.get(0)).unwrap();
    assert_eq!(kept, 1);
}

#[test]
fn a_row_that_does_not_read_is_no_set() {
    let dir = Dir::new("row");
    let mut table = dir.table();
    for wrong in ["songs='nothing'", "spare='{}'", "basis=x'0102'", "made=-1"] {
        table.put(1, "41", &made(NOW), NOW).unwrap();
        table.0.execute(&format!("UPDATE sets SET {wrong}"), []).unwrap();
        assert_eq!(table.get(1, "41").unwrap(), None, "{wrong}");
    }
}
