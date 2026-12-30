//! The trace file: JSON Lines, one entry per line, events and the native results inside them.
//!
//! ```text
//! {"v":1}
//! {"t":"event","n":"OnPlayerCommandText","a":[{"t":"i","v":0},{"t":"s","v":"/pos"}]}
//! {"t":"native","n":"random","a":[100],"r":42}
//! {"t":"end","e":0,"r":1}
//! ```

use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};

pub const VERSION: u32 = 1;

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
pub struct Header {
    pub v: u32,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "t", rename_all = "lowercase")]
pub enum Arg {
    I { v: i32 },
    F { v: f32 },
    S { v: String },
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "t", rename_all = "lowercase")]
pub enum Line {
    Event { n: String, a: Vec<Arg> },
    Native { n: String, a: Vec<i32>, r: i32 },
    End { e: i32, r: i32 },
}

#[derive(Debug, Clone)]
pub struct NativeCall {
    pub name: String,
    pub args: Vec<i32>,
    pub ret: i32,
}

#[derive(Debug, Clone)]
pub struct Group {
    pub name: String,
    pub args: Vec<Arg>,
    pub natives: Vec<NativeCall>,
    /// AMX error code the call ended with, if recording got that far.
    pub end_error: Option<i32>,
}

pub struct Writer {
    out: BufWriter<File>,
    pub count: usize,
}

impl Writer {
    pub fn create(path: &Path) -> io::Result<Self> {
        let file = File::create(path)?;
        let mut out = BufWriter::new(file);
        serde_json::to_writer(&mut out, &Header { v: VERSION })?;
        out.write_all(b"\n")?;
        out.flush()?;
        Ok(Self { out, count: 0 })
    }

    pub fn write(&mut self, line: &Line) -> io::Result<()> {
        serde_json::to_writer(&mut self.out, line)?;
        self.out.write_all(b"\n")?;
        self.out.flush()
    }
}

/// Reads a trace, grouping each callback with the native results produced while it ran.
pub fn read(path: &Path) -> Result<Vec<Group>, String> {
    let file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut lines = BufReader::new(file).lines();
    let header: Header = match lines.next() {
        Some(Ok(first)) => serde_json::from_str(&first).map_err(|e| format!("bad header: {e}"))?,
        Some(Err(e)) => return Err(format!("cannot read trace: {e}")),
        None => return Err("empty trace".into()),
    };
    if header.v != VERSION {
        return Err(format!("trace version {} is not supported", header.v));
    }
    let mut groups: Vec<Group> = Vec::new();
    for (number, line) in lines.enumerate() {
        let line = line.map_err(|e| format!("line {}: {e}", number + 2))?;
        if line.trim().is_empty() {
            continue;
        }
        let parsed: Line =
            serde_json::from_str(&line).map_err(|e| format!("line {}: {e}", number + 2))?;
        match parsed {
            Line::Event { n, a } => groups.push(Group {
                name: n,
                args: a,
                natives: Vec::new(),
                end_error: None,
            }),
            Line::Native { n, a, r } => {
                let group = groups
                    .last_mut()
                    .ok_or_else(|| format!("line {}: native outside any callback", number + 2))?;
                group.natives.push(NativeCall {
                    name: n,
                    args: a,
                    ret: r,
                });
            }
            Line::End { e, .. } => {
                let group = groups
                    .last_mut()
                    .ok_or_else(|| format!("line {}: end outside any callback", number + 2))?;
                group.end_error = Some(e);
            }
        }
    }
    Ok(groups)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_events_with_natives_and_results() {
        let dir = std::env::temp_dir().join(format!("pawnreplay-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("roundtrip.jsonl");
        let mut writer = Writer::create(&path).unwrap();
        writer
            .write(&Line::Event {
                n: "OnPlayerCommandText".to_owned(),
                a: vec![
                    Arg::I { v: 4 },
                    Arg::S {
                        v: "/pos".to_owned(),
                    },
                ],
            })
            .unwrap();
        writer
            .write(&Line::Native {
                n: "random".to_owned(),
                a: vec![100],
                r: 42,
            })
            .unwrap();
        writer.write(&Line::End { e: 0, r: 1 }).unwrap();
        drop(writer);

        let groups = read(&path).unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].name, "OnPlayerCommandText");
        assert_eq!(
            groups[0].args[1],
            Arg::S {
                v: "/pos".to_owned()
            }
        );
        assert_eq!(groups[0].natives[0].name, "random");
        assert_eq!(groups[0].natives[0].ret, 42);
        assert_eq!(groups[0].end_error, Some(0));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn keeps_float_bits_intact() {
        let dir = std::env::temp_dir().join(format!("pawnreplay-float-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("float.jsonl");
        let mut writer = Writer::create(&path).unwrap();
        writer
            .write(&Line::Event {
                n: "OnTick".to_owned(),
                a: vec![Arg::F { v: -12.25 }],
            })
            .unwrap();
        writer.write(&Line::End { e: 11, r: 0 }).unwrap();
        drop(writer);

        let groups = read(&path).unwrap();
        assert_eq!(groups[0].args, vec![Arg::F { v: -12.25 }]);
        assert_eq!(groups[0].end_error, Some(11));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn rejects_unknown_version() {
        let dir = std::env::temp_dir().join(format!("pawnreplay-version-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("v2.jsonl");
        std::fs::write(&path, "{\"v\":2}\n").unwrap();
        let error = read(&path).unwrap_err();
        assert!(error.contains("version"), "{error}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn rejects_native_outside_callback() {
        let dir = std::env::temp_dir().join(format!("pawnreplay-orphan-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("orphan.jsonl");
        std::fs::write(
            &path,
            "{\"v\":1}\n{\"t\":\"native\",\"n\":\"random\",\"a\":[1],\"r\":0}\n",
        )
        .unwrap();
        let error = read(&path).unwrap_err();
        assert!(error.contains("outside"), "{error}");
        std::fs::remove_dir_all(&dir).ok();
    }
}
