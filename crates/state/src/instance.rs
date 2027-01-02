//! One running copy of an app per data folder.

use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// What a launch finds when it asks for a name.
#[derive(Debug)]
pub enum Launch {
    /// Nobody had the name; this process has it now. Keep the [`Instance`] as long as the app runs.
    First(Instance),
    /// Another process has it, and has been told. This one has nothing left to do but end.
    Again,
}

/// The name this process holds, and where it hears of later launches. Clones are the same hold; the name is free again when
/// the last is dropped, when one is [released](Instance::release), or when the process ends, however it ends.
#[derive(Debug, Clone)]
pub struct Instance(Arc<imp::Held>);

/// Asks for `name`, before the app makes anything else: a window, a backend, a file it writes.
///
/// A second copy on the same data would open a second window where the person meant the first, and two processes would write
/// one set of files. The name decides what "the same" is. An app with one data folder uses its identifier; one that can be
/// started on another folder (a test run's, a portable copy's) adds something of the folder —
/// [`folder_key`](crate::folder_key) — so that those do not meet. Keep the name from release to release: two that differ
/// run side by side.
///
/// The hold is the operating system's, not a file's existence, so a process that was killed leaves nothing that locks the
/// next one out. On Windows it is a named event of the person's session and `folder` is not used. Elsewhere it is a lock on
/// `<folder>/<name>.lock`, with a socket beside it; the files stay, the hold does not. Choose a folder of the person's own
/// with a short path: a socket's address has room for about a hundred bytes.
///
/// An error says the hold could not be made at all. An app that would rather run twice than not at all goes on without.
///
/// ```no_run
/// # fn main() -> std::io::Result<()> {
/// use std::{path::Path, time::Duration};
/// use tauri_kit_state::{claim_instance, Launch};
///
/// let Launch::First(instance) = claim_instance("com.example.notes", Path::new("app-cache"))? else {
///     return Ok(()); // the copy that runs has been told
/// };
/// std::thread::spawn(move || loop {
///     if instance.wait(Duration::from_secs(30)) {
///         // another launch: bring the window forward
///     }
/// });
/// # Ok(())
/// # }
/// ```
pub fn claim_instance(name: &str, folder: &Path) -> io::Result<Launch> {
    if name.is_empty() || name.contains(['/', '\\', '\0']) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a name is not empty and holds no slash",
        ));
    }
    Ok(match imp::claim(name, folder)? {
        Some(held) => Launch::First(Instance(Arc::new(held))),
        None => Launch::Again,
    })
}

impl Instance {
    /// Waits up to `timeout` for another launch; `true` when there was one. A launch that came before this was called is not
    /// missed, and several that came meanwhile may be answered as one.
    ///
    /// On Windows that launch has passed on its right to take the foreground, so a window shown in answer comes to the front.
    pub fn wait(&self, timeout: Duration) -> bool {
        self.0.wait(timeout)
    }

    /// Gives the name up while this process still runs — before it starts the copy that replaces it, after an update. What
    /// waits is woken, and from here on [`wait`](Instance::wait) only lets the time pass.
    pub fn release(&self) {
        self.0.release();
    }
}

#[cfg(windows)]
mod imp {
    use std::io;
    use std::path::Path;
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};
    use windows_sys::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, ASFW_ANY};

    /// A handle to the named event. The name lasts as long as any handle to it.
    #[derive(Debug)]
    struct Event(HANDLE);

    // SAFETY: a handle to a kernel object may be used from any thread.
    unsafe impl Send for Event {}
    // SAFETY: as above; the calls made with it here are safe to make at once.
    unsafe impl Sync for Event {}

    impl Drop for Event {
        fn drop(&mut self) {
            // SAFETY: the handle is open and nobody else closes it.
            unsafe { CloseHandle(self.0) };
        }
    }

    #[derive(Debug)]
    pub struct Held(Mutex<Option<Arc<Event>>>);

    pub fn claim(name: &str, _folder: &Path) -> io::Result<Option<Held>> {
        let wide: Vec<u16> = format!("Local\\{name}").encode_utf16().chain([0]).collect();
        // An event that resets itself, so that one signal is one answer.
        // SAFETY: `wide` ends in a zero and outlives the call.
        let handle = unsafe { CreateEventW(std::ptr::null(), 0, 0, wide.as_ptr()) };
        // SAFETY: nothing was called on this thread since.
        let error = unsafe { GetLastError() };
        if handle.is_null() {
            return Err(io::Error::from_raw_os_error(error as i32));
        }
        let event = Event(handle);
        if error != ERROR_ALREADY_EXISTS {
            return Ok(Some(Held(Mutex::new(Some(Arc::new(event))))));
        }
        // The launch the person just made may take the foreground, and is about to end: it lets the other do so.
        // SAFETY: plain calls; without the right the other's window only flashes in the taskbar.
        unsafe {
            AllowSetForegroundWindow(ASFW_ANY);
            SetEvent(event.0);
        }
        Ok(None)
    }

    impl Held {
        fn event(&self) -> Option<Arc<Event>> {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        }

        pub fn wait(&self, timeout: Duration) -> bool {
            let Some(event) = self.event() else {
                std::thread::sleep(timeout);
                return false;
            };
            let ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX - 1);
            // SAFETY: `event` keeps the handle open for the call.
            let woken = unsafe { WaitForSingleObject(event.0, ms) } == WAIT_OBJECT_0;
            woken && self.event().is_some()
        }

        pub fn release(&self) {
            let event = self.0.lock().unwrap_or_else(PoisonError::into_inner).take();
            if let Some(event) = event {
                // A thread that waits holds the handle too: woken, it lets go.
                // SAFETY: `event` keeps the handle open for the call.
                unsafe { SetEvent(event.0) };
            }
        }
    }
}

#[cfg(unix)]
mod imp {
    use std::fs::{self, File, TryLockError};
    use std::io;
    use std::os::unix::net::{SocketAddr, UnixDatagram};
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    /// How long a launch tries to tell the one that holds the name, which may be only just starting.
    const TELL_WITHIN: Duration = Duration::from_secs(2);

    #[derive(Debug)]
    pub struct Held {
        lock: File,
        socket: UnixDatagram,
        released: AtomicBool,
    }

    pub fn claim(name: &str, folder: &Path) -> io::Result<Option<Held>> {
        let address = folder.join(format!("{name}.sock"));
        // Said before anything is held: a path that is too long is so at every launch.
        SocketAddr::from_pathname(&address)?;
        fs::create_dir_all(folder)?;
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(folder.join(format!("{name}.lock")))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                tell(&address);
                return Ok(None);
            }
            Err(TryLockError::Error(e)) => return Err(e),
        }
        // The lock is this process's, so a socket that is there was left by one that has ended.
        match fs::remove_file(&address) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let socket = UnixDatagram::bind(&address)?;
        Ok(Some(Held {
            lock,
            socket,
            released: AtomicBool::new(false),
        }))
    }

    fn tell(address: &Path) {
        let Ok(socket) = UnixDatagram::unbound() else {
            return;
        };
        let until = Instant::now() + TELL_WITHIN;
        while socket.send_to(b"1", address).is_err() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    impl Held {
        pub fn wait(&self, timeout: Duration) -> bool {
            let asked = Instant::now();
            // A timeout of nothing would be none at all.
            let patience = timeout.max(Duration::from_millis(1));
            let heard = !self.released.load(Ordering::Acquire)
                && self.socket.set_read_timeout(Some(patience)).is_ok()
                && self.socket.recv(&mut [0; 1]).is_ok();
            if heard && !self.released.load(Ordering::Acquire) {
                return true;
            }
            // Also when the socket answers with an error at once: what calls this in a loop must not spin.
            std::thread::sleep(timeout.saturating_sub(asked.elapsed()));
            false
        }

        pub fn release(&self) {
            self.released.store(true, Ordering::Release);
            // Cannot fail for a lock this process holds, and ends with the process if it does.
            let _ = self.lock.unlock();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A name no other test run uses: on Windows the folder does not keep them apart.
    fn name(of: &str) -> String {
        format!("tauri-kit-test-{of}-{}", std::process::id())
    }

    fn first(name: &str, folder: &Path) -> Instance {
        match claim_instance(name, folder).unwrap() {
            Launch::First(instance) => instance,
            Launch::Again => panic!("{name} is held"),
        }
    }

    fn again(name: &str, folder: &Path) -> bool {
        matches!(claim_instance(name, folder).unwrap(), Launch::Again)
    }

    const SOON: Duration = Duration::from_secs(5);
    const MOMENT: Duration = Duration::from_millis(50);

    #[test]
    fn a_second_launch_finds_the_name_held_and_the_first_hears_of_it_once() {
        let (dir, name) = (tempfile::tempdir().unwrap(), name("second"));
        let instance = first(&name, dir.path());
        assert!(!instance.wait(MOMENT), "nobody came");
        assert!(again(&name, dir.path()), "it came before anybody waited");
        assert!(instance.wait(SOON));
        assert!(!instance.wait(MOMENT));
    }

    #[test]
    fn two_names_do_not_meet() {
        let dir = tempfile::tempdir().unwrap();
        let _a = first(&name("a"), dir.path());
        let _b = first(&name("b"), dir.path());
    }

    #[test]
    fn the_name_is_free_once_the_last_hold_is_dropped() {
        let (dir, name) = (tempfile::tempdir().unwrap(), name("dropped"));
        let instance = first(&name, dir.path());
        let clone = instance.clone();
        drop(instance);
        assert!(again(&name, dir.path()), "a clone is the same hold");
        drop(clone);
        let _next = first(&name, dir.path());
    }

    #[test]
    fn a_released_name_is_free_while_a_thread_still_waits_on_it() {
        let (dir, name) = (tempfile::tempdir().unwrap(), name("released"));
        let instance = first(&name, dir.path());
        let waiting = instance.clone();
        let waiter = std::thread::spawn(move || waiting.wait(Duration::from_secs(2)));
        std::thread::sleep(MOMENT);
        instance.release();
        // On Windows the waiting thread lets go a moment after it is woken.
        let until = std::time::Instant::now() + Duration::from_secs(1);
        let next = loop {
            match claim_instance(&name, dir.path()).unwrap() {
                Launch::First(next) => break next,
                Launch::Again => assert!(std::time::Instant::now() < until, "still held"),
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        assert!(!waiter.join().unwrap(), "no launch is made up");
        assert!(!instance.wait(MOMENT));
        instance.release();
        assert!(
            again(&name, dir.path()),
            "a second release does not touch the next holder"
        );
        assert!(next.wait(SOON));
    }

    #[test]
    fn a_name_that_is_a_path_or_nothing_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        for bad in ["", "a/b", "..\\a", "a\0"] {
            assert_eq!(
                claim_instance(bad, dir.path()).unwrap_err().kind(),
                io::ErrorKind::InvalidInput,
                "{bad:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_too_deep_for_a_socket_is_an_error_and_holds_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let deep = dir.path().join("a".repeat(120));
        assert_eq!(
            claim_instance("x", &deep).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert!(!deep.exists());
    }

    #[cfg(unix)]
    #[test]
    fn what_a_killed_process_leaves_does_not_lock_the_next_out() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("x.lock"), b"").unwrap();
        drop(std::os::unix::net::UnixDatagram::bind(dir.path().join("x.sock")).unwrap());
        let instance = first("x", dir.path());
        assert!(again("x", dir.path()));
        assert!(instance.wait(SOON));
    }
}
