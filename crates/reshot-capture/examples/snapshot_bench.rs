//! Times still captures of the whole desktop, with and without a device made ahead. Nothing is
//! kept or written.
//!
//! cargo run -p reshot-capture --release --example snapshot_bench

use std::time::{Duration, Instant};

use reshot_capture::ScreenCaptureService;

fn main() -> anyhow::Result<()> {
    let service = ScreenCaptureService::new();
    for prepared in [false, true, false, true, false, true] {
        if prepared {
            service.prepare();
        }
        let started = Instant::now();
        let frame = service.snapshot_all_monitors()?;
        println!("{}x{}, device ready: {prepared}: {:.1} ms", frame.width, frame.height, started.elapsed().as_secs_f64() * 1000.0);
        std::thread::sleep(Duration::from_millis(150));
    }
    Ok(())
}
