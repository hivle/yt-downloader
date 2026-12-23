//! One copy of the app at a time. Two would overwrite each other's downloads
//! list, and on Windows it is easy to start a second one while the first is
//! hidden in the tray. The second copy hands its link, if it was given one, to
//! the first, which comes to the front; then the second one ends.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::tools;

/// Held for as long as this copy runs.
pub struct Only {
    #[allow(dead_code)]
    lock: imp::Lock,
}

/// Claims the place of the only copy. None means another copy is running; it
/// has been told to open, with `link`.
///
/// After an update (`relaunched`) the new version starts before the old one has
/// ended, so that is waited for. Otherwise the other copy is told at once; but it
/// may be just closing, and then this one takes over after all.
pub fn claim(link: &str, relaunched: bool) -> Option<Only> {
    let started = Instant::now();
    let patience = Duration::from_secs(if relaunched { 15 } else { 3 });
    let mut told = false;
    loop {
        if let Some(lock) = imp::Lock::take() {
            if told {
                imp::take_back();
            }
            return Some(Only { lock });
        }
        if !told && (!relaunched || started.elapsed() >= patience) {
            told = true;
            imp::tell_other(link);
        }
        if started.elapsed() >= patience {
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Calls `hear` with the link (or nothing) each time another copy is started.
/// Runs on a thread that sleeps in between.
pub fn listen(hear: impl Fn(String) + Send + 'static) {
    std::thread::spawn(move || imp::listen(hear));
}

fn data_file(name: &str) -> PathBuf {
    let dir = tools::app_dir();
    let _ = std::fs::create_dir_all(&dir);
    dir.join(name)
}

#[cfg(unix)]
mod imp {
    use std::io::{Read, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::PathBuf;
    use std::time::Duration;

    pub struct Lock {
        _file: Option<std::fs::File>,
    }

    impl Lock {
        pub fn take() -> Option<Lock> {
            // Released by the system when the app ends, however it ends.
            let open = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(super::data_file("running.lock"));
            // Without a place to put the lock there is nothing to protect either.
            let Ok(file) = open else { return Some(Lock { _file: None }) };
            let taken = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
            (taken || std::io::Error::last_os_error().raw_os_error() != Some(libc::EWOULDBLOCK))
                .then_some(Lock { _file: Some(file) })
        }
    }

    /// A short path (sockets allow about 100 characters), its own per data folder.
    fn socket() -> PathBuf {
        use std::hash::{Hash, Hasher};
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        crate::tools::app_dir().hash(&mut hash);
        dirs::runtime_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join(format!("yt-downloader-{}-{:x}.sock", unsafe { libc::getuid() }, hash.finish()))
    }

    pub fn tell_other(link: &str) {
        if let Ok(mut stream) = UnixStream::connect(socket()) {
            let _ = stream.write_all(link.as_bytes());
        }
    }

    /// (nothing is left lying around: the other copy heard it or it didn't)
    pub fn take_back() {}

    pub fn listen(hear: impl Fn(String)) {
        let path = socket();
        let _ = std::fs::remove_file(&path);
        let Ok(listener) = UnixListener::bind(&path) else { return };
        for stream in listener.incoming().flatten() {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut link = String::new();
            let _ = stream.take(16_384).read_to_string(&mut link);
            hear(link);
        }
    }
}

#[cfg(windows)]
mod imp {
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateMutexW(security: *const core::ffi::c_void, own: i32, name: *const u16) -> isize;
        fn CreateEventW(security: *const core::ffi::c_void, manual: i32, set: i32, name: *const u16) -> isize;
        fn SetEvent(event: isize) -> i32;
        fn WaitForSingleObject(handle: isize, millis: u32) -> u32;
        fn CloseHandle(handle: isize) -> i32;
        fn GetLastError() -> u32;
    }
    #[link(name = "user32")]
    extern "system" {
        fn AllowSetForegroundWindow(process: u32) -> i32;
    }
    const ERROR_ALREADY_EXISTS: u32 = 183;
    const ANY_PROCESS: u32 = u32::MAX;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    /// The mutex goes when the process ends, however it ends.
    pub struct Lock {
        handle: isize,
    }

    impl Lock {
        pub fn take() -> Option<Lock> {
            let name = wide("Local\\YtDownloader.App.Running");
            let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
            if handle != 0 && unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
                unsafe { CloseHandle(handle) };
                return None;
            }
            Some(Lock { handle })
        }
    }

    impl Drop for Lock {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.handle) };
        }
    }

    fn event() -> isize {
        let name = wide("Local\\YtDownloader.App.Open");
        unsafe { CreateEventW(std::ptr::null(), 0, 0, name.as_ptr()) }
    }

    pub fn tell_other(link: &str) {
        let _ = crate::store::write(&super::data_file("open-request.txt"), link.as_bytes());
        unsafe {
            // Only the program the user just started may bring a window forward;
            // pass that right on.
            AllowSetForegroundWindow(ANY_PROCESS);
            SetEvent(event());
        }
    }

    /// The message was for a copy that has ended: don't hear it oneself.
    pub fn take_back() {
        let _ = std::fs::remove_file(super::data_file("open-request.txt"));
        unsafe { WaitForSingleObject(event(), 0) };
    }

    pub fn listen(hear: impl Fn(String)) {
        let event = event();
        if event == 0 {
            return;
        }
        while unsafe { WaitForSingleObject(event, u32::MAX) } == 0 {
            let file = super::data_file("open-request.txt");
            let link = std::fs::read_to_string(&file).unwrap_or_default();
            let _ = std::fs::remove_file(&file);
            hear(link);
        }
    }
}
