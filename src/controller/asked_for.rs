//! The Requests page's own reads (C98). What is read when, and what is shown of it, is decided
//! in `nexus_core::requests::AskedFor`; here are the threads that read and the page that is drawn.

use std::rc::Rc;
use std::time::Instant;

use nexus_core::nexus::requests::{Refusal, RequestError};

use slint::ComponentHandle;

use super::{Controller, Route, post};
use crate::pages;
use crate::requests::Connection;

impl Controller {
    /// Reads what was asked for, and what of it is still to arrive, for the page on screen.
    pub(super) fn read_asked_for(self: &Rc<Self>) {
        let Some(connection) = crate::requests::current() else { return };
        let Some((context, client, number)) = connection.server() else { return };
        if crate::requests::unreachable(context) {
            self.asked_for.borrow_mut().open();
            return self.draw_asked_for(pages::asked_for_words(number, nexus_core::nexus::requests::APP_UNAVAILABLE));
        }
        let turn = self.asked_for.borrow_mut().ask(number);
        let client = client.clone();
        self.api_pool.spawn(move || {
            let history = client.asked_history().map(crate::requests::project_history);
            post(move |ctl| {
                if !connection.still_selected() {
                    return;
                }
                let then = match history {
                    Ok(rows) => ctl.asked_for.borrow_mut().history(number, turn, rows),
                    Err(_) if !ctl.asked_for.borrow().failed(number, turn) => return,
                    Err(reason) => {
                        let words = ctl.asked_for_error(&connection, reason);
                        return ctl.draw_asked_for(pages::asked_for_words(number, &words));
                    }
                };
                ctl.asked_for_next(connection, then);
            });
        });
    }

    fn asked_for_next(self: &Rc<Self>, connection: Connection, then: nexus_core::requests::Then) {
        let Some((_, client, number)) = connection.server() else { return };
        if then.draw && let Some(page) = pages::asked_for_page(number, &self.asked_for.borrow()) {
            self.draw_asked_for(page);
        }
        if !then.read {
            return;
        }
        let client = client.clone();
        self.api_pool.spawn(move || {
            let pending = client.pending_rows();
            post(move |ctl| {
                if !connection.still_selected() {
                    return;
                }
                let answer = pending.map_err(|reason| ctl.asked_for_error(&connection, reason));
                let open = ctl.current_route() == Some(Route::Requests);
                let then = ctl.asked_for.borrow_mut().pending(number, answer, open);
                ctl.asked_for_next(connection, then);
            });
        });
    }

    fn asked_for_error(&self, connection: &Connection, reason: RequestError) -> String {
        if matches!(reason, RequestError::Refused(Refusal::SwitchedOff | Refusal::LidarrNotSetUp))
            && let Some((context, _, _)) = connection.server()
        {
            crate::requests::switched_off(context);
        }
        if reason.temporarily_unreachable() {
            nexus_core::nexus::requests::APP_UNAVAILABLE.into()
        } else {
            reason.to_string()
        }
    }

    fn draw_asked_for(self: &Rc<Self>, page: pages::PageData) {
        if self.current_route() == Some(Route::Requests) {
            self.remember(&Route::Requests.cache_key(), Instant::now(), page.clone());
            if self.ui.global::<crate::ui::View>().get_loading() {
                self.apply_page(page, 0.0);
            } else {
                self.apply_if_changed(page);
            }
        }
    }
}
