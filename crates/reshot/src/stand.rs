//! Debug builds only: `reshot --stand <scene> [steps…]` draws one of Reshot's windows without
//! showing it, sends it input and writes what it drew to a PNG, or times it. The tray, the
//! hotkeys, the settings file, the cursor and the foreground are never touched, so it is safe
//! to run next to an installed Reshot and while someone works at the machine.
//!
//! Scenes: `overlay[:WxH]`, `settings[:tab]`, `radial`, `hud`, `corners`, `update`, `tracks`,
//! `record:FOLDER` (really records the primary monitor's corner of 320x240 there, no sound;
//! `record-sound:FOLDER` with what the computer plays).
//! Steps, in order, coordinates in logical pixels of the window:
//!
//! - `move:X,Y`, `down:X,Y`, `up:X,Y`, `click:X,Y`, `double:X,Y`, `right:X,Y`
//! - `drag:X,Y,X,Y` press, go there in ten moves, let go; `hold:X,Y` the right button, not let go
//! - `key:ctrl-a`, `type:some text`, `wheel:LINES`, `wait:MS`
//! - `shot:FILE.png` the window over a plain backdrop
//! - `bench:X,Y,X,Y,N` N mouse moves along that line, each drawn, and what a frame costs;
//!   `time:STEP` what one other step takes, drawing included
//! - `recording:stop` as the hotkey does, `recording:quit` as leaving Reshot does
//! - `set:hide-overlay` and the like: see [`setting`]; `--log` prints what Reshot logs

use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use gpui_kit::{
    AnyWindowHandle, App, AsyncApp, KeyUpEvent, Keystroke, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, OperatingSystem, Pixels, PlatformInput, Point, ScrollDelta, ScrollEvent, Window, point, px,
};
use reshot_capture::{CapturedFrame, CapturedMonitor};
use reshot_core::export;
use reshot_core::settings::{AppSettings, SettingsService};
use reshot_platform::shell::Shell;
use reshot_platform::win::{self, PxRect};
use reshot_recording::AudioSources;

use crate::{app, assets, overlay, radial, recording, settings_window, updater, winutil};

/// Runs the stand when the arguments ask for it; `false` starts Reshot as usual.
pub fn run() -> bool {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(at) = args.iter().position(|a| a == "--stand") else { return false };
    let steps = args[at + 1..].to_vec();
    let Some((scene, steps)) = steps.split_first().map(|(s, r)| (s.clone(), r.to_vec())) else {
        eprintln!("--stand takes a scene");
        std::process::exit(2);
    };
    if let Some(lang) = args.iter().find_map(|a| a.strip_prefix("--lang=")) {
        reshot_core::i18n::apply(lang);
    }
    winutil::set_on_stand();
    if args.iter().any(|a| a == "--log") {
        log::set_boxed_logger(Box::new(Stdout)).map(|()| log::set_max_level(log::LevelFilter::Info)).ok();
    }
    gpui_kit::application().with_assets(assets::Assets).with_quit_mode(gpui_kit::QuitMode::Explicit).run(move |cx| {
        gpui_kit::init(cx);
        app::init_look(cx);
        let steps: Vec<String> = steps.into_iter().filter(|s| !s.starts_with("--")).collect();
        let mut settings = AppSettings::default();
        for s in steps.iter().filter_map(|s| s.strip_prefix("set:")) {
            setting(&mut settings, s);
        }
        // Never written: the folder of a file that does not exist is not made either.
        let mut service = SettingsService::new(std::env::temp_dir().join("reshot-stand").join("settings.json"));
        *service.current_mut() = settings.clone();
        app::init_for_stand(cx, service, Shell::detached());
        let started = Instant::now();
        if let Err(e) = open(&scene, settings, cx) {
            fail(&e);
        }
        log::info!("Stand: the scene opened in {:.1} ms.", started.elapsed().as_secs_f64() * 1000.0);
        cx.spawn(async move |cx: &mut AsyncApp| {
            for step in steps.iter().filter(|s| !s.starts_with("set:")) {
                if let Err(e) = send(step, cx).await {
                    fail(&e.context(step.clone()));
                }
            }
            std::process::exit(0);
        })
        .detach();
    });
    true
}

/// `--log`: Reshot's own log lines, to the terminal.
struct Stdout;

impl log::Log for Stdout {
    fn enabled(&self, record: &log::Metadata) -> bool {
        record.target().starts_with("reshot")
    }

    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            println!("[{}] {}", record.level(), record.args());
        }
    }

    fn flush(&self) {}
}

fn fail(e: &anyhow::Error) -> ! {
    eprintln!("stand: {e:#}");
    std::process::exit(1);
}

fn setting(s: &mut AppSettings, name: &str) {
    match name {
        "hide-overlay" => s.overlay.hide_from_capture = true,
        "hide-cursor" => {
            s.overlay.hide_from_capture = true;
            s.overlay.hide_cursor_movement = true;
        }
        "click-radial" => s.radial.click_to_choose = true,
        other => eprintln!("stand: no setting {other}"),
    }
}

fn open(scene: &str, settings: AppSettings, cx: &mut App) -> Result<()> {
    let (name, value) = scene.split_once(':').unwrap_or((scene, ""));
    let size = value.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)));
    match name {
        "overlay" => {
            let (w, h) = size.unwrap_or((1600, 900));
            let frame = desktop(w, h);
            let started = Instant::now();
            overlay::Overlay::open(frame, settings, cx).context("the overlay did not open")?;
            log::info!("Stand: the overlay itself in {:.1} ms.", started.elapsed().as_secs_f64() * 1000.0);
        }
        "settings" => settings_window::open_tab(cx, value),
        "radial" => radial::open(cx, 0),
        "hud" => recording::preview_recording_hud(cx, false),
        "corners" => recording::preview_recording_hud(cx, true),
        "update" => updater::preview(cx),
        "tracks" => recording::preview_track_prompt(cx),
        "record" | "record-sound" => {
            app::set_videos_folder_for_stand(cx, value);
            let p = win::primary_monitor_bounds();
            let rect = PxRect { left: p.left, top: p.top, right: p.left + 320, bottom: p.top + 240 };
            let sources = AudioSources { system_full: name == "record-sound", ..Default::default() };
            recording::start_video_with(cx, rect, None, Some(sources));
        }
        other => bail!("no scene {other}"),
    }
    Ok(())
}

/// A stand-in for a frozen desktop: a soft gradient, a white "document" with dark lines and
/// saturated blocks, so dimming, colours and anti-aliasing all show.
fn desktop(w: u32, h: u32) -> CapturedFrame {
    let mut px = vec![255u8; (w * h * 4) as usize];
    for (i, p) in px.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = (i as u32 % w, i as u32 / w);
        let c = if (w / 10..w / 2).contains(&x) && (h / 10..h * 8 / 10).contains(&y) {
            if (y / 11).is_multiple_of(2) && x % 97 > 14 { [40, 40, 44] } else { [250, 250, 250] }
        } else if (x / 90 + y / 90).is_multiple_of(7) {
            [(x % 256) as u8, 150, (y % 256) as u8]
        } else {
            [(120 + x * 80 / w) as u8, (90 + y * 90 / h) as u8, 70]
        };
        p[..3].copy_from_slice(&c);
    }
    let monitor = CapturedMonitor { left: 0, top: 0, width: w, height: h, is_primary: true, name: "stand".into() };
    CapturedFrame { pixels_bgra: px, width: w, height: h, stride: w as usize * 4, virtual_left: 0, virtual_top: 0, monitors: vec![monitor] }
}

/// The window opened last: a scene may open more than one.
fn window(cx: &App) -> Result<AnyWindowHandle> {
    cx.windows().last().copied().context("no window is open")
}

fn numbers<const N: usize>(s: &str) -> Result<[f32; N]> {
    let v: Vec<f32> = s.split(',').map(|n| n.trim().parse::<f32>()).collect::<Result<_, _>>()?;
    v.try_into().map_err(|_| anyhow::anyhow!("takes {N} numbers"))
}

async fn send(step: &str, cx: &mut AsyncApp) -> Result<()> {
    let (step, timed) = step.strip_prefix("time:").map_or((step, false), |s| (s, true));
    let started = Instant::now();
    perform(step, cx).await?;
    if timed {
        println!("time: {step} {:.2} ms", started.elapsed().as_secs_f64() * 1000.0);
    }
    Ok(())
}

async fn perform(step: &str, cx: &mut AsyncApp) -> Result<()> {
    let (name, value) = step.split_once(':').unwrap_or((step, ""));
    if name == "wait" {
        cx.background_executor().timer(Duration::from_millis(value.parse()?)).await;
    }
    if name == "recording" {
        cx.update(|cx| match value {
            "stop" => recording::stop(cx),
            _ => recording::shutdown(cx),
        });
    }
    if matches!(name, "wait" | "recording") && cx.update(|cx| window(cx).is_err()) {
        return Ok(()); // nothing to draw
    }
    let (name, value) = (name.to_owned(), value.to_owned());
    cx.update(|cx| {
        let handle = window(cx)?;
        handle.update(cx, |_, window, cx| -> Result<()> {
            draw(window, cx);
            let at = |s: &str| numbers::<2>(s).map(|[x, y]| point(px(x), px(y)));
            match name.as_str() {
                "wait" | "recording" => {}
                "move" => moved(at(&value)?, None, window, cx),
                "down" => press(MouseButton::Left, at(&value)?, 1, window, cx),
                "hold" => press(MouseButton::Right, at(&value)?, 1, window, cx),
                "up" => release(MouseButton::Left, at(&value)?, 1, window, cx),
                "click" => click(MouseButton::Left, at(&value)?, 1, window, cx),
                "right" => click(MouseButton::Right, at(&value)?, 1, window, cx),
                "double" => {
                    click(MouseButton::Left, at(&value)?, 1, window, cx);
                    click(MouseButton::Left, at(&value)?, 2, window, cx);
                }
                "drag" => {
                    let [x, y, tx, ty] = numbers(&value)?;
                    press(MouseButton::Left, point(px(x), px(y)), 1, window, cx);
                    for i in 1..=10 {
                        let t = i as f32 / 10.0;
                        moved(point(px(x + (tx - x) * t), px(y + (ty - y) * t)), Some(MouseButton::Left), window, cx);
                        draw(window, cx);
                    }
                    release(MouseButton::Left, point(px(tx), px(ty)), 1, window, cx);
                }
                "key" => {
                    let keystroke = match Keystroke::parse_with_os(&value, OperatingSystem::Windows) {
                        Ok(k) => k,
                        Err(_) => bail!("no key {value}"),
                    };
                    window.dispatch_keystroke(keystroke.clone(), cx);
                    window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke }), cx);
                }
                "type" => {
                    for letter in value.chars() {
                        let key = if letter == ' ' { "space".to_owned() } else { letter.to_lowercase().to_string() };
                        let keystroke = Keystroke { key, key_char: Some(letter.to_string()), ..Default::default() };
                        window.dispatch_keystroke(keystroke, cx);
                        draw(window, cx);
                    }
                }
                "wheel" => {
                    let delta = ScrollDelta::Lines(point(0.0, value.parse()?));
                    let event = ScrollEvent { position: window.mouse_position(), delta, ..Default::default() };
                    window.dispatch_event(PlatformInput::Scroll(event), cx);
                }
                "shot" => shot(Path::new(&value), window)?,
                "bench" => {
                    let [x, y, tx, ty, n] = numbers(&value)?;
                    bench([x, y, tx, ty], n as usize, window, cx);
                }
                other => bail!("no step {other}"),
            }
            draw(window, cx);
            Ok(())
        })?
    })
}

fn draw(window: &mut Window, cx: &mut App) {
    window.refresh();
    window.draw(cx).clear(cx);
}

fn moved(position: Point<Pixels>, pressed_button: Option<MouseButton>, window: &mut Window, cx: &mut App) {
    let event = MouseMoveEvent { position, pressed_button, modifiers: Modifiers::default() };
    window.dispatch_event(PlatformInput::MouseMove(event), cx);
}

fn press(button: MouseButton, position: Point<Pixels>, click_count: usize, window: &mut Window, cx: &mut App) {
    moved(position, None, window, cx);
    draw(window, cx);
    let event = MouseDownEvent { button, position, modifiers: Modifiers::default(), click_count, first_mouse: false };
    window.dispatch_event(PlatformInput::MouseDown(event), cx);
    draw(window, cx);
}

fn release(button: MouseButton, position: Point<Pixels>, click_count: usize, window: &mut Window, cx: &mut App) {
    let event = MouseUpEvent { button, position, modifiers: Modifiers::default(), click_count };
    window.dispatch_event(PlatformInput::MouseUp(event), cx);
}

fn click(button: MouseButton, position: Point<Pixels>, count: usize, window: &mut Window, cx: &mut App) {
    press(button, position, count, window, cx);
    release(button, position, count, window, cx);
    draw(window, cx);
}

/// `count` moves back and forth along a line, the button as the window last saw it: hold it
/// with `down:` first to time a stroke or a drag. Prints what the input and the draw took.
fn bench([x, y, tx, ty]: [f32; 4], count: usize, window: &mut Window, cx: &mut App) {
    let mut took: Vec<Duration> = Vec::with_capacity(count);
    for i in 0..count {
        let phase = (i as f32 / 60.0).fract() * 2.0;
        let t = if phase > 1.0 { 2.0 - phase } else { phase };
        let started = Instant::now();
        moved(point(px(x + (tx - x) * t), px(y + (ty - y) * t)), None, window, cx);
        window.draw(cx).clear(cx);
        took.push(started.elapsed());
    }
    took.sort();
    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
    let mean = took.iter().sum::<Duration>() / took.len().max(1) as u32;
    println!("bench: {count} frames, mean {:.3} ms, median {:.3}, p95 {:.3}, worst {:.3}",
        ms(mean), ms(took[took.len() / 2]), ms(took[took.len() * 95 / 100]), ms(took[took.len() - 1]));
}

/// Over a plain backdrop, as the windows are translucent and their pixels premultiplied.
fn shot(path: &Path, window: &mut Window) -> Result<()> {
    const BACKDROP: [u16; 3] = [0x38, 0x40, 0x50];
    let mut image = window.render_to_image()?;
    for p in image.pixels_mut() {
        let a = 255 - u16::from(p.0[3]);
        for (c, b) in p.0[..3].iter_mut().zip(BACKDROP) {
            *c = (u16::from(*c) + b * a / 255).min(255) as u8;
        }
        p.0[3] = 255;
        p.0.swap(0, 2);
    }
    let (w, h) = (image.width(), image.height());
    let bitmap = export::bitmap_from_bgra(w as i32, h as i32, w as usize * 4, image.as_raw());
    let png = export::encode(&bitmap, export::ImageFormat::Png, 100).context("encoding the picture")?;
    std::fs::write(path, png).with_context(|| format!("writing {}", path.display()))?;
    println!("shot: {w}x{h} {}", path.display());
    Ok(())
}
