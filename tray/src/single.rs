//! One tray per person. The first one holds a lock in EO Mini's data folder,
//! which is the person's own, for as long as it runs. The system lets go of
//! the lock when the process ends, however it ends, so a tray that crashed
//! or was killed never keeps the next one from starting.
//!
//! A second start tells the one that runs and ends: a tray shows its panel,
//! a window comes to the front. The other kind takes over instead, since
//! that's what the person asked for: `eom-tray --window` closes the tray
//! and opens the window, and `eom-tray` closes the window and puts the icon
//! in the tray.

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Held by the tray that runs.
const LOCK: &str = "tray.lock";
/// What the one that runs is. Beside the lock and not in it: Windows lets
/// nobody read a locked file.
const RUNNING: &str = "tray.running";

/// How long the one that runs may take to answer or to close.
const PATIENCE: Duration = Duration::from_secs(10);
const RETRY: Duration = Duration::from_millis(50);
/// How long one that's asked to close has to do so by itself. Well below
/// [`PATIENCE`], so that whoever asked sees it end.
pub const GRACE: Duration = Duration::from_secs(2);
/// How long what the last tray held may take to be free, once it ended.
pub const FREED: Duration = Duration::from_secs(30);

/// The two ways to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Tray,
    Window,
}

impl Kind {
    const ALL: [Kind; 2] = [Kind::Tray, Kind::Window];

    pub fn name(self) -> &'static str {
        match self {
            Kind::Tray => "tray",
            Kind::Window => "window",
        }
    }

    fn other(self) -> Kind {
        match self {
            Kind::Tray => Kind::Window,
            Kind::Window => Kind::Tray,
        }
    }

    fn parse(name: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.name() == name.trim())
    }
}

/// What a later start asks of the one that runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ask {
    /// Show yourself.
    Show,
    /// Close: the other kind takes over.
    Close,
}

/// How a start went.
#[derive(Debug)]
pub enum Start {
    /// This is the one that runs, until the value is dropped.
    Only(Only),
    /// One of this kind runs already. Whether it could be told to show
    /// itself.
    Already { told: bool },
}

/// The right to run.
#[derive(Debug)]
pub struct Only {
    dir: PathBuf,
    kind: Kind,
    _lock: File,
}

/// Claims the right to run, or tells the one that has it. `dir` is EO Mini's
/// data folder. An error says that this can't be told here (a folder that
/// can't be written, a file system without locks) or that the other kind
/// didn't close.
pub fn start(dir: &Path, kind: Kind) -> io::Result<Start> {
    start_within(dir, kind, PATIENCE)
}

fn start_within(dir: &Path, kind: Kind, patience: Duration) -> io::Result<Start> {
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(LOCK))?;
    let begun = Instant::now();
    loop {
        match lock.try_lock() {
            Ok(()) => {
                std::fs::write(dir.join(RUNNING), kind.name())?;
                return Ok(Start::Only(Only {
                    dir: dir.to_path_buf(),
                    kind,
                    _lock: lock,
                }));
            }
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(e)) => return Err(e),
        }
        let late = begun.elapsed() >= patience;
        // Until the other one wrote it, or from one that ended since: read
        // it again each time round.
        let running = running(dir);
        // One that has only just started doesn't listen yet.
        let told = running.is_some() && tell(dir, kind);
        if running == Some(kind) && (told || late) {
            return Ok(Start::Already { told });
        }
        if late {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the one that runs didn't close",
            ));
        }
        std::thread::sleep(RETRY);
    }
}

/// Closes the one that runs, if any, and says which kind it was. An update
/// does this before it replaces the program.
pub fn close(dir: &Path) -> io::Result<Option<Kind>> {
    let lock = match OpenOptions::new().write(true).open(dir.join(LOCK)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        opened => opened?,
    };
    let begun = Instant::now();
    let mut closed = None;
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(closed),
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(e)) => return Err(e),
        }
        if begun.elapsed() >= PATIENCE {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the one that runs didn't close",
            ));
        }
        if let Some(kind) = running(dir) {
            closed = Some(kind);
            // It closes for the other kind, which any tray with a lock does.
            tell(dir, kind.other());
        }
        std::thread::sleep(RETRY);
    }
}

/// What the one that runs, or the last one that ran, is.
fn running(dir: &Path) -> Option<Kind> {
    Kind::parse(&std::fs::read_to_string(dir.join(RUNNING)).ok()?)
}

impl Only {
    /// Calls `asked` with what later starts ask, on a thread of its own. An
    /// error says that they can't ask; they still don't start.
    pub fn listen(&self, asked: impl Fn(Ask) + Send + 'static) -> io::Result<()> {
        let kind = self.kind;
        listen(&self.dir, move |from| {
            asked(if from == kind { Ask::Show } else { Ask::Close });
        })
    }
}

/// Passes on what's asked, and calls `end` if this one still runs `grace`
/// after it was first asked to close. The event loop takes no requests while
/// the tray still starts, and making the web view can take longer than
/// [`PATIENCE`] on a slow computer.
pub fn or_end(
    asked: impl Fn(Ask) + Send + 'static,
    grace: Duration,
    end: impl FnOnce() + Send + 'static,
) -> impl Fn(Ask) + Send + 'static {
    let end = std::cell::Cell::new(Some(end));
    move |ask| {
        asked(ask);
        if ask == Ask::Close
            && let Some(end) = end.take()
        {
            std::thread::spawn(move || {
                std::thread::sleep(grace);
                end();
            });
        }
    }
}

/// What `make` gives, tried again while it fails because something the last
/// tray held isn't free yet, for as long as `patience`. The lock says that
/// the last tray ended, not that the processes it started did.
pub fn once_free<T, E>(
    patience: Duration,
    in_use: impl Fn(&E) -> bool,
    mut make: impl FnMut() -> Result<T, E>,
) -> Result<T, E> {
    let begun = Instant::now();
    loop {
        match make() {
            Err(e) if in_use(&e) && begun.elapsed() < patience => std::thread::sleep(RETRY),
            made => return made,
        }
    }
}

/// A socket in the data folder, which only the person can open.
#[cfg(unix)]
fn socket(dir: &Path) -> PathBuf {
    dir.join("tray.sock")
}

#[cfg(unix)]
fn listen(dir: &Path, told: impl Fn(Kind) + Send + 'static) -> io::Result<()> {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixListener;
    let path = socket(dir);
    // One an earlier tray left. No other listens on it: this one has the lock.
    match std::fs::remove_file(&path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let listener = UnixListener::bind(&path)?;
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else {
                // Out of file descriptors, say: not in a hot loop.
                std::thread::sleep(RETRY);
                continue;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
            let mut name = String::new();
            if (&stream).take(16).read_to_string(&mut name).is_ok()
                && let Some(kind) = Kind::parse(&name)
            {
                told(kind);
                let _ = stream.write_all(HEARD);
            }
        }
    });
    Ok(())
}

/// The answer of the one that runs. A connection alone says little: the
/// system also makes one to a tray that's being killed, as an update does
/// just before it starts the new one.
#[cfg(unix)]
const HEARD: &[u8] = b"ok";

/// Tells the one that runs that `kind` was started. Whether it heard.
#[cfg(unix)]
fn tell(dir: &Path, kind: Kind) -> bool {
    use std::io::{Read, Write};
    use std::net::Shutdown;
    use std::os::unix::net::UnixStream;
    let ask = || -> io::Result<bool> {
        let mut s = UnixStream::connect(socket(dir))?;
        s.set_read_timeout(Some(Duration::from_secs(1)))?;
        s.write_all(kind.name().as_bytes())?;
        s.shutdown(Shutdown::Write)?;
        let mut answer = Vec::new();
        s.take(16).read_to_end(&mut answer)?;
        Ok(answer == HEARD)
    };
    ask().unwrap_or(false)
}

#[cfg(windows)]
use events::{listen, tell};

/// Windows: an event per kind, named after the data folder, in the person's
/// own session.
#[cfg(windows)]
mod events {
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{
        CreateEventW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, SetEvent, WaitForMultipleObjects,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};

    use super::Kind;

    fn name(dir: &Path, kind: Kind) -> Vec<u16> {
        // The same folder may be written in two ways.
        let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
        // FNV-1a: any build of the tray has to come to the same name.
        let hash = dir
            .as_os_str()
            .encode_wide()
            .fold(0xcbf2_9ce4_8422_2325_u64, |h, c| {
                (h ^ u64::from(c)).wrapping_mul(0x0100_0000_01b3)
            });
        format!("Local\\eo-mini-tray-{hash:016x}-{}", kind.name())
            .encode_utf16()
            .chain([0])
            .collect()
    }

    pub fn listen(dir: &Path, told: impl Fn(Kind) + Send + 'static) -> io::Result<()> {
        let mut events = [0usize; Kind::ALL.len()];
        for (event, kind) in events.iter_mut().zip(Kind::ALL) {
            // SAFETY: the name ends in a nul and outlives the call. The event
            // resets itself, and lives as long as the process.
            let h = unsafe { CreateEventW(std::ptr::null(), 0, 0, name(dir, kind).as_ptr()) };
            if h.is_null() {
                return Err(io::Error::last_os_error());
            }
            *event = h as usize;
        }
        std::thread::spawn(move || {
            let handles = events.map(|e| e as HANDLE);
            loop {
                // SAFETY: the handles stay open for good.
                let r = unsafe {
                    WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, INFINITE)
                };
                match Kind::ALL.get(r.wrapping_sub(WAIT_OBJECT_0) as usize) {
                    Some(kind) => told(*kind),
                    None => return,
                }
            }
        });
        Ok(())
    }

    pub fn tell(dir: &Path, kind: Kind) -> bool {
        // SAFETY: the name ends in a nul and outlives the call, and the
        // handle is closed once.
        unsafe {
            let h = OpenEventW(EVENT_MODIFY_STATE, 0, name(dir, kind).as_ptr());
            if h.is_null() {
                return false;
            }
            // The person started this one, so it may come to the front. It
            // passes that on to the one that runs.
            AllowSetForegroundWindow(ASFW_ANY);
            let set = SetEvent(h) != 0;
            CloseHandle(h);
            set
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Receiver, channel};

    use super::*;

    const SOON: Duration = Duration::from_secs(5);

    fn only(dir: &Path, kind: Kind) -> Only {
        match start(dir, kind).unwrap() {
            Start::Only(o) => o,
            other => panic!("{kind:?} should run: {other:?}"),
        }
    }

    fn asked(o: &Only) -> Receiver<Ask> {
        let (tx, rx) = channel();
        o.listen(move |a| {
            let _ = tx.send(a);
        })
        .unwrap();
        rx
    }

    #[test]
    fn a_second_start_shows_the_one_that_runs() {
        for kind in Kind::ALL {
            let dir = tempfile::tempdir().unwrap();
            let first = only(dir.path(), kind);
            let asks = asked(&first);
            for _ in 0..3 {
                let second = start(dir.path(), kind).unwrap();
                assert!(
                    matches!(second, Start::Already { told: true }),
                    "{second:?}"
                );
                assert_eq!(asks.recv_timeout(SOON), Ok(Ask::Show));
            }
        }
    }

    #[test]
    fn the_other_kind_takes_over_once_the_first_closed() {
        for (first, second) in [(Kind::Tray, Kind::Window), (Kind::Window, Kind::Tray)] {
            let dir = tempfile::tempdir().unwrap();
            let running = only(dir.path(), first);
            let asks = asked(&running);
            let closing = std::thread::spawn(move || {
                assert_eq!(asks.recv_timeout(SOON), Ok(Ask::Close));
                std::thread::sleep(Duration::from_millis(200));
                drop(running);
            });
            let now = only(dir.path(), second);
            closing.join().unwrap();
            // And it's the new one that a later start finds. Not tried on
            // Windows: the first one's thread, which ends with its process,
            // still waits in this one.
            if cfg!(unix) {
                let asks = asked(&now);
                assert!(matches!(
                    start(dir.path(), second).unwrap(),
                    Start::Already { told: true }
                ));
                assert_eq!(asks.recv_timeout(SOON), Ok(Ask::Show));
            }
        }
    }

    #[test]
    fn an_update_closes_the_one_that_runs_and_learns_which_it_was() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(close(dir.path()).unwrap(), None, "none ever ran");
        for kind in Kind::ALL {
            let running = only(dir.path(), kind);
            let asks = asked(&running);
            let closing = std::thread::spawn(move || {
                assert_eq!(asks.recv_timeout(SOON), Ok(Ask::Close));
                std::thread::sleep(Duration::from_millis(200));
                drop(running);
            });
            assert_eq!(close(dir.path()).unwrap(), Some(kind));
            closing.join().unwrap();
            assert_eq!(close(dir.path()).unwrap(), None, "it closed");
            // Windows: the first one's thread, which ends with its process,
            // still waits here and would take the next one's events.
            if cfg!(windows) {
                break;
            }
        }
    }

    /// The event loop doesn't run yet, so nobody acts on what's asked.
    #[test]
    fn one_that_still_starts_closes_too() {
        let dir = tempfile::tempdir().unwrap();
        let starting = only(dir.path(), Kind::Tray);
        let (ended, end) = channel();
        let (tx, asks) = channel();
        starting
            .listen(or_end(
                move |a| {
                    let _ = tx.send(a);
                },
                Duration::from_millis(200),
                move || ended.send(()).unwrap(),
            ))
            .unwrap();
        // Being asked for the panel doesn't end it.
        start(dir.path(), Kind::Tray).unwrap();
        assert_eq!(asks.recv_timeout(SOON), Ok(Ask::Show));
        assert!(end.recv_timeout(Duration::from_millis(400)).is_err());

        let closing = std::thread::spawn(move || {
            end.recv_timeout(SOON).unwrap();
            drop(starting);
        });
        assert_eq!(close(dir.path()).unwrap(), Some(Kind::Tray));
        closing.join().unwrap();
        assert_eq!(asks.recv_timeout(SOON), Ok(Ask::Close));
    }

    #[test]
    fn what_the_last_one_still_holds_is_waited_for() {
        let in_use = |e: &&str| *e == "in use";
        let mut tries = 0;
        let made = once_free(SOON, in_use, || {
            tries += 1;
            if tries < 4 { Err("in use") } else { Ok(tries) }
        });
        assert_eq!(made, Ok(4));

        // Not for good, and not for anything else that's wrong.
        let mut tries = 0;
        let never = once_free(RETRY * 2, in_use, || {
            tries += 1;
            Err::<(), _>("in use")
        });
        assert_eq!(never, Err("in use"));
        assert!(tries > 1);
        let mut tries = 0;
        let missing = once_free(SOON, in_use, || {
            tries += 1;
            Err::<(), _>("missing")
        });
        assert_eq!((missing, tries), (Err("missing"), 1));
    }

    #[test]
    fn one_that_wont_close_or_answer_still_runs_alone() {
        let dir = tempfile::tempdir().unwrap();
        let _deaf = only(dir.path(), Kind::Tray);
        let short = Duration::from_millis(150);
        assert!(matches!(
            start_within(dir.path(), Kind::Tray, short).unwrap(),
            Start::Already { told: false }
        ));
        let e = start_within(dir.path(), Kind::Window, short).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn what_an_ended_tray_left_behind_stops_nobody() {
        let dir = tempfile::tempdir().unwrap();
        for name in [LOCK, RUNNING, "tray.sock"] {
            std::fs::write(dir.path().join(name), "window").unwrap();
        }
        let o = only(dir.path(), Kind::Tray);
        let asks = asked(&o);
        start(dir.path(), Kind::Tray).unwrap();
        assert_eq!(asks.recv_timeout(SOON), Ok(Ask::Show));
    }

    #[test]
    fn each_person_has_their_own() {
        let (mine, yours) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let _mine = only(mine.path(), Kind::Tray);
        let _yours = only(yours.path(), Kind::Tray);
    }

    #[test]
    fn a_start_as_the_first_one_begins_waits_for_it_to_listen() {
        let dir = tempfile::tempdir().unwrap();
        let first = only(dir.path(), Kind::Tray);
        let path = dir.path().to_path_buf();
        let second = std::thread::spawn(move || start(&path, Kind::Tray).unwrap());
        std::thread::sleep(Duration::from_millis(200));
        let asks = asked(&first);
        assert!(matches!(
            second.join().unwrap(),
            Start::Already { told: true }
        ));
        assert_eq!(asks.recv_timeout(SOON), Ok(Ask::Show));
    }

    /// A tray that's being killed still has its socket for a moment, and
    /// takes a connection without ever answering. The next one waits for the
    /// lock and starts, rather than leave the person with none.
    #[cfg(unix)]
    #[test]
    fn a_start_while_the_last_one_dies_runs() {
        let dir = tempfile::tempdir().unwrap();
        let dying = only(dir.path(), Kind::Tray);
        let socket = std::os::unix::net::UnixListener::bind(socket(dir.path())).unwrap();
        let end = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            drop(socket);
            drop(dying);
        });
        only(dir.path(), Kind::Tray);
        end.join().unwrap();
    }

    /// A socket's path has a length limit; the lock has none.
    #[cfg(unix)]
    #[test]
    fn a_folder_too_deep_for_a_socket_still_runs_one() {
        let dir = tempfile::tempdir().unwrap();
        let deep = dir.path().join("d".repeat(120));
        std::fs::create_dir(&deep).unwrap();
        let first = only(&deep, Kind::Tray);
        assert!(first.listen(|_| {}).is_err());
        assert!(matches!(
            start_within(&deep, Kind::Tray, RETRY).unwrap(),
            Start::Already { told: false }
        ));
    }
}
