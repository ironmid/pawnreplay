# PawnReplay

**Your open.mp server crashed. What happened, and does your fix help?** PawnReplay records every
call the server makes into your scripts, then makes the same calls again on a fresh server.

```console
> pawnreplay record --server C:\server\omp-server.exe --trace crash.jsonl
...
pawnreplay: 48213 callbacks recorded; the server stopped inside OnTurfTick (exit code 0xc0000005)

> pawnreplay replay --server C:\server\omp-server.exe --trace crash.jsonl
...
pawnreplay: reproduced: the server crashed (exit code 0xc0000005) in OnTurfTick (callback #48212), as recorded
```

> [!IMPORTANT]
> **Players and databases are not simulated.** During a replay nobody is connected, so
> `GetPlayerName` and similar natives behave as they do for an empty slot, and MySQL queries go to
> the real database. PawnReplay works for bugs in your own logic: timers, game state, random
> choices, parsing. A bug that depends on player data will usually show up as a divergence.

## Install

You need a Windows open.mp server. Download both files from the
[latest release](https://github.com/ironbabatekkral/pawnreplay/releases/latest):

- `pawnreplay.dll` goes into the server's `components` folder. It does nothing unless
  `pawnreplay.exe` starts the server.
- `pawnreplay.exe` can be anywhere.

They are not code-signed, so SmartScreen may warn on first start.

## Use

```powershell
pawnreplay record --server C:\server\omp-server.exe --trace crash.jsonl
pawnreplay replay --server C:\server\omp-server.exe --trace crash.jsonl
pawnreplay inspect crash.jsonl
```

Stop a recording with Ctrl+C, or let the server crash. An existing trace is never overwritten.
Compile with `-d3` to get line numbers in the server's own error messages.

`inspect` lists the callbacks, every script error and the last calls before the end.

| Exit code of `replay` | Meaning |
|---|---|
| 0 | Every callback went as recorded, including script errors, a crash or a hang. |
| 1 | Something went differently. The message says where and what. |
| 2 | The replay could not run: component missing, broken trace, different `.amx`. |
| 130 | Stopped with Ctrl+C. |

"As recorded" covers the return value, the AMX error, and the order, arguments and number of
`random` and `GetTickCount` calls. The replay continues after ordinary script errors, as the server
does.

To test a fix you need the old `.amx`: a changed script is refused, because recorded memory
addresses would no longer fit it.

> [!WARNING]
> **Traces contain what players typed**: chat, commands and dialog input, including login
> passwords. Only the password of RCON login attempts is masked. Treat a trace like a database
> dump and do not attach it to a public issue.

## Limits

- Only `random` and `GetTickCount` return recorded values. All other natives run for real: files,
  databases, HTTP requests and `gettime` see the present. Replay on a test copy of the server.
- Only calls from the server are recorded. Calls a script makes itself (`CallLocalFunction`) happen
  again on their own.
- If a script was reloaded, by `gmx` for example, only its last life is replayed.
- The whole recording runs in one server tick, so timers and player events of the replaying server
  never fire.
- Recording writes every callback to disk at once, to survive a crash. Expect large files on a busy
  server: `OnPlayerUpdate` alone runs dozens of times per second per player.
- open.mp on Windows only, no SA-MP server.

## How it works

The component hooks `amx_Exec`, the function the server uses to enter a script. For each call it
stores the raw arguments and the script's heap, where the server puts strings and arrays. A replay
puts the same cells at the same addresses, so there is no guessing which argument is a string.
The trace is JSON Lines; the format is described in [`core/src/trace.rs`](core/src/trace.rs).

## Develop

```powershell
rustup target add i686-pc-windows-msvc
cargo test
cargo build --release
cargo build --release --manifest-path plugin/Cargo.toml --target i686-pc-windows-msvc

# Records and replays on a real server; needs an unpacked open.mp-win-x86.zip
$env:PAWNREPLAY_OMP = "C:\path\to\Server"
cargo test --test e2e -- --ignored
```

## License

[MIT](LICENSE)
