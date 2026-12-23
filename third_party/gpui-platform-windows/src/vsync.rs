use std::{
    sync::{
        Arc, LazyLock, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use gpui::FrameRequestSource;
use gpui_util::ResultExt;
use windows::Win32::{
    Foundation::{CloseHandle, HANDLE, HWND},
    Graphics::Dwm::{DWM_TIMING_INFO, DwmFlush, DwmGetCompositionTimingInfo},
    System::{
        Performance::QueryPerformanceFrequency,
        Threading::{
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateEventW, CreateWaitableTimerExW, INFINITE,
            SetEvent, SetWaitableTimer, TIMER_ALL_ACCESS, WaitForMultipleObjects,
            WaitForSingleObject,
        },
    },
};

static QPC_TICKS_PER_SECOND: LazyLock<u64> = LazyLock::new(|| {
    let mut frequency = 0;
    // On systems that run Windows XP or later, the function will always succeed and
    // will thus never return zero.
    unsafe { QueryPerformanceFrequency(&mut frequency).unwrap() };
    frequency as u64
});

const VSYNC_INTERVAL_THRESHOLD: Duration = Duration::from_millis(1);
const DEFAULT_VSYNC_INTERVAL: Duration = Duration::from_micros(16_666); // ~60Hz

/// How often the vsync thread looks at the windows while none wants a frame: cloaking (another
/// virtual desktop) sends a window no message, so its presentability is polled.
const IDLE_LOOK: Duration = Duration::from_millis(100);

/// Wakes the vsync thread when a window wants frames again. While no window does, the thread sleeps
/// instead of invalidating every window on every vsync, so an idle window costs no frames at all.
pub(crate) struct VSyncWake {
    /// Auto-reset: a wake that comes before the sleep ends it at once.
    event: HANDLE,
}

// SAFETY: a handle of a kernel event, which any thread may set and wait on.
unsafe impl Send for VSyncWake {}
unsafe impl Sync for VSyncWake {}

impl VSyncWake {
    pub(crate) fn new() -> Result<Self> {
        let event = unsafe { CreateEventW(None, false, false, None) }?;
        Ok(Self { event })
    }

    pub(crate) fn wake(&self) {
        unsafe { SetEvent(self.event) }.log_err();
    }
}

impl Drop for VSyncWake {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.event) }.log_err();
    }
}

/// The vsync thread's sleep between frames.
pub(crate) struct VSyncSleep {
    wake: Arc<VSyncWake>,
    /// Ends a sleep within a millisecond of its time, where a plain wait takes up to a system
    /// timer tick (15.6 ms) longer and would miss frames of a paced window.
    timer: Option<HANDLE>,
}

impl VSyncSleep {
    pub(crate) fn new(wake: Arc<VSyncWake>) -> Self {
        let timer = unsafe {
            CreateWaitableTimerExW(
                None,
                None,
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
        };
        Self {
            wake,
            timer: timer.log_err(),
        }
    }

    /// Sleeps until a window asks for a frame, until `due`, when one asked to have it then, or for
    /// `IDLE_LOOK`.
    pub(crate) fn sleep(&self, due: Option<Instant>) {
        let wait = due.map(|due| due.saturating_duration_since(Instant::now()));
        let Some(wait) = wait.filter(|wait| *wait < IDLE_LOOK) else {
            unsafe { WaitForSingleObject(self.wake.event, IDLE_LOOK.as_millis() as u32) };
            return;
        };
        // Relative times are negative, in units of 100 ns.
        let ticks = -((wait.as_nanos() / 100) as i64).max(1);
        if let Some(timer) = self.timer
            && unsafe { SetWaitableTimer(timer, &ticks, 0, None, None, false) }.is_ok()
        {
            unsafe { WaitForMultipleObjects(&[self.wake.event, timer], false, INFINITE) };
        } else {
            unsafe { WaitForSingleObject(self.wake.event, wait.as_millis() as u32 + 1) };
        }
    }
}

impl Drop for VSyncSleep {
    fn drop(&mut self) {
        if let Some(timer) = self.timer {
            unsafe { CloseHandle(timer) }.log_err();
        }
    }
}

/// One window's demand for a frame: set on the window's thread, taken by the vsync thread, which
/// invalidates the window at the next vsync. GPUI asks again after every frame that left demand.
pub(crate) struct FrameDemand {
    wanted: AtomicBool,
    /// A frame wanted no sooner than then: GPUI limits the rate of this window's frames.
    due: Mutex<Option<Instant>>,
    vsync: Arc<VSyncWake>,
}

impl FrameDemand {
    /// Starts wanting a frame: a new window draws its first.
    pub(crate) fn new(vsync: Arc<VSyncWake>) -> Self {
        Self {
            wanted: AtomicBool::new(true),
            due: Mutex::new(None),
            vsync,
        }
    }

    /// Asks for a frame at the next vsync, waking the vsync thread if it sleeps.
    pub(crate) fn request(&self) {
        if !self.wanted.swap(true, Ordering::AcqRel) {
            self.vsync.wake();
        }
    }

    /// Asks for a frame at the first vsync after this delay, unless one is asked for sooner.
    pub(crate) fn request_after(&self, delay: Duration) {
        *self.lock_due() = Some(Instant::now() + delay);
        self.vsync.wake();
    }

    /// Asks for a frame from the vsync thread itself, which needs no waking.
    pub(crate) fn mark(&self) {
        self.wanted.store(true, Ordering::Release);
    }

    /// Whether a frame is wanted by now.
    pub(crate) fn is_wanted(&self, now: Instant) -> bool {
        self.wanted.load(Ordering::Acquire) || self.due().is_some_and(|due| due <= now)
    }

    /// When a later frame is wanted.
    pub(crate) fn due(&self) -> Option<Instant> {
        *self.lock_due()
    }

    /// Takes the demand: true if a frame is wanted by now. It serves the later one too: GPUI asks
    /// again if it still has to wait.
    pub(crate) fn take(&self, now: Instant) -> bool {
        let is_wanted = self.is_wanted(now);
        if is_wanted {
            *self.lock_due() = None;
            self.wanted.store(false, Ordering::Release);
        }
        is_wanted
    }

    fn lock_due(&self) -> MutexGuard<'_, Option<Instant>> {
        self.due.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub(crate) struct VSyncProvider {
    interval: Duration,
    f: Box<dyn Fn() -> bool>,
}

impl VSyncProvider {
    pub(crate) fn new() -> Self {
        let interval = get_dwm_interval()
            .context("Failed to get DWM interval")
            .log_err()
            .unwrap_or(DEFAULT_VSYNC_INTERVAL);
        let f = Box::new(|| unsafe { DwmFlush().is_ok() });
        Self { interval, f }
    }

    pub(crate) fn wait_for_vsync(&self) -> FrameRequestSource {
        let vsync_start = Instant::now();
        let wait_succeeded = (self.f)();
        let elapsed = vsync_start.elapsed();
        // DwmFlush and DCompositionWaitForCompositorClock returns very early
        // instead of waiting until vblank when the monitor goes to sleep or is
        // unplugged (nothing to present due to desktop occlusion). We use 1ms as
        // a threshold for the duration of the wait functions and fallback to
        // Sleep() if it returns before that. This could happen during normal
        // operation for the first call after the vsync thread becomes non-idle,
        // but it shouldn't happen often.
        if !wait_succeeded || elapsed < VSYNC_INTERVAL_THRESHOLD {
            log::trace!("VSyncProvider::wait_for_vsync() took less time than expected");
            std::thread::sleep(self.interval);
            FrameRequestSource::LocalSchedule
        } else {
            FrameRequestSource::NativeCallback
        }
    }
}

fn get_dwm_interval() -> Result<Duration> {
    let mut timing_info = DWM_TIMING_INFO {
        cbSize: std::mem::size_of::<DWM_TIMING_INFO>() as u32,
        ..Default::default()
    };
    unsafe { DwmGetCompositionTimingInfo(HWND::default(), &mut timing_info) }?;
    let interval = retrieve_duration(timing_info.qpcRefreshPeriod, *QPC_TICKS_PER_SECOND);
    // Check for interval values that are impossibly low. A 29 microsecond
    // interval was seen (from a qpcRefreshPeriod of 60).
    if interval < VSYNC_INTERVAL_THRESHOLD {
        Ok(retrieve_duration(
            timing_info.rateRefresh.uiDenominator as u64,
            timing_info.rateRefresh.uiNumerator as u64,
        ))
    } else {
        Ok(interval)
    }
}

#[inline]
fn retrieve_duration(counts: u64, ticks_per_second: u64) -> Duration {
    let ticks_per_microsecond = ticks_per_second / 1_000_000;
    Duration::from_micros(counts / ticks_per_microsecond)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_request_ends_the_vsync_threads_sleep() {
        let wake = Arc::new(VSyncWake::new().unwrap());
        let sleep = VSyncSleep::new(wake.clone());
        let demand = FrameDemand::new(wake);
        let now = Instant::now();
        assert!(demand.take(now), "a new window wants its first frame");
        assert!(!demand.is_wanted(now));

        // One that came before the sleep ends it as well.
        demand.request();
        demand.request();
        sleep.sleep(None);
        assert!(now.elapsed() < IDLE_LOOK / 2, "woken, not timed out");
        assert!(demand.take(Instant::now()));
        assert!(!demand.take(Instant::now()), "taken once");

        let slept = Instant::now();
        sleep.sleep(None);
        assert!(slept.elapsed() >= IDLE_LOOK / 2, "two requests are one wake");
    }

    #[test]
    fn a_later_frame_is_wanted_at_its_time_and_not_before() {
        let wake = Arc::new(VSyncWake::new().unwrap());
        let sleep = VSyncSleep::new(wake.clone());
        let demand = FrameDemand::new(wake);
        let asked = Instant::now();
        demand.take(asked);
        demand.request_after(Duration::from_millis(20));
        assert!(!demand.is_wanted(asked));
        // The first sleep ends at once: the thread was woken to learn the time.
        while !demand.is_wanted(Instant::now()) {
            sleep.sleep(demand.due());
        }
        assert!(asked.elapsed() >= Duration::from_millis(20));
        assert!(demand.take(Instant::now()));
        assert_eq!(demand.due(), None);

        // One wanted sooner is not held back, and serves the later one.
        demand.request_after(Duration::from_secs(5));
        demand.request();
        assert!(demand.take(Instant::now()));
        assert_eq!(demand.due(), None);
    }

    #[test]
    fn successful_compositor_wait_reports_native_callback() {
        let provider = VSyncProvider {
            interval: Duration::ZERO,
            f: Box::new(|| {
                std::thread::sleep(VSYNC_INTERVAL_THRESHOLD * 2);
                true
            }),
        };

        assert_eq!(
            provider.wait_for_vsync(),
            FrameRequestSource::NativeCallback
        );
    }

    #[test]
    fn failed_compositor_wait_reports_local_schedule_even_after_threshold() {
        let provider = VSyncProvider {
            interval: Duration::ZERO,
            f: Box::new(|| {
                std::thread::sleep(VSYNC_INTERVAL_THRESHOLD * 2);
                false
            }),
        };

        assert_eq!(provider.wait_for_vsync(), FrameRequestSource::LocalSchedule);
    }
}
