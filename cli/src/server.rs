//! Runs the server and watches the component's status file.

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use std::{env, fs, thread};

use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
use windows_sys::core::BOOL;

use pawnreplay_core::status::Status;
use pawnreplay_core::{ENV_MODE, ENV_STATUS, ENV_TRACE};

const POLL: Duration = Duration::from_millis(50);
/// For the component to load, and for the server to get from there to its first tick.
const STARTUP: Duration = Duration::from_secs(60);

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

pub struct Ending {
    pub code: u32,
    pub hung: bool,
    pub interrupted: bool,
    pub status: Option<Status>,
}

pub struct Server {
    child: Child,
    dir: PathBuf,
    status: PathBuf,
}

impl Server {
    pub fn start(mode: &str, exe: &Path, trace: &Path, args: &[String]) -> Result<Self, String> {
        let absolute =
            |path: &Path| std::path::absolute(path).map_err(|e| format!("{}: {e}", path.display()));
        let exe = absolute(exe)?;
        let dir = exe.parent().unwrap_or(&exe).to_owned();
        let status = env::temp_dir().join(format!("pawnreplay-{}.json", std::process::id()));
        let _ = fs::remove_file(&status);
        catch_interrupts();
        let child = Command::new(&exe)
            .args(args)
            .current_dir(&dir)
            .env(ENV_MODE, mode)
            .env(ENV_TRACE, absolute(trace)?)
            .env(ENV_STATUS, &status)
            .spawn()
            .map_err(|e| format!("cannot start {}: {e}", exe.display()))?;
        Ok(Self { child, dir, status })
    }

    /// Waits for the server to end. With `hang`, stops it once a callback runs longer than that.
    pub fn wait(mut self, hang: Option<Duration>) -> Result<Ending, String> {
        let mut seen = None;
        let mut changed = Instant::now();
        loop {
            let exit = self.child.try_wait().map_err(|e| e.to_string())?;
            let status = Status::read(&self.status);
            if status.is_some() && status != seen {
                seen = status;
                changed = Instant::now();
            }
            if let Some(exit) = exit {
                if seen.is_none() && !interrupted() {
                    return Err(self.not_loaded());
                }
                return Ok(self.ending(exit.code().unwrap_or(-1) as u32, false, seen));
            }
            let limit = match (&seen, hang) {
                (None, _) => Some(STARTUP),
                (Some(Status::Ready), Some(_)) => Some(STARTUP),
                (Some(Status::Running { .. }), hang) => hang,
                _ => None,
            };
            if limit.is_some_and(|limit| changed.elapsed() > limit) {
                self.stop();
                if seen.is_none() {
                    return Err(self.not_loaded());
                }
                return Ok(self.ending(0, true, seen));
            }
            thread::sleep(POLL);
        }
    }

    fn ending(&self, code: u32, hung: bool, status: Option<Status>) -> Ending {
        Ending {
            code,
            hung,
            interrupted: interrupted(),
            status,
        }
    }

    fn stop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    fn not_loaded(&self) -> String {
        format!(
            "the server did not load the PawnReplay component; put pawnreplay.dll into {}",
            self.dir.join("components").display()
        )
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
        let _ = fs::remove_file(&self.status);
    }
}

fn interrupted() -> bool {
    INTERRUPTED.load(Ordering::Relaxed)
}

/// The server gets Ctrl+C as well and shuts down; stay alive to report on it.
fn catch_interrupts() {
    unsafe extern "system" fn handler(_: u32) -> BOOL {
        INTERRUPTED.store(true, Ordering::Relaxed);
        1
    }
    // SAFETY: the handler is a static function.
    unsafe { SetConsoleCtrlHandler(Some(handler), 1) };
}
