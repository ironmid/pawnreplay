//! PawnReplay open.mp component. Does nothing unless `pawnreplay.exe` started the server.
//!
//! Recording writes down every call the server makes into a script and what `random` and
//! `GetTickCount` returned meanwhile. Replaying blocks the server's own calls, makes the
//! recorded ones in a single server tick and ends the process with the verdict.

mod session;
mod vm;

use std::io::Write;
use std::sync::{Mutex, OnceLock};

use pawnreplay_core::status::Status;
use pawnreplay_core::trace::{Call, End};
use pawnreplay_core::{EXIT_DIVERGED, EXIT_MATCHED, EXIT_SETUP, describe_error, is_script_error};
use samp::initialize_plugin;
use samp::plugin::TickContext;
use samp::prelude::*;
use samp_sdk::exports::{Exec, Export};
use samp_sdk::omp::PawnComponent;
use samp_sdk::raw::functions::AmxNative;
use samp_sdk::raw::types::AMX;

use session::{Before, Job, Session};
use vm::ExecFn;

/// Natives whose results differ from run to run.
const HOOKS: [(&str, AmxNative); 2] = [("random", random), ("GetTickCount", get_tick_count)];

static SESSION: Mutex<Option<Session>> = Mutex::new(None);
static EXEC: OnceLock<retour::GenericDetour<ExecFn>> = OnceLock::new();

/// Keep script code out of `f`: a callback re-enters this through the hooks.
fn with_session<T>(f: impl FnOnce(&mut Session) -> T) -> Option<T> {
    SESSION.lock().unwrap().as_mut().map(f)
}

fn original_exec(amx: *mut AMX, result: *mut i32, index: i32) -> i32 {
    let detour = EXEC.get().expect("the hook only runs once installed");
    detour.call(amx, result, index)
}

fn install_exec_hook() -> Result<(), String> {
    let table = samp::plugin::omp_query::<PawnComponent>()
        .map(|pawn| pawn.amx_functions())
        .ok_or("the server has no Pawn component")?;
    let exec = Exec::try_from_table(table).ok_or("the server does not export amx_Exec")?;
    // SAFETY: `exec` is the server's amx_Exec and `on_exec` has the same signature.
    unsafe {
        let detour = retour::GenericDetour::<ExecFn>::new(exec, on_exec)
            .map_err(|e| format!("cannot hook amx_Exec: {e}"))?;
        EXEC.get_or_init(|| detour)
            .enable()
            .map_err(|e| format!("cannot hook amx_Exec: {e}"))
    }
}

extern "C" fn on_exec(amx: *mut AMX, result: *mut i32, index: i32) -> i32 {
    match with_session(|s| s.before_call(amx, index)) {
        None | Some(Before::Run) => original_exec(amx, result, index),
        Some(Before::Skip) => {
            // SAFETY: the server prepared this call; `result` is null or writable.
            unsafe {
                vm::drop_args(amx);
                if let Some(result) = result.as_mut() {
                    *result = 0;
                }
            }
            0
        }
        Some(Before::RunRecorded) => {
            let error = original_exec(amx, result, index);
            // SAFETY: as above.
            let value = unsafe { result.as_ref() }.copied();
            with_session(|s| s.after_call(error, value));
            error
        }
    }
}

extern "C" fn random(amx: *mut AMX, params: *mut i32) -> i32 {
    on_native(0, amx, params)
}

extern "C" fn get_tick_count(amx: *mut AMX, params: *mut i32) -> i32 {
    on_native(1, amx, params)
}

fn on_native(hook: usize, amx: *mut AMX, params: *mut i32) -> i32 {
    let name = HOOKS[hook].0;
    // SAFETY: the VM passes the argument size in bytes, followed by the arguments.
    let args = unsafe {
        let count = params.read_unaligned() / 4;
        (1..=count as usize)
            .map(|i| params.add(i).read_unaligned())
            .collect::<Vec<_>>()
    };
    if let Some(recorded) = with_session(|s| s.recorded_native(name, &args)).flatten() {
        return recorded;
    }
    let original = with_session(|s| s.original_native(amx, hook)).expect("hooks need a session");
    let result = original(amx, params);
    with_session(|s| s.native_called(name, args, result));
    result
}

type Verdict = (u8, String);

fn diverged(call: &Call, number: usize, what: impl std::fmt::Display) -> Verdict {
    let message = format!("diverged in {} (callback #{number}): {what}", call.name);
    (EXIT_DIVERGED, message)
}

fn replay() -> Verdict {
    let trace = with_session(|s| match &mut s.job {
        Job::Replay(replayer) => std::mem::take(&mut replayer.trace),
        Job::Record(_) => unreachable!("only called when replaying"),
    })
    .expect("only called when replaying");
    if trace.calls.is_empty() {
        return (EXIT_SETUP, "the trace has no callbacks".into());
    }
    if trace.calls.iter().any(|c| c.name.starts_with("OnPlayer")) {
        println!(
            "[pawnreplay] note: the trace has player callbacks, but no players are connected here"
        );
    }

    let mut errors = 0;
    for (number, call) in trace.calls.iter().enumerate() {
        let wanted = &trace.scripts[call.script];
        let found = with_session(|s| {
            s.report_running(number, &call.name, call.end.is_none());
            let script = s
                .scripts
                .iter_mut()
                .filter(|script| script.fingerprint == wanted.fingerprint)
                .nth(wanted.nth)?;
            script.hook_natives();
            Some((script.amx(), script.index_of(&call.name)))
        });
        let Some((amx, index)) = found.flatten() else {
            let message = format!(
                "{} (callback #{number}) belongs to a script this server has not loaded; \
                 replay needs the same .amx files",
                call.name
            );
            return (EXIT_SETUP, message);
        };
        let Some(index) = index else {
            return diverged(call, number, "the script has no such public function");
        };

        expect_natives(Some(call));
        // SAFETY: the script is loaded, and the memory layout is the recorded one because the
        // fingerprint matches.
        let outcome = unsafe { vm::call(original_exec, amx, index, &call.args, &call.heap) };
        let divergence = expect_natives(None);

        let Some((error, result)) = outcome else {
            return diverged(call, number, "its arguments do not fit on the stack");
        };
        if let Some(what) = divergence {
            return diverged(call, number, what);
        }
        let Some(end) = call.end else {
            return diverged(
                call,
                number,
                "it returned, but the recording stops inside it",
            );
        };
        if let Some(what) = compare(end, error, result) {
            return diverged(call, number, what);
        }
        if is_script_error(error) {
            errors += 1;
            println!(
                "[pawnreplay] reproduced in {} (callback #{number}): {}",
                call.name,
                describe_error(error)
            );
        }
    }
    let message = format!(
        "all {} callbacks matched, {errors} script errors reproduced",
        trace.calls.len()
    );
    (EXIT_MATCHED, message)
}

fn compare(recorded: End, error: i32, result: i32) -> Option<String> {
    if recorded.error != error {
        return Some(format!(
            "{}, recorded was {}",
            describe_error(error),
            describe_error(recorded.error)
        ));
    }
    let expected = recorded.result?;
    (expected != result).then(|| format!("returned {result}, recorded was {expected}"))
}

/// Starts feeding the natives of `call`, or ends it and says how the script left the recording.
fn expect_natives(call: Option<&Call>) -> Option<String> {
    with_session(|s| {
        let Job::Replay(replayer) = &mut s.job else {
            return None;
        };
        let next = call.map(|c| c.natives.clone().into_iter());
        let left = std::mem::replace(&mut replayer.expected, next);
        replayer.divergence.take().or_else(|| {
            let missing = left?.next()?;
            Some(format!("never called {}, which was recorded", missing.name))
        })
    })
    .flatten()
}

fn finish((code, message): Verdict) -> ! {
    println!("[pawnreplay] {message}");
    let _ = std::io::stdout().flush();
    with_session(|s| s.report(&Status::Done { code, message }));
    std::process::exit(code.into())
}

#[derive(Default)]
struct PawnReplay;

impl SampPlugin for PawnReplay {
    fn on_load(&mut self) {
        let session = Session::from_env();
        if session
            .as_ref()
            .is_some_and(|s| matches!(s.job, Job::Replay(_)))
        {
            samp::plugin::enable_tick();
        }
        *SESSION.lock().unwrap() = session;
    }

    /// Also the moment to hook amx_Exec: the server only announces that it is ready after the
    /// first scripts have run.
    fn on_amx_load(&mut self, amx: &Amx) {
        if let Some(amx) = amx.amx()
            && with_session(|s| s.loaded(amx.as_ptr())).is_some()
            && EXEC.get().is_none()
            && let Err(message) = install_exec_hook()
        {
            finish((EXIT_SETUP, message));
        }
    }

    fn on_amx_unload(&mut self, amx: &Amx) {
        if let Some(amx) = amx.amx() {
            with_session(|s| s.unloaded(amx.as_ptr()));
        }
    }

    /// The first tick comes after the server has loaded all its scripts.
    fn on_tick(&mut self, _: TickContext) {
        finish(replay());
    }
}

initialize_plugin!(type: PawnReplay);
