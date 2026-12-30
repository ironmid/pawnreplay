//! PawnReplay open.mp component.
//!
//! `PAWNREPLAY_MODE=record` + `PAWNREPLAY_TRACE=<file>` writes every callback the server
//! runs, with the arguments it received and the results of `random` and `GetTickCount`.
//! `PAWNREPLAY_MODE=replay` replaces the server's first callback with the whole recorded
//! sequence, feeding those natives the same results, then exits:
//!
//!   0  every recorded step ran and ended exactly as recorded
//!   1  the replay diverged (a native call or callback outcome differed)
//!   2  setup error
//!
//! Only `random` and `GetTickCount` are replayed; every other native runs for real.

mod state;
mod vm;

use std::io::Write;
use std::sync::OnceLock;

use samp::initialize_plugin;
use samp::plugin::TickContext;
use samp::prelude::*;
use samp_sdk::consts::AmxExecIdx;
use samp_sdk::error::AmxError;
use samp_sdk::exports::{Exec, Export};
use samp_sdk::omp::PawnComponent;
use samp_sdk::raw::functions::AmxNative;
use samp_sdk::raw::types::AMX;

use pawnreplay_core::sig;
use pawnreplay_core::trace::Arg;
use state::Mode;

type ExecFn = extern "C" fn(*mut AMX, *mut i32, i32) -> i32;

struct Detour(retour::GenericDetour<ExecFn>);
// SAFETY: open.mp runs scripts on one thread; the detour is only touched there.
unsafe impl Send for Detour {}
unsafe impl Sync for Detour {}
static EXEC: OnceLock<Detour> = OnceLock::new();

/// A script whose natives we hooked, with the functions we replaced. A script only
/// lists the natives it actually calls, so either one may be absent.
struct Hooked {
    amx: usize,
    random: Option<AmxNative>,
    tick: Option<AmxNative>,
}

static ORIGINALS: OnceLock<std::sync::Mutex<Vec<Hooked>>> = OnceLock::new();

fn originals() -> &'static std::sync::Mutex<Vec<Hooked>> {
    ORIGINALS.get_or_init(|| std::sync::Mutex::new(Vec::new()))
}

fn install_detour() -> usize {
    let table = samp::plugin::omp_query::<PawnComponent>()
        .map(|pawn| pawn.amx_functions())
        .unwrap_or(0);
    if table == 0 || EXEC.get().is_some() {
        return table;
    }
    let Some(exec) = Exec::try_from_table(table) else {
        return table;
    };
    let Ok(detour) = (unsafe { retour::GenericDetour::new(exec, exec_hook as ExecFn) }) else {
        return table;
    };
    let cell = EXEC.get_or_init(|| Detour(detour));
    if let Err(error) = unsafe { cell.0.enable() } {
        eprintln!("[pawnreplay] cannot hook amx_Exec: {error}");
    }
    table
}

fn error_code(error: &AmxError) -> i32 {
    use AmxError::*;
    match error {
        Exit => 1,
        Assert => 2,
        StackError => 3,
        Bounds => 4,
        MemoryAccess => 5,
        InvalidInstruction => 6,
        StackLow => 7,
        HeapLow => 8,
        Callback => 9,
        Native => 10,
        Divide => 11,
        Sleep => 12,
        InvalidState => 13,
        Memory => 16,
        Format => 17,
        Version => 18,
        NotFound => 19,
        Index => 20,
        Debug => 21,
        Init => 22,
        UserData => 23,
        InitJit => 24,
        Params => 25,
        Domain => 26,
        General => 27,
        Overlay => 28,
        Unknown => 0,
    }
}

/// Turns the pushed cells into typed values for the trace.
fn read_args(amx: *mut AMX, name: &str, cells: &[i32]) -> Vec<Arg> {
    let kinds = sig::kinds(name);
    cells
        .iter()
        .enumerate()
        .map(|(i, &cell)| match kinds.and_then(|k| k.get(i)) {
            Some(sig::Kind::S) => match unsafe { vm::string(amx, cell, 4096) } {
                Some(text) => Arg::S { v: text },
                None => Arg::I { v: cell },
            },
            Some(sig::Kind::F) => Arg::F {
                v: f32::from_bits(cell as u32),
            },
            Some(sig::Kind::I) => Arg::I { v: cell },
            None if unsafe { vm::looks_like_string(amx, cell) } => Arg::S {
                v: unsafe { vm::string(amx, cell, 4096) }.unwrap_or_default(),
            },
            None => Arg::I { v: cell },
        })
        .collect()
}

extern "C" fn exec_hook(amx: *mut AMX, retval: *mut i32, index: i32) -> i32 {
    if state::mode() != Mode::Off {
        ensure_hooked(amx);
    }
    match state::mode() {
        Mode::Replay => {
            if state::take_first_callback() {
                // Hold the server still: consume the call and return a neutral value. The
                // recorded sequence runs from the next tick, outside any amx_Exec frame.
                unsafe { vm::consume_args(amx) };
                if !retval.is_null() {
                    unsafe { *retval = 0 };
                }
                return 0;
            }
            EXEC.get().unwrap().0.call(amx, retval, index)
        }
        Mode::Record => {
            let top = state::enter_exec();
            if !top {
                let result = EXEC.get().unwrap().0.call(amx, retval, index);
                state::leave_exec();
                return result;
            }
            let cells = unsafe { vm::args(amx) };
            let name = if index == -1 {
                "main".to_owned()
            } else if index == -2 {
                "cont".to_owned()
            } else {
                unsafe { vm::public_name(amx, index) }.unwrap_or_default()
            };
            let args = read_args(amx, &name, &cells);
            state::record_event(amx, index, &args);
            let result = EXEC.get().unwrap().0.call(amx, retval, index);
            let out = if retval.is_null() {
                0
            } else {
                unsafe { *retval }
            };
            state::record_end(result, out);
            state::leave_exec();
            result
        }
        Mode::Off => EXEC.get().unwrap().0.call(amx, retval, index),
    }
}

/// Repeats the recorded callbacks against the live script.
fn replay(amx: *mut AMX) {
    state::mark_done();
    let wrapped = Amx::new(amx, state::fn_table());
    let groups = state::groups();
    for (i, group) in groups.iter().enumerate() {
        let index = match group.name.as_str() {
            "main" => AmxExecIdx::Main,
            "cont" => AmxExecIdx::Continue,
            name => match wrapped.find_public(name) {
                Ok(index) => index,
                Err(_) => finish(
                    1,
                    &format!("recorded callback {name} does not exist in this script"),
                ),
            },
        };
        state::begin_group(i);
        let result = exec_with_args(&wrapped, index, &group.args);
        let (divergence, unconsumed) = state::end_group();
        match result {
            Err(error) => {
                let code = error_code(&error);
                let more = i + 1 < groups.len();
                match group.end_error {
                    Some(expected) if expected == code => {
                        // "Invalid index" on main is the server probing a script without one;
                        // it carries on, so the replay does too.
                        if code == 20 && more {
                            continue;
                        }
                        finish(
                            0,
                            &format!(
                                "reproduced {} (event #{i}): AMX error {code} ({error})",
                                group.name
                            ),
                        );
                    }
                    Some(expected) => finish(
                        1,
                        &format!(
                            "different outcome in {} (event #{i}): AMX error {code} ({error}), recorded was {expected}",
                            group.name
                        ),
                    ),
                    None => finish(
                        0,
                        &format!(
                            "reproduced {} (event #{i}): AMX error {code} ({error})",
                            group.name
                        ),
                    ),
                }
            }
            Ok(value) => {
                if let Some(expected) = group.end_error {
                    if expected == 20 && group.name == "main" {
                        continue;
                    }
                    if expected != 0 {
                        finish(
                            1,
                            &format!(
                                "not reproduced: {} recorded AMX error {expected} but returned {value}",
                                group.name
                            ),
                        );
                    }
                }
                if let Some(d) = divergence {
                    finish(1, &format!("diverged in {}: {d}", group.name));
                }
                if let Some(u) = unconsumed {
                    finish(1, &format!("diverged in {}: {u}", group.name));
                }
            }
        }
    }
    // An error that was not hit above now means the trace received it without this
    // build seeing it: report it rather than calling the replay clean.
    let missed = groups.iter().find(|g| {
        g.end_error.is_some_and(|e| e != 0) && !(g.end_error == Some(20) && g.name == "main")
    });
    if let Some(group) = missed {
        finish(
            1,
            &format!("recorded error in {} never happened", group.name),
        );
    }
    finish(
        0,
        &format!("matched: replayed {} callbacks, no error", groups.len()),
    );
}

fn exec_with_args(amx: &Amx, index: AmxExecIdx, args: &[Arg]) -> samp_sdk::error::AmxResult<i32> {
    let allocator = amx.allocator();
    for arg in args.iter().rev() {
        match arg {
            Arg::I { v } => amx.push(*v)?,
            Arg::F { v } => amx.push(v.to_bits() as i32)?,
            Arg::S { v } => {
                let text = allocator.allot_string(v)?;
                amx.push(text)?;
            }
        }
    }
    amx.exec(index)
}

fn finish(code: i32, message: &str) -> ! {
    println!("[pawnreplay] {message}");
    let _ = std::io::stdout().flush();
    std::process::exit(code)
}

fn params_params(params: *mut i32) -> Vec<i32> {
    unsafe {
        if params.is_null() {
            return Vec::new();
        }
        let bytes = std::ptr::read_unaligned(params);
        if bytes <= 0 {
            return Vec::new();
        }
        (1..=bytes / 4)
            .map(|i| std::ptr::read_unaligned(params.add(i as usize)))
            .collect()
    }
}

fn originals_for(amx: *mut AMX) -> Option<(Option<AmxNative>, Option<AmxNative>)> {
    originals()
        .lock()
        .unwrap()
        .iter()
        .find(|entry| entry.amx == amx as usize)
        .map(|entry| (entry.random, entry.tick))
}

extern "C" fn hook_random(amx: *mut AMX, params: *mut i32) -> i32 {
    let args = params_params(params);
    let Some((Some(random), _)) = originals_for(amx) else {
        return 0;
    };
    state::native_call("random", args, || random(amx, params))
}

extern "C" fn hook_tick(amx: *mut AMX, params: *mut i32) -> i32 {
    let Some((_, Some(tick))) = originals_for(amx) else {
        return 0;
    };
    state::native_call("GetTickCount", Vec::new(), || tick(amx, params))
}

/// The script's natives are registered by open.mp after the load event, so the hook
/// goes in right before the first call. An entry that still holds an index (not an
/// address) means registration has not happened yet; try again next time.
fn ensure_hooked(amx: *mut AMX) {
    let key = amx as usize;
    let random_hook: AmxNative = hook_random;
    let tick_hook: AmxNative = hook_tick;
    let mut list = originals().lock().unwrap();
    if let Some(entry) = list.iter_mut().find(|entry| entry.amx == key) {
        if entry.random.is_none() {
            entry.random = unsafe { patch_one(amx, "random", random_hook as usize as i32) };
        }
        if entry.tick.is_none() {
            entry.tick = unsafe { patch_one(amx, "GetTickCount", tick_hook as usize as i32) };
        }
        return;
    }
    let random = unsafe { patch_one(amx, "random", random_hook as usize as i32) };
    let tick = unsafe { patch_one(amx, "GetTickCount", tick_hook as usize as i32) };
    if random.is_some() || tick.is_some() {
        list.push(Hooked {
            amx: key,
            random,
            tick,
        });
    }
}

/// Replaces one native table entry if the script uses it and the server has already
/// filled in its address. Returns the original function.
unsafe fn patch_one(amx: *mut AMX, name: &str, replacement: i32) -> Option<AmxNative> {
    let (_, address) = unsafe { vm::native_entry(amx, name) }?;
    if address < 0x10000 {
        return None;
    }
    unsafe { vm::patch_native(amx, name, replacement) }?;
    Some(unsafe { std::mem::transmute::<usize, AmxNative>(address as usize) })
}

#[derive(Default)]
struct Replay;

impl SampPlugin for Replay {
    fn on_load(&mut self) {
        samp::plugin::enable_tick();
        state::init_from_env();
    }
    fn on_omp_ready(&mut self) {
        state::set_fn_table(install_detour());
    }
    fn on_amx_load(&mut self, amx: &Amx) {
        state::set_fn_table(install_detour());
        if let Some(ptr) = amx.amx() {
            state::set_amx(ptr.as_ptr());
        }
    }
    fn on_tick(&mut self, _ctx: TickContext) {
        if state::replay_pending() {
            let amx = state::amx();
            if !amx.is_null() {
                replay(amx);
            }
        }
    }
}

initialize_plugin!(type: Replay);
