# Contributing

## What you need

- Windows 10 2004+ x64
- [Rust](https://rustup.rs/) with the MSVC toolchain. `rust-toolchain.toml` names the version, and
  rustup installs it on the first build

Skia comes prebuilt through `skia-safe`, so no LLVM or ninja is needed as long as no extra
Skia features are enabled.

```powershell
cargo test --workspace
cargo clippy --workspace -- -D warnings
cargo run -p reshot -- --capture          # start a capture right away
cargo run -p reshot -- --settings=info    # open the settings window on a tab
cargo run -p reshot -- --preview-tray-menu # inspect the native tray menu without starting gpui (debug only)
cargo run -p reshot -- --preview-update   # the update offer with a made-up release (debug only)
```

`--stand` (debug only) draws a window without showing it, sends it input and writes a picture or
times it. It touches no tray, hotkeys, settings or cursor, so it runs next to an installed copy:

```powershell
cargo run -p reshot -- --stand overlay drag:200,150,900,650 key:8 click:300,300 type:Hello shot:out.png
cargo run -p reshot -- --stand settings:info --lang=ru shot:out.png
cargo run -p reshot --profile release-dev -- --stand overlay:3840x2160 drag:100,100,3000,2000 key:2 down:300,300 bench:300,300,2900,1900,240
```

The scenes and steps are listed at the top of `crates/reshot/src/stand.rs`.

Windows are drawn with GPUI through `gpui-kit`, over a patched copy in `third_party`; read
[third_party/RESHOT.md](third_party/RESHOT.md) before you touch or update it.

Debug builds never check for updates on their own. With `RESHOT_UPDATE_PRETEND=1.4.2` set they
act as that version against the real latest release, two seconds after launch. A developer copy
is not an installation, so the offer only opens the release page.

Recording needs `ffmpeg.exe`. `pwsh build/fetch-ffmpeg.ps1` downloads the pinned build into
`build/ffmpeg`, where a debug build can use it. A release build accepts only `ffmpeg.exe`
beside `reshot.exe`. AppData, PATH and neighbouring subdirectories are never searched.
Before execution, the file must match the SHA-256 embedded from `build/ffmpeg.sha256`.
The verified file and its parent directories stay locked while FFmpeg is running; concurrent
encoder probes share that verification. No FFmpeg process is launched on a verification error.

Administrator mode requires an all-users installation under Program Files with a trusted
owner and restrictive ACLs on the installation directories and executables. Developer and
portable copies outside that location must run unelevated.

## Running next to an installed Reshot

A debug build (and the `release-dev` profile, optimised with debug assertions on) uses its
own single-instance names, logs to `%AppData%\reshot\logs\reshot-dev.log`, never touches
autostart, and says "Reshot (dev)" in the tray. It shares `settings.json` with the installed
app. While the installed app owns the hotkey, start captures with `--capture` or a double
click on the dev tray icon.

```powershell
cargo build -p reshot --profile release-dev
```

## How the workspace is laid out

| Crate | Purpose |
|---|---|
| `crates/reshot` | The application on gpui: composition root and every window |
| `crates/reshot-core` | **No windows, no Win32**: document model, history, selections, editor, settings, hotkeys |
| `crates/reshot-capture` | The only place Desktop Duplication and Windows.Graphics.Capture live |
| `crates/reshot-recording` | ffmpeg and WASAPI; the only place an ffmpeg command line is built |
| `crates/reshot-ocr` | Windows.Media.Ocr |
| `crates/reshot-platform` | Tray, hotkeys, single instance, autostart, clipboard, Win32 window helpers |

Boundaries worth keeping:

1. **`reshot-core` knows nothing about windows.** That is what lets the document model, the
   history and the settings be unit tested without a display.
2. **D3D, DXGI and WGC live only in `reshot-capture`.** The rest of the code sees
   `ScreenCaptureService`.
3. **Everything that talks to ffmpeg lives in `reshot-recording`.**
4. **`settings.json` keeps the key names earlier versions wrote**, so an upgrade keeps the
   user's settings.

## Things that bite

- **Do not `cargo update` blindly.** The lockfile pins `bindgen 0.73.2` to `prettyplease
  0.3.0`; without that, skia-bindings fails to build. CI builds with `--locked`.
- **gpui quits when its last window closes**, so the app keeps one hidden anchor window.
- **Win32 calls that re-enter the window procedure** (`SetWindowPos`, `SetForegroundWindow`,
  `ShowWindow`) must not run inside a gpui update: `winutil::after_update` defers them.
- **A refresh asked for while a frame is drawn can be lost**; ask for it with
  `window.defer(cx, |window, _| window.refresh())`.
- More of these, with the reasoning, are in [docs/rust-rewrite.md](docs/rust-rewrite.md).

## Style

- Comments explain **why**, they do not restate the code
- Documentation, comments and the user interface are all in English
- New logic in `reshot-core` comes with tests

## Verifying changes

A running `reshot.exe` holds a lock on its own file, so close it before rebuilding:

```powershell
taskkill /IM reshot.exe /F
```

The overlay is a fullscreen window and launching it for every check is disruptive. Whatever
can be verified without it should be: the core logic is covered by unit tests, and the
settings window opens on its own with `--settings=<tab>`.

## Building a release

See [build/README.md](build/README.md).
