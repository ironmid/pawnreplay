//! Process-wide recording and replay state.

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use samp_sdk::raw::types::AMX;

use pawnreplay_core::trace::{self, Arg, Group, Line, Writer};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Off,
    Record,
    Replay,
}

pub struct State {
    pub mode: Mode,
    pub writer: Option<Writer>,
    pub groups: Vec<Group>,
    /// Nested `amx_Exec` count. Greater than zero means a native call sits inside a
    /// callback, so it belongs in the trace.
    pub depth: i32,
    /// In replay mode the server's first callback is skipped; the tick then replays.
    pub started: bool,
    pub replay_active: bool,
    pub group: usize,
    pub native_cursor: usize,
    pub fn_table: usize,
    pub amx: usize,
    pub divergence: Option<String>,
}

impl State {
    fn new() -> Self {
        Self {
            mode: Mode::Off,
            writer: None,
            groups: Vec::new(),
            depth: 0,
            started: false,
            replay_active: false,
            group: 0,
            native_cursor: 0,
            fn_table: 0,
            amx: 0,
            divergence: None,
        }
    }
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();

pub fn state() -> &'static Mutex<State> {
    STATE.get_or_init(|| Mutex::new(State::new()))
}

pub fn init_from_env() {
    let mode = std::env::var("PAWNREPLAY_MODE").unwrap_or_default();
    let path = std::env::var("PAWNREPLAY_TRACE").unwrap_or_default();
    if path.is_empty() || (mode != "record" && mode != "replay") {
        return;
    }
    let path = PathBuf::from(path);
    let mut st = state().lock().unwrap();
    match mode.as_str() {
        "record" => match Writer::create(&path) {
            Ok(writer) => {
                st.writer = Some(writer);
                st.mode = Mode::Record;
                eprintln!("[pawnreplay] recording to {}", path.display());
            }
            Err(error) => {
                eprintln!("[pawnreplay] cannot create {}: {error}", path.display());
                std::process::exit(2);
            }
        },
        "replay" => match trace::read(&path) {
            Ok(groups) => {
                eprintln!(
                    "[pawnreplay] loaded {} callbacks from {}",
                    groups.len(),
                    path.display()
                );
                st.groups = groups;
                st.mode = Mode::Replay;
            }
            Err(error) => {
                eprintln!("[pawnreplay] cannot read {}: {error}", path.display());
                std::process::exit(2);
            }
        },
        _ => {}
    }
}

pub fn mode() -> Mode {
    state().lock().unwrap().mode
}

/// True for the outermost `amx_Exec` only.
pub fn enter_exec() -> bool {
    let mut st = state().lock().unwrap();
    let top = st.depth == 0;
    st.depth += 1;
    top
}

pub fn leave_exec() {
    let mut st = state().lock().unwrap();
    st.depth = (st.depth - 1).max(0);
}

/// Native hooks use the depth only for recording; replay needs no AMX call boundary.
pub fn inside_callback() -> bool {
    state().lock().unwrap().depth > 0
}

pub fn record_event(amx: *mut AMX, index: i32, types: &[Arg]) {
    let name = if index == -1 {
        "main".to_owned()
    } else if index == -2 {
        "cont".to_owned()
    } else {
        unsafe { crate::vm::public_name(amx, index) }.unwrap_or_else(|| format!("public#{index}"))
    };
    let mut st = state().lock().unwrap();
    if let Some(writer) = st.writer.as_mut() {
        let line = Line::Event {
            n: name,
            a: types.to_vec(),
        };
        if let Err(error) = writer.write(&line) {
            eprintln!("[pawnreplay] write failed: {error}");
        } else {
            writer.count += 1;
        }
    }
}

pub fn record_end(error: i32, result: i32) {
    let mut st = state().lock().unwrap();
    if let Some(writer) = st.writer.as_mut()
        && let Err(e) = writer.write(&Line::End {
            e: error,
            r: result,
        })
    {
        eprintln!("[pawnreplay] write failed: {e}");
    }
}

/// Called by the native hooks. Outside a recorded callback it does nothing.
pub fn native_call(name: &str, args: Vec<i32>, original: impl FnOnce() -> i32) -> i32 {
    match mode() {
        Mode::Record => {
            let record = inside_callback();
            let result = original();
            if record {
                let mut st = state().lock().unwrap();
                if let Some(writer) = st.writer.as_mut() {
                    let line = Line::Native {
                        n: name.to_owned(),
                        a: args,
                        r: result,
                    };
                    if let Err(e) = writer.write(&line) {
                        eprintln!("[pawnreplay] write failed: {e}");
                    }
                }
            }
            result
        }
        Mode::Replay => {
            let mut st = state().lock().unwrap();
            if !st.replay_active {
                drop(st);
                return original();
            }
            let group_index = st.group;
            let cursor = st.native_cursor;
            let call = st
                .groups
                .get(group_index)
                .and_then(|g| g.natives.get(cursor))
                .cloned();
            match call {
                Some(call) => {
                    if call.name != name || call.args != args {
                        st.divergence = Some(format!(
                            "{} called with {args:?}, recorded {}({:?})",
                            name, call.name, call.args
                        ));
                    }
                    st.native_cursor += 1;
                    drop(st);
                    call.ret
                }
                None => {
                    st.divergence = Some(format!("native {name} called after the recorded ones"));
                    drop(st);
                    original()
                }
            }
        }
        Mode::Off => original(),
    }
}

pub fn set_fn_table(table: usize) {
    state().lock().unwrap().fn_table = table;
}

pub fn fn_table() -> usize {
    state().lock().unwrap().fn_table
}

pub fn set_amx(amx: *mut AMX) {
    state().lock().unwrap().amx = amx as usize;
}

pub fn amx() -> *mut AMX {
    state().lock().unwrap().amx as *mut AMX
}

/// For the detour: whether this is the server's first callback in replay mode.
pub fn take_first_callback() -> bool {
    let mut st = state().lock().unwrap();
    if st.mode == Mode::Replay && !st.started {
        st.started = true;
        true
    } else {
        false
    }
}

pub fn replay_pending() -> bool {
    let st = state().lock().unwrap();
    st.mode == Mode::Replay
        && st.started
        && !st.replay_active
        && !st.groups.is_empty()
        && st.amx != 0
}

pub fn begin_group(index: usize) {
    let mut st = state().lock().unwrap();
    st.replay_active = true;
    st.group = index;
    st.native_cursor = 0;
}

pub fn end_group() -> (Option<String>, Option<String>) {
    let mut st = state().lock().unwrap();
    st.replay_active = false;
    let divergence = st.divergence.take();
    let unconsumed = st
        .groups
        .get(st.group)
        .and_then(|g| g.natives.get(st.native_cursor))
        .map(|n| format!("native {} was recorded but never called", n.name));
    (divergence, unconsumed)
}

pub fn groups() -> Vec<Group> {
    state().lock().unwrap().groups.clone()
}

pub fn mark_done() {
    let mut st = state().lock().unwrap();
    st.amx = 0;
}
