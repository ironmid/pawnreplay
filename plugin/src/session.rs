//! What to record and what to replay. Nothing here holds a lock while script code runs.

use std::path::PathBuf;
use std::time::{Duration, Instant};
use std::{env, io};

use pawnreplay_core::status::Status;
use pawnreplay_core::trace::{self, Line, NativeCall, Trace, Writer};
use pawnreplay_core::{ENV_MODE, ENV_STATUS, ENV_TRACE, EXIT_SETUP, MODE_RECORD, MODE_REPLAY};
use samp_sdk::raw::functions::AmxNative;
use samp_sdk::raw::types::AMX;

use crate::{HOOKS, vm};

const STATUS_INTERVAL: Duration = Duration::from_secs(1);

pub struct Script {
    /// `*mut AMX` as an address, so the session can live in a static.
    amx: usize,
    /// Its number in the trace being recorded.
    id: usize,
    pub fingerprint: String,
    pub publics: Vec<String>,
    /// The natives behind `HOOKS`; `None` until the first call into the script.
    natives: Option<[Option<AmxNative>; HOOKS.len()]>,
}

impl Script {
    pub fn amx(&self) -> *mut AMX {
        self.amx as *mut AMX
    }

    fn name_of(&self, index: i32) -> &str {
        match index {
            vm::MAIN => "main",
            vm::CONTINUE => "cont",
            _ => usize::try_from(index)
                .ok()
                .and_then(|i| self.publics.get(i))
                .map_or("?", String::as_str),
        }
    }

    pub fn index_of(&self, name: &str) -> Option<i32> {
        match name {
            "main" => Some(vm::MAIN),
            "cont" => Some(vm::CONTINUE),
            _ => self
                .publics
                .iter()
                .position(|p| p == name)
                .map(|i| i as i32),
        }
    }

    /// The server fills in native addresses after the load event, so this waits for the first
    /// call. It must come before the VM runs, which may cache the addresses.
    pub fn hook_natives(&mut self) {
        if self.natives.is_none() {
            let amx = self.amx();
            // SAFETY: `amx` is loaded; it is dropped from the session on unload.
            let hook = |(name, hook)| unsafe { vm::hook_native(amx, name, hook) };
            self.natives = Some(HOOKS.map(hook));
        }
    }
}

pub struct Recorder {
    writer: Writer,
    scripts_seen: usize,
    /// Nested calls are made by the script itself and happen again on their own.
    depth: usize,
}

impl Recorder {
    fn write(&mut self, line: &Line) {
        if let Err(error) = self.writer.write(line) {
            // A trace with a hole is worse than none, and the server matters more than either.
            eprintln!("[pawnreplay] cannot write the trace, stopping the server: {error}");
            std::process::exit(EXIT_SETUP.into());
        }
    }
}

#[derive(Default)]
pub struct Replayer {
    pub trace: Trace,
    /// The recorded natives of the running callback, or `None` between callbacks.
    pub expected: Option<std::vec::IntoIter<NativeCall>>,
    pub divergence: Option<String>,
    last_status: Option<Instant>,
}

pub enum Job {
    Record(Recorder),
    Replay(Replayer),
}

pub struct Session {
    pub job: Job,
    pub scripts: Vec<Script>,
    status: PathBuf,
}

pub enum Before {
    Run,
    /// Run it, then report the outcome to `after_call`.
    RunRecorded,
    /// Replaying: the server's own calls must not disturb the script.
    Skip,
}

impl Session {
    /// `None` when the server was not started by the command line tool.
    pub fn from_env() -> Option<Self> {
        let mode = env::var(ENV_MODE).ok()?;
        let path = PathBuf::from(env::var_os(ENV_TRACE)?);
        let status = PathBuf::from(env::var_os(ENV_STATUS)?);
        let job = match mode.as_str() {
            MODE_RECORD => Writer::create(&path)
                .map(|writer| {
                    Job::Record(Recorder {
                        writer,
                        scripts_seen: 0,
                        depth: 0,
                    })
                })
                .map_err(|e: io::Error| format!("{}: {e}", path.display())),
            MODE_REPLAY => trace::read(&path).map(|trace| {
                Job::Replay(Replayer {
                    trace,
                    ..Replayer::default()
                })
            }),
            _ => return None,
        };
        let (job, first) = match job {
            Ok(job) => (Some(job), Status::Ready),
            Err(message) => {
                let code = EXIT_SETUP;
                (None, Status::Done { code, message })
            }
        };
        if let Err(error) = first.write(&status) {
            eprintln!("[pawnreplay] cannot write {}: {error}", status.display());
        }
        Some(Self {
            job: job.unwrap_or_else(|| std::process::exit(EXIT_SETUP.into())),
            scripts: Vec::new(),
            status,
        })
    }

    pub fn loaded(&mut self, amx: *mut AMX) {
        // SAFETY: the server just loaded it and has not run it yet.
        let (fingerprint, publics, heap_start) =
            unsafe { (vm::fingerprint(amx), vm::publics(amx), vm::heap_start(amx)) };
        let mut id = 0;
        if let Job::Record(recorder) = &mut self.job {
            id = recorder.scripts_seen;
            recorder.scripts_seen += 1;
            recorder.write(&Line::Load {
                s: id,
                f: fingerprint.clone(),
                h: heap_start,
            });
        }
        self.scripts.push(Script {
            amx: amx as usize,
            id,
            fingerprint,
            publics,
            natives: None,
        });
    }

    pub fn unloaded(&mut self, amx: *mut AMX) {
        if let Some(at) = self.position(amx) {
            let script = self.scripts.remove(at);
            if let Job::Record(recorder) = &mut self.job {
                recorder.write(&Line::Unload { s: script.id });
            }
        }
    }

    fn position(&self, amx: *mut AMX) -> Option<usize> {
        self.scripts.iter().position(|s| s.amx == amx as usize)
    }

    pub fn before_call(&mut self, amx: *mut AMX, index: i32) -> Before {
        let Some(at) = self.position(amx) else {
            return Before::Run;
        };
        let script = &mut self.scripts[at];
        script.hook_natives();
        match &mut self.job {
            Job::Replay(replayer) if replayer.expected.is_some() => Before::Run,
            Job::Replay(_) => Before::Skip,
            Job::Record(recorder) => {
                recorder.depth += 1;
                if recorder.depth == 1 {
                    let name = script.name_of(index);
                    // SAFETY: the server prepared this call on a loaded script.
                    let (args, mut heap, start) =
                        unsafe { (vm::args(amx), vm::heap(amx), vm::heap_start(amx)) };
                    trace::hide_rcon_password(name, &args, &mut heap, start);
                    recorder.write(&Line::Call {
                        s: script.id,
                        n: name.to_owned(),
                        a: args,
                        h: heap,
                    });
                }
                Before::RunRecorded
            }
        }
    }

    pub fn after_call(&mut self, error: i32, result: Option<i32>) {
        if let Job::Record(recorder) = &mut self.job {
            recorder.depth -= 1;
            if recorder.depth == 0 {
                recorder.write(&Line::End {
                    e: error,
                    r: result.filter(|_| error == 0),
                });
            }
        }
    }

    pub fn original_native(&self, amx: *mut AMX, hook: usize) -> AmxNative {
        self.position(amx)
            .and_then(|at| self.scripts[at].natives?[hook])
            .expect("only hooked scripts reach the hook")
    }

    /// During a replay: the recorded result, unless the script has already left the recorded path.
    pub fn recorded_native(&mut self, name: &str, args: &[i32]) -> Option<i32> {
        let Job::Replay(replayer) = &mut self.job else {
            return None;
        };
        if replayer.divergence.is_some() {
            return None;
        }
        match replayer.expected.as_mut()?.next() {
            Some(call) if call.name == name && call.args == args => Some(call.result),
            Some(call) => {
                replayer.divergence = Some(format!(
                    "called {name}({args:?}), recorded was {}({:?})",
                    call.name, call.args
                ));
                None
            }
            None => {
                replayer.divergence =
                    Some(format!("called {name}({args:?}), which was not recorded"));
                None
            }
        }
    }

    pub fn native_called(&mut self, name: &str, args: Vec<i32>, result: i32) {
        if let Job::Record(recorder) = &mut self.job
            && recorder.depth > 0
        {
            recorder.write(&Line::Native {
                n: name.to_owned(),
                a: args,
                r: result,
            });
        }
    }

    pub fn report(&mut self, status: &Status) {
        if let Err(error) = status.write(&self.status) {
            eprintln!(
                "[pawnreplay] cannot write {}: {error}",
                self.status.display()
            );
        }
    }

    /// Tells the command line tool where the replay is, without a file write per callback.
    pub fn report_running(&mut self, callback: usize, name: &str, unfinished: bool) {
        let Job::Replay(replayer) = &mut self.job else {
            return;
        };
        let due = replayer
            .last_status
            .is_none_or(|at| at.elapsed() >= STATUS_INTERVAL);
        if due || unfinished {
            replayer.last_status = Some(Instant::now());
            self.report(&Status::Running {
                callback,
                name: name.to_owned(),
                unfinished,
            });
        }
    }
}
