# Buddy

A voice-first desktop assistant for Windows 11, written in Rust. [PLAN.md](PLAN.md) is the design and the milestone list.

## Status: M0 (skeleton)

M0 includes:

- **`buddy.toml` settings.** Validated strictly: an unknown key or a bad value is an error, never a silent default. Changes apply while Buddy runs, and an invalid edit is rejected while the current settings stay.
- **Stop hotkey** (default `Ctrl+Alt+Backspace`). It cancels everything Buddy is doing. It runs on its own time-critical thread and uses `RegisterHotKey`, which Windows can't silently remove the way it removes a slow low-level hook.
- **Per-Monitor-V2 DPI awareness.** It comes from the embedded manifest and is checked at startup: Buddy refuses to run without it, because every coordinate it will use depends on it.
- **One instance per session.**
- **Logs.** They go to the console and a daily file in `%LOCALAPPDATA%\Buddy\logs`, kept for 14 days. `BUDDY_LOG` overrides the level, e.g. `BUDDY_LOG=debug`.

Not built yet: no voice, screen reading or input. Those are M1–M3.

## Build and run

Requires Rust (pinned in `rust-toolchain.toml`) and the Visual Studio C++ Build Tools.

```powershell
cargo build --release
.\target\release\buddy.exe init-config      # writes %APPDATA%\Buddy\buddy.toml
.\target\release\buddy.exe check-config
.\target\release\buddy.exe                  # run; Ctrl+C quits
```

To check the stop hotkey yourself, run `buddy run --simulate-load` and press the stop hotkey while every core is busy. The log shows how long the stop took to reach the running task.

Exit codes:

| Code | Meaning |
|---|---|
| 2 | Invalid settings |
| 3 | DPI awareness missing |
| 4 | Already running |
| 5 | Stop hotkey unavailable |

## Layout

| Crate | Contents |
|---|---|
| `buddy-core` | Settings, shortcut parsing, the supervisor that owns cancellation. No `unsafe`. |
| `buddy-win` | Every Win32 call: hotkey thread, DPI check, single-instance lock. |
| `buddy-app` | The `buddy` executable: CLI, logging, settings reload, manifest. |

## Checks

```powershell
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test
```

`buddy-win/tests/stop_hotkey.rs` is the M0 acceptance test. It registers a real hotkey, saturates every core, and requires a stop to reach waiting work within 100 ms. It sends no keys to the desktop.
