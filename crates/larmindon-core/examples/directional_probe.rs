//! Directional audio probe: list playback devices, or show live per-channel
//! levels for one, labelled by speaker position. Nothing is recorded or sent
//! anywhere.
//!
//! ```text
//! cargo run --release --example directional_probe                       # list devices
//! cargo run --release --example directional_probe -- --device 2         # meter by list index
//! cargo run --release --example directional_probe -- --device voicemeeter --seconds 120
//! ```
//!
//! `--device` takes a list index, `default`, an endpoint ID, or part of the
//! device name. Press Enter (or wait for `--seconds`) to stop and print a
//! summary. The summary compares channel pairs: on a 7.1 device it shows
//! whether the side and back pairs carry different signals, which decides
//! whether separate side and rear cues are honest.
//!
//! The live meter redraws in place with ANSI escapes (Windows Terminal handles
//! them). Pass `--plain` to print one line per refresh instead, or `--quiet`
//! for the summary only.
//!
//! `--csv PATH` writes every window's per-channel RMS and peak in dBFS, for
//! tuning the cue logic offline. Levels only: no audio is written.

#[cfg(not(target_os = "windows"))]
fn main() {
    eprintln!("directional_probe is Windows-only for now.");
    std::process::exit(1);
}

#[cfg(target_os = "windows")]
fn main() {
    if let Err(e) = probe::run() {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

#[cfg(target_os = "windows")]
mod probe {
    use larmindon_core::directional_audio::layout::{ChannelMap, Speaker};
    use larmindon_core::directional_audio::levels::{
        correlation, to_dbfs, ChannelLevel, WindowMeter, DBFS_FLOOR,
    };
    use larmindon_core::directional_audio::wasapi_loopback::{
        list_render_endpoints, LoopbackCapture, LoopbackEnd, LoopbackEvent, Pace, RenderEndpoint,
    };
    use std::error::Error;
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::{Duration, Instant};

    const WINDOW_MS: u32 = 10;
    const REFRESH: Duration = Duration::from_millis(100);
    /// Meter scale: this many dB below full scale is an empty bar.
    const BAR_RANGE_DB: f32 = 60.0;
    const BAR_WIDTH: usize = 40;
    /// A window counts as "active" for the summary above this level.
    const ACTIVE_DBFS: f32 = -50.0;
    /// Pair comparisons use only windows where either channel exceeds this,
    /// so long shared silences don't read as correlation.
    const PAIR_FLOOR_DBFS: f32 = -60.0;

    struct Args {
        device: Option<String>,
        seconds: Option<f64>,
        plain: bool,
        quiet: bool,
        csv: Option<std::path::PathBuf>,
    }

    fn parse_args() -> Result<Args, Box<dyn Error>> {
        let mut args = Args {
            device: None,
            seconds: None,
            plain: false,
            quiet: false,
            csv: None,
        };
        let raw: Vec<String> = std::env::args().skip(1).collect();
        let mut i = 0;
        while i < raw.len() {
            match raw[i].as_str() {
                "--device" => {
                    args.device = Some(raw.get(i + 1).ok_or("--device needs a value")?.clone());
                    i += 2;
                }
                "--seconds" => {
                    args.seconds = Some(raw.get(i + 1).ok_or("--seconds needs a value")?.parse()?);
                    i += 2;
                }
                "--plain" => {
                    args.plain = true;
                    i += 1;
                }
                "--quiet" => {
                    args.quiet = true;
                    i += 1;
                }
                "--csv" => {
                    args.csv = Some(raw.get(i + 1).ok_or("--csv needs a path")?.into());
                    i += 2;
                }
                "--help" | "-h" => {
                    println!(
                        "usage: directional_probe [--device <index|default|id|name>] \
                         [--seconds N] [--plain | --quiet] [--csv PATH]"
                    );
                    std::process::exit(0);
                }
                other => return Err(format!("unknown argument: {other}").into()),
            }
        }
        Ok(args)
    }

    pub fn run() -> Result<(), Box<dyn Error>> {
        let args = parse_args()?;
        let endpoints = list_render_endpoints()?;
        let Some(query) = args.device.as_deref() else {
            print_list(&endpoints);
            return Ok(());
        };
        let endpoint = select(&endpoints, query)?;
        meter(endpoint, &args)
    }

    fn print_list(endpoints: &[RenderEndpoint]) {
        println!("Playback devices (* = default):");
        let w = endpoints
            .iter()
            .map(|e| e.name.chars().count())
            .max()
            .unwrap_or(0);
        for (i, e) in endpoints.iter().enumerate() {
            let mark = if e.is_default { '*' } else { ' ' };
            match &e.format {
                Ok(f) => println!(
                    "  [{i}] {mark} {:<w$} {} ch @ {} Hz  {:<10}  {}",
                    e.name,
                    f.channels,
                    f.sample_rate,
                    f.map.layout.label(),
                    f.map.labels().join(" ")
                ),
                Err(err) => println!("  [{i}] {mark} {:<w$} format unavailable: {err}", e.name),
            }
            println!("          id: {}", e.id);
        }
        println!("\nMeter one with: --device <index|default|id|part of name>");
    }

    fn select<'a>(
        endpoints: &'a [RenderEndpoint],
        query: &str,
    ) -> Result<&'a RenderEndpoint, Box<dyn Error>> {
        if query.eq_ignore_ascii_case("default") {
            return endpoints
                .iter()
                .find(|e| e.is_default)
                .ok_or_else(|| "no default playback device".into());
        }
        if let Ok(index) = query.parse::<usize>() {
            return endpoints
                .get(index)
                .ok_or_else(|| format!("no device at index {index}").into());
        }
        if let Some(e) = endpoints.iter().find(|e| e.id == query) {
            return Ok(e);
        }
        let needle = query.to_lowercase();
        let matches: Vec<_> = endpoints
            .iter()
            .filter(|e| e.name.to_lowercase().contains(&needle))
            .collect();
        match matches.as_slice() {
            [one] => Ok(one),
            [] => Err(format!("no playback device matches {query:?}").into()),
            many => Err(format!(
                "{query:?} matches {} devices: {}",
                many.len(),
                many.iter()
                    .map(|e| e.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
            .into()),
        }
    }

    /// What the capture callback shares with the display loop.
    #[derive(Default)]
    struct Shared {
        /// Loudest window per channel since the last redraw.
        display: Vec<ChannelLevel>,
        windows_since_draw: u64,
        /// RMS dBFS of every window, per channel, for the summary.
        history: Vec<Vec<f32>>,
        /// Peak dBFS of every window, per channel, for `--csv`.
        peak_history: Vec<Vec<f32>>,
        peak_max: Vec<f32>,
        windows: u64,
        discontinuities: u64,
        ended: Option<LoopbackEnd>,
    }

    fn meter(endpoint: &RenderEndpoint, args: &Args) -> Result<(), Box<dyn Error>> {
        let shared = Arc::new(Mutex::new(Shared::default()));
        let cb_shared = Arc::clone(&shared);
        let mut window_meter: Option<WindowMeter> = None;

        let capture = LoopbackCapture::start(&endpoint.id, move |event| {
            match event {
                LoopbackEvent::Started(format) => {
                    window_meter = Some(WindowMeter::for_rate(
                        format.channels,
                        format.sample_rate,
                        WINDOW_MS,
                    ));
                    let mut s = cb_shared.lock().unwrap();
                    s.display = vec![ChannelLevel::default(); format.channels];
                    s.history = vec![Vec::new(); format.channels];
                    s.peak_history = vec![Vec::new(); format.channels];
                    s.peak_max = vec![0.0; format.channels];
                }
                LoopbackEvent::Frames {
                    samples,
                    discontinuity,
                } => {
                    let Some(m) = window_meter.as_mut() else {
                        return Pace::Relaxed;
                    };
                    if discontinuity {
                        m.reset();
                        cb_shared.lock().unwrap().discontinuities += 1;
                    }
                    m.push_interleaved(samples, |levels| {
                        let mut s = cb_shared.lock().unwrap();
                        for (ch, level) in levels.iter().enumerate() {
                            let d = &mut s.display[ch];
                            d.rms = d.rms.max(level.rms);
                            d.peak = d.peak.max(level.peak);
                            s.peak_max[ch] = s.peak_max[ch].max(level.peak);
                            s.history[ch].push(to_dbfs(level.rms));
                            s.peak_history[ch].push(to_dbfs(level.peak));
                        }
                        s.windows += 1;
                        s.windows_since_draw += 1;
                    });
                }
                LoopbackEvent::Idle => {}
                LoopbackEvent::Ended(end) => {
                    cb_shared.lock().unwrap().ended = Some(end);
                }
            }
            Pace::Relaxed
        })?;

        let format = capture.format().clone();
        let labels = format.map.labels();
        println!(
            "{} - {}, {} ch @ {} Hz, mask 0x{:X}",
            endpoint.name,
            format.map.layout.label(),
            format.channels,
            format.sample_rate,
            format.channel_mask
        );
        if !format.map.layout.supports_direction() {
            println!(
                "note: this layout carries nothing behind the listener; \
                 directional cues would be blocked for it."
            );
        }
        println!("Press Enter to stop.\n");

        let stop = Arc::new(AtomicBool::new(false));
        let stdin_stop = Arc::clone(&stop);
        thread::spawn(move || {
            // EOF (no console, or input redirected from nothing) is not a
            // request to stop; only a line the user typed is.
            let mut line = String::new();
            if matches!(std::io::stdin().read_line(&mut line), Ok(n) if n > 0) {
                stdin_stop.store(true, Ordering::Relaxed);
            }
        });

        let started = Instant::now();
        let deadline = args.seconds.map(|s| started + Duration::from_secs_f64(s));
        let mut drawn_lines = 0;
        let end = loop {
            thread::sleep(REFRESH);
            let ended = {
                let mut s = shared.lock().unwrap();
                let lines = render(&labels, &s, started.elapsed());
                if !args.quiet {
                    if !args.plain && drawn_lines > 0 {
                        print!("\x1b[{drawn_lines}A");
                    }
                    draw(&lines, args.plain);
                    drawn_lines = lines.len();
                }
                s.display
                    .iter_mut()
                    .for_each(|d| *d = ChannelLevel::default());
                s.windows_since_draw = 0;
                s.ended.clone()
            };
            if let Some(end) = ended {
                break end;
            }
            if stop.load(Ordering::Relaxed) || deadline.is_some_and(|d| Instant::now() >= d) {
                break LoopbackEnd::Stopped;
            }
        };
        capture.stop();

        match &end {
            LoopbackEnd::Stopped => {}
            LoopbackEnd::DeviceInvalidated => {
                println!("\nThe device was removed, disabled or changed format.")
            }
            LoopbackEnd::Error(e) => println!("\nCapture failed: {e}"),
        }
        let s = shared.lock().unwrap();
        print_summary(&format.map, &labels, &s, started.elapsed());
        if let Some(path) = &args.csv {
            write_csv(path, &labels, &s)?;
            println!("\nWrote {} windows to {}", s.windows, path.display());
        }
        Ok(())
    }

    fn render(labels: &[String], s: &Shared, elapsed: Duration) -> Vec<String> {
        let mut lines = vec![format!(
            "{:6.1} s  {} windows  {} discontinuities{}",
            elapsed.as_secs_f64(),
            s.windows,
            s.discontinuities,
            if s.windows_since_draw == 0 {
                "  (idle: no audio packets)"
            } else {
                ""
            }
        )];
        for (label, level) in labels.iter().zip(&s.display) {
            let rms_db = to_dbfs(level.rms);
            let filled = (((rms_db + BAR_RANGE_DB) / BAR_RANGE_DB).clamp(0.0, 1.0)
                * BAR_WIDTH as f32)
                .round() as usize;
            lines.push(format!(
                "{label:>4} {} {} peak {}",
                fmt_db(rms_db),
                "#".repeat(filled) + &".".repeat(BAR_WIDTH - filled),
                fmt_db(to_dbfs(level.peak)),
            ));
        }
        lines
    }

    fn draw(lines: &[String], plain: bool) {
        let mut out = std::io::stdout().lock();
        if plain {
            // One line: elapsed plus each channel's RMS.
            let _ = writeln!(out, "{}", lines.join(" | "));
        } else {
            for line in lines {
                let _ = writeln!(out, "\x1b[2K{line}");
            }
        }
        let _ = out.flush();
    }

    fn fmt_db(db: f32) -> String {
        if db <= DBFS_FLOOR {
            "  -inf".to_string()
        } else {
            format!("{db:6.1}")
        }
    }

    /// One row per 10 ms window: its start time, then RMS and peak dBFS for
    /// every channel. Discontinuities reset the meter, so rows are contiguous
    /// in delivered audio rather than wall-clock time.
    fn write_csv(path: &std::path::Path, labels: &[String], s: &Shared) -> std::io::Result<()> {
        let mut out = std::io::BufWriter::new(std::fs::File::create(path)?);
        let header: Vec<String> = std::iter::once("t_ms".to_string())
            .chain(labels.iter().map(|l| format!("{l}_rms")))
            .chain(labels.iter().map(|l| format!("{l}_peak")))
            .collect();
        writeln!(out, "{}", header.join(","))?;
        let rows = s.history.first().map_or(0, Vec::len);
        for w in 0..rows {
            let mut row = vec![(w as u32 * WINDOW_MS).to_string()];
            row.extend(s.history.iter().map(|h| format!("{:.1}", h[w])));
            row.extend(s.peak_history.iter().map(|h| format!("{:.1}", h[w])));
            writeln!(out, "{}", row.join(","))?;
        }
        out.flush()
    }

    fn print_summary(map: &ChannelMap, labels: &[String], s: &Shared, elapsed: Duration) {
        println!(
            "\nSummary: {:.1} s, {} windows of {WINDOW_MS} ms, {} discontinuities",
            elapsed.as_secs_f64(),
            s.windows,
            s.discontinuities
        );
        if s.windows == 0 {
            println!("No audio arrived. Is anything playing to this device?");
            return;
        }
        println!("\nChannel  active  mean while active  max peak");
        for (ch, label) in labels.iter().enumerate() {
            let active: Vec<f32> = s.history[ch]
                .iter()
                .copied()
                .filter(|&db| db > ACTIVE_DBFS)
                .collect();
            let share = 100.0 * active.len() as f64 / s.history[ch].len().max(1) as f64;
            let mean = if active.is_empty() {
                "      -".to_string()
            } else {
                format!("{:7.1}", active.iter().sum::<f32>() / active.len() as f32)
            };
            println!(
                "{label:>7}  {share:5.1}%  {mean} dBFS       {} dBFS",
                fmt_db(to_dbfs(s.peak_max[ch]))
            );
        }

        use Speaker::*;
        let pairs = [
            (SideLeft, BackLeft),
            (SideRight, BackRight),
            (FrontLeft, SideLeft),
            (FrontRight, SideRight),
            (FrontLeft, BackLeft),
            (FrontRight, BackRight),
            (FrontLeft, FrontRight),
        ];
        let mut printed_header = false;
        for (a, b) in pairs {
            let (Some(ia), Some(ib)) = (map.index_of(a), map.index_of(b)) else {
                continue;
            };
            if !printed_header {
                println!(
                    "\nPair comparison over windows where either channel is above \
                     {PAIR_FLOOR_DBFS} dBFS:"
                );
                printed_header = true;
            }
            let (xa, xb): (Vec<f32>, Vec<f32>) = s.history[ia]
                .iter()
                .zip(&s.history[ib])
                .filter(|(x, y)| x.max(**y) > PAIR_FLOOR_DBFS)
                .map(|(x, y)| (x.max(PAIR_FLOOR_DBFS), y.max(PAIR_FLOOR_DBFS)))
                .unzip();
            let (la, lb) = (a.short_label(), b.short_label());
            match correlation(&xa, &xb) {
                Some(r) => {
                    let diff =
                        xb.iter().zip(&xa).map(|(y, x)| y - x).sum::<f32>() / xa.len() as f32;
                    println!(
                        "  {la:>3} vs {lb:<3} r = {r:5.2}   {lb} averages {diff:+5.1} dB vs {la}   ({} windows)",
                        xa.len()
                    );
                }
                None => println!("  {la:>3} vs {lb:<3} not enough activity to compare"),
            }
        }
        if printed_header {
            println!(
                "\nr near 1.00 with a steady level difference means the two channels carry \
                 the same signal. Distinct side and rear cues need the side/back pairs \
                 to differ while you turn."
            );
        }
    }
}
