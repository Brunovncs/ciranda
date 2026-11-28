//! One Ciranda at a time. As in OpenController, starting Ciranda again shows the running copy's
//! window instead; "one" is per settings folder, so copies started with their own
//! `CIRANDA_DATA_DIR` still run side by side.

pub use platform::{Instance, quit_running};

#[cfg(windows)]
mod platform {
    use crate::tray::Event;
    use crate::win32::wide;
    use sha2::{Digest, Sha256};
    use std::path::Path;
    use std::time::Duration;
    use windows::Win32::Foundation::{HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{
        CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, OpenMutexW, ReleaseMutex, SYNCHRONIZATION_SYNCHRONIZE,
        SetEvent, WaitForMultipleObjects, WaitForSingleObject,
    };
    use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
    use windows::core::PCWSTR;

    /// The settings folder's claim: a mutex this (the main) thread holds until Ciranda exits,
    /// and the events another start signals to have the window shown, or Ciranda quit.
    pub struct Instance {
        show: Option<isize>,
        quit: Option<isize>,
    }

    /// `Local\Ciranda-<hash of the settings folder>`, the mutex's name; the events add a suffix.
    fn instance_name(app: &str, data_dir: &Path) -> String {
        let hash = hex::encode(Sha256::digest(data_dir.to_string_lossy().to_lowercase().as_bytes()));
        format!(r"Local\{app}-{}", &hash[..16])
    }

    /// Asks the Ciranda running on this settings folder to quit, as its menu's Quit would, and
    /// waits up to `timeout` for it to be gone; false when it is still there. The installer
    /// runs this (`--quit`) before it replaces or removes the program.
    pub fn quit_running(data_dir: &Path, timeout: Duration) -> bool {
        let name = instance_name("Ciranda", data_dir);
        let (mutex, quit) = (wide(&name), wide(&format!("{name}-quit")));
        // SAFETY: plain Win32 calls with nul-terminated names that outlive them; every handle
        // opened here is closed when the process exits, moments later.
        unsafe {
            let Ok(m) = OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(mutex.as_ptr())) else { return true };
            if let Ok(ev) = OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(quit.as_ptr())) {
                let _ = SetEvent(ev);
            }
            let got = WaitForSingleObject(m, timeout.as_millis().min(u32::MAX as u128) as u32);
            let gone = got == WAIT_OBJECT_0 || got == WAIT_ABANDONED;
            if gone {
                let _ = ReleaseMutex(m);
            }
            gone
        }
    }

    impl Instance {
        /// `None` when another Ciranda runs on this settings folder: it has been asked to show its
        /// window and this one should exit. After an update restarts Ciranda (`wait`), the copy
        /// being replaced is given time to finish quitting first.
        pub fn claim(data_dir: &Path, wait: bool) -> Option<Instance> {
            Instance::claim_as("Ciranda", data_dir, wait)
        }

        /// The claim a Harmony up to 4.1.1 holds on its folder, so the folder is moved only once
        /// that copy has quit: after the update to Ciranda it is still quitting as this one starts.
        pub fn claim_legacy(data_dir: &Path, wait: bool) -> Option<Instance> {
            Instance::claim_as("Harmony", data_dir, wait)
        }

        fn claim_as(app: &str, data_dir: &Path, wait: bool) -> Option<Instance> {
            let name = instance_name(app, data_dir);
            let (mutex, show, quit) = (wide(&name), wide(&format!("{name}-show")), wide(&format!("{name}-quit")));
            // SAFETY: plain Win32 calls with nul-terminated names that outlive them. The handles
            // stay open for the life of the process.
            unsafe {
                let Ok(m) = CreateMutexW(None, false, PCWSTR(mutex.as_ptr())) else {
                    log::warn!("single instance: no mutex, running anyway");
                    return Some(Instance { show: None, quit: None });
                };
                // An abandoned mutex is one whose holder exited without letting go: it is ours.
                let got = WaitForSingleObject(m, if wait { 15_000 } else { 0 });
                if got != WAIT_OBJECT_0 && got != WAIT_ABANDONED {
                    if let Ok(ev) = OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(show.as_ptr())) {
                        // The running copy may take the foreground, which this start has from the
                        // click that launched it.
                        let _ = AllowSetForegroundWindow(ASFW_ANY);
                        let _ = SetEvent(ev);
                    }
                    return None;
                }
                let event = |name: &[u16]| CreateEventW(None, false, false, PCWSTR(name.as_ptr())).ok().map(|h| h.0 as isize);
                Some(Instance { show: event(&show), quit: event(&quit) })
            }
        }

        /// Sends `Event::Open` each time another start asks for the window, and `Event::Quit`
        /// when `--quit` asks Ciranda to go.
        pub fn on_show(&self, events: async_channel::Sender<Event>) {
            // Each event, and whether it is the one asking to quit.
            let events_of: Vec<(isize, bool)> =
                [(self.show, false), (self.quit, true)].into_iter().filter_map(|(h, q)| Some((h?, q))).collect();
            if events_of.is_empty() {
                return;
            }
            let spawned = std::thread::Builder::new().name("ciranda-instance".into()).spawn(move || {
                let handles: Vec<HANDLE> = events_of.iter().map(|&(h, _)| HANDLE(h as _)).collect();
                loop {
                    // SAFETY: the events stay open for the life of the process.
                    let got = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
                    let Some(&(_, quit)) = events_of.get(got.0.wrapping_sub(WAIT_OBJECT_0.0) as usize) else { break };
                    if events.send_blocking(if quit { Event::Quit } else { Event::Open }).is_err() {
                        break;
                    }
                }
            });
            if spawned.is_err() {
                log::warn!("single instance: no thread to hear other starts");
            }
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use crate::tray::Event;
    use std::path::Path;

    /// One Ciranda per settings folder, as on Windows: the copy that holds the lock on a file in
    /// that folder is the one, and listens on a socket beside it; a start that can't take the
    /// lock asks that copy, through the socket, to show its window and exits. The lock goes with
    /// the process however it ends, so a crash leaves nothing to clear up, and two starts at the
    /// same moment can't both take it.
    pub struct Instance {
        listener: Option<std::os::unix::net::UnixListener>,
        /// Held until Ciranda exits.
        _lock: Option<std::fs::File>,
    }

    const SOCKET: &str = "instance.sock";
    const LOCK: &str = "instance.lock";

    /// Says `what` to the copy listening on `dir`; false when none is.
    fn tell(dir: &Path, what: &[u8]) -> bool {
        use std::io::Write;
        std::os::unix::net::UnixStream::connect(dir.join(SOCKET)).and_then(|mut s| s.write_all(what)).is_ok()
    }

    impl Instance {
        /// `None` when another Ciranda runs on this settings folder: it has been asked to show its
        /// window and this one should exit. After an update restarts Ciranda (`wait`), the copy
        /// being replaced is given time to finish quitting first.
        pub fn claim(data_dir: &Path, wait: bool) -> Option<Instance> {
            use std::fs::TryLockError;
            use std::os::unix::fs::OpenOptionsExt;
            use std::time::{Duration, Instant};
            let _ = crate::core::settings::create_private_dir(data_dir);
            let path = data_dir.join(LOCK);
            let lock = match std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).mode(0o600).open(&path) {
                Ok(lock) => lock,
                Err(e) => {
                    log::warn!("single instance: {}: {e}, running anyway", path.display());
                    return Some(Instance::listen(data_dir, None));
                }
            };
            // A copy holding the lock binds its socket straight after taking it; one that does
            // not answer within this is stuck, and this start runs rather than never starting.
            let deadline = Instant::now() + Duration::from_secs(if wait { 15 } else { 5 });
            loop {
                match lock.try_lock() {
                    Ok(()) => return Some(Instance::listen(data_dir, Some(lock))),
                    // A copy being replaced by an update is left to quit, not asked to show.
                    Err(TryLockError::WouldBlock) if !wait && tell(data_dir, b"open") => return None,
                    Err(TryLockError::WouldBlock) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(100)),
                    Err(TryLockError::WouldBlock) if tell(data_dir, b"open") => return None,
                    Err(TryLockError::WouldBlock) => {
                        log::warn!("single instance: the copy holding {} does not answer, running anyway", path.display());
                        return Some(Instance::listen(data_dir, None));
                    }
                    // A file system without locks.
                    Err(TryLockError::Error(e)) => {
                        log::warn!("single instance: {}: {e}, running anyway", path.display());
                        return Some(Instance::listen(data_dir, None));
                    }
                }
            }
        }

        /// Harmony never ran here: there is nothing to wait for.
        pub fn claim_legacy(_: &Path, _: bool) -> Option<Instance> {
            Some(Instance { listener: None, _lock: None })
        }

        /// Listens on the folder's socket, replacing one left by a copy that did not exit cleanly
        /// (only the lock's holder gets here, so it is never a running copy's).
        fn listen(data_dir: &Path, lock: Option<std::fs::File>) -> Instance {
            let path = data_dir.join(SOCKET);
            let _ = std::fs::remove_file(&path);
            let listener = std::os::unix::net::UnixListener::bind(&path)
                .inspect_err(|e| log::warn!("single instance: {}: {e}, running anyway", path.display()))
                .ok();
            Instance { listener, _lock: lock }
        }

        /// Sends `Event::Open` each time another start asks for the window, and `Event::Quit`
        /// when `--quit` asks Ciranda to go.
        pub fn on_show(&self, events: async_channel::Sender<Event>) {
            let Some(listener) = self.listener.as_ref().and_then(|l| l.try_clone().ok()) else { return };
            let spawned = std::thread::Builder::new().name("ciranda-instance".into()).spawn(move || {
                use std::io::Read;
                for stream in listener.incoming() {
                    let mut what = Vec::new();
                    // A start that is only waiting for this copy to go connects and says nothing.
                    let Ok(_) = stream.and_then(|s| s.take(16).read_to_end(&mut what)) else { continue };
                    if what.is_empty() {
                        continue;
                    }
                    if events.send_blocking(if what == b"quit" { Event::Quit } else { Event::Open }).is_err() {
                        break;
                    }
                }
            });
            if spawned.is_err() {
                log::warn!("single instance: no thread to hear other starts");
            }
        }
    }

    /// Asks the Ciranda running on this settings folder to quit, and waits up to `timeout` for it
    /// to be gone; false when it is still there.
    pub fn quit_running(data_dir: &Path, timeout: std::time::Duration) -> bool {
        if !tell(data_dir, b"quit") {
            return true;
        }
        let deadline = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < deadline {
            if std::os::unix::net::UnixStream::connect(data_dir.join(SOCKET)).is_err() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        false
    }
}
