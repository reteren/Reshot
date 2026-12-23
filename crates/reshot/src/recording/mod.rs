//! Recording orchestration lives apart from the app shell so the video and audio recorders,
//! the visible HUD, and the post-recording track choice share one lifetime.

mod corners;
mod hud;
mod track_prompt;

use reshot_core::i18n::{tr, trf};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Result, anyhow};
use async_channel::{Receiver, RecvError, TryRecvError};

use gpui_kit::{App, AsyncApp, Global, WindowHandle};
use reshot_capture::ScreenCaptureService;
use reshot_core::settings::VideoCornersSettings;
use reshot_core::{filename, paths};
use reshot_platform::shell::BalloonIcon;
use reshot_platform::win::{self, PxRect};
use reshot_recording::{AudioRecorder, AudioSources, Ffmpeg, VideoRecorder};

use crate::app::{self, ReshotApp};
use hud::HudWindows;
use track_prompt::{Decision, TrackPrompt};

#[derive(Default)]
struct RecordingState {
    active: Option<Active>,
    pending: HashMap<u64, PendingVideo>,
    /// Threads writing finished recordings; the app waits for them before it exits.
    saves: Vec<JoinHandle<()>>,
    /// Every path given to a recording since the start: its file appears only at the end.
    paths: HashSet<PathBuf>,
    serial: u64,
}
impl Global for RecordingState {}

enum Active {
    StartingVideo {
        serial: u64,
        stop_requested: bool,
        receiver: Receiver<Result<VideoRecorder>>,
        rect: PxRect,
        corners: VideoCornersSettings,
    },
    StartingAudio {
        serial: u64,
        stop_requested: bool,
        receiver: Receiver<Result<AudioRecorder>>,
    },
    Video {
        recorder: Box<VideoRecorder>,
        hud: Option<HudWindows>,
    },
    Audio {
        recorder: Box<AudioRecorder>,
        hud: Option<HudWindows>,
    },
}

/// A take that is over and waits for the choice of its audio tracks.
struct PendingVideo {
    take: Take,
    prompt: Option<WindowHandle<TrackPrompt>>,
}

/// A recorder being stopped on a thread of its own: ffmpeg still has frames to write.
struct Take {
    stopping: JoinHandle<Box<VideoRecorder>>,
    path: PathBuf,
    has_system: bool,
    has_mic: bool,
}

impl Take {
    fn stop(mut recorder: Box<VideoRecorder>) -> Self {
        Self {
            path: recorder.path.clone(),
            has_system: recorder.has_system_track,
            has_mic: recorder.has_mic_track,
            stopping: thread::spawn(move || {
                recorder.stop();
                recorder
            }),
        }
    }
}

fn state(cx: &mut App) -> &mut RecordingState {
    if !cx.has_global::<RecordingState>() {
        cx.set_global(RecordingState::default());
    }
    cx.global_mut::<RecordingState>()
}

pub fn is_active(cx: &App) -> bool {
    cx.try_global::<RecordingState>()
        .is_some_and(|s| s.active.is_some())
}

pub fn start_video(cx: &mut App, rect: PxRect, mask: Option<Vec<u8>>) {
    start_video_with(cx, rect, mask, None);
}

/// Overlay source picker variant; captures independent PCM tracks for the selected processes.
pub fn start_video_with(
    cx: &mut App,
    rect: PxRect,
    mask: Option<Vec<u8>>,
    sources: Option<AudioSources>,
) {
    if is_active(cx) {
        return;
    }
    if rect.width() <= 0 || rect.height() <= 0 {
        log::warn!("Recording: empty selection");
        return;
    }
    if !Ffmpeg::is_available() {
        log::error!("Recording unavailable: {}", Ffmpeg::missing_message());
        app::balloon(
            cx,
            tr("Reshot: recording unavailable"),
            tr("The bundled ffmpeg.exe is missing. Reinstall Reshot to restore screen and audio recording."),
            BalloonIcon::Error,
        );
        return;
    }

    let settings = cx.global::<ReshotApp>().settings.current().clone();
    let directory = if settings.paths.videos.trim().is_empty() {
        (*paths::DEFAULT_VIDEOS_DIR).clone()
    } else {
        PathBuf::from(&settings.paths.videos)
    };
    if let Err(error) = fs::create_dir_all(&directory) {
        log::error!("Recording folder: {error}");
        app::balloon(
            cx,
            tr("Reshot: recording unavailable"),
            &trf("Cannot create recording folder: {error}", &[("error", &error.to_string())]),
            BalloonIcon::Error,
        );
        return;
    }
    let path = new_path(cx, &directory, "mp4");
    let width = rect.width() as u32;
    let height = rect.height() as u32;
    let fps = if settings.video.fps <= 0 {
        60
    } else {
        settings.video.fps as u32
    };
    let bitrate = reshot_recording::video_bitrate(width, height, fps, settings.video.min_bitrate_kbps);
    let sources = sources.unwrap_or_else(|| AudioSources {
        system_full: settings.video.audio.system,
        mic: settings.video.audio.mic,
        mic_device: Some(settings.audio.mic_device.clone()),
        include_pids: Vec::new(),
    });
    let (sender, receiver) = async_channel::bounded(1);
    thread::spawn(move || {
        let asked = std::time::Instant::now();
        let capture = ScreenCaptureService::new();
        let result = VideoRecorder::new(
            &capture,
            rect.left,
            rect.top,
            width,
            height,
            fps,
            bitrate,
            &path,
            sources,
            mask,
            width as usize,
        );
        log::info!("Recorder ready in {} ms.", asked.elapsed().as_millis());
        let _ = sender.send_blocking(result);
    });
    let serial = {
        let s = state(cx);
        s.serial += 1;
        s.active = Some(Active::StartingVideo {
            serial: s.serial,
            stop_requested: false,
            receiver: receiver.clone(),
            rect,
            corners: settings.video.corners,
        });
        s.serial
    };
    cx.spawn(async move |cx: &mut AsyncApp| {
        let result = receiver.recv().await;
        cx.update(|cx| video_started(cx, serial, result));
    })
    .detach();
}

pub fn start_audio(cx: &mut App, sources: AudioSources) {
    if is_active(cx) {
        return;
    }
    if !Ffmpeg::is_available() {
        log::error!("Audio recording unavailable: {}", Ffmpeg::missing_message());
        app::balloon(
            cx,
            tr("Reshot: audio unavailable"),
            tr("The bundled ffmpeg.exe is missing. Reinstall Reshot to restore screen and audio recording."),
            BalloonIcon::Error,
        );
        return;
    }
    let settings = cx.global::<ReshotApp>().settings.current().clone();
    let directory = if settings.paths.records.trim().is_empty() {
        (*paths::DEFAULT_RECORDS_DIR).clone()
    } else {
        PathBuf::from(&settings.paths.records)
    };
    if let Err(error) = fs::create_dir_all(&directory) {
        log::error!("Audio recording folder: {error}");
        app::balloon(
            cx,
            tr("Reshot: audio unavailable"),
            &trf("Cannot create recording folder: {error}", &[("error", &error.to_string())]),
            BalloonIcon::Error,
        );
        return;
    }
    let path = new_path(cx, &directory, "m4a");
    {
        let app = cx.global_mut::<ReshotApp>();
        app.settings.current_mut().audio.system = sources.system_full;
        app.settings.current_mut().audio.mic = sources.mic;
        app.settings.save();
    }
    let (sender, receiver) = async_channel::bounded(1);
    thread::spawn(move || {
        let _ = sender.send_blocking(AudioRecorder::new(&path, &sources));
    });
    let serial = {
        let s = state(cx);
        s.serial += 1;
        s.active = Some(Active::StartingAudio {
            serial: s.serial,
            stop_requested: false,
            receiver: receiver.clone(),
        });
        s.serial
    };
    cx.spawn(async move |cx: &mut AsyncApp| {
        let result = receiver.recv().await;
        cx.update(|cx| audio_started(cx, serial, result));
    })
    .detach();
}

fn new_path(cx: &mut App, directory: &Path, extension: &str) -> PathBuf {
    let template = cx.global::<ReshotApp>().settings.current().filename.template.clone();
    let name = filename::build(&template, extension, filename::now());
    let paths = &mut state(cx).paths;
    let path = filename::unused(directory, &name, |p| p.exists() || paths.contains(p));
    paths.insert(path.clone());
    path
}

/// What the worker that starts a recorder came back with; no answer means it panicked.
fn started<T>(result: Result<Result<T>, RecvError>) -> Result<T> {
    result.unwrap_or_else(|_| Err(anyhow!(tr("Recording startup worker terminated unexpectedly."))))
}

fn video_started(cx: &mut App, serial: u64, result: Result<Result<VideoRecorder>, RecvError>) {
    let (stop_requested, rect, corners) = match state(cx).active.take() {
        Some(Active::StartingVideo { serial: id, stop_requested, rect, corners, .. }) if id == serial => {
            (stop_requested, rect, corners)
        }
        other => {
            state(cx).active = other;
            return;
        }
    };
    match started(result) {
        Ok(recorder) if stop_requested => {
            save_whole(cx, Take::stop(Box::new(recorder)));
        }
        Ok(recorder) => {
            let hud = HudWindows::open(
                format!("{}×{}", recorder.width, recorder.height),
                Some((rect, &corners)),
                cx,
            );
            log::info!("Recording started: {}", recorder.path.display());
            let hotkey = cx.global::<ReshotApp>().settings.current().hotkey.clone();
            app::balloon(
                cx,
                tr("Reshot: recording"),
                &trf("Recording started. Press {hotkey} to stop.", &[("hotkey", &hotkey)]),
                BalloonIcon::Info,
            );
            state(cx).active = Some(Active::Video {
                recorder: Box::new(recorder),
                hud,
            });
        }
        Err(error) => {
            log::error!("Recording failed to start: {error:#}");
            app::balloon(cx, tr("Reshot: recording failed"), &format!("{error:#}"), BalloonIcon::Error);
        }
    }
}

fn audio_started(cx: &mut App, serial: u64, result: Result<Result<AudioRecorder>, RecvError>) {
    let stop_requested = match state(cx).active.take() {
        Some(Active::StartingAudio { serial: id, stop_requested, .. }) if id == serial => stop_requested,
        other => {
            state(cx).active = other;
            return;
        }
    };
    match started(result) {
        Ok(recorder) if stop_requested => save_audio(cx, recorder),
        Ok(recorder) => {
            let hud = HudWindows::open(tr("Audio").into(), None, cx);
            log::info!("Audio recording started: {}", recorder.path.display());
            let settings = cx.global::<ReshotApp>().settings.current();
            let hotkey = if settings.audio_hotkey.is_empty() {
                settings.hotkey.clone()
            } else {
                settings.audio_hotkey.clone()
            };
            app::balloon(
                cx,
                tr("Reshot: audio recording"),
                &trf("Audio recording started. Press {hotkey} to stop.", &[("hotkey", &hotkey)]),
                BalloonIcon::Info,
            );
            state(cx).active = Some(Active::Audio {
                recorder: Box::new(recorder),
                hud,
            });
        }
        Err(error) => {
            log::error!("Audio recording failed to start: {error:#}");
            app::balloon(cx, tr("Reshot: audio recording failed"), &format!("{error:#}"), BalloonIcon::Error);
        }
    }
}

pub fn stop(cx: &mut App) {
    match &mut state(cx).active {
        // The recorder is still on its way; it is stopped as soon as it is there.
        Some(Active::StartingVideo { stop_requested, .. } | Active::StartingAudio { stop_requested, .. }) => {
            *stop_requested = true;
            return;
        }
        Some(Active::Video { .. } | Active::Audio { .. }) => {}
        None => return,
    }
    match state(cx).active.take() {
        Some(Active::Video { recorder, hud }) => {
            if let Some(hud) = hud {
                hud.close(cx);
            }
            let take = Take::stop(recorder);
            let audio = cx.global::<ReshotApp>().settings.current().video.audio.clone();
            let (has_system, has_mic) = (take.has_system, take.has_mic);
            if !audio.ask_on_save || !(has_system || has_mic) {
                save_video(cx, take, has_system, has_mic);
                return;
            }
            let id = {
                let s = state(cx);
                s.serial += 1;
                s.pending.insert(s.serial, PendingVideo { take, prompt: None });
                s.serial
            };
            let prompt = TrackPrompt::open(id, has_system, has_mic, audio.system, audio.mic, cx);
            if prompt.is_none() {
                let everything = Decision { keep_system: has_system, keep_mic: has_mic, never_ask: false };
                decide(id, everything, cx);
            } else if let Some(pending) = state(cx).pending.get_mut(&id) {
                pending.prompt = prompt;
            }
        }
        Some(Active::Audio { recorder, hud }) => {
            if let Some(hud) = hud {
                hud.close(cx);
            }
            save_audio(cx, *recorder);
        }
        other => state(cx).active = other,
    }
}

fn save_video(cx: &mut App, take: Take, keep_system: bool, keep_mic: bool) {
    let titles = (tr("Reshot: recording saved"), tr("Reshot: recording save failed"));
    let path = take.path.clone();
    save(cx, titles, path.clone(), move || {
        let mut recorder = take.stopping.join().map_err(|_| anyhow!("the recorder panicked"))?;
        anyhow::ensure!(recorder.finish(keep_system, keep_mic)?, "{}", path.display());
        Ok(())
    });
}

fn save_audio(cx: &mut App, mut recorder: AudioRecorder) {
    let titles = (tr("Reshot: audio saved"), tr("Reshot: audio save failed"));
    save(cx, titles, recorder.path.clone(), move || recorder.stop());
}

/// Runs `work`, which writes a finished recording, on a thread of its own and tells in the tray
/// how it went. ffmpeg may need seconds for a long take; until then the hotkey, the settings
/// and the next recording work as usual.
fn save(
    cx: &mut App,
    (saved, failed): (&'static str, &'static str),
    path: PathBuf,
    work: impl FnOnce() -> Result<()> + Send + 'static,
) {
    let (sender, receiver) = async_channel::bounded(1);
    let file = path.clone();
    let worker = thread::spawn(move || {
        let started = std::time::Instant::now();
        let result = work();
        // Told here: on exit nothing else gets to run any more.
        match &result {
            Ok(()) => log::info!("Recording saved in {} ms: {}", started.elapsed().as_millis(), file.display()),
            Err(error) => log::error!("Recording save failed: {error:#}"),
        }
        let _ = sender.send_blocking(result);
    });
    let saves = &mut state(cx).saves;
    saves.retain(|worker| !worker.is_finished());
    saves.push(worker);
    cx.spawn(async move |cx: &mut AsyncApp| {
        let result = receiver.recv().await.unwrap_or_else(|_| Err(anyhow!("{}", path.display())));
        cx.update(|cx| match result {
            Ok(()) => app::balloon(cx, saved, &path.display().to_string(), BalloonIcon::Info),
            Err(error) => app::balloon(cx, failed, &format!("{error:#}"), BalloonIcon::Error),
        });
    })
    .detach();
}

/// Debug builds: the audio-track prompt with no recording behind it (`--preview-track-prompt`).
/// Its id matches nothing pending, so closing it decides nothing.
#[cfg(debug_assertions)]
pub fn preview_track_prompt(cx: &mut App) {
    let _ = TrackPrompt::open(u64::MAX, true, true, true, true, cx);
}

/// Debug builds: the REC indicator and the brackets around a fixed area, with no recording
/// behind them (`--preview-recording-hud`). They stay until the process exits.
#[cfg(debug_assertions)]
pub fn preview_recording_hud(cx: &mut App, brackets: bool) {
    let region = reshot_platform::win::PxRect { left: 400, top: 300, right: 1200, bottom: 800 };
    let look = VideoCornersSettings { enabled: brackets, ..Default::default() };
    let _ = hud::HudWindows::open("800x500".into(), Some((region, &look)), cx);
}

fn decide(id: u64, decision: Decision, cx: &mut App) {
    let Some(pending) = state(cx).pending.remove(&id) else {
        return;
    };
    if decision.never_ask {
        let app = cx.global_mut::<ReshotApp>();
        app.settings.current_mut().video.audio.ask_on_save = false;
        app.settings.save();
    }
    save_video(cx, pending.take, decision.keep_system, decision.keep_mic);
}

/// Called by the app's exit path: finishes whatever is being recorded, asked about or written,
/// and returns once it is all on the disk.
pub fn shutdown(cx: &mut App) {
    match state(cx).active.take() {
        // A startup worker owns the recorder until its result arrives. Wait for it here: otherwise
        // quitting before WGC's first frame could discard a take that has already begun.
        Some(Active::StartingVideo { receiver, .. }) => match wait_for(&receiver) {
            Ok(recorder) => save_whole(cx, Take::stop(Box::new(recorder))),
            Err(error) => log::error!("Recording startup on exit: {error:#}"),
        },
        Some(Active::StartingAudio { receiver, .. }) => match wait_for(&receiver) {
            Ok(recorder) => save_audio(cx, recorder),
            Err(error) => log::error!("Audio startup on exit: {error:#}"),
        },
        Some(Active::Video { recorder, hud }) => {
            if let Some(hud) = hud {
                hud.close(cx);
            }
            save_whole(cx, Take::stop(recorder));
        }
        Some(Active::Audio { recorder, hud }) => {
            if let Some(hud) = hud {
                hud.close(cx);
            }
            save_audio(cx, *recorder);
        }
        None => {}
    }
    for (_, pending) in std::mem::take(&mut state(cx).pending) {
        if let Some(prompt) = pending.prompt {
            let _ = prompt.update(cx, |_, window, _| window.remove_window());
        }
        save_whole(cx, pending.take);
    }
    for worker in std::mem::take(&mut state(cx).saves) {
        let _ = worker.join();
    }
}

fn save_whole(cx: &mut App, take: Take) {
    let (system, mic) = (take.has_system, take.has_mic);
    save_video(cx, take, system, mic);
}

/// Waits on the spot. Not with `recv_blocking`: the task that awaits the same channel would be
/// the one woken, and it cannot run while the main thread stands here.
fn wait_for<T>(receiver: &Receiver<Result<T>>) -> Result<T> {
    loop {
        match receiver.try_recv() {
            Ok(result) => return result,
            Err(TryRecvError::Empty) => thread::sleep(Duration::from_millis(10)),
            Err(TryRecvError::Closed) => return started(Err(RecvError)),
        }
    }
}

pub fn quick_record_primary_monitor(cx: &mut App) {
    start_video(cx, win::primary_monitor_bounds(), None);
}

pub fn quick_audio_all_sources(cx: &mut App) {
    let mic_device = cx
        .global::<ReshotApp>()
        .settings
        .current()
        .audio
        .mic_device
        .clone();
    start_audio(
        cx,
        AudioSources {
            mic: true,
            mic_device: Some(mic_device),
            system_full: true,
            include_pids: Vec::new(),
        },
    );
}

pub fn toggle_audio_from_settings(cx: &mut App) {
    match cx
        .try_global::<RecordingState>()
        .and_then(|s| s.active.as_ref())
    {
        Some(Active::Audio { .. }) | Some(Active::StartingAudio { .. }) => stop(cx),
        Some(_) => {}
        None => quick_audio_all_sources(cx),
    }
}
