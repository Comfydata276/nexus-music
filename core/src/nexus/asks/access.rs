//! Whether this person may ask for music, and what is said where they can't.

/// What a checked status says about the account's access to Requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppRoute {
    Server,
    Disabled,
    Unavailable,
}

impl AppRoute {
    /// A temporary outage leaves the last account decision in force.
    pub fn checked(self, previous: Option<Self>) -> Self {
        if self == Self::Unavailable { previous.unwrap_or(self) } else { self }
    }
}

pub const APP_DISABLED: &str = "Requests aren’t switched on for this account. The Nexus server admin decides who can make requests.";
pub const APP_CHECKING: &str = "Checking whether requests are available…";
pub const APP_OFFLINE: &str = super::OFFLINE;
pub const APP_SIGN_IN: &str = "Sign in to Nexus Music to use Requests.";
pub const APP_UNAVAILABLE: &str = "Requests can’t be reached right now. Nexus Music will retry.";
pub const APP_REVOKED: &str = "Requests are no longer available for this account. The Nexus server admin manages access.";

#[cfg(test)]
mod tests {
    use super::AppRoute::*;

    #[test]
    fn a_server_out_of_reach_for_a_moment_does_not_take_requests_away() {
        for before in [Server, Disabled] {
            assert_eq!(Unavailable.checked(Some(before)), before);
            assert_eq!((Server.checked(Some(before)), Disabled.checked(Some(before))), (Server, Disabled));
        }
        assert_eq!(Unavailable.checked(None), Unavailable);
    }
}
