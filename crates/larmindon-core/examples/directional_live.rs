//! Runs the directional worker and prints each border snapshot it sends.
//!
//! ```text
//! cargo run --release --example directional_live -- [--seconds N] [--device ID]
//! ```
//!
//! Exercises exactly what the app runs: capture, analysis and the delivery
//! scheduler, so the printed lines are the updates the overlay would draw.
//! Prints only when a snapshot goes out; nothing while the border is still.

#[cfg(target_os = "windows")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use larmindon_core::directional_audio::delivery::ZONE_COUNT;
    use larmindon_core::directional_audio::pipeline::Tuning;
    use larmindon_core::directional_audio::worker::{
        resolve_endpoint, DirectionalWorker, WorkerEvent,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    let mut seconds = 20u64;
    let mut device = String::new();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--seconds" => {
                seconds = args.get(i + 1).ok_or("--seconds needs a value")?.parse()?;
                i += 1;
            }
            "--device" => {
                device = args.get(i + 1).ok_or("--device needs an ID")?.clone();
                i += 1;
            }
            other => return Err(format!("unknown argument {other}").into()),
        }
        i += 1;
    }

    let endpoint = resolve_endpoint(&device)?;
    println!("Device: {}", endpoint.name);
    let sends = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&sends);
    let start = Instant::now();
    let worker =
        DirectionalWorker::start(&endpoint.id, Tuning::default(), move |event| match event {
            WorkerEvent::Cues(s) => {
                counter.fetch_add(1, Ordering::Relaxed);
                const NAMES: [&str; ZONE_COUNT] = ["FL", "C", "FR", "SL", "SR", "BL", "BR"];
                let line: Vec<String> = NAMES
                    .iter()
                    .zip(s)
                    .map(|(n, v)| format!("{n}:{v:>2}"))
                    .collect();
                println!(
                    "{:>8.3}s  {}",
                    start.elapsed().as_secs_f64(),
                    line.join("  ")
                );
            }
            WorkerEvent::Levels(_) => {}
            WorkerEvent::Ended(end) => println!("ended: {end:?}"),
        })?;
    let f = worker.format();
    println!(
        "Layout {} ({} channels at {} Hz). Running {seconds} s...",
        f.map.layout.label(),
        f.channels,
        f.sample_rate
    );
    std::thread::sleep(Duration::from_secs(seconds));
    worker.stop();
    let n = sends.load(Ordering::Relaxed);
    println!(
        "{n} snapshots in {seconds} s ({:.1}/s)",
        n as f64 / seconds as f64
    );
    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn main() {
    eprintln!("directional_live needs Windows.");
}
