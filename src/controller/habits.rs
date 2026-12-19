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
