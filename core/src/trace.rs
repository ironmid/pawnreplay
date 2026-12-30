//! The trace file: JSON Lines.
//!
//! ```text
//! {"v":2}
//! {"t":"load","s":0,"f":"9a3c...","h":620}
//! {"t":"call","s":0,"n":"OnPlayerText","a":[3,620],"h":[104,105,0]}
//! {"t":"native","n":"random","a":[100],"r":42}
//! {"t":"end","e":0,"r":1}
//! {"t":"unload","s":0}
//! ```
//!
//! Arguments are raw cells. The server passes strings and arrays by copying them to the script's
//! heap, so the heap is stored next to them and nothing has to guess which cell is an address.

use std::collections::HashSet;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};

pub const VERSION: u32 = 2;

#[derive(Serialize, Deserialize)]
struct Header {
    v: u32,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "t", rename_all = "lowercase")]
pub enum Line {
    /// A script appeared: its number in this trace, fingerprint and heap start.
    Load {
        s: usize,
        f: String,
        h: i32,
    },
    Unload {
        s: usize,
    },
    /// The server called a public function of script `s`.
    Call {
        s: usize,
        n: String,
        a: Vec<i32>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        h: Vec<i32>,
    },
    Native {
        n: String,
        a: Vec<i32>,
        r: i32,
    },
    /// AMX error and return value. `r` is missing after an error or if nobody asked for it.
    End {
        e: i32,
        r: Option<i32>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Script {
    pub fingerprint: String,
    pub heap_start: i32,
    /// Which one this is among loaded scripts with the same fingerprint.
    pub nth: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NativeCall {
    pub name: String,
    pub args: Vec<i32>,
    pub result: i32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct End {
    pub error: i32,
    pub result: Option<i32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    /// Index into `Trace::scripts`.
    pub script: usize,
    pub name: String,
    pub args: Vec<i32>,
    pub heap: Vec<i32>,
    pub natives: Vec<NativeCall>,
    /// Missing if the server died or hung inside this callback.
    pub end: Option<End>,
}

#[derive(Debug, Default)]
pub struct Trace {
    pub scripts: Vec<Script>,
    pub calls: Vec<Call>,
}

pub struct Writer(File);

impl Writer {
    pub fn create(path: &Path) -> io::Result<Self> {
        let mut writer = Self(File::create_new(path)?);
        writer.line(&Header { v: VERSION })?;
        Ok(writer)
    }

    pub fn write(&mut self, line: &Line) -> io::Result<()> {
        self.line(line)
    }

    /// One write per line and no buffering: the line has to survive the crash that follows it.
    fn line(&mut self, value: &impl Serialize) -> io::Result<()> {
        let mut text = serde_json::to_vec(value)?;
        text.push(b'\n');
        self.0.write_all(&text)
    }
}

pub fn read(path: &Path) -> Result<Trace, String> {
    let file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    parse(BufReader::new(file)).map_err(|e| format!("{}: {e}", path.display()))
}

fn parse(input: impl BufRead) -> Result<Trace, String> {
    let mut trace = Trace::default();
    let mut unloaded = HashSet::new();
    // Scripts that were loaded again later, by a `gmx` for example.
    let mut replaced = HashSet::new();

    let mut lines = input.lines();
    let first = lines
        .next()
        .ok_or("empty file")?
        .map_err(|e| e.to_string())?;
    let Header { v } = serde_json::from_str(&first).map_err(|_| "not a PawnReplay trace")?;
    if v != VERSION {
        return Err(format!("trace version {v}, this build reads {VERSION}"));
    }

    for (i, line) in lines.enumerate() {
        let fail = |message: &dyn std::fmt::Display| format!("line {}: {message}", i + 2);
        let line = line.map_err(|e| fail(&e))?;
        match serde_json::from_str(&line).map_err(|e| fail(&e))? {
            Line::Load { s, f, h } => {
                if s != trace.scripts.len() {
                    return Err(fail(&"script numbers are out of order"));
                }
                let old = (0..s).find(|old| {
                    unloaded.contains(old)
                        && !replaced.contains(old)
                        && trace.scripts[*old].fingerprint == f
                });
                replaced.extend(old);
                let nth = (0..s)
                    .filter(|o| !replaced.contains(o) && trace.scripts[*o].fingerprint == f)
                    .count();
                trace.scripts.push(Script {
                    fingerprint: f,
                    heap_start: h,
                    nth,
                });
            }
            Line::Unload { s } => {
                unloaded.insert(s);
            }
            Line::Call { s, n, a, h } => {
                if s >= trace.scripts.len() {
                    return Err(fail(&"call into a script that was never loaded"));
                }
                trace.calls.push(Call {
                    script: s,
                    name: n,
                    args: a,
                    heap: h,
                    natives: Vec::new(),
                    end: None,
                });
            }
            Line::Native { n, a, r } => {
                let call = open_call(&mut trace).ok_or_else(|| fail(&"native outside a call"))?;
                call.natives.push(NativeCall {
                    name: n,
                    args: a,
                    result: r,
                });
            }
            Line::End { e, r } => {
                let call = open_call(&mut trace).ok_or_else(|| fail(&"end outside a call"))?;
                call.end = Some(End {
                    error: e,
                    result: r,
                });
            }
        }
    }
    // A reloaded script starts from scratch, so what its earlier life did no longer matters.
    trace.calls.retain(|call| !replaced.contains(&call.script));
    Ok(trace)
}

fn open_call(trace: &mut Trace) -> Option<&mut Call> {
    trace.calls.last_mut().filter(|call| call.end.is_none())
}

/// Overwrites the password of an RCON login, which the server passes in clear text.
pub fn hide_rcon_password(name: &str, args: &[i32], heap: &mut [i32], heap_start: i32) {
    if name == "OnRconLoginAttempt"
        && let Some(offset) = args.get(1).and_then(|a| heap_offset(*a, heap, heap_start))
    {
        for cell in heap[offset..].iter_mut().take_while(|c| **c != 0) {
            *cell = '*' as i32;
        }
    }
}

/// Where in the recorded heap an argument points, if it points there at all.
fn heap_offset(arg: i32, heap: &[i32], heap_start: i32) -> Option<usize> {
    let bytes = usize::try_from(arg.checked_sub(heap_start)?).ok()?;
    (bytes % 4 == 0 && bytes / 4 < heap.len()).then_some(bytes / 4)
}

/// `OnPlayerText(3, "hi")`, for people. Floats show as the integer with the same bits.
pub fn describe_call(call: &Call, script: &Script) -> String {
    let args: Vec<String> = call
        .args
        .iter()
        .map(
            |arg| match heap_offset(*arg, &call.heap, script.heap_start) {
                Some(offset) => {
                    let text: Vec<u8> = call.heap[offset..]
                        .iter()
                        .take_while(|c| **c != 0)
                        .map(|c| *c as u8)
                        .collect();
                    format!("{:?}", String::from_utf8_lossy(&text))
                }
                None => arg.to_string(),
            },
        )
        .collect();
    format!("{}({})", call.name, args.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_lines(lines: &[&str]) -> Result<Trace, String> {
        parse(format!("{{\"v\":2}}\n{}\n", lines.join("\n")).as_bytes())
    }

    const LOAD: &str = r#"{"t":"load","s":0,"f":"a","h":100}"#;

    #[test]
    fn written_lines_read_back_and_an_existing_trace_is_never_overwritten() {
        let path = std::env::temp_dir().join(format!("pawnreplay-{}.jsonl", std::process::id()));
        let mut writer = Writer::create(&path).unwrap();
        for line in [
            Line::Load {
                s: 0,
                f: "a".into(),
                h: 100,
            },
            Line::Call {
                s: 0,
                n: "X".into(),
                a: vec![i32::MIN, 100],
                h: vec![-1, 0],
            },
            Line::Native {
                n: "random".into(),
                a: vec![5],
                r: 4,
            },
            Line::End { e: 11, r: None },
        ] {
            writer.write(&line).unwrap();
        }
        let second = Writer::create(&path).map(drop).unwrap_err();
        let trace = read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();

        assert_eq!(second.kind(), io::ErrorKind::AlreadyExists);
        let call = &trace.calls[0];
        assert_eq!(
            (&call.args[..], &call.heap[..]),
            (&[i32::MIN, 100][..], &[-1, 0][..])
        );
        assert_eq!(call.natives[0].result, 4);
        assert_eq!(
            call.end,
            Some(End {
                error: 11,
                result: None
            })
        );
    }

    #[test]
    fn a_call_without_end_stays_unfinished() {
        let trace = parse_lines(&[LOAD, r#"{"t":"call","s":0,"n":"X","a":[]}"#]).unwrap();
        assert_eq!(trace.calls[0].end, None);
    }

    #[test]
    fn only_the_last_life_of_a_reloaded_script_counts() {
        let trace = parse_lines(&[
            LOAD,
            r#"{"t":"load","s":1,"f":"side","h":100}"#,
            r#"{"t":"call","s":0,"n":"Old","a":[]}"#,
            r#"{"t":"end","e":0,"r":1}"#,
            r#"{"t":"call","s":1,"n":"Side","a":[]}"#,
            r#"{"t":"end","e":0,"r":1}"#,
            r#"{"t":"unload","s":0}"#,
            r#"{"t":"load","s":2,"f":"a","h":100}"#,
            r#"{"t":"call","s":2,"n":"New","a":[]}"#,
            r#"{"t":"end","e":0,"r":1}"#,
            // Shutdown unloads everything; that must not drop anything.
            r#"{"t":"unload","s":2}"#,
            r#"{"t":"unload","s":1}"#,
        ])
        .unwrap();
        let names: Vec<_> = trace.calls.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["Side", "New"]);
        assert_eq!(trace.scripts[2].nth, 0);
    }

    #[test]
    fn the_same_script_loaded_twice_is_told_apart() {
        let trace = parse_lines(&[LOAD, r#"{"t":"load","s":1,"f":"a","h":100}"#]).unwrap();
        assert_eq!((trace.scripts[0].nth, trace.scripts[1].nth), (0, 1));
    }

    #[test]
    fn broken_traces_are_refused() {
        assert!(parse(&b""[..]).is_err());
        assert!(
            parse(&b"{\"v\":1}\n"[..])
                .unwrap_err()
                .contains("version 1")
        );
        let native = r#"{"t":"native","n":"random","a":[1],"r":0}"#;
        assert!(parse_lines(&[LOAD, native]).is_err());
        assert!(parse_lines(&[r#"{"t":"call","s":0,"n":"X","a":[]}"#]).is_err());
    }

    #[test]
    fn rcon_passwords_are_hidden_and_strings_are_shown() {
        // "ip", "pw", success
        let args = vec![100, 112, 1];
        let mut heap: Vec<i32> = b"ip\0pw\0".iter().map(|b| i32::from(*b)).collect();
        hide_rcon_password("OnPlayerText", &args, &mut heap, 100);
        assert_eq!(heap[3], i32::from(b'p'));
        hide_rcon_password("OnRconLoginAttempt", &args, &mut heap, 100);
        let call = Call {
            script: 0,
            name: "OnRconLoginAttempt".into(),
            args,
            heap,
            natives: Vec::new(),
            end: None,
        };
        let script = Script {
            fingerprint: String::new(),
            heap_start: 100,
            nth: 0,
        };
        assert_eq!(
            describe_call(&call, &script),
            r#"OnRconLoginAttempt("ip", "**", 1)"#
        );
    }
}
