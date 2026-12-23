//! Alone in its file: it needs a process in which nothing else has started COM.

use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use reshot_capture::ScreenCaptureService;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};

/// The capture classes are found while another thread keeps COM running, as a sound source does,
/// and used again after that thread has gone. Without a hold on COM of our own Windows unloads
/// them in between, and the second capture calls into memory that is no longer there.
///
/// A computer without a screen refuses both captures, which is fine: they still use the classes.
#[test]
fn capture_outlives_the_thread_that_started_com() {
    let (ready_tx, ready_rx) = mpsc::channel();
    let (leave_tx, leave_rx) = mpsc::channel::<()>();
    let other = thread::spawn(move || {
        // SAFETY: Balanced by the call below on the same thread.
        unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.unwrap();
        ready_tx.send(()).unwrap();
        let _ = leave_rx.recv();
        // SAFETY: RoInitialize succeeded on this thread.
        unsafe { RoUninitialize() };
    });
    ready_rx.recv().unwrap();

    let capture = ScreenCaptureService::new();
    drop(capture.start_monitor_stream(0, 0));
    // The request for borderless capture runs on a thread of its own and holds COM as well.
    thread::sleep(Duration::from_millis(500));
    drop(leave_tx);
    other.join().unwrap();

    drop(capture.start_monitor_stream(0, 0));
}
