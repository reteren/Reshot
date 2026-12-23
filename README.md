<p align="center">
  <img src="reshot.png" width="128" alt="Reshot">
</p>

# Reshot

screenshot and screen recording tool for windows that sits in the tray and does nothing until you press the hotkey

press PrtScn and every monitor freezes in one frame. then you select any area, draw on it and send it to the clipboard or a file. hold the key instead and you get a radial menu with quick screen recording, an audio recorder and settings

the whole interface is styled like half-life 2 / source vgui

what it can do:

selection: rectangle, ellipse, triangle, lasso, polygon, several at once with ctrl, a selection inside another one cuts a hole in it. drag the frame line to move it, with any tool

drawing: brush, shapes, lines and arrows, text in any installed font, blur and pixelation, three erasers, eyedropper and a full colour picker, 32 steps of undo. hold s, f or r and turn the wheel to change size, opacity or hardness on the spot. drag text to move it; double-click it with the text tool to edit it

search: send the selection straight to google lens in your browser with ctrl+g or the toolbar button. the browser uploads it, so the results open in your own google session

text: recognised words can be selected right over the frozen screen and copied. it works offline through the windows engine in any language windows has an ocr pack for. auto mode reads the interface language and english first and shows them right away, then checks the other installed languages

languages: the interface comes in 30 languages, all of europe plus chinese, japanese and korean, and follows the windows language unless you pick one in settings

recording: mp4 of any shape, system sound and mic go to separate tracks so you choose what to keep after you stop, sound from a single app, and a separate audio only recorder

everything outside a non rectangular selection stays transparent, in the clipboard too

## a few notes from the build side

- in the tray it takes about 21 mb and 0% cpu. the ui isn't even loaded until the first press
- screenshots go through desktop duplication, so the cursor doesn't blink when the screen freezes. windows.graphics.capture takes over where duplication fails, like exclusive fullscreen games
- up to 1.2.4 it was c# and wpf, and the settings were a separate webview window. now it's all rust on gpui, one exe, no .net and no webview. old settings carry over
- recording converts frames on the gpu and encodes with nvenc, amf or qsv if the card has them, libx264 if not
- the overlay and the rec indicator are hidden from capture, so they never end up in your own video
- the installer is around 48 mb because ffmpeg is inside. ffmpeg is gpl, reshot is mit, details in [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md)
- it can't come up over a program running as admin, windows doesn't let a normal process do that. for that there's a "start with windows as administrator" checkbox in settings, available after installing for all users in protected Program Files
- it checks github for a new release at startup and twice a day and offers it in the corner. that's the only network traffic it makes on its own, and the checkbox in settings turns it off. the installer it downloads has to match the sha-256 github lists for it
- on windows 11 the print screen key belongs to the snipping tool by default and reshot never sees it. reshot notices that and asks once whether to hand the key over; ctrl+prtscn works either way
- no runtimes to install: the visual c++ runtime ships next to reshot.exe, ffmpeg is a static build, and there's no .net or webview
- monitors with different dpi scaling aren't supported yet
- sound from a single app needs windows 11. text recognition in a language needs that language's ocr pack in windows language settings

## install

grab `reshot-x.y.z-setup.exe` or the portable zip from [releases](https://github.com/reteren/reshot/releases). the installer offers a per-user installation without admin rights, or an all-users installation in Program Files for administrator mode. portable copies run without administrator rights. the build isn't signed so smartscreen will complain on first run, click more info and run anyway

recording accepts only the bundled ffmpeg next to reshot.exe and checks its built-in SHA-256 before running it. if that file is missing or changed, recording is blocked; reinstall or restore the matching bundled file.

## license

MIT, see [LICENSE](LICENSE)

## building

needs [rust](https://rustup.rs) with the msvc toolchain (rustup picks the version from `rust-toolchain.toml`), on windows 10 (2004+) or 11

```powershell
cargo run -p reshot                 # run it, it goes to the tray
pwsh build/fetch-ffmpeg.ps1         # ffmpeg, needed for recording
pwsh build/build-release.ps1        # installer and portable zip in dist/
```

more in [CONTRIBUTING.md](CONTRIBUTING.md) and [ARCHITECTURE.md](ARCHITECTURE.md)
