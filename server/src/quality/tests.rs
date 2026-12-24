use super::{*, facts::{Fact, quality}, list::File, table::tests::Rig};

/// A list with one song in it, as its worker leaves it.
pub(crate) fn prepared() -> (Quality, impl Drop) {
    let rig = Rig::new();
    let fact = Fact::Known(quality("FLAC", Some(96_000), Some(24), Some(true)));
    rig.table().take(&[File { recording: "song:recording:a".into(), size: 10, album: 1, mark: "1".into(), fact }]).unwrap();
    let service = Quality { location: Some(Arc::new((rig.0.clone(), "fixture".into()))), ..Quality::inactive("current") };
    (service, rig)
}

#[tokio::test]
async fn a_damaged_list_is_not_answered_with_and_the_worker_is_told() {
    let (service, _rig) = prepared();
    assert_eq!(service.after(None, 0).await.unwrap().songs.len(), 1);
    assert!(!service.shared.was_damaged());
    std::fs::write(service.location.as_ref().unwrap().0.join(table::FILE), [7; 9000]).unwrap();
    assert!(service.after(None, 0).await.is_none());
    assert!(service.shared.was_damaged());
    assert!(Quality::disabled().after(None, 0).await.is_none());
}

#[test]
fn without_a_reader_there_is_no_list_and_the_page_is_told_why() {
    let (bench, _) = crate::accounts::bench::Bench::new("quality-reader", &[]);
    let rig = Rig::new();
    let file = rig.0.join("reader");
    let look = || {
        let service = Quality::from_file(&bench.accounts, rig.0.clone(), &file);
        (service.configured(), serde_json::to_value(service.status()).unwrap()["state"].as_str().unwrap().to_owned())
    };
    assert_eq!(look(), (false, "off".into()));
    std::fs::write(&file, "{}").unwrap();
    assert_eq!(look(), (false, "configuration".into()));
}
