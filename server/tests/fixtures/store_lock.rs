//! Coordination between test threads that open a store directly and threads that launch child
//! programs in the same test binary.

use std::path::Path;
use std::sync::RwLock;
use std::time::Duration;

// A parallel fixture's child can inherit the open lock files until exec,
// even after this fixture has closed its keeper. Let those launches finish
// before reopening the same store. New children cannot inherit closed files.
//
// `spawn` may return a moment before the child has closed what it inherited:
// so the locks themselves are waited for too, while nothing is launched that
// could inherit them from here.
static LAUNCHES: RwLock<()> = RwLock::new(());

pub fn launch<T>(start: impl FnOnce() -> T) -> T {
    let _launch = LAUNCHES.read().unwrap();
    start()
}

pub fn before_reopen(root: &Path) {
    let none_launched = LAUNCHES.write().unwrap();
    let held = ["state", "data"].into_iter().find(|folder| {
        let Ok(file) = std::fs::File::options().read(true).write(true).open(root.join(folder).join("lock")) else { return false };
        let (tell, told) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let got = file.lock().is_ok();
            drop(file);
            let _ = tell.send(got);
        });
        told.recv_timeout(Duration::from_secs(10)) != Ok(true)
    });
    // Before it is said, or every other test would stop with this one.
    drop(none_launched);
    assert_eq!(held, None, "a server still holds this folder");
}
