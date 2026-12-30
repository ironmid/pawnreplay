//! Shared by the open.mp component and the command line tool.

pub mod status;
pub mod trace;

/// How the command line tool tells the component what to do.
pub const ENV_MODE: &str = "PAWNREPLAY_MODE";
pub const ENV_TRACE: &str = "PAWNREPLAY_TRACE";
pub const ENV_STATUS: &str = "PAWNREPLAY_STATUS";
pub const MODE_RECORD: &str = "record";
pub const MODE_REPLAY: &str = "replay";

pub const EXIT_MATCHED: u8 = 0;
pub const EXIT_DIVERGED: u8 = 1;
pub const EXIT_SETUP: u8 = 2;

/// `amx_Exec` was asked for a public or `main` the script does not have.
pub const AMX_ERR_INDEX: i32 = 20;
/// The script called `sleep`; it will be continued later.
pub const AMX_ERR_SLEEP: i32 = 12;

pub fn is_script_error(code: i32) -> bool {
    !matches!(code, 0 | AMX_ERR_INDEX | AMX_ERR_SLEEP)
}

pub fn describe_error(code: i32) -> String {
    let text = match code {
        0 => return "no error".into(),
        1 => "forced exit",
        2 => "assertion failed",
        3 => "stack/heap collision",
        4 => "index out of bounds",
        5 => "invalid memory access",
        6 => "invalid instruction",
        7 => "stack underflow",
        8 => "heap underflow",
        9 => "no callback, or invalid callback",
        10 => "native function failed",
        11 => "divide by zero",
        AMX_ERR_SLEEP => "sleep",
        AMX_ERR_INDEX => "no such public function",
        _ => return format!("AMX error {code}"),
    };
    format!("AMX error {code} ({text})")
}
