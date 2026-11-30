use nexus_core::nexus::{account::Name, client::App};

pub(crate) fn device_name(chosen: &str) -> Name {
    let computer = std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME")).unwrap_or_default();
    App::pc_name(chosen, &computer)
}
