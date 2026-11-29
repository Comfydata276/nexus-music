//! Direct request fixtures for the released wire-order tests.

use std::sync::RwLock;

pub use nexus_core::lidarr::{ArtistOffer, Lidarr, Offers};
use nexus_core::offer::Offer;

static CURRENT: RwLock<Option<Lidarr>> = RwLock::new(None);
static OFFERS: Offers = Offers::new();

pub fn current() -> Option<Lidarr> {
    CURRENT.read().ok()?.clone()
}

pub fn set_current(lidarr: Option<Lidarr>) {
    if let Ok(mut current) = CURRENT.write() {
        *current = lidarr;
    }
}

pub fn offers() -> &'static Offers {
    &OFFERS
}

pub fn remember_artists(artists: &[ArtistOffer]) {
    OFFERS.remember_artists(artists)
}

pub fn remember(offers: &[Offer]) {
    OFFERS.remember(offers)
}

pub fn forget_offers() {
    OFFERS.forget()
}

pub fn mark(album: &str, requested: bool) {
    OFFERS.mark(album, requested);
}
