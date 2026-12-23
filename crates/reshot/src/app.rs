//! Composition root: owns settings, the shell thread, the capture service and the windows,
//! and routes shell events (hotkeys, tray) to them. Holds no editing or capture logic.

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::{App, AppContext, AsyncApp, Global, WindowHandle};
use reshot_capture::ScreenCaptureService;
use reshot_core::hotkey::HotkeyDefinition;
use reshot_core::i18n::{tr, trf};
use reshot_core::session::{SessionState, SessionStateMachine};
use reshot_core::settings::{AppSettings, SettingsService};
use reshot_platform::shell::{BalloonIcon, HotkeySlot, Shell, ShellEvent};
use reshot_platform::single_instance::SingleInstance;
use reshot_platform::{autostart, win};

use crate::overlay::Overlay;
use crate::winutil;

/// Holding the hotkey longer than this opens the radial menu instead of capturing.
const HOLD_THRESHOLD: Duration = Duration::from_millis(250);
/// Hold-detection poll interval. It is pure added latency after the finger leaves the key, so
/// it is as short as is worth making; it only runs while the key is physically down.
const HOLD_POLL: Duration = Duration::from_millis(8);

pub struct ReshotApp {
    pub settings: SettingsService,
    shell: Shell,
    _single: Option<SingleInstance>,
    capture: Arc<ScreenCaptureService>,
    session: SessionStateMachine,
    paused: bool,
    main_vk: u32,
    hold_detecting: bool,
    /// Bumped by every press; a hold poll from an older press gives up.
    press_generation: u64,
    /// Bumped by every capture; a frame that comes back under an old number was superseded
    /// and is dropped, so a slow capture never opens a session on a screen the user left.
    capture_generation: u64,
    overlay: Option<WindowHandle<Overlay>>,
}

impl Global for ReshotApp {}

/// What `main` prepared before gpui started: the shell is up, the hotkeys are registered and
/// the settings are loaded, so the tray works while no UI framework is loaded at all.
pub struct Resident {
    pub settings: SettingsService,
    pub shell: Shell,
    pub single: SingleInstance,
    pub main_vk: u32,
}

/// Registers the hotkeys on the shell and returns the main key's virtual-key code (0 when
/// it could not be parsed). Runs before gpui exists.
pub fn register_startup_hotkeys(shell: &Shell, s: &AppSettings) -> u32 {
    let vk = register_main(shell, &s.hotkey);
    register_audio(shell, &s.audio_hotkey);
    vk
}

/// True when `text` is a bare Print Screen and Windows hands that key to its Snipping Tool.
/// `RegisterHotKey` succeeds anyway and `WM_HOTKEY` never comes, so this is the only sign.
pub fn print_screen_conflict(text: &str) -> bool {
    HotkeyDefinition::parse(text).is_ok_and(|def| def.is_bare_print_screen())
        && reshot_platform::print_screen::taken_by_snipping()
}

/// Asks whether to turn off the Windows Print Screen shortcut and does it on Yes. Returns
/// false when the user said No. A modal message box, not a balloon: until this is settled
/// the hotkey is dead, and a balloon is exactly what nobody noticed before.
pub fn ask_release_print_screen() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        IDYES, MB_ICONWARNING, MB_SETFOREGROUND, MB_TOPMOST, MB_YESNO, MessageBoxW,
    };
    let title = windows::core::HSTRING::from(tr("Reshot: Print Screen is taken by Windows"));
    let text = windows::core::HSTRING::from(tr(
        "Windows sends the Print Screen key to its Snipping Tool, so Reshot never receives it and the hotkey does nothing.\n\nTurn off this Windows shortcut now? It is Settings > Accessibility > Keyboard > \"Use the Print screen key to open screen capture\".\n\nIf you choose No, pick another hotkey in Reshot settings, for example Ctrl+PrtScn.",
    ));
    // SAFETY: plain modal message box with no owner.
    let answer = unsafe {
        MessageBoxW(None, &text, &title, MB_YESNO | MB_ICONWARNING | MB_SETFOREGROUND | MB_TOPMOST)
    };
    if answer != IDYES {
        log::info!("Hotkey: the user kept the Windows Print Screen shortcut.");
        return false;
    }
    match reshot_platform::print_screen::release_from_snipping() {
        Ok(()) => log::info!("Hotkey: turned off the Windows Print Screen shortcut at the user's request."),
        Err(e) => log::error!("Hotkey: {e:#}"),
    }
    true
}

fn register_main(shell: &Shell, text: &str) -> u32 {
    match HotkeyDefinition::parse(text) {
        Ok(def) => {
            if def.is_bare_print_screen() && reshot_platform::print_screen::taken_by_snipping() {
                log::warn!("Hotkey: Windows sends Print Screen to the Snipping Tool; WM_HOTKEY will not arrive until that shortcut is off.");
            }
            if let Err(e) = shell.register_hotkey(HotkeySlot::Main, &def) {
                log::error!("{e}");
                shell.show_balloon(
                    tr("Reshot: hotkey unavailable"),
                    &trf("Could not register '{hotkey}'. It may be in use by another app. Pick another in Settings.", &[("hotkey", text)]),
                    BalloonIcon::Warning,
                );
            }
            def.virtual_key
        }
        Err(e) => {
            log::error!("Hotkey: cannot parse '{text}': {e}");
            0
        }
    }
}

fn register_audio(shell: &Shell, text: &str) {
    shell.unregister_hotkey(HotkeySlot::Audio);
    if text.trim().is_empty() {
        return;
    }
    match HotkeyDefinition::parse(text) {
        Ok(def) => {
            if let Err(e) = shell.register_hotkey(HotkeySlot::Audio, &def) {
                log::error!("{e}");
            }
        }
        Err(e) => log::error!("Audio hotkey: cannot parse '{text}': {e}"),
    }
}

/// Fonts and how text is laid out: everything a window needs before it is opened.
pub fn init_look(cx: &mut App) {
    crate::assets::register_fonts(cx);
    // Lists scroll as they do in a browser: the wheel glides, 100 px a notch of three lines, and
    // the middle button pans. Both come with the GPUI fork (F26 and F32 in its NEMORA.md).
    cx.set_global(gpui_kit::WheelMotion {
        line: gpui_kit::px(100.0 / 3.0),
        elapsed: |since, cx| {
            win::animations_enabled().then(|| cx.background_executor().now().saturating_duration_since(since))
        },
    });
    gpui_kit::MiddleClickAutoscroll::init(cx);
}

/// The app's state for the debug stand: no tray, no hotkeys, settings that are never saved.
#[cfg(debug_assertions)]
pub fn init_for_stand(cx: &mut App, settings: SettingsService, shell: Shell) {
    cx.set_global(ReshotApp {
        settings,
        shell,
        _single: None,
        capture: Arc::new(ScreenCaptureService::new()),
        session: SessionStateMachine::new(),
        paused: false,
        main_vk: 0,
        hold_detecting: false,
        press_generation: 0,
        capture_generation: 0,
        overlay: None,
    });
}

#[cfg(debug_assertions)]
pub fn set_videos_folder_for_stand(cx: &mut App, folder: &str) {
    cx.global_mut::<ReshotApp>().settings.current_mut().paths.videos = folder.into();
}

pub fn init(
    cx: &mut App,
    resident: Resident,
    events: async_channel::Receiver<ShellEvent>,
    initial_event: Option<ShellEvent>,
    capture_now: bool,
    settings_now: Option<String>,
) {
    let Resident { settings, shell, single, main_vk } = resident;

    init_look(cx);

    let app = ReshotApp {
        settings,
        shell,
        _single: Some(single),
        capture: Arc::new(ScreenCaptureService::new()),
        session: SessionStateMachine::new(),
        paused: false,
        main_vk,
        hold_detecting: false,
        press_generation: 0,
        capture_generation: 0,
        overlay: None,
    };
    cx.set_global(app);
    cx.on_window_closed(on_window_closed).detach();

    cx.spawn(async move |cx: &mut AsyncApp| {
        // Keep the event which woke the UI ahead of clicks queued during UI startup.
        if let Some(event) = initial_event {
            cx.update(|cx| on_shell_event(event, cx));
        }
        while let Ok(event) = events.recv().await {
            cx.update(|cx| on_shell_event(event, cx));
        }
    })
    .detach();

    if capture_now {
        cx.spawn(async move |cx: &mut AsyncApp| {
            cx.update(|cx| capture(cx, "cli --capture"));
        })
        .detach();
    }
    // Debug builds: `--preview-track-prompt` opens the audio-track prompt with no recording
    // behind it, to look at; closing it decides nothing. `--preview-radial` opens the radial
    // menu at the cursor in its click mode, as if its key had been tapped.
    #[cfg(debug_assertions)]
    {
        let has = |flag: &str| std::env::args().any(|a| a.eq_ignore_ascii_case(flag));
        if has("--preview-track-prompt") {
            cx.spawn(async move |cx: &mut AsyncApp| {
                cx.update(crate::recording::preview_track_prompt);
            })
            .detach();
        }
        // `--bench-video` records a 1920x1080 area of the primary monitor and
        // `--bench-audio` records audio from the settings' sources, with no UI, to measure
        // what a recording costs. Stopped by killing the process.
        if has("--bench-video") {
            cx.spawn(async move |cx: &mut AsyncApp| {
                cx.update(|cx| {
                    let p = win::primary_monitor_bounds();
                    let rect = win::PxRect { left: p.left, top: p.top, right: p.left + 1920, bottom: p.top + 1080 };
                    crate::recording::start_video(cx, rect, None);
                });
            })
            .detach();
        }
        // `--bench-cycles` opens and closes the overlay eight times, 3 s each, to see
        // whether memory comes back after a session.
        if has("--bench-cycles") {
            cx.spawn(async move |cx: &mut AsyncApp| {
                for _ in 0..8 {
                    cx.update(|cx| capture(cx, "bench"));
                    cx.background_executor().timer(Duration::from_secs(3)).await;
                    cx.update(|cx| {
                        if let Some(h) = cx.global::<ReshotApp>().overlay {
                            let _ = h.update(cx, |o, window, cx| o.bench_close(window, cx));
                        }
                    });
                    cx.background_executor().timer(Duration::from_secs(3)).await;
                }
                log::info!("Bench: cycles done.");
            })
            .detach();
        }
        // `--bench-mem` walks the steps of a screenshot session 5 s apart, logging each, so
        // an outside sampler can tell which step leaves memory behind.
        if has("--bench-mem") {
            cx.spawn(async move |cx: &mut AsyncApp| {
                let wait = || Duration::from_secs(5);
                cx.background_executor().timer(wait()).await;
                log::info!("Bench: step 1, capture only.");
                let service = cx.update(|cx| cx.global::<ReshotApp>().capture.clone());
                drop(cx.background_executor().spawn(async move { service.snapshot_all_monitors() }).await);
                cx.background_executor().timer(wait()).await;
                log::info!("Bench: step 2, font catalogue.");
                reshot_core::fonts::warmup();
                cx.background_executor().timer(wait()).await;
                for n in 3..6 {
                    log::info!("Bench: step {n}, overlay open.");
                    cx.update(|cx| capture(cx, "bench"));
                    cx.background_executor().timer(wait()).await;
                    log::info!("Bench: step {n}, overlay closed.");
                    cx.update(|cx| {
                        if let Some(h) = cx.global::<ReshotApp>().overlay {
                            let _ = h.update(cx, |o, window, cx| o.bench_close(window, cx));
                        }
                    });
                    cx.background_executor().timer(wait()).await;
                }
                log::info!("Bench: done.");
            })
            .detach();
        }
        if has("--bench-audio") {
            cx.spawn(async move |cx: &mut AsyncApp| {
                cx.update(crate::recording::toggle_audio_from_settings);
            })
            .detach();
        }
        if has("--preview-recording-hud") {
            cx.spawn(async move |cx: &mut AsyncApp| {
                cx.update(|cx| crate::recording::preview_recording_hud(cx, true));
            })
            .detach();
        }
        if has("--preview-update") {
            cx.spawn(async move |cx: &mut AsyncApp| {
                cx.update(crate::updater::preview);
            })
            .detach();
        }
        if has("--preview-radial") {
            cx.spawn(async move |cx: &mut AsyncApp| {
                cx.update(|cx| crate::radial::open(cx, 0));
            })
            .detach();
        }
    }
    if let Some(tab) = settings_now {
        cx.spawn(async move |cx: &mut AsyncApp| {
            cx.update(|cx| crate::settings_window::open_tab(cx, &tab));
        })
        .detach();
    }
    log::info!("UI started.");
}

impl ReshotApp {
    fn register_main_hotkey(&mut self, text: &str) {
        self.main_vk = register_main(&self.shell, text);
    }

    fn register_audio_hotkey(&mut self, text: &str) {
        register_audio(&self.shell, text);
    }
}

fn on_shell_event(event: ShellEvent, cx: &mut App) {
    match event {
        ShellEvent::Hotkey(HotkeySlot::Main) => on_hotkey(cx),
        ShellEvent::Hotkey(HotkeySlot::Audio) => crate::recording::toggle_audio_from_settings(cx),
        ShellEvent::TrayCapture => capture(cx, "tray"),
        ShellEvent::TraySettings => open_settings(cx),
        ShellEvent::TrayPause(paused) => set_paused(cx, paused),
        ShellEvent::TrayQuit => quit(cx),
        ShellEvent::SecondInstance => {
            log::info!("SingleInstance: another launch was redirected here.");
            balloon(cx, tr("Reshot is already running"), tr("It lives in the tray."), BalloonIcon::Info);
        }
        ShellEvent::UpdateAvailable => crate::updater::on_available(cx),
    }
}

/// Main hotkey pressed. A quick tap is a screenshot; holding it past [`HOLD_THRESHOLD`] opens
/// the radial menu. Telling them apart needs key-up, which RegisterHotKey does not give, so
/// the key is polled while it is held, and only then.
fn on_hotkey(cx: &mut App) {
    // The settings window is recording a new binding: the press is its input, not a capture.
    if crate::settings_window::is_capturing_hotkey(cx) {
        return;
    }
    let recording = crate::recording::is_active(cx);
    let app = cx.global::<ReshotApp>();
    let hold_detecting = app.hold_detecting;
    // Logged before every guard below: each is a silent return, and this line tells "the
    // hotkey never arrived" apart from "it arrived and was swallowed".
    log::info!(
        "Hotkey pressed [overlay={}, holdDetecting={}, recording={recording}].",
        app.overlay.is_some(),
        app.hold_detecting,
    );
    // Recording: the hotkey is the Stop control, no menu.
    if recording {
        crate::recording::stop(cx);
        return;
    }
    // The overlay is already up: pull it back in front. A game that took the foreground back is
    // exactly when the user presses again.
    if bring_overlay_back(cx, true) || hold_detecting {
        return;
    }
    let app = cx.global::<ReshotApp>();
    let (vk, service) = (app.main_vk, app.capture.clone());
    if vk == 0 {
        capture(cx, "hotkey");
        return;
    }
    let generation = {
        let app = cx.global_mut::<ReshotApp>();
        app.hold_detecting = true;
        app.press_generation += 1;
        app.press_generation
    };
    // Nothing is captured until the press is known to be a tap: opening a capture session
    // takes the cursor off its hardware plane, one visible blink, and a hold never needs
    // a frame at all.
    // The graphics device can be made meanwhile, though: that shows nowhere.
    cx.background_spawn(async move { service.prepare() }).detach();
    let started = Instant::now();
    cx.spawn(async move |cx: &mut AsyncApp| {
        loop {
            cx.background_executor().timer(HOLD_POLL).await;
            let down = win::is_key_down(vk);
            let held = started.elapsed() >= HOLD_THRESHOLD;
            if down && !held {
                continue;
            }
            cx.update(|cx| {
                let app = cx.global_mut::<ReshotApp>();
                if app.press_generation != generation {
                    return; // superseded by a newer press; that one owns the outcome
                }
                app.hold_detecting = false;
                if down {
                    log::info!("Hotkey held: radial menu.");
                    let service = app.capture.clone();
                    cx.background_executor().spawn(async move { service.discard_prepared() }).detach();
                    crate::radial::open(cx, vk);
                } else {
                    capture(cx, "hotkey tap");
                }
            });
            break;
        }
    })
    .detach();
}

/// Freezes every monitor on a worker thread, then opens the overlay. Device creation plus the
/// wait for the first frame is the bulk of hotkey-to-overlay time; on the UI thread it froze
/// the app instead of merely delaying it.
pub fn capture(cx: &mut App, source: &'static str) {
    // While recording, any capture request is the Stop control (SPEC §10).
    if crate::recording::is_active(cx) {
        log::info!("Stop recording via {source}.");
        crate::recording::stop(cx);
        return;
    }
    // Already up: bring it back in front instead of starting a second session.
    if bring_overlay_back(cx, false) {
        return;
    }
    let app = cx.global_mut::<ReshotApp>();
    if !app.session.try_transition(SessionState::Capturing) {
        return;
    }
    app.capture_generation += 1;
    let generation = app.capture_generation;
    let service = app.capture.clone();
    log::info!("Capture requested ({source}).");
    let started = Instant::now();
    cx.spawn(async move |cx: &mut AsyncApp| {
        let result = cx.background_executor().spawn(async move { service.snapshot_all_monitors() }).await;
        cx.update(|cx| {
            let app = cx.global_mut::<ReshotApp>();
            if app.capture_generation != generation {
                log::info!("Capture: dropped a superseded frame.");
                return;
            }
            match result {
                Ok(frame) => {
                    log::info!("Capture: {}x{} in {} ms.", frame.width, frame.height, started.elapsed().as_millis());
                    let settings = app.settings.current().clone();
                    let handle = Overlay::open(frame, settings, cx);
                    let app = cx.global_mut::<ReshotApp>();
                    app.overlay = handle;
                    if app.overlay.is_some() {
                        app.session.try_transition(SessionState::Selecting);
                    } else {
                        app.session.reset();
                    }
                }
                Err(e) => {
                    log::error!("Capture failed: {e:#}");
                    app.session.reset();
                    app.shell.show_balloon(tr("Reshot: capture failed"), &format!("{e}"), BalloonIcon::Error);
                }
            }
        });
    })
    .detach();
}

/// Puts an open overlay back in front; `false` when none is open.
fn bring_overlay_back(cx: &mut App, invasive: bool) -> bool {
    let Some(overlay) = cx.global::<ReshotApp>().overlay else { return false };
    let Ok(hwnd) = overlay.update(cx, |_, window, _| {
        window.activate_window();
        winutil::hwnd(window)
    }) else {
        log::warn!("Overlay: its window is gone; starting anew.");
        overlay_closed(cx);
        return false;
    };
    if let Some(raw) = hwnd.map(|h| h.0 as isize) {
        winutil::after_update(cx, move || {
            win::force_foreground(win::hwnd(raw), invasive);
        });
    }
    true
}

/// A window has closed, by whatever way: Escape, an export, Alt+F4. If it was the overlay, the
/// next press of the hotkey may open another.
fn on_window_closed(cx: &mut App, window: gpui_kit::WindowId) {
    if cx.global::<ReshotApp>().overlay.is_some_and(|o| o.window_id() == window) {
        overlay_closed(cx);
    }
}

fn overlay_closed(cx: &mut App) {
    let app = cx.global_mut::<ReshotApp>();
    app.overlay = None;
    app.session.reset();
}

pub fn set_paused(cx: &mut App, paused: bool) {
    let app = cx.global_mut::<ReshotApp>();
    app.paused = paused;
    app.shell.set_paused(paused);
    if paused {
        app.shell.unregister_hotkey(HotkeySlot::Main);
        app.shell.show_balloon("Reshot", tr("Hotkey paused."), BalloonIcon::Info);
        log::info!("Hotkey paused by user.");
    } else {
        let hotkey = app.settings.current().hotkey.clone();
        app.register_main_hotkey(&hotkey);
        app.shell.show_balloon("Reshot", tr("Hotkey resumed."), BalloonIcon::Info);
        log::info!("Hotkey resumed by user.");
    }
}

/// Persists settings from the settings window and re-applies the ones that act live.
pub fn apply_settings(cx: &mut App, updated: AppSettings) {
    let app = cx.global_mut::<ReshotApp>();
    let old = app.settings.current().clone();
    app.settings.update(updated.clone());
    if old.language != updated.language {
        reshot_core::i18n::apply(&updated.language);
        log::info!("Settings: interface language {}.", reshot_core::i18n::current().code);
    }
    if !old.audio_hotkey.eq_ignore_ascii_case(&updated.audio_hotkey) {
        app.register_audio_hotkey(&updated.audio_hotkey);
    }
    // A paused hotkey stays paused; it picks up the new binding on resume.
    if !app.paused && !old.hotkey.eq_ignore_ascii_case(&updated.hotkey) {
        app.shell.unregister_hotkey(HotkeySlot::Main);
        app.register_main_hotkey(&updated.hotkey);
        // Picked by hand, so ask even if startup was once told No. Off the UI thread: the
        // message box is modal and would freeze every window while it waits.
        if print_screen_conflict(&updated.hotkey) {
            std::thread::spawn(|| {
                ask_release_print_screen();
            });
        }
    }
    crate::updater::set_enabled(updated.update.auto);
    log::info!("Settings updated from the settings window.");

    if old.autostart == updated.autostart && old.autostart_elevated == updated.autostart_elevated {
        return;
    }
    // The elevated lane may raise UAC and wait on schtasks, so it runs off the UI thread.
    let (enabled, wanted) = (updated.autostart, updated.autostart_elevated);
    cx.spawn(async move |cx: &mut AsyncApp| {
        let elevated = cx.background_spawn(async move { autostart::apply(enabled, wanted, true) }).await;
        if elevated == wanted {
            return;
        }
        // The checkbox must not claim something Windows never agreed to.
        cx.update(|cx| {
            let app = cx.global_mut::<ReshotApp>();
            app.settings.current_mut().autostart_elevated = elevated;
            app.settings.save();
            if !elevated {
                app.shell.show_balloon(
                    tr("Reshot: starting normally"),
                    tr("Administrator startup was not enabled. It requires a protected all-users installation in Program Files and Windows permission. Reshot will start normally."),
                    BalloonIcon::Warning,
                );
            }
        });
    })
    .detach();
}

/// A capture session or a recording is on screen: nothing else should pop up now.
pub fn is_busy(cx: &App) -> bool {
    cx.global::<ReshotApp>().overlay.is_some() || crate::recording::is_active(cx)
}

pub fn open_settings(cx: &mut App) {
    crate::settings_window::open(cx);
}

pub fn quit(cx: &mut App) {
    log::info!("Quit requested.");
    // A recording in flight is finalised rather than thrown away.
    crate::recording::shutdown(cx);
    cx.quit();
}

/// A tray balloon, for anything that has to tell the user something without a window.
pub fn balloon(cx: &App, title: &str, text: &str, icon: BalloonIcon) {
    cx.global::<ReshotApp>().shell.show_balloon(title, text, icon);
}
