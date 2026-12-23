//! Automatic updates (ARCHITECTURE §10). A background thread asks GitHub for the latest
//! release a little after startup and twice a day after that. A newer one is offered in a
//! VGUI panel in the corner above the tray, which stays until the user picks Update or Later.
//!
//! Update downloads the release's installer, checks it against the SHA-256 GitHub reports,
//! and runs it silently into the same folder and mode. The installer closes Reshot through
//! Restart Manager, replaces the files and starts it again. A portable or developer copy is
//! never overwritten: there the panel opens the release page instead.

use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context as _, Result};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext, AsyncApp, Context, FontWeight, Global, InteractiveElement, IntoElement, ParentElement, Render,
    StatefulInteractiveElement, Styled, Window, WindowHandle, div, px, relative, rgb, rgba, svg,
};
use reshot_core::i18n::{tr, trf};
use reshot_core::update::{self, Release, Version};
use reshot_platform::installer::{self, HeldFile, Installation};
use reshot_platform::shell::ShellEvent;
use reshot_platform::win::{self, PxRect};

use crate::settings_window::vgui;
use crate::{theme, winutil};

/// After startup the network may not be up yet, the more so right after Windows signs in.
const FIRST_CHECK: Duration = Duration::from_secs(20);
/// Waits after a failed check: a boot without network gets a few more tries soon.
const RETRIES: [Duration; 3] = [Duration::from_secs(60), Duration::from_secs(5 * 60), Duration::from_secs(30 * 60)];
/// A machine that is never restarted still hears about a release within a day.
const RECHECK: Duration = Duration::from_secs(12 * 60 * 60);
/// While a capture or a recording is on screen the offer waits, so it is never in a shot.
const BUSY_RETRY: Duration = Duration::from_secs(5);
const MAX_JSON: u64 = 1 << 20;

const WIDTH: f32 = 340.0;

static ENABLED: AtomicBool = AtomicBool::new(true);
/// The release waiting to be shown.
static PENDING: Mutex<Option<Release>> = Mutex::new(None);
/// The newest version offered in this session; a later check offers only something newer.
static OFFERED: Mutex<Option<Version>> = Mutex::new(None);

fn current_version() -> Version {
    // Debug builds can pretend to be older, to see the offer against the real latest release.
    let pretend = cfg!(debug_assertions).then(|| std::env::var("RESHOT_UPDATE_PRETEND").ok()).flatten();
    pretend.as_deref().and_then(Version::parse).or_else(|| Version::parse(env!("CARGO_PKG_VERSION"))).unwrap_or(Version(0, 0, 0))
}

fn user_agent() -> String {
    format!("Reshot/{}", env!("CARGO_PKG_VERSION"))
}

/// Starts the checker. Developer builds only check with `RESHOT_UPDATE_PRETEND` set, so a
/// debug run never offers to install over itself.
pub fn start(enabled: bool, events: async_channel::Sender<ShellEvent>) {
    ENABLED.store(enabled, Ordering::Relaxed);
    let dev = cfg!(debug_assertions);
    if dev && std::env::var_os("RESHOT_UPDATE_PRETEND").is_none() {
        return;
    }
    let first = if dev { Duration::from_secs(2) } else { FIRST_CHECK };
    let spawned = std::thread::Builder::new().name("reshot-update".into()).spawn(move || {
        std::thread::sleep(first);
        let mut failures = 0usize;
        loop {
            let wait = if !ENABLED.load(Ordering::Relaxed) {
                RECHECK
            } else {
                match check() {
                    Ok(found) => {
                        failures = 0;
                        if let Some(release) = found {
                            log::info!("Update: {} is available.", release.version);
                            *PENDING.lock().unwrap() = Some(release);
                            if events.try_send(ShellEvent::UpdateAvailable).is_err() {
                                return; // the app is shutting down
                            }
                        }
                        RECHECK
                    }
                    Err(e) => {
                        log::warn!("Update: check failed: {e:#}");
                        failures += 1;
                        RETRIES.get(failures - 1).copied().unwrap_or(RECHECK)
                    }
                }
            };
            std::thread::sleep(wait);
        }
    });
    if let Err(e) = spawned {
        log::error!("Update: could not start the checker: {e}");
    }
}

/// Follows the "Check for updates automatically" setting without a restart.
pub fn set_enabled(enabled: bool) {
    ENABLED.store(enabled, Ordering::Relaxed);
}

/// The latest release, when it is newer than this build and than anything offered already.
fn check() -> Result<Option<Release>> {
    let body = reshot_platform::http::get(update::LATEST_URL, &user_agent(), "application/vnd.github+json", MAX_JSON)?;
    let release = update::parse_release(std::str::from_utf8(&body)?).map_err(anyhow::Error::msg)?;
    let offered = *OFFERED.lock().unwrap();
    let newer = update::is_newer(&release, current_version()) && offered.is_none_or(|o| release.version > o);
    Ok(newer.then_some(release))
}

struct Popup(Option<WindowHandle<UpdatePopup>>);
impl Global for Popup {}

/// The checker found something: show it, unless a capture or a recording is on screen.
pub fn on_available(cx: &mut App) {
    let Some(release) = PENDING.lock().unwrap().clone() else { return };
    if crate::app::is_busy(cx) {
        cx.spawn(async move |cx: &mut AsyncApp| {
            cx.background_executor().timer(BUSY_RETRY).await;
            cx.update(on_available);
        })
        .detach();
        return;
    }
    PENDING.lock().unwrap().take();
    show(release, installer::current(), cx);
}

fn show(release: Release, installation: Option<Installation>, cx: &mut App) {
    let open = cx.try_global::<Popup>().and_then(|p| p.0);
    if let Some(handle) = open
        && handle.update(cx, |_, window, _| window.remove_window()).is_ok()
    {
        log::info!("Update: replacing the open offer with a newer one.");
    }
    *OFFERED.lock().unwrap() = Some(release.version);
    let handle = UpdatePopup::open(release, installation, cx);
    cx.set_global(Popup(handle));
}

/// Debug builds, `--preview-update`: the panel with a made-up release, to look at.
#[cfg(debug_assertions)]
pub fn preview(cx: &mut App) {
    let v = current_version();
    let release = Release {
        version: Version(v.0, v.1, v.2 + 1),
        page: "https://github.com/reteren/Reshot/releases".into(),
        notes: vec![
            "Search with Google Lens: button right of the mic, or Ctrl+G".into(),
            "Drag the frame line to move the selection, handles to resize it, with any tool".into(),
        ],
        installer: None,
    };
    show(release, None, cx);
}

#[derive(Clone, PartialEq)]
enum Stage {
    Offer,
    Downloading { done: u64, total: u64 },
    Installing,
    Failed(String),
}

enum Progress {
    Downloaded(u64),
    Installing,
    /// The installer ended while Reshot was still running: it never got as far as replacing
    /// the files.
    Ended(u32),
    Failed(String),
}

pub struct UpdatePopup {
    release: Release,
    installation: Option<Installation>,
    stage: Stage,
    cancel: std::sync::Arc<AtomicBool>,
}

impl UpdatePopup {
    fn height(release: &Release) -> f32 {
        // Padding 32, caption 16, headline 15, separator 2, the bottom row 24, and 12 between
        // the blocks; each note is a 15 px line, 4 apart.
        let n = release.notes.len() as f32;
        let notes = if n > 0.0 { 12.0 + n * 15.0 + (n - 1.0) * 4.0 } else { 0.0 };
        32.0 + 16.0 + 12.0 + 15.0 + notes + 12.0 + 2.0 + 12.0 + 24.0
    }

    fn open(release: Release, installation: Option<Installation>, cx: &mut App) -> Option<WindowHandle<Self>> {
        let primary = win::primary_monitor_bounds();
        let work = win::working_area(primary.left + 1, primary.top + 1);
        let scale = winutil::primary_scale(cx);
        let width = (WIDTH * scale).round() as i32;
        let height = (Self::height(&release) * scale).round() as i32;
        let margin = (16.0 * scale).round() as i32;
        let (right, bottom) = (work.right - margin, work.bottom - margin);
        let rect = PxRect { left: right - width, top: bottom - height, right, bottom };
        // Not focused: it comes up while the user is busy with something else, and must not
        // take the keyboard from it.
        let handle = cx
            .open_window_sync(winutil::popup_options(winutil::logical(rect, scale), false), |_, cx| {
                cx.new(|_| UpdatePopup { release, installation, stage: Stage::Offer, cancel: Default::default() })
            })
            .map_err(|e| log::error!("Update: could not open the offer: {e}"))
            .ok()?;
        if let Some(hwnd) = handle.update(cx, |_, window, _| winutil::hwnd(window)).ok().flatten() {
            let raw = hwnd.0 as isize;
            winutil::after_update(cx, move || {
                let hwnd = win::hwnd(raw);
                win::no_frame(hwnd);
                // Kept out of screenshots and recordings, like the rest of Reshot's own UI.
                // Debug builds: RESHOT_PREVIEW_CAPTURABLE leaves it in screenshots, to look at.
                if !(cfg!(debug_assertions) && std::env::var_os("RESHOT_PREVIEW_CAPTURABLE").is_some()) {
                    win::exclude_from_capture(hwnd, true);
                }
                win::place_topmost(hwnd, rect);
            });
        }
        Some(handle)
    }

    fn later(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A download in flight stops; an installer already running carries on.
        self.cancel.store(true, Ordering::Relaxed);
        log::info!("Update: {} put off.", self.release.version);
        window.remove_window();
        cx.defer(|cx| cx.set_global(Popup(None)));
    }

    fn start_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.stage, Stage::Downloading { .. } | Stage::Installing) {
            return;
        }
        let (Some(installation), Some(asset)) = (self.installation.clone(), self.release.installer.clone()) else {
            // A portable copy, or a release that cannot be verified: the page, by hand.
            if let Err(e) = reshot_platform::browser::open_url(&self.release.page) {
                self.stage = Stage::Failed(e.to_string());
                cx.notify();
                return;
            }
            return self.later(window, cx);
        };
        log::info!("Update: installing {} into {} ({}).", self.release.version, installation.dir.display(),
            if installation.all_users { "all users" } else { "this user" });
        self.cancel = Default::default();
        self.stage = Stage::Downloading { done: 0, total: asset.size };
        cx.notify();

        let (tx, rx) = async_channel::unbounded::<Progress>();
        let cancel = self.cancel.clone();
        let spawned = std::thread::Builder::new().name("reshot-update-install".into()).spawn(move || {
            let result = (|| -> Result<u32> {
                let path = download(&asset, &cancel, &tx)?;
                let held = HeldFile::verify(&path, &asset.sha256)?;
                let _ = tx.send_blocking(Progress::Installing);
                let args = update::installer_arguments(&installation.dir.to_string_lossy(), installation.all_users);
                held.run_and_wait(&args)
            })();
            let _ = tx.send_blocking(match result {
                Ok(code) => Progress::Ended(code),
                Err(e) => Progress::Failed(format!("{e:#}")),
            });
        });
        if let Err(e) = spawned {
            self.stage = Stage::Failed(e.to_string());
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(p) = rx.recv().await {
                let stop = this
                    .update(cx, |this, cx| {
                        this.stage = match p {
                            Progress::Downloaded(done) => {
                                let total = match this.stage { Stage::Downloading { total, .. } => total, _ => 0 };
                                Stage::Downloading { done, total }
                            }
                            Progress::Installing => Stage::Installing,
                            Progress::Ended(code) => {
                                log::warn!("Update: the installer ended with code {code} and Reshot is still running.");
                                Stage::Failed(match code {
                                    // Inno Setup: cancelled before or during the installation,
                                    // which is also what declining the UAC prompt gives.
                                    2 | 5 => tr("The update was cancelled.").to_string(),
                                    code => trf("The installer stopped with code {code}.", &[("code", &code.to_string())]),
                                })
                            }
                            Progress::Failed(e) => {
                                log::error!("Update: {e}");
                                Stage::Failed(trf("Update failed: {error}", &[("error", &e)]))
                            }
                        };
                        cx.notify();
                        matches!(this.stage, Stage::Failed(_))
                    })
                    .unwrap_or(true);
                if stop {
                    break;
                }
            }
        })
        .detach();
    }
}

/// Downloads the installer into its own folder in %TEMP%, removing earlier downloads.
fn download(asset: &update::Installer, cancel: &AtomicBool, tx: &async_channel::Sender<Progress>) -> Result<PathBuf> {
    let dir = std::env::temp_dir().join("reshot-update");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).context("could not create the download folder")?;
    let path = dir.join(&asset.name);
    let mut sink = BufWriter::new(std::fs::File::create(&path).context("could not create the download file")?);
    let mut last_percent = u64::MAX;
    let limit = if asset.size > 0 { asset.size } else { 512 << 20 };
    let mut progress = |done: u64| {
        let percent = done * 100 / asset.size.max(1);
        if percent != last_percent {
            last_percent = percent;
            let _ = tx.try_send(Progress::Downloaded(done));
        }
    };
    struct Cancellable<'a, W: Write>(&'a mut W, &'a AtomicBool);
    impl<W: Write> Write for Cancellable<'_, W> {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            if self.1.load(Ordering::Relaxed) {
                return Err(std::io::Error::other("cancelled"));
            }
            self.0.write(b)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            self.0.flush()
        }
    }
    let got = reshot_platform::http::download(&asset.url, &user_agent(), &mut Cancellable(&mut sink, cancel), limit, &mut progress)?;
    sink.flush()?;
    drop(sink);
    if asset.size > 0 && got != asset.size {
        anyhow::bail!("the download is incomplete ({got} of {} bytes)", asset.size);
    }
    Ok(path)
}

impl Render for UpdatePopup {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = matches!(self.stage, Stage::Downloading { .. } | Stage::Installing);
        let installs = self.installation.is_some() && self.release.installer.is_some();
        let label = if installs { tr("Update") } else { tr("Download") };
        let status: Option<String> = match &self.stage {
            Stage::Offer => None,
            Stage::Downloading { done, total } if *total > 0 => {
                Some(trf("Downloading… {percent}%", &[("percent", &(done * 100 / total).to_string())]))
            }
            Stage::Downloading { .. } => Some(trf("Downloading… {percent}%", &[("percent", "0")])),
            Stage::Installing => Some(tr("Installing… Reshot will restart.").to_string()),
            Stage::Failed(e) => Some(e.clone()),
        };
        let fraction = match self.stage {
            Stage::Downloading { done, total } if total > 0 => Some((done as f32 / total as f32).clamp(0.0, 1.0)),
            Stage::Installing => Some(1.0),
            _ => None,
        };
        let failed = matches!(self.stage, Stage::Failed(_));

        let headline = trf(
            "Reshot {version} is available. You have {current}.",
            &[("version", &self.release.version.to_string()), ("current", &current_version().to_string())],
        );
        let notes = div().flex().flex_col().gap(px(4.)).children(
            self.release.notes.iter().map(|n| vgui::text(12., vgui::LINE).truncate().child(format!("•  {n}"))),
        );

        // Status or progress on the left of the buttons, the buttons pinned right.
        let left = div().flex_1().min_w(px(0.)).flex().flex_col().justify_center().gap(px(3.))
            .children(status.map(|s| {
                vgui::text(12., vgui::LINE).truncate().when(failed, |d| d.text_color(rgb(0xF0A08C))).child(s)
            }))
            .children(fraction.map(|f| {
                div().h(px(4.)).w_full().bg(theme::rule_dark()).child(div().h_full().w(relative(f)).bg(theme::accent()))
            }));
        let buttons = div()
            .flex()
            .flex_none()
            .gap(px(6.))
            .child(vgui::button("update-later", tr("Later"), false, false).on_click(cx.listener(|this, _, window, cx| this.later(window, cx))))
            .child(
                vgui::button("update-now", if failed { tr("Retry") } else { label }, false, busy)
                    .on_click(cx.listener(|this, _, window, cx| this.start_update(window, cx))),
            );

        div()
            .size_full()
            .rounded(px(8.))
            .bg(theme::dialog_bg())
            .p(px(16.))
            .flex()
            .flex_col()
            .gap(px(12.))
            .font_family(vgui::FONT)
            .font_weight(FontWeight::THIN)
            .text_size(px(12.))
            .line_height(px(vgui::LINE))
            .text_color(theme::text())
            .child(
                // The settings dialog's caption row, as in the audio-track prompt.
                div()
                    .h(px(16.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div().flex_grow_1().mt(px(2.)).text_size(px(10.)).line_height(px(12.5)).font_weight(FontWeight::BOLD)
                            .child(tr("RESHOT UPDATE")),
                    )
                    .child(
                        div()
                            .id("close-update")
                            .size(px(16.))
                            .flex_none()
                            .cursor_pointer()
                            .hover(|s| s.bg(rgba(0x00000026)))
                            .child(svg().path("icons/dialog-close.svg").size(px(16.)).text_color(rgb(0xC1C1C1)))
                            .on_click(cx.listener(|this, _, window, cx| this.later(window, cx))),
                    ),
            )
            .child(vgui::text(12., vgui::LINE).truncate().child(headline))
            .when(!self.release.notes.is_empty(), |d| d.child(notes))
            .child(theme::separator())
            .child(div().flex_1().flex().items_end().gap(px(10.)).child(left).child(buttons))
    }
}

