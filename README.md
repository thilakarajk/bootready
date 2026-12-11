# bootready

A small Windows app (Rust) that runs at logon. It shows a top-center progress toast until the system has settled, then exits. It also recommends startup apps and services to change so the next boot is faster.

Two executables:

| Exe | Built with | Used for |
|---|---|---|
| `bootready.exe` (~350 KB) | `windows-sys` only | logon task, lightweight toast, install, apply/undo (the only part that ever runs as admin) |
| `bootready-ui.exe` | [GPUI](https://www.gpui.rs) via `gpui-kit`: Mica, system accent colour, light/dark | "Speed up startup" window, rich logon toast |

Workspace layout: `crates/bootready-core` holds the shared logic (checks, analysis, estimate, toast session, apply/undo). `crates/bootready` and `crates/bootready-ui` contain the two exes.

## When is the system "ready"?
All of these must hold for 3 samples in a row, taken 2 s apart:
- CPU busy ≤ 15 %
- the busiest physical disk is ≥ 85 % idle (`IOCTL_DISK_PERFORMANCE` on every `\\.\PhysicalDriveN`)
- no automatic-start service is still starting or waiting to start
- every enabled startup app has been seen running. Apps never seen, such as one-shot launchers that already exited, stop blocking after 15 s of an otherwise quiet system.

It gives up after 5 minutes and shows what is still pending.

## Install
```powershell
cargo build --release --workspace
.\target\release\bootready.exe --install | Out-String      # optionally: --toast lite|gpui
```
`--install` does the following:
1. Copies both exes to `%LOCALAPPDATA%\bootready\`.
2. Profiles the machine (cores, RAM, SSD/HDD, startup apps and services) to get an initial startup-time estimate.
3. Benchmarks both toasts, 3 runs each, keeping the median: time to first paint, CPU time, disk read and memory. It prints a comparison table.
4. Registers the logon task for the chosen toast.
5. Opens the **Speed up startup** window.

## Speed up startup window
It lists what can be changed, each row with a toggle, the reason, the measured impact and the planned change:
- **Startup apps → Disable.** This writes the same `StartupApproved` flag Task Manager uses. Updaters are pre-selected. Helpers, launchers and apps with high or medium impact are listed but not pre-selected.
- **Services → Delayed start.** This only ever sets *Automatic (Delayed Start)*, so the service still runs about 2 minutes after boot. Third-party updater services are pre-selected. A short allowlist of Windows services (Print Spooler, Search indexing, Telemetry…) and other third-party services are listed but not pre-selected. Security services (Defender and similar) and all other Windows services are never offered.
- **Impact** is the startup app's CPU and disk use recorded at the end of each logon. Before the first logon it uses live numbers, but only for apps started in the last 10 minutes.
- **Apply** changes your own startup entries directly. Anything needing admin rights goes through a single UAC prompt (`bootready.exe --apply-pending`).
- **Undo** everything with `bootready --restore`. Original values are kept in `changes.txt`.

### Logon toast: Lightweight vs Rich
Both toasts behave the same way: top-center, never take focus, low priority, and they disappear when the system is ready. The window and `bootready --toast lite|gpui` show what each one costs. The numbers are measured at install, then replaced by real logon numbers. If the Rich toast adds more than 0.5 s, or more than 2 % of your startup time, a warning appears and Lightweight is recommended.

## Commands
```
bootready --install [--toast lite|gpui]   install / reinstall
bootready --toast lite|gpui               switch logon toast (prints cost comparison)
bootready --recommend                     open the Speed up startup window
bootready --analyse                       print recommendations to the console
bootready --restore                       undo applied recommendations
bootready --status                        estimate, toast + cost, profile, recent log
bootready --uninstall                     remove the logon task
bootready [--verbose]                     run the readiness check now (manual)
```
In PowerShell, add `| Out-String` so it waits for the output of these GUI-subsystem exes and shows it.

State, the log, benchmark results and the undo journal are all in `%LOCALAPPDATA%\bootready\`.
