# bootready

Tiny Windows app (Rust, `windows-sys` only) that runs at logon and shows a
top-center, click-through progress overlay until the system has settled, then exits.

"Settled" means all of the following hold for 3 consecutive samples (2 s apart):

- CPU busy ≤ 15 % (`GetSystemTimes`)
- Disk idle ≥ 85 % on the busiest physical disk (`IOCTL_DISK_PERFORMANCE` on every `\\.\PhysicalDriveN`, found automatically at start)
- No automatic-start service (excluding delayed and trigger-start ones) is still starting or not yet started
- Every enabled startup app (Run keys and Startup folders, respecting Task Manager's enable/disable) has been seen running. Apps never seen, such as one-shot launchers that already exited, stop blocking after 15 s of an otherwise quiet system.

It gives up after 5 minutes and shows what is still pending.

## Estimate
- `--install` profiles the machine: cores, RAM, SSD/HDD, number of startup apps and services. It turns that into a heuristic estimate of the startup time, and the overlay's progress bar uses this estimate.
- After each logon that completes, the real time is folded into the estimate: the first logon replaces the heuristic, and each later one moves it 30 % of the way toward the new time.
- Time is measured from logon, using the start time of `explorer.exe` in your session.

## Usage
```powershell
cargo build --release
.\target\release\bootready.exe --install | Out-String   # copy to %LOCALAPPDATA%\bootready, register logon task
.\target\release\bootready.exe --status  | Out-String   # estimate, profile, recent log
.\target\release\bootready.exe --verbose                # run now (manual runs don't change the estimate)
.\target\release\bootready.exe --uninstall | Out-String # remove the task
```
(`| Out-String` makes PowerShell wait for and show the output of this GUI-subsystem exe.)

## Footprint
- Runs in `PROCESS_MODE_BACKGROUND_BEGIN`, which lowers its CPU, I/O and memory priority. The task priority is 7, and the task starts 10 s after logon.
- It runs on a single thread driven by timers. It never busy-waits, and spawns no PowerShell, WMI or COM.
- The release exe is about 330 KB. While running it uses about 0.3 s of CPU in total, roughly 9 MB of working set and under 2 MB of private memory.
- The overlay uses the Windows default UI font (the system message font, DPI-scaled); no font is hardcoded.

State and log live in `%LOCALAPPDATA%\bootready\`. Thresholds are constants at the top of `src/checker.rs`, `src/overlay.rs` and `src/main.rs`.
