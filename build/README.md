# Building a release

This folder holds everything that turns the sources into the files you attach to a GitHub
release.

| File | What it does |
|---|---|
| `build-release.ps1` | Builds it all: tests, application, archive, installer, checksums |
| `fetch-ffmpeg.ps1` | Downloads and SHA-256-verifies the pinned GPL FFmpeg build, then extracts `ffmpeg.exe` |
| `ffmpeg.sha256` | The executable hash shared by the downloader, packager and compiled runtime |
| `installer.iss` | Inno Setup 6 installer script (invoked by the script above) |

## What you need installed

| Tool | Why | Required |
|---|---|---|
| [Rust](https://rustup.rs/) (MSVC; the version is in `rust-toolchain.toml`) | Building the application | yes |
| [Inno Setup 6.3+](https://jrsoftware.org/isdl.php) | The installer | no: without it you still get the archive |

## Running it

```powershell
pwsh build/build-release.ps1
```

The version comes from `[workspace.package] version` in `Cargo.toml`, so a new release only
needs that bumped; it is stamped into the executable and the artifact names alike.

Useful switches:

```powershell
pwsh build/build-release.ps1 -Version 1.0.1     # override the version
pwsh build/build-release.ps1 -SkipFfmpeg        # verify and reuse build/ffmpeg/ffmpeg.exe
```

The script keeps the paths of the computer it runs on, and with them the account name, out of
`reshot.exe`, and refuses to package one that contains them. A plain `cargo build --release`
does not do this, so publish only what the script made.

`build-release.ps1` runs `fetch-ffmpeg.ps1` by default. Run the fetcher by itself when
you need to pre-populate or verify the binary:

```powershell
pwsh build/fetch-ffmpeg.ps1
pwsh build/fetch-ffmpeg.ps1 -Force              # re-download and verify the package
```

The pinned package is **BtbN FFmpeg `N-125875-g5d4d3bdc61-20260731`** (`win64-gpl`,
release `autobuild-2026-07-31-14-10`). Its archive SHA-256 is
`68a5e966533002785c3e4b9a98327e21d5277802668bf889d94086cb6426cbb4`; the extracted
`ffmpeg.exe` SHA-256 is `dcec5129f94a0e7338303a9bdb6548889d28238f57e1a2315884946c47fa1c40`.
To bump it, update the version, URL and archive hash in `fetch-ffmpeg.ps1` and the executable
hash in `ffmpeg.sha256`, then run the fetcher with `-Force` to verify the replacement.
Rebuild Reshot to embed the new executable pin. The release packager checks the hash even
with `-SkipFfmpeg`, and verifies the staged copy before making any distributable.

## What comes out

Everything lands in `dist/`, which is gitignored:

```
dist/
├── reshot/                                  staging layout
│   ├── reshot.exe                           the application, settings window included
│   ├── ffmpeg.exe                           the pinned GPL build that records
│   ├── LICENSE
│   ├── README.md
│   └── THIRD-PARTY-NOTICES.md
├── reshot-1.0.0-win-x64-portable.zip        portable build
├── reshot-1.0.0-setup.exe                   installer
└── SHA256SUMS.txt                           checksums
```

## Things worth knowing

- **A running application locks its own executable.** The script closes only copies from
  this repository's build or staging output; a separately installed copy can keep running.
- **The build is `--locked`.** The lockfile pins what skia-bindings needs to build; the
  release never re-resolves dependencies.
- **Tests run first.** If they fail, nothing is packaged.
- **FFmpeg is shipped with every artifact.** The app finds `ffmpeg.exe` beside
  `reshot.exe` and verifies its embedded SHA-256 before execution. It is a GPL v3-or-later
  BtbN build with libx264, documented in `THIRD-PARTY-NOTICES.md`.
- The installer offers **current user** (the default, no administrator rights) and **all
  users** (`/ALLUSERS`, UAC required). The latter installs in Program Files and is required
  for the optional administrator startup mode. The runtime checks ownership and ACLs rather
  than trusting the directory name. Do not grant ordinary users write access to the binaries.
- All-users installation does not write an administrator's HKCU preferences. Reshot manages
  per-user autostart when the original user launches it. The Print Screen Windows preference
  can be changed in Windows Settings for each user.
