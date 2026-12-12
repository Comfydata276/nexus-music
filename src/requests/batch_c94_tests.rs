use crate::ui;
use slint::{ComponentHandle, Model};

fn result(id: u64, count: usize) -> View {
    let lines = (0..count).map(|n| serde_json::json!({
        "title": format!("{id} song {n}"), "detail": "Meadow · Finch · On the list"
    })).collect::<Vec<_>>();
    serde_json::from_value(serde_json::json!({
        "job":id, "notice":"The request batch has finished.", "lines":lines
    })).unwrap()
}

#[test]
fn c94_only_long_finished_imports_fold_and_the_closed_model_omits_their_rows() {
    let _events = crate::controller::test_loop::take();
    let win = ui::MainWindow::new().unwrap();
    let page = win.global::<ui::View>();
    let c = ctx(1, 5);
    let mut st = Coord::default();
    st.ended.push((c, result(1, 30), false));
    composed(&st, c).update(&page, &View::default());
    assert_eq!(page.get_server_batch_lines().row_count(), 30);
    assert!(page.get_server_batch_button().is_empty());

    st.ended = vec![(c, result(2, 31), false)];
    let batch = composed(&st, c);
    batch.update(&page, &View::default());
    assert_eq!(page.get_server_batch_lines().row_count(), 0);
    assert_eq!(page.get_server_batch_button().as_str(), "Show 31 songs");
    assert_eq!(serde_json::to_value(&batch).unwrap(), serde_json::to_value(&st.ended[0].1).unwrap());
    assert_eq!(page.get_server_batch_notice().as_str(), batch.notice.as_str());
    batch.show(&page, true);
    assert_eq!(page.get_server_batch_lines().row_count(), 31);
    batch.update(&page, &batch);
    assert_eq!(page.get_server_batch_button().as_str(), "Hide songs", "refreshing the same result keeps it open");
    batch.show(&page, false);
    assert_eq!(page.get_server_batch_lines().row_count(), 0);

    st.view = Some((c, result(3, 45)));
    st.ended.push((c, result(4, 2), false));
    let together = composed(&st, c);
    batch.show(&page, true);
    together.update(&page, &batch);
    assert!(!page.get_server_batch_expanded(), "a new result closes the list");
    let titles = || page.get_server_batch_lines().iter().map(|line| line.title.to_string()).collect::<Vec<_>>();
    assert_eq!(titles().len(), 47);
    assert_eq!(&titles()[44..], ["3 song 44", "4 song 0", "4 song 1"]);
    together.show(&page, true);
    assert_eq!(titles(), together.lines.iter().map(|line| line.title.clone()).collect::<Vec<_>>());
}

#[test]
fn c94_mixed_import_counts_are_grouped_once_without_zeroes() {
    let _events = crate::controller::test_loop::take();
    let win = ui::MainWindow::new().unwrap();
    let page = win.global::<ui::View>();
    let c = ctx(1, 5);
    let mut st = Coord::default();
    for id in 1..=5 { st.ended.push((c, result(id, 500), false)); }
    let mut batch = composed(&st, c);
    for line in &mut batch.lines[..14] { line.detail = "Finch · Couldn't find a release".into(); }
    for line in &mut batch.lines[14..20] { line.detail = "Finch · Look-up failed".into(); }
    batch.show(&page, false);
    assert_eq!(page.get_server_batch_button().as_str(), "Show 2,500 songs");
    let counts = "2,480 on the list · 14 not found · 6 failed";
    assert_eq!(page.get_server_batch_counts().as_str(), counts);
    assert_eq!(page.get_server_batch_lines().row_count(), 0);
    batch.notice.push_str(&format!("\n{counts}"));
    batch.show(&page, false);
    assert!(page.get_server_batch_counts().is_empty());
}
