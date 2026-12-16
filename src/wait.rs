//! `eom wait`: the listener behind the plugin's monitor (plan §11).
//!
//! It prints wake lines on stdout and nothing else, because the host turns
//! every stdout line into a notification. What it does besides goes to
//! `wait.log` in the project's data directory. It ticks the engine, so
//! deferred releases and queued jobs move on while the session is quiet, and
//! it keeps going through its own errors: a monitor that dies wakes no one.

use std::fs::OpenOptions;
use std::io::Write;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::Result;

use crate::engine::Engine;
use crate::ids;
use crate::proc;
use crate::project::{Found, Project};

static STOP: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

#[cfg(unix)]
fn catch_signals() {
    let handler = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
    // SAFETY: the handler only stores to an atomic, which is async-signal-safe.
    unsafe {
        libc::signal(libc::SIGTERM, handler);
        libc::signal(libc::SIGINT, handler);
        libc::signal(libc::SIGHUP, handler);
    }
}

/// Ctrl-C, Ctrl-Break and the console closing stop the loop, as the signals do on Unix.
#[cfg(windows)]
fn catch_signals() {
    crate::win::catch_ctrl_c(|| STOP.store(true, Ordering::SeqCst));
}

struct Log(Option<PathBuf>);

impl Log {
    fn line(&self, msg: &str) {
        if let Some(path) = &self.0
            && let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path)
        {
            let _ = writeln!(
                f,
                "{} [{}] {msg}",
                ids::format_ms(ids::now_ms()),
                proc::me()
            );
        }
    }
}

/// Runs until a signal, until stdout is gone (the host ended the monitor),
/// or, with `stop_after`, until that long has passed: then it prints
/// `MONITOR_RESTART_LINE` and ends its listener, so a monitor the Monitor
/// tool started (which Claude Code ends at its deadline, 30 minutes at
/// most) stops before it is killed and wakes the session to start it again.
pub fn run(cwd: &Path, bin: PathBuf, round: Duration, stop_after: Option<Duration>) -> Result<()> {
    catch_signals();
    let started = Instant::now();
    let host = proc::host_session();
    let mut engine: Option<Engine> = None;
    let mut listener: Option<String> = None;
    let mut log = Log(None);
    let mut said_not_set_up = false;
    while !STOP.load(Ordering::SeqCst) {
        let round_result = catch_unwind(AssertUnwindSafe(|| -> Result<bool> {
            if engine.is_none() {
                // A session's project, EOM_PROJECT included (plan §3).
                match Project::find_for_session(cwd, None).0 {
                    Found::Project(p) => {
                        let e = Engine::open(*p, bin.clone())?;
                        log = Log(Some(e.data_dir.join("wait.log")));
                        let id = e.register_listener(host.as_ref())?;
                        log.line(&format!(
                            "listening as {id} in {} (session {})",
                            cwd.display(),
                            host.as_ref()
                                .map(|h| format!("{} {}", h.name, h.pid))
                                .unwrap_or_else(|| "unknown".into())
                        ));
                        listener = Some(id);
                        engine = Some(e);
                    }
                    _ => {
                        if !said_not_set_up {
                            eprintln!(
                                "eom wait: no EO Mini project here yet; waiting for `eom init`."
                            );
                            said_not_set_up = true;
                        }
                        return Ok(true);
                    }
                }
            }
            let (Some(e), Some(id)) = (engine.as_ref(), listener.as_deref()) else {
                return Ok(true);
            };
            e.listener_heartbeat(id)?;
            e.tick()?;
            let lines = e.due_lines(id)?;
            let mut out = std::io::stdout().lock();
            for line in &lines {
                log.line(&format!("wake: {line}"));
                if writeln!(out, "{line}").and_then(|_| out.flush()).is_err() {
                    return Ok(false);
                }
            }
            Ok(true)
        }));
        match round_result {
            Ok(Ok(true)) => {}
            Ok(Ok(false)) => break,
            Ok(Err(err)) => log.line(&format!("error: {err:#}")),
            Err(_) => log.line("error: a round panicked; carrying on"),
        }
        if let Some(limit) = stop_after
            && started.elapsed() >= limit
        {
            log.line("stopping before the host's deadline; the line says to start it again");
            let mut out = std::io::stdout().lock();
            let _ =
                writeln!(out, "{}", crate::listen::MONITOR_RESTART_LINE).and_then(|_| out.flush());
            break;
        }
        let mut slept = Duration::ZERO;
        let step = Duration::from_millis(100).min(round);
        while slept < round && !STOP.load(Ordering::SeqCst) {
            std::thread::sleep(step);
            slept += step;
        }
    }
    if let (Some(e), Some(id)) = (engine.as_ref(), listener.as_deref()) {
        let _ = e.end_listener(id);
        log.line(&format!("{id} stopped"));
    }
    Ok(())
}
