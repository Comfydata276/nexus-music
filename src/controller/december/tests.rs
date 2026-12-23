use nexus_core::nexus::events::{
    december::{self as core_page, Block, DecemberView, Policy, RecordingState, ViewState},
    lookback::{self, DayTotal, FirstPlay, LibraryCandidates, LocalDate, Lookback, Rank},
};
use slint::private_unstable_api::re_exports::{ComplexText, ItemRc, LogicalRect, SimpleText, WindowInner};
use slint::{ComponentHandle, Model};
use crate::{pages::{CardData, PageData, december}, search::Library, subsonic::{Playlist, Song}, ui};

fn example(plays: u64) -> Lookback {
    let date = LocalDate::from_ymd(2026, 12, 1).unwrap();
    let rank = |key: &str, name: &str| Rank {
        key: key.into(), name: name.into(), detail: String::new(), album: String::new(),
        plays, heard_ms: plays * 30_000,
    };
    Lookback {
        starts: plays, plays, heard_ms: plays * 30_000, fallback_local_plays: plays,
        unique_songs: 1, unique_playlists: 1, unique_artists: 1, unique_albums: 1, unique_genres: 1,
        songs: vec![Rank { detail: "Juniper Static".into(), album: "Glasswork".into(), ..rank("song", "Glass Lantern") }],
        artists: vec![rank("juniper", "Juniper Static")],
        albums: vec![Rank { detail: "Juniper Static".into(), ..rank("glass", "Glasswork") }],
        genres: vec![rank("Folk", "Folk")], playlists: vec![rank("night", "Night Drive")],
        first_play: Some(FirstPlay {
            song_id: "song".into(), title: "Glass Lantern".into(), artist: "Juniper Static".into(),
            album: "Glasswork".into(), started_at_ms: 1_796_074_920_000, local_date: date,
            local_hour: 7, local_minute: 42, local_estimated: true,
        }),
        days: vec![DayTotal { date, plays, heard_ms: plays * 30_000 }],
        ..lookback::tally(&[], core_page::query(600), None, 0, None)
    }
}

fn window(width: f32, height: f32) -> ui::MainWindow {
    let win = ui::MainWindow::new().unwrap();
    win.window().set_size(slint::LogicalSize::new(width, height));
    let app = win.global::<ui::App>();
    app.set_signed_in(true);
    app.set_page(ui::Page::Search);
    app.set_queue_open(width >= 1100.);
    win.show().unwrap();
    win
}

fn page(answer: &Lookback) -> PageData {
    december::project(Some(answer), ViewState::default(), None, &[])
}

fn draw(win: &ui::MainWindow, old: &PageData, new: &PageData) -> ui::DecemberPage {
    let view = win.global::<ui::View>();
    super::install(&view, old.december.as_deref(), new.december.as_deref());
    view.get_december()
}

// Walk the actual Slint text items after layout, including the rest of the scrollable page.
fn word_items(win: &ui::MainWindow) -> Vec<(String, ItemRc)> {
    win.window().take_snapshot().unwrap();
    win.window().take_snapshot().unwrap();
    current_word_items(win)
}

fn current_word_items(win: &ui::MainWindow) -> Vec<(String, ItemRc)> {
    fn visit(item: &ItemRc, out: &mut Vec<(String, ItemRc)>) {
        let text = item.downcast::<ComplexText>().map(|t| t.as_pin_ref().text().to_string())
            .or_else(|| item.downcast::<SimpleText>().map(|t| t.as_pin_ref().text().to_string()));
        if let Some(s) = text.filter(|s| !s.is_empty()) {
            out.push((s, item.clone()));
        }
        let mut child = item.first_child();
        while let Some(at) = child {
            visit(&at, out);
            child = at.next_sibling();
        }
    }
    let mut out = Vec::new();
    visit(&WindowInner::from_pub(win.window()).window_item_rc().unwrap(), &mut out);
    out
}

fn words(win: &ui::MainWindow) -> Vec<String> {
    word_items(win).into_iter().map(|(s, _)| s).collect()
}

fn expected(v: &DecemberView) -> Vec<String> {
    let mut out = vec![v.back_label.clone(), v.title.clone(), v.refresh_label.clone(), v.subtitle.clone(), v.rule_note.clone()];
    out.extend(v.notices.iter().cloned());
    out.extend(v.status_message.iter().chain(&v.empty_message).cloned());
    out.extend(v.empty_notes.iter().cloned());
    for block in &v.blocks {
        match block {
            Block::Overview(a) => {
                let s = &a.first_song;
                out.extend([s.heading.clone(), s.title.clone()]);
                out.extend(s.artist.iter().chain(&s.album).chain(&s.playlist).cloned());
                out.push(s.when.clone());
                for figure in &a.figures {
                    out.extend(figure.value.iter().cloned());
                    out.push(figure.label.clone());
                }
                out.extend(a.notes.iter().cloned());
            }
            Block::List(list) => {
                out.push(list.heading.clone());
                out.extend(list.summary.iter().cloned());
                out.push(list.note.clone());
                for row in &list.rows {
                    out.extend([row.name.clone(), row.detail.clone(), row.count.clone()]);
                }
                out.extend(list.footnotes.iter().cloned());
            }
            Block::Days(d) => {
                out.push(d.heading.clone());
                out.extend(d.bars.iter().map(|b| b.tick.clone()));
                out.extend(d.lines.iter().chain(&d.notes).cloned());
            }
            Block::Habits(h) => {
                out.push(h.heading.clone());
                for chart in &h.charts {
                    out.extend([chart.heading.clone(), chart.summary.clone()]);
                    out.extend(chart.bars.iter().map(|b| b.tick.clone()));
                }
                out.extend(h.notes.iter().cloned());
            }
        }
    }
    if let Some(about) = &v.about {
        out.push(about.heading.clone());
        out.extend(about.lines.iter().cloned());
    }
    out.retain(|s| !s.is_empty());
    out
}

#[test]
fn december_renders_core_states() {
    let _loop = crate::controller::test_loop::take();
    let win = window(820., 560.);
    let chrome = words(&win);
    let mut old = PageData::default();
    let mut check = |answer: &Lookback, state| {
        let core = core_page::view(Some(answer), &LibraryCandidates::default(), state);
        let data = december::project(Some(answer), state, None, &[]);
        draw(&win, &old, &data);
        let actual = words(&win);
        let title = actual.iter().position(|s| s == &core.title);
        assert!(title.is_some(), "missing December heading for {:?}", core.status);
        let mut all = chrome.clone();
        // Back immediately precedes the title. Every other item outside the page stays put.
        let start = title.unwrap() - 1;
        all.splice(start..start, expected(&core));
        assert_eq!(actual, all, "page differs from core for {:?}", core.status);
        assert!(data.local && !serde_json::to_string(&data).unwrap().contains("Glass Lantern"));
        old = data;
    };
    let ready = ViewState::default();
    check(&example(2), ViewState::loading());
    check(&example(2), ViewState::failed());
    let mut empty = lookback::tally(&[], core_page::query(600), None, 1, None);
    for (short, missing) in [(0, 0), (1, 0), (1, 1)] {
        empty.starts = short + missing;
        empty.short_heard = short;
        empty.unknown_heard = missing;
        check(&empty, ready);
    }
    let mut one = example(1);
    one.unique_artists = 0;
    one.artists.clear();
    check(&one, ready);
    let mut many = example(6);
    many.unique_songs = 6;
    many.songs = (1..=6).map(|n| Rank {
        key: n.to_string(), name: format!("Song {n}"), plays: 1, heard_ms: 30_000, ..many.songs[0].clone()
    }).collect();
    check(&two_dates(many), ready);
    win.hide().unwrap();
}

#[test]
fn december_announces_a_refresh_error_once_until_recovery() {
    let _loop = crate::controller::test_loop::take();
    let win = window(820., 560.);
    let empty = lookback::tally(&[], core_page::query(600), None, 0, None);
    let mut old = PageData::default();
    for answer in [example(2), empty] {
        let good = page(&answer);
        let original = &good.december.as_ref().unwrap().view;
        let first = draw(&win, &old, &good);
        assert_eq!(first.announcement.as_str(), original.accessible_summary.as_str());

        let mut failed = good.clone();
        failed.december.as_mut().unwrap().view.notices.push(core_page::ERROR_MESSAGE.into());
        let announced = draw(&win, &good, &failed);
        assert_eq!(announced.announcement.as_str(), core_page::ERROR_MESSAGE);
        let following = original.empty_message.as_deref().unwrap_or("First song");
        assert!(words(&win).windows(2).any(|pair| pair[0] == core_page::ERROR_MESSAGE && pair[1] == following));

        // Identical ticks leave the live region alone. A redraw with the
        // same error and another notice must not announce the failure again.
        let unchanged = draw(&win, &failed, &failed);
        assert!(unchanged.notices == announced.notices);
        assert_eq!(unchanged.announcement, announced.announcement);
        let mut changed = failed.clone();
        changed.december.as_mut().unwrap().view.notices.push(core_page::UNREADABLE_HISTORY_NOTICE.into());
        assert!(draw(&win, &failed, &changed).announcement.is_empty());
        assert!(draw(&win, &changed, &good).announcement.is_empty());
        assert_eq!(draw(&win, &good, &failed).announcement.as_str(), core_page::ERROR_MESSAGE);
        assert!(draw(&win, &failed, &good).announcement.is_empty());
        old = good;
    }
    win.hide().unwrap();
}

#[test]
fn december_places_recording_notices_before_the_result() {
    let _loop = crate::controller::test_loop::take();
    let win = window(820., 560.);
    let mut old = PageData::default();
    let policy = Policy { show_when_recording_off: true, ..Default::default() };
    for (state, note) in [(RecordingState::Off, core_page::RECORDING_OFF_NOTE),
                          (RecordingState::NotAccepted, core_page::NOT_ACCEPTED_NOTE)] {
        let data = december::project(Some(&example(2)), ViewState::ready(state, policy), None, &[]);
        draw(&win, &old, &data);
        let shown = words(&win);
        assert!(shown.windows(2).any(|pair| pair[0] == note && pair[1] == "First song"), "missing notice for {state:?}");
        old = data;
    }
    win.hide().unwrap();
}

#[test]
fn december_resolves_only_current_targets_and_art() {
    let _loop = crate::controller::test_loop::take();
    let win = window(820., 560.);
    let card = |id: &str| CardData { id: id.into(), cover: id.into(), ..Default::default() };
    let library = Library {
        songs: vec![Song { id: "song".into(), cover_art: "art".into(), ..Default::default() }],
        artists: vec![card("juniper")], albums: vec![card("glass")], ..Default::default()
    };
    let playlist = Playlist { id: "night".into(), name: "After dark".into(), ..Default::default() };
    let data = december::project(Some(&example(2)), ViewState::default(), Some(&library), &[playlist]);
    let shown = draw(&win, &PageData::default(), &data);
    let rows = |p: &ui::DecemberPage| p.blocks.iter().filter_map(|b| b.rows.row_data(0))
        .map(|r| (r.available, r.art.to_string())).collect::<Vec<_>>();
    assert_eq!(rows(&shown), ["art", "juniper", "glass", "", ""].map(|art| (true, art.to_owned())), "resolved rows");
    assert!(words(&win).iter().any(|s| s == "After dark"));
    let gone = draw(&win, &data, &page(&example(2)));
    assert_eq!(rows(&gone), [false, false, false, true, false].map(|available| (available, String::new())));
    assert!(words(&win).iter().any(|s| s == "Night Drive"));
    win.hide().unwrap();
}

#[test]
fn december_late_answer_replaces_the_first_song() {
    let _loop = crate::controller::test_loop::take();
    let win = window(820., 560.);
    let first = page(&example(2));
    draw(&win, &PageData::default(), &first);
    assert!(words(&win).iter().any(|s| s == "Glass Lantern"), "first answer missing");
    let mut late = example(3);
    late.first_play.as_mut().unwrap().title = "Dawn".into();
    late.first_play.as_mut().unwrap().local_hour = 6;
    draw(&win, &first, &page(&late));
    let shown = words(&win);
    assert!(shown.windows(2).any(|pair| pair[0] == "First song" && pair[1] == "Dawn"));
    assert!(shown.iter().any(|s| s == "3 plays"));
    assert!(!shown.iter().any(|s| s.contains("7:42")));
    win.hide().unwrap();
}

#[test]
fn december_unchanged_answer_keeps_the_drawn_models() {
    let _loop = crate::controller::test_loop::take();
    let win = window(820., 560.);
    let data = page(&example(2));
    let first = draw(&win, &PageData::default(), &data);
    assert!(first.blocks.row_count() > 0, "no drawn blocks to retain");
    // ModelRc equality compares identity. An equal reconstruction would lose row focus.
    let again = draw(&win, &data, &page(&example(2)));
    assert_eq!(first.blocks, again.blocks);
    draw(&win, &data, &PageData::default());
    assert!(!words(&win).iter().any(|s| s == core_page::TITLE));
    win.hide().unwrap();
}

/// A first song named at absurd length (WIN-FIX2 F): the whole title, and below it the artist and
/// the time, clear of each other and reached by scrolling. (Until then the title was cut at two
/// lines, and this asked for the time in sight without scrolling: a title never cut, about 24
/// lines here, puts it below the window. Titles people have are in `fixes/first_song.rs`.)
#[test]
fn december_keeps_an_endless_title_the_time_under_it_and_spoken_peaks() {
    let _loop = crate::controller::test_loop::take();
    let mut answer = two_dates(example(3));
    let title = "Glass Lantern on a very long winter night ".repeat(24);
    answer.first_play.as_mut().unwrap().title = title.clone();
    for (width, height) in [(820., 560.), (1143., 746.)] {
        let win = window(width, height);
        let shown = draw(&win, &PageData::default(), &page(&answer));
        assert!(shown.blocks.row_count() > 0, "missing first-song card at {width}x{height}");
        let first = shown.blocks.row_data(0).unwrap();
        assert!(first.spoken.contains(title.as_str()));
        assert_eq!(first.time.as_str(), "Tue 1 Dec, about 7:42 am");
        let core = core_page::view(Some(&answer), &LibraryCandidates::default(), ViewState::default());
        let [.., Block::Days(days), Block::Habits(habits)] = core.blocks.as_slice() else {
            panic!("the two-date fixture must exercise Days and Habits");
        };
        assert_eq!(days.bars.len(), 31);
        assert_eq!(habits.charts.len(), 2);
        assert_eq!(shown.blocks.row_count(), core.blocks.len());
        let daily = shown.blocks.row_data(core.blocks.len() - 2).unwrap();
        assert_eq!(daily.heading.as_str(), days.heading.as_str());
        assert_eq!(daily.spoken.as_str(), days.spoken.as_str());
        assert!(daily.spoken.contains("2 plays"));
        let last = shown.blocks.row_data(core.blocks.len() - 1).unwrap();
        assert_eq!(last.heading.as_str(), habits.heading.as_str());
        assert_eq!(last.spoken.as_str(), habits.spoken.as_str());
        let place = |wanted: &str| {
            let item = word_items(&win).into_iter().find(|(text, _)| text == wanted).unwrap_or_else(|| panic!("no {wanted}")).1;
            let r = item.geometry();
            LogicalRect::new(item.map_to_window(r.origin), r.size)
        };
        let card = || (place(&title), place("Juniper Static"), place(&first.time));
        let (name, artist, time) = card();
        // The least it can take: letters of this face at this size average over 9 px, a line over 23.
        let least = (title.len() as f32 * 9.0 / name.width()).ceil() * 23.0;
        assert!(name.height() >= least, "{} of {least} px at {width}: the title is cut", name.height());
        assert!(name.max_y() <= artist.min_y() && artist.max_y() <= time.min_y(), "{name:?} {artist:?} {time:?} at {width}");
        // By the wheel, as a person gets there: the artist and the time stand whole in the page.
        let page = 60.0..height - 84.0;
        let seen = |r: &LogicalRect| page.contains(&r.min_y()) && page.contains(&r.max_y());
        let reached = (0..60).any(|_| {
            win.window().dispatch_event(slint::platform::WindowEvent::PointerScrolled {
                position: slint::LogicalPosition::new(500., 300.), delta_x: 0., delta_y: -60.,
            });
            slint::platform::update_timers_and_animations();
            let (name, artist, time) = card();
            assert!(name.max_y() <= artist.min_y() && artist.max_y() <= time.min_y(), "at {width}, scrolled");
            seen(&artist) && seen(&time)
        });
        assert!(reached, "the time can't be scrolled to at {width}x{height}: {:?}", card());
        win.hide().unwrap();
    }
}

// Two active dates make core return both Days and Habits.
fn two_dates(mut answer: Lookback) -> Lookback {
    let day = LocalDate::from_ymd(2026, 12, 8).unwrap();
    answer.days[0].plays -= 1;
    answer.days[0].heard_ms -= 30_000;
    answer.days.push(DayTotal { date: day, plays: 1, heard_ms: 30_000 });
    answer.by_hour_plays[7] = answer.plays;
    answer.by_hour_heard_ms[7] = answer.heard_ms;
    answer.by_weekday_plays[1] = answer.plays;
    answer.by_weekday_heard_ms[1] = answer.heard_ms;
    answer
}

mod charts;
mod route;
