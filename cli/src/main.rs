//! Command line front end: starts the server with the plugin's env vars and inspects traces.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use pawnreplay_core::trace;

const USAGE: &str = "\
pawnreplay - record and replay open.mp server callbacks

USAGE:
    pawnreplay record  --server <omp-server.exe> --trace <file> [-- server args...]
    pawnreplay replay  --server <omp-server.exe> --trace <file> [-- server args...]
    pawnreplay inspect <trace>

record   starts the server with the plugin recording into <file>; stop it when the bug happened
replay   starts the server with the plugin replaying <file>; exit 0 = reproduced exactly,
         1 = diverged, 2 = setup error
inspect  lists what a trace contains";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("record") | Some("replay") => run(&args),
        Some("inspect") => match args.get(1) {
            Some(path) => inspect(Path::new(path)),
            None => usage_error("inspect needs a trace file"),
        },
        _ => usage_error("unknown command"),
    }
}

fn usage_error(message: &str) -> ExitCode {
    eprintln!("pawnreplay: {message}\n\n{USAGE}");
    ExitCode::from(2)
}

fn run(args: &[String]) -> ExitCode {
    let mode = &args[0];
    let mut server: Option<PathBuf> = None;
    let mut trace_path: Option<PathBuf> = None;
    let mut server_args = Vec::new();
    let mut rest = args[1..].iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--server" => server = rest.next().map(PathBuf::from),
            "--trace" => trace_path = rest.next().map(PathBuf::from),
            "--" => {
                server_args.extend(rest);
                break;
            }
            other => return usage_error(&format!("unexpected argument {other}")),
        }
    }
    let (Some(server), Some(trace_path)) = (server, trace_path) else {
        return usage_error("--server and --trace are required");
    };
    if mode == "replay" && !trace_path.is_file() {
        return usage_error(&format!("no trace at {}", trace_path.display()));
    }
    let trace_path = std::path::absolute(&trace_path).unwrap_or(trace_path);
    match Command::new(&server)
        .args(&server_args)
        .env("PAWNREPLAY_MODE", mode)
        .env("PAWNREPLAY_TRACE", &trace_path)
        .status()
    {
        Ok(status) => ExitCode::from(status.code().unwrap_or(1) as u8),
        Err(error) => {
            eprintln!("pawnreplay: cannot start {}: {error}", server.display());
            ExitCode::from(2)
        }
    }
}

fn inspect(path: &Path) -> ExitCode {
    let groups = match trace::read(path) {
        Ok(groups) => groups,
        Err(error) => {
            eprintln!("pawnreplay: {error}");
            return ExitCode::from(2);
        }
    };
    let mut by_native: BTreeMap<String, u64> = BTreeMap::new();
    let mut natives = 0u64;
    let mut ended = 0u64;
    for group in &groups {
        for call in &group.natives {
            natives += 1;
            *by_native.entry(call.name.clone()).or_default() += 1;
        }
        if group.end_error.is_some() {
            ended += 1;
        }
    }
    println!(
        "{} callbacks, {} native results, {} ended",
        groups.len(),
        natives,
        ended
    );
    for (name, count) in by_native {
        println!("  {count:>6}  {name}");
    }
    ExitCode::SUCCESS
}
