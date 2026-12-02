//! Signals from the device, independent of the Nexus reachability look.

#[derive(Default)]
pub(super) struct Sample {
    #[cfg(windows)]
    network: u64,
    #[cfg(windows)]
    sleep_bias: Option<u64>,
}

impl Sample {
    pub(super) fn changed(&mut self) -> bool {
        #[cfg(windows)]
        {
            use windows::Win32::System::WindowsProgramming::{QueryInterruptTimePrecise, QueryUnbiasedInterruptTimePrecise};
            let current = windows_events::NETWORK.load(std::sync::atomic::Ordering::Acquire);
            let path_changed = std::mem::replace(&mut self.network, current) != current;
            // Both counters use units of 100 ns. Only the unbiased counter stops in sleep.
            // Ignore a sample interrupted between calls and sub-millisecond sampling noise.
            let sample = || {
                let (before, awake, after) = unsafe {
                    (QueryInterruptTimePrecise(), QueryUnbiasedInterruptTimePrecise(), QueryInterruptTimePrecise())
                };
                (after.saturating_sub(before) <= 10_000).then(|| before.saturating_sub(awake))
            };
            let resumed = sample().or_else(sample).is_some_and(|bias| {
                self.sleep_bias.replace(bias).is_some_and(|last| bias > last.saturating_add(20_000))
            });
            path_changed || resumed
        }
        #[cfg(not(windows))]
        false
    }
}

#[cfg(windows)]
mod windows_events {
    use std::ffi::c_void;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering};
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::NetworkManagement::IpHelper::{
        CancelMibChangeNotify2, MIB_IPINTERFACE_ROW, MIB_IPFORWARD_ROW2, MIB_NOTIFICATION_TYPE, NotifyIpInterfaceChange, NotifyRouteChange2,
    };
    use windows::Win32::Networking::WinSock::AF_UNSPEC;

    pub(super) static NETWORK: AtomicU64 = AtomicU64::new(0);
    static HANDLES: Mutex<[Option<usize>; 2]> = Mutex::new([None; 2]);

    fn path_changed() {
        NETWORK.fetch_add(1, Ordering::Release);
        let _machine = super::super::machine();
        super::super::LINE_WAKE.notify_one();
    }

    unsafe extern "system" fn interface_changed(_: *const c_void, _: *const MIB_IPINTERFACE_ROW, _: MIB_NOTIFICATION_TYPE) {
        path_changed();
    }

    unsafe extern "system" fn route_changed(_: *const c_void, row: *const MIB_IPFORWARD_ROW2, _: MIB_NOTIFICATION_TYPE) {
        // The system owns the row for this callback. A route to a local subnet
        // does not move the Internet path.
        if unsafe { row.as_ref() }.is_some_and(|row| row.DestinationPrefix.PrefixLength == 0) {
            path_changed();
        }
    }

    pub(super) fn register() {
        let mut interface = HANDLE::default();
        let mut route = HANDLE::default();
        // No caller data or borrowed row survives a callback.
        let i = unsafe { NotifyIpInterfaceChange(AF_UNSPEC, Some(interface_changed), None, false, &mut interface) };
        let r = unsafe { NotifyRouteChange2(AF_UNSPEC, Some(route_changed), std::ptr::null(), false, &mut route) };
        *HANDLES.lock().unwrap_or_else(|p| p.into_inner()) = [
            (i.0 == 0).then_some(interface.0 as usize),
            (r.0 == 0).then_some(route.0 as usize),
        ];
    }

    pub(super) fn unregister() {
        let handles = std::mem::take(&mut *HANDLES.lock().unwrap_or_else(|p| p.into_inner()));
        for handle in handles.into_iter().flatten() {
            let _ = unsafe { CancelMibChangeNotify2(HANDLE(handle as *mut c_void)) };
        }
    }
}

pub(super) fn register() {
    #[cfg(windows)]
    windows_events::register();
}

pub(super) fn unregister() {
    #[cfg(windows)]
    windows_events::unregister();
}
