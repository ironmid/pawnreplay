# PawnReplay

Record what an open.mp server did leading up to a crash, then run that sequence again on a fresh
server. A callback that only breaks with the right random numbers, timer order or arguments is no
longer something you have to catch live.

```
pawnreplay record --server .\omp-server.exe --trace crash.jsonl   # play until the bug happens
pawnreplay replay --server .\omp-server.exe --trace crash.jsonl   # exit 0 = the same error again
```

## How it works

`pawnreplay.dll` is an open.mp component. It hooks the script VM's `amx_Exec` and the script's
native table:

- **Record** writes every callback to a JSON Lines trace: its name, typed arguments and how it
  ended (return value or AMX error). Calls to `random` and `GetTickCount` inside a callback are
  written with the arguments and the value the script saw.
- **Replay** holds the server's first callback, then feeds the recorded callbacks to the live
  script through the real VM, pushing the recorded arguments and returning the recorded
  `random`/`GetTickCount` values. A division by zero, invalid memory access, assertion or any
  other AMX error that happened during recording is triggered again the same way.

Exit codes of `replay`:

| code | meaning |
|------|---------|
| 0 | the recorded sequence ran and ended exactly as recorded (including the recorded error) |
| 1 | the replay diverged or the recorded error did not happen |
| 2 | setup error (trace missing/unreadable, server did not start) |

## Install

Download `pawnreplay.exe` and `pawnreplay.dll` from the latest release. Put `pawnreplay.dll` in
the server's `components` folder; open.mp loads every component there at startup. Keep
`pawnreplay.exe` anywhere and run the commands from the folder containing `config.json` (or point
`--server` at `omp-server.exe` while your shell is in that folder).

Building from source:

```sh
cargo build -p pawnreplay --release
cargo build --manifest-path plugin/Cargo.toml --release --target i686-pc-windows-msvc
```

The component is 32-bit because the server is 32-bit. Both binaries link the C runtime
statically and need no Visual C++ redistributable.

## Recording

```sh
pawnreplay record --server .\omp-server.exe --trace crash.jsonl
```

This starts your server normally with `PAWNREPLAY_MODE=record` and `PAWNREPLAY_TRACE=<file>`,
writes the trace as callbacks run, and stops recording when the process stops. Arguments after
`--` are passed to the server:

```sh
pawnreplay record --server .\omp-server.exe --trace crash.jsonl -- --config server/config.json
```

`GetTickCount` returns whatever the host clock says during recording. Replaying gives the script
the recorded values, so loops that wait on the clock still terminate.

## Replaying

```sh
pawnreplay replay --server .\omp-server.exe --trace crash.jsonl
```

The script must load with the same callbacks and must be in the same state the trace was recorded
against. The first callback the server tries to make is swallowed; the recorded sequence starts
on the next 5 ms tick. When the trace ends, the process exits with the result. The example above
ends with:

```
[pawnreplay] reproduced OnCrashTick (event #2): AMX error 11 (Divide by zero)
```

If the script changed or behaves differently, the replay reports where it first went off:

```
[pawnreplay] diverged in OnGameModeInit: random called with [999], recorded random([1000])
```

## Trace format

One JSON object per line, UTF-8. The first line is the version, then one `event` followed by its
`native` lines and one `end`:

```json
{"v":1}
{"t":"event","n":"OnTickTest","a":[{"t":"s","v":"hello world"},{"t":"i","v":7},{"t":"i","v":1067450368}]}
{"t":"native","n":"random","a":[1000],"r":350}
{"t":"end","e":0,"r":100}
```

`e` is the AMX error code (`0` = none, `11` = divide by zero, ...). Arguments are `i` (cell),
`f` (float) or `s` (string). `pawnreplay inspect <trace>` prints a summary.

## Limits

- **Only `random` and `GetTickCount` are replayed.** Every other native runs against the real
  server: same files, database and network during recording and replay.
- **Same script required.** Record and replay must use the same `.amx`; a changed callback or
  argument list shows up as a divergence.
- **Standard callback signatures are known** (`OnPlayerCommandText`, `OnDialogResponse`, ...) so
  their strings and floats round-trip as `s`/`f`. For custom callbacks, cells are recorded as
  integers, and a cell that points to readable ASCII in the script's memory is treated as a string,
  which covers most string arguments. Floats in custom callbacks are kept as their raw cell bits
  and replay correctly, but they appear as `i` in the trace.
- **Before the first tick.** Callbacks that run inside the swallowed first call and before the
  next tick (typically `main`) still run once for real; only their recorded form is replayed.
- **open.mp only.** The component is built against the open.mp component ABI; SA-MP 0.3.7 is not
  supported.
- **Traces are for the same build and platform.** They are plain JSON so you can edit them, but
  the replay trusts the recorded callback names and argument layout.

## License

MIT
