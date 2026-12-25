# ClockR

A local Windows time tracker with timers, manual entries, voice descriptions, project management, reports and CSV export.

![ClockR time tracker screenshot](assets/clockr-screenshot.png)

While a timer is running, click **Pause** next to **Stop** to freeze the elapsed time. Click **Resume** to continue the same entry, or click **Stop** to open **Save time** and add a description. Paused time is excluded from the saved duration.

## Install or update

Extract the Windows release ZIP and run `powershell -ExecutionPolicy Bypass -File .\setup.ps1` to install the app and create desktop and Start-menu shortcuts. Add `-EnableStartup` to launch ClockR automatically at Windows sign-in.

The executable installs to `Projects\ClockR\ClockR.exe` under the Windows Desktop folder. Desktop, Start-menu, and Startup entries are shortcuts pointing to that executable; the full executable stays inside Projects. Pass `-InstallDirectory` to choose another installation folder. Existing Startup shortcuts are repointed during updates. Remove the Startup shortcut to disable automatic launch.

Versions through 4.0.1 ship as **clockifyREA**. When upgrading from one of those versions, quit clockifyREA from the tray before running the ClockR installer. The installer replaces the old shortcuts, preserves your startup preference, and uses the same local database.

The supplied transparent red R logo is embedded in the executable for Windows and the taskbar. Shortcuts use `ClockR-<version>.ico` alongside the executable so Windows refreshes the icon when it changes. The original PNG and the Windows icon are kept in `assets/`.

## Voice descriptions

Once a Whisper model is configured, **Add time manually** and **Save time** start recording from the Windows default microphone as soon as the form opens. Click **Save** to stop recording and queue the transcript. Use the microphone button to stop early, or clear **Record automatically** in either form to control recording manually in both forms. Manually started clips stop after 10 seconds. The transcript fills in the description when ready and appends to any text you typed.

Recordings are queued locally as soon as they stop. Closing the window to the system tray stops the microphone and allows transcription to continue. If a form already has a recorded draft, opening it again keeps that draft until you save, remove, or replace it. Choosing **Cancel** on a manual entry discards its draft. A full quit leaves unfinished recordings in the local queue for the next launch. Use **Retry** next to a failed transcription to try again.

Expand the window and open **Settings** below **Auto tracking**. Enter the full path to a local Whisper GGML model and use an FFmpeg executable built with the Whisper filter. Leave **FFmpeg executable** blank to use FFmpeg on PATH. Use a multilingual model and choose **Detect automatically** if you dictate in both English and Spanish. Settings apply to the next transcription. Audio is removed from the queue after successful transcription. [FFmpeg Whisper filter documentation](https://ffmpeg.org/ffmpeg-filters.html#whisper)

You can also supply the executable and model through `CLOCKIFY_FFMPEG` and `CLOCKIFY_WHISPER_MODEL` when the corresponding fields are blank. Automatic processing honors `CLOCKIFY_WHISPER_CPU` if set.

## Compact and expanded views

Every manual or startup launch opens a 400 by 620 pixel window near the lower-left corner of the rightmost portrait display, with a 6 pixel left margin and 16 pixel bottom margin above the taskbar. If there is no portrait display, it uses the primary display. Dimensions are clamped to the available work area, and coordinates handle mixed display scaling and negative monitor origins.

Drag the empty space in the app header to move the window. Drag an edge to resize down to 320 by 380, or use the diagonal-arrow button to switch between compact and expanded sizes. The minus button minimizes to the taskbar. The X closes the interface to the Windows system tray and releases its WebView while manual timers and auto tracking continue. Click the red R in the tray to reopen the window, or right-click it and choose **Quit ClockR** to exit. The icon may be under the taskbar's hidden icons arrow.

## Auto tracking

In expanded view, open **Auto tracking** below **Projects** and add a group. Choose a project and enter executable names, website prefixes, or both, one per line. A group matches when any rule matches. The group name becomes the time entry description.

ClockR checks every 10 seconds, including in the tray. Executable rules match the full file name, ignoring case, and include background processes in the same Windows session. List each executable you want to track on its own line. The automatic timer ends when a check finds none of the group's executables running and no website rule is keeping it active.

Enter a domain such as `example.com` to track that host or a prefix such as `example.com/projects/` to track URLs beginning with that path, including any query string or fragment appended to it. Website rules check the selected tab while Opera GX or Zen is in the foreground. Brief gaps while a page loads or another window takes focus can stay part of the same website timer. After 30 seconds without a confirmed match, the timer ends at the last confirmed check. Switching to a confirmed nonmatching page ends the website match at that check.

When several groups match, the current automatic timer continues. If no group is tracking, the first matching group starts. Manual timers take priority. Stopping an automatic timer pauses its group until the matching activity clears.

## Data

The app stores data at `%LOCALAPPDATA%\ClockifyLocal\clockify-local.sqlite3`. New databases start with one **General** project. Updates preserve existing projects, settings, and entries. Quit the app from the tray before copying the database for backup.

While the app is running, including in the tray, the same interface is available at `http://127.0.0.1:8765`. No cloud sync or Clockify time-history import is performed.

## Development

Install Rust 1.90 or newer (MSVC toolchain), Visual Studio C++ build tools with a Windows SDK, and Microsoft Edge WebView2 Runtime. WebView2 is normally already available on Windows 10/11. The packaged executable requires WebView2 but does not require Rust, Python, Node.js or an internet connection to run.

Run `powershell -ExecutionPolicy Bypass -File .\build_windows.ps1 -Check` to compile the WebAssembly interface, embed it with the HTML/CSS, run formatting/tests/Clippy, and build `dist\ClockR.exe`. The script adds the Rust WebAssembly target and downloads the pinned official `wasm-bindgen` CLI into `work\tools`. The first build needs internet access. Dependencies are pinned in `Cargo.lock`; generated browser bindings and build artifacts are ignored by Git. `setup.ps1` continues to install the executable and shortcuts.

After building, run `cargo test --locked -p ClockR -p clockify-model` for database, HTTP and desktop geometry tests. Run `smoke_windows.ps1` for an isolated packaged-executable check. GitHub Actions runs these checks on Windows and uploads the executable as an artifact.

For an isolated development server, use `dist\ClockR.exe --no-browser --port 8766 --db work\test-data\clockify-local.sqlite3`. `--web-only` opens the interface in the default browser. The default mode opens the frameless desktop window. Use Ctrl+C to stop a console development server. On non-Windows systems the browser server can be compiled, while native desktop integration is Windows-specific.

The Rust database code opens existing SQLite data and applies schema updates automatically. Running timers, IDs, colors, clients, archived status and hidden billing flags survive the update. Reports and CSV exports use all stored entries. Tests use temporary databases.

Source layout: `src/` contains the native server, SQLite and Windows shell; `client/` contains the Rust WebAssembly interface; `shared/` contains typed records and formatting/export helpers; `web/` contains the retained HTML/CSS and generated `pkg/` assets. Build the client before using `cargo run` or native Cargo checks, because its generated assets are embedded at compile time.
