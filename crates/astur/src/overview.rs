//! Keeps the workspace overview program running (`overview_program`): started
//! with Astur, started again when it stops, ended when the setting is emptied,
//! which gives Win+Tab back to the bar's own view. The program is told Astur's
//! process (`--parent`) and leaves with it.

use crate::{log_on, log_push, LOG_ERROR};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Its exit code when another copy of it is already running.
const ALREADY_RUNNING: i32 = 2;
/// A run this long was a good one: the next stop is restarted at once again.
const SETTLED: Duration = Duration::from_secs(30);

static WANTED: Mutex<String> = Mutex::new(String::new());
/// What the view shows, told to it by the server (`overview_hidden_count`,
/// `overview_minimized`).
pub(crate) static HIDDEN_COUNT: AtomicBool = AtomicBool::new(false);
pub(crate) static MINIMIZED: AtomicBool = AtomicBool::new(false);

/// Switched off from a bar (`command overview program off`): the setting stays,
/// the program does not run. Kept as a file next to state.conf.
static OFF: AtomicBool = AtomicBool::new(false);

fn off_mark() -> std::path::PathBuf {
    crate::config_path("ASTUR_STATE", "state.conf").with_file_name("overview.off")
}

/// Whether the configured program is to run; None with none configured.
pub(crate) fn switched() -> Option<bool> {
    let wanted = WANTED.lock().unwrap_or_else(|e| e.into_inner());
    (!wanted.is_empty()).then(|| !OFF.load(Ordering::Relaxed))
}

/// Run the configured program or leave the view to the bar, from now on.
pub(crate) fn switch(on: bool) {
    OFF.store(!on, Ordering::Relaxed);
    let done = if on {
        match std::fs::remove_file(off_mark()) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    } else {
        std::fs::write(off_mark(), "")
    };
    if let Err(e) = done {
        log_error!("overview: the switch will not outlive a restart: {e}");
    }
}

/// The program to keep running, "" for none.
pub(crate) fn want(program: &str) {
    OFF.store(off_mark().exists(), Ordering::Relaxed);
    let program = program.trim().trim_matches('"');
    let mut wanted = WANTED.lock().unwrap_or_else(|e| e.into_inner());
    if *wanted != program {
        *wanted = program.to_string();
    }
    drop(wanted);
    if !program.is_empty() {
        static STARTED: std::sync::Once = std::sync::Once::new();
        STARTED.call_once(|| crate::spawn_named("overview", supervise));
    }
}

/// How long to wait before the next start: 1 s, doubled for each quick stop in
/// a row, a minute at most. Never given up on.
fn delay(quick: u32) -> Duration {
    Duration::from_secs((1u64 << quick.min(6)).min(60))
}

struct Run {
    child: Child,
    program: String,
    since: Instant,
}

fn supervise() {
    let mut run: Option<Run> = None;
    let mut quick = 0;
    let mut next = Instant::now();
    let mut last = String::new();
    loop {
        // The settings window writes the mark itself.
        OFF.store(off_mark().exists(), Ordering::Relaxed);
        let wanted = if OFF.load(Ordering::Relaxed) {
            String::new()
        } else {
            WANTED.lock().unwrap_or_else(|e| e.into_inner()).clone()
        };
        if wanted != last {
            // Another program, or none: the old one goes, and no waiting.
            if let Some(mut old) = run.take() {
                let _ = old.child.kill();
                let _ = old.child.wait();
            }
            (quick, next) = (0, Instant::now());
            last = wanted.clone();
        }
        if let Some(r) = run.as_mut() {
            if let Ok(Some(status)) = r.child.try_wait() {
                let wait = if status.code() == Some(ALREADY_RUNNING) {
                    Duration::from_secs(5)
                } else {
                    quick = if r.since.elapsed() < SETTLED {
                        quick + 1
                    } else {
                        0
                    };
                    log_error!("overview: {} stopped ({status}); starting again", r.program);
                    delay(quick)
                };
                next = Instant::now() + wait;
                run = None;
            }
        } else if !wanted.is_empty() && Instant::now() >= next {
            match Command::new(&wanted)
                .arg("--resident")
                .arg("--parent")
                .arg(std::process::id().to_string())
                .spawn()
            {
                Ok(child) => {
                    run = Some(Run {
                        child,
                        program: wanted,
                        since: Instant::now(),
                    });
                }
                Err(e) => {
                    log_error!("overview: could not start {wanted}: {e}");
                    quick += 1;
                    next = Instant::now() + delay(quick);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_stops_wait_longer_each_time_up_to_a_minute() {
        let seconds: Vec<u64> = [0, 1, 2, 5, 6, 40].map(|n| delay(n).as_secs()).to_vec();
        assert_eq!(seconds, [1, 2, 4, 32, 60, 60]);
    }
}
