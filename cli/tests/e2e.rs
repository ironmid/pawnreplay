//! Records and replays on a real open.mp server.
//!
//!     cargo build --release --manifest-path plugin/Cargo.toml --target i686-pc-windows-msvc
//!     $env:PAWNREPLAY_OMP = "C:\path\to\Server"   # unpacked open.mp-win-x86.zip
//!     cargo test --test e2e -- --ignored

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::{Duration, Instant};

const PLUGIN: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../plugin/target/i686-pc-windows-msvc/release/pawnreplay.dll"
);

static PORT: AtomicU16 = AtomicU16::new(17_770);

/// A throwaway server folder.
struct Omp(PathBuf);

impl Omp {
    fn new(name: &str, gamemode: &str) -> Self {
        let source = PathBuf::from(std::env::var_os("PAWNREPLAY_OMP").expect("set PAWNREPLAY_OMP"));
        let dir = std::env::temp_dir().join(format!("pawnreplay-{}-{name}", std::process::id()));
        for folder in ["components", "gamemodes", "filterscripts"] {
            fs::create_dir_all(dir.join(folder)).unwrap();
        }
        fs::copy(source.join("omp-server.exe"), dir.join("omp-server.exe")).unwrap();
        for entry in fs::read_dir(source.join("components")).unwrap() {
            let entry = entry.unwrap();
            if entry.path().extension().is_some_and(|e| e == "dll") {
                fs::copy(entry.path(), dir.join("components").join(entry.file_name())).unwrap();
            }
        }
        fs::copy(PLUGIN, dir.join(r"components\pawnreplay.dll")).expect("build the plugin first");
        let omp = Self(dir);
        omp.configure(&[]);
        omp.compile("gamemodes/test", gamemode);
        omp
    }

    fn configure(&self, side_scripts: &[&str]) {
        let config = serde_json::json!({
            "announce": false,
            "enable_query": false,
            "network": { "bind": "127.0.0.1", "port": PORT.fetch_add(1, Ordering::Relaxed) },
            "pawn": { "main_scripts": ["test 1"], "side_scripts": side_scripts },
            "rcon": { "password": "changed-for-tests" },
        });
        fs::write(self.0.join("config.json"), config.to_string()).unwrap();
    }

    fn compile(&self, name: &str, body: &str) {
        let qawno = Path::new(&std::env::var_os("PAWNREPLAY_OMP").unwrap()).join("qawno");
        let source = self.0.join(format!("{name}.pwn"));
        fs::write(&source, format!("#include <open.mp>\n{body}")).unwrap();
        let output = Command::new(qawno.join("pawncc.exe"))
            .arg(&source)
            .arg(format!("-i{}", qawno.join("include").display()))
            .arg(format!("-o{}", self.0.join(name).display()))
            .args(["-d3", "-;+", "-(+"])
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(self.0.join(format!("{name}.amx")).exists(), "{text}");
    }

    fn trace(&self) -> PathBuf {
        self.0.join("trace.jsonl")
    }

    fn command(&self, mode: &str, flags: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_pawnreplay"));
        command
            .arg(mode)
            .arg("--server")
            .arg(self.0.join("omp-server.exe"))
            .arg("--trace")
            .arg(self.trace())
            .args(flags);
        command
    }

    fn run(&self, mode: &str, flags: &[&str]) -> (i32, String) {
        let output = self.command(mode, flags).output().unwrap();
        let text = String::from_utf8_lossy(&[output.stdout, output.stderr].concat()).into_owned();
        println!("--- {mode}\n{text}");
        (output.status.code().unwrap(), text)
    }

    fn inspect(&self) -> (i32, String) {
        let output = Command::new(env!("CARGO_BIN_EXE_pawnreplay"))
            .arg("inspect")
            .arg(self.trace())
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        (output.status.code().unwrap(), text)
    }

    /// Records a script that ends the server itself, and returns the trace.
    fn record(&self) -> String {
        let (code, text) = self.run("record", &[]);
        assert_eq!(code, 0, "{text}");
        fs::read_to_string(self.trace()).unwrap()
    }

    fn edit_trace(&self, from: &str, to: &str) {
        let text = fs::read_to_string(self.trace()).unwrap();
        assert!(text.contains(from), "{from} not in\n{text}");
        fs::write(self.trace(), text.replacen(from, to, 1)).unwrap();
    }
}

impl Drop for Omp {
    fn drop(&mut self) {
        // The server's files stay locked for a moment after it exits.
        for _ in 0..20 {
            if fs::remove_dir_all(&self.0).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

const ARGUMENTS: &str = r#"
forward Mixed(const text[], id, Float:x, const list[], size);
forward Number(id);
forward Stop();
main() {}
public OnGameModeInit() {
    new list[3] = {-1, 0x7FC00000, 0};
    SetTimerEx("Mixed", 50, false, "sifai", "\xFE\xFD\x80 %s", 7, 1.25, list, sizeof list);
    // Each of these is also the address of something in the script's data.
    for (new i = 0; i < 400; i += 4) SetTimerEx("Number", 100, false, "i", i);
    SetTimer("Stop", 300, false);
    return 1;
}
public Mixed(const text[], id, Float:x, const list[], size) {
    printf("MIXED %d %d %d %d %.2f %x", text[0], text[1], text[2], id, x, list[1]);
    return text[0] + text[2] + id + list[0] + size + random(1000000) + GetTickCount();
}
public Number(id) return id + strlen("some text the numbers could point at");
public Stop() { SendRconCommand("exit"); return 1; }
"#;

#[test]
#[ignore = "needs an open.mp server"]
fn arguments_natives_and_results_come_back_exactly() {
    let omp = Omp::new("arguments", ARGUMENTS);
    let trace = omp.record();
    assert_eq!(trace.matches(r#""n":"OnGameModeInit""#).count(), 1);
    assert_eq!(trace.matches(r#""n":"Number""#).count(), 100);
    assert_eq!(trace.matches(r#""n":"random""#).count(), 1);
    let (code, text) = omp.run("replay", &[]);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("MIXED 254 253 128 7 1.25 7FC00000"), "{text}");
}

#[test]
#[ignore = "needs an open.mp server"]
fn any_difference_is_a_divergence() {
    let omp = Omp::new("difference", ARGUMENTS);
    let original = omp.record();
    let native = r#"{"t":"native","n":"random","a":[1000000]"#;
    for (from, to) in [
        // Another return value, native argument, missing native, error, and no end at all.
        (r#""e":0,"r":36}"#, r#""e":0,"r":37}"#),
        (native, r#"{"t":"native","n":"random","a":[5]"#),
        (
            native,
            "{\"t\":\"native\",\"n\":\"random\",\"a\":[1000000],\"r\":1}\n{\"t\":\"native\",\"n\":\"random\",\"a\":[1000000]",
        ),
        (r#""e":0,"r":36}"#, r#""e":11,"r":null}"#),
        ("{\"t\":\"end\",\"e\":0,\"r\":36}\n", ""),
    ] {
        fs::write(omp.trace(), &original).unwrap();
        omp.edit_trace(from, to);
        let (code, text) = omp.run("replay", &[]);
        assert_eq!(code, 1, "{from} -> {to}\n{text}");
    }
}

#[test]
#[ignore = "needs an open.mp server"]
fn script_errors_do_not_end_the_replay_early() {
    let omp = Omp::new(
        "errors",
        r#"
new zero;
forward Soft(); forward Boom(); forward Stop();
main() {}
public OnGameModeInit() {
    SetTimer("Soft", 50, false); SetTimer("Boom", 100, false); SetTimer("Stop", 200, false);
    return 1;
}
public Soft() { new a[2]; a[5 + zero] = 1; return a[0]; }
public Boom() { return random(10) / zero; }
public Stop() { SendRconCommand("exit"); return 1; }
"#,
    );
    omp.record();
    let (code, text) = omp.run("replay", &[]);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("reproduced in Soft") && text.contains("reproduced in Boom"));
    assert!(text.contains("2 script errors reproduced"));

    // The same error on another path is not the same bug.
    omp.edit_trace(r#""n":"random","a":[10]"#, r#""n":"random","a":[11]"#);
    assert_eq!(omp.run("replay", &[]).0, 1);
}

#[test]
#[ignore = "needs an open.mp server"]
fn a_server_crash_is_reproduced() {
    // Every level of CallLocalFunction uses native stack; the script's own must outlast it.
    let crash = |recurse: &str| {
        format!(
            r#"
#pragma dynamic 1000000
forward Crash();
main() {{}}
public OnGameModeInit() {{ SetTimer("Crash", 50, false); return 1; }}
public Crash() {{ {recurse} return 1; }}
"#
        )
    };
    let omp = Omp::new("crash", &crash(r#"CallLocalFunction("Crash", "");"#));
    let (code, text) = omp.run("record", &[]);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("stopped inside Crash"), "{text}");
    let (code, text) = omp.run("replay", &[]);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("reproduced: the server crashed"), "{text}");

    // A trace from another build of the script says nothing about this one.
    omp.compile("gamemodes/test", &crash(r#"print("fixed");"#));
    let (code, text) = omp.run("replay", &[]);
    assert_eq!(code, 2, "{text}");
}

#[test]
#[ignore = "needs an open.mp server"]
fn a_hang_is_reproduced() {
    let omp = Omp::new(
        "hang",
        r#"
new forever = 1;
forward Hang();
main() {}
public OnGameModeInit() { SetTimer("Hang", 50, false); return 1; }
public Hang() { while (forever) {} return 1; }
"#,
    );
    let mut recording = omp
        .command("record", &[])
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !fs::read_to_string(omp.trace()).is_ok_and(|t| t.contains("Hang")) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(50));
    }
    let pid = recording.id().to_string();
    let kill = Command::new("taskkill")
        .args(["/T", "/F", "/PID", &pid])
        .output()
        .unwrap();
    assert!(kill.status.success());
    recording.wait().unwrap();

    let (code, text) = omp.run("replay", &["--hang", "2"]);
    assert_eq!(code, 0, "{text}");
    assert!(
        text.contains("reproduced: the server hung in Hang"),
        "{text}"
    );
}

#[test]
#[ignore = "needs an open.mp server"]
fn side_scripts_and_restarts() {
    let omp = Omp::new(
        "scripts",
        r#"
forward Again(); forward Stop();
main() {}
public OnGameModeInit() {
    if (GetSVarInt("restarted")) SetTimer("Stop", 400, false);
    else SetTimer("Again", 400, false);
    SetSVarInt("restarted", 1);
    return random(1000);
}
public Again() { SendRconCommand("gmx"); return 1; }
public Stop() { SendRconCommand("exit"); return 1; }
"#,
    );
    let side = r#"
new ticks;
forward Tick();
public OnFilterScriptInit() { SetTimer("Tick", 100, true); return 1; }
public Tick() return ++ticks * 1000 + random(1000);
"#;
    omp.compile("filterscripts/side", side);
    omp.configure(&["filterscripts/side"]);
    let trace = omp.record();
    assert!(trace.matches(r#""t":"load""#).count() >= 3, "{trace}");
    assert!(trace.matches(r#""n":"Tick""#).count() >= 3, "{trace}");
    let (code, text) = omp.run("replay", &[]);
    assert_eq!(code, 0, "{text}");
    // The first life of the gamemode is over; only the second one is replayed.
    let (_, listing) = omp.inspect();
    assert!(
        listing.contains("Stop") && !listing.contains("Again"),
        "{listing}"
    );
}

#[test]
#[ignore = "needs an open.mp server"]
fn setup_problems_are_reported_as_such() {
    let stop = r#"
forward Stop();
main() {}
public OnGameModeInit() { SetTimer("Stop", 50, false); return 1; }
public Stop() { SendRconCommand("exit"); return 1; }
"#;
    let omp = Omp::new("setup", stop);
    fs::write(omp.trace(), "{\"v\":2}\n").unwrap();
    let (code, text) = omp.run("record", &[]);
    assert!(code == 2 && text.contains("already exists"), "{text}");
    let (code, text) = omp.run("replay", &[]);
    assert!(code == 2 && text.contains("no callbacks"), "{text}");
    fs::write(omp.trace(), "nonsense\n").unwrap();
    assert_eq!(omp.run("replay", &[]).0, 2);

    fs::remove_file(omp.trace()).unwrap();
    fs::remove_file(omp.0.join(r"components\pawnreplay.dll")).unwrap();
    let (code, text) = omp.run("record", &[]);
    assert!(
        code == 2 && text.contains("put pawnreplay.dll into"),
        "{text}"
    );
}
