//! Convert the shared stats view to Slint models without interpreting the calendar.
use nexus_core::nexus::events::habits::{HabitChart, MonthLink};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use super::Controller;
use crate::ui;

impl Controller {
    #[cfg(test)]
    pub(crate) fn load_stats_library_fixture(self: &std::rc::Rc<Self>, disk: Option<crate::search::Library>) -> impl Fn() -> bool + '_ {
        if let Some(library) = disk {
            let dir = self.pages_dir().unwrap();
            std::fs::create_dir_all(&dir).unwrap();
            library.save(&crate::config::library_file(&dir));
        }
        self.load_library();
        assert!(self.library_busy.get());
        move || self.library_busy.get()
    }

    #[cfg(test)]
    pub(crate) fn open_stats_fixture(&self, period: usize) {
        let route = super::Route::Stats(period);
        let app = self.ui.global::<ui::App>();
        app.set_signed_in(true);
        app.set_route(route.key().into());
        app.set_page(route.page());
        self.ui.global::<ui::View>().set_tracks(self.tracks_model.clone().into());
        let mut nav = self.nav.borrow_mut();
        nav.history = vec![super::HistoryEntry { route, scroll: 0.0 }];
        nav.index = 0;
    }

    // A month button changes the charts in place, keeping scroll, focus and library rows.
    pub(crate) fn replace_stats_charts(&self, charts: Vec<HabitChart>) {
        self.draw_stats_charts(&charts);
        self.page.borrow_mut().stats_habits = charts;
    }

    pub(super) fn draw_stats_charts(&self, charts: &[HabitChart]) {
        let view = self.ui.global::<ui::View>();
        let model = view.get_stats_habits();
        if model.row_count() != charts.len() {
            let rows = charts.iter().map(chart_row).collect::<Vec<_>>();
            view.set_stats_habits(ModelRc::new(VecModel::from(rows)));
        } else {
            let old = self.page.borrow();
            for (index, chart) in charts.iter().enumerate() {
                if old.stats_habits.get(index) != Some(chart) {
                    model.set_row_data(index, chart_row(chart));
                }
            }
        }
    }
}

fn link(value: Option<&MonthLink>) -> (SharedString, SharedString) {
    value.map(|v| (v.label.as_str().into(), v.token.as_str().into())).unwrap_or_default()
}

fn chart_row(chart: &HabitChart) -> ui::HabitChart {
    let (previous_label, previous_token) = link(chart.previous.as_ref());
    let (next_label, next_token) = link(chart.next.as_ref());
    let bars = chart.bars.iter().map(|bar| ui::HabitBar {
        tick: bar.tick.as_str().into(),
        caption: bar.text.as_str().into(),
        steps: i32::from(bar.height),
        today: bar.today,
        emphasis: false,
    }).collect::<Vec<_>>();
    ui::HabitChart {
        title: chart.title.as_str().into(),
        dates: chart.range.as_str().into(),
        scale: chart.scale.as_str().into(),
        previous_label,
        previous_token,
        next_label,
        next_token,
        bars: ModelRc::new(VecModel::from(bars)),
    }
}

#[test]
fn four_stats_tiles_show_the_last_letter_of_minutes_listened() {
    let _event_loop = crate::controller::test_loop::take();
    for (width, height) in [(820., 560.), (1143., 746.)] {
        let win = ui::MainWindow::new().unwrap();
        win.window().set_size(slint::LogicalSize::new(width, height));
        let app = win.global::<ui::App>();
        app.set_signed_in(true);
        app.set_route("stats".into());
        app.set_queue_open(width >= 1100.);
        win.show().unwrap();
        let figures = ModelRc::new(VecModel::from(vec![ui::Stat::default(); 4]));
        win.global::<ui::View>().set_stats(figures.clone());
        let draw = |label: &str| {
            figures.set_row_data(0, ui::Stat { value: "9".into(), label: label.into() });
            win.window().take_snapshot().unwrap();
            win.window().take_snapshot().unwrap()
        };
        // Only the last glyph changes. Both elided labels paint as "minutes listen…".
        let full = draw("minutes listened");
        let other = draw("minutes listeneb");
        assert!(full.as_bytes() != other.as_bytes(), "last letter lost at {width}x{height}");
        win.hide().unwrap();
    }
}
