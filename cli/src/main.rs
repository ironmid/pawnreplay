#[cfg(not(windows))]
compile_error!("pawnreplay only works on Windows");

mod server;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use clap::{Args, Parser, Subcommand};

use pawnreplay_core::status::Status;
use pawnreplay_core::trace::{self, Call, Trace, describe_call};
use pawnreplay_core::{
    EXIT_DIVERGED, EXIT_MATCHED, EXIT_SETUP, MODE_RECORD, MODE_REPLAY, describe_error,
    is_script_error,
};
use server::{Ending, Server};

const EXIT_INTERRUPTED: u8 = 130;

/// Record what an open.mp server did before a crash and run it again.
///
/// Exit codes of replay: 0 everything went as recorded, 1 it went differently, 2 it could not
/// run, 130 stopped with Ctrl+C.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Start the server and record until it stops or crashes
    Record(Target),
    /// Start the server and repeat a recording in it
    Replay {
        #[command(flatten)]
        target: Target,
        /// How long a single callback may run before it counts as hanging
        #[arg(long, value_name = "SECONDS", default_value_t = 30)]
        hang: u64,
    },
    /// Show what a recording contains
    Inspect {
        trace: PathBuf,
        /// Show this many of the last callbacks
        #[arg(long, default_value_t = 20)]
        last: usize,
    },
}

#[derive(Args)]
struct Target {
    /// Path to omp-server.exe; it runs in its own folder
    #[arg(long, value_name = "FILE")]
    server: PathBuf,
    /// The recording
    #[arg(long, value_name = "FILE")]
    trace: PathBuf,
    /// Arguments for the server
    #[arg(last = true)]
    args: Vec<String>,
}

type Verdict = (u8, String);

fn main() -> ExitCode {
    let result = match Cli::parse().command {
        Cmd::Record(target) => record(&target),
        Cmd::Replay { target, hang } => replay(&target, Duration::from_secs(hang)),
        Cmd::Inspect { trace, last } => inspect(&trace, last),
    };
    let (code, message) = result.unwrap_or_else(|message| (EXIT_SETUP, message));
    if code == EXIT_SETUP {
        eprintln!("pawnreplay: {message}");
    } else {
        println!("pawnreplay: {message}");
    }
    ExitCode::from(code)
}

fn record(target: &Target) -> Result<Verdict, String> {
    if target.trace.exists() {
        let path = target.trace.display();
        return Err(format!("{path} already exists, choose another file"));
    }
    println!(
        "pawnreplay: recording. The trace will contain chat, commands and dialog input, \
         passwords included; do not publish it"
    );
    let server = Server::start(MODE_RECORD, &target.server, &target.trace, &target.args)?;
    let ending = server.wait(None)?;
    if let Some(Status::Done { code, message }) = ending.status {
        return Ok((code, message));
    }
    let trace = trace::read(&target.trace)?;
    let mut message = format!("{} callbacks recorded", trace.calls.len());
    if let Some(call) = trace.calls.last().filter(|c| c.end.is_none()) {
        message += &format!(
            "; the server stopped inside {} (exit code {:#x})",
            call.name, ending.code
        );
    }
    Ok((EXIT_MATCHED, message))
}

fn replay(target: &Target, hang: Duration) -> Result<Verdict, String> {
    // Reports a bad trace before the server starts.
    trace::read(&target.trace)?;
    let server = Server::start(MODE_REPLAY, &target.server, &target.trace, &target.args)?;
    Ok(judge(server.wait(Some(hang))?))
}

/// The component cannot report a crash or a hang itself, so those are judged from outside.
fn judge(ending: Ending) -> Verdict {
    if ending.interrupted {
        return (EXIT_INTERRUPTED, "stopped".into());
    }
    match ending.status {
        Some(Status::Done { code, message }) => (code, message),
        Some(Status::Running {
            callback,
            name,
            unfinished,
        }) => {
            let what = if ending.hung {
                "the server hung".to_owned()
            } else {
                format!("the server crashed (exit code {:#x})", ending.code)
            };
            if unfinished {
                let message =
                    format!("reproduced: {what} in {name} (callback #{callback}), as recorded");
                (EXIT_MATCHED, message)
            } else {
                let message = format!(
                    "diverged: {what} in or shortly after {name} (callback #{callback}), \
                     which the recording got through"
                );
                (EXIT_DIVERGED, message)
            }
        }
        Some(Status::Ready) | None => {
            let message = format!(
                "the server stopped before the replay began (exit code {:#x})",
                ending.code
            );
            (EXIT_SETUP, message)
        }
    }
}

fn inspect(path: &Path, last: usize) -> Result<Verdict, String> {
    let trace = trace::read(path)?;
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for call in &trace.calls {
        *counts.entry(&call.name).or_default() += 1;
    }
    for (name, count) in counts {
        println!("{count:>8}  {name}");
    }

    let first_shown = trace.calls.len().saturating_sub(last);
    println!(
        "\nErrors, and the last {} callbacks:",
        trace.calls.len() - first_shown
    );
    let mut failed = 0;
    for (number, call) in trace.calls.iter().enumerate() {
        let error = call.end.is_none_or(|end| is_script_error(end.error));
        failed += usize::from(error);
        if error || number >= first_shown {
            println!("{}", describe(&trace, number, call));
        }
    }
    let message = format!("{} callbacks, {failed} failed", trace.calls.len());
    Ok((EXIT_MATCHED, message))
}

fn describe(trace: &Trace, number: usize, call: &Call) -> String {
    let outcome = match call.end {
        None => "the server stopped here".to_owned(),
        Some(end) if end.error != 0 => describe_error(end.error),
        Some(end) => end.result.map_or("done".into(), |r| r.to_string()),
    };
    let text = describe_call(call, &trace.scripts[call.script]);
    format!("#{number} [script {}] {text} -> {outcome}", call.script)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn running(unfinished: bool) -> Ending {
        Ending {
            code: 0xC000_0005,
            hung: false,
            interrupted: false,
            status: Some(Status::Running {
                callback: 7,
                name: "Boom".into(),
                unfinished,
            }),
        }
    }

    #[test]
    fn a_crash_only_counts_as_reproduced_where_it_was_recorded() {
        assert_eq!(judge(running(true)).0, EXIT_MATCHED);
        assert_eq!(judge(running(false)).0, EXIT_DIVERGED);
    }

    #[test]
    fn a_server_that_exits_cleanly_without_a_verdict_is_not_a_success() {
        let ending = Ending {
            code: 0,
            status: Some(Status::Ready),
            ..running(false)
        };
        assert_eq!(judge(ending).0, EXIT_SETUP);
    }

    #[test]
    fn ctrl_c_is_never_a_verdict() {
        let ending = Ending {
            interrupted: true,
            ..running(true)
        };
        assert_eq!(judge(ending).0, EXIT_INTERRUPTED);
    }
}
