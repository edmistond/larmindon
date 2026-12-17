//! Replays a `directional_probe --csv` capture through the cue analyzer and
//! reports how the border would behave: how often each zone lights, for how
//! long, and how many border updates per second that costs.
//!
//! ```text
//! cargo run --release --example directional_replay -- capture.csv
//! cargo run --release --example directional_replay -- capture.csv --threshold 8 --fade 300
//! cargo run --release --example directional_replay -- capture.csv --timeline cues.csv
//! ```
//!
//! Tuning flags (defaults from `CueParams::default()`): `--floor`,
//! `--threshold`, `--center-offset`, `--front-offset`, `--side-offset`,
//! `--rear-offset`, `--surround-offset`, `--relevance`, `--range` (dB), `--background`,
//! `--recovery` (seconds), `--smoothing`, `--hold`, `--fade` (ms). `--rate` sets the sustained update cap in Hz
//! (default 30). `--timeline PATH` writes every window's intensities.
//!
//! Border statistics use the live zone map and scheduler. The optional
//! timeline retains the unquantized per-channel analyzer output.

use larmindon_core::directional_audio::cues::{CueAnalyzer, CueParams};
use larmindon_core::directional_audio::delivery::{
    CueScheduler, DeliveryParams, Snapshot, ZoneLevels, ZoneMap, ZONE_COUNT,
};
use larmindon_core::directional_audio::layout::{ChannelMap, Speaker};
use larmindon_core::directional_audio::levels::ChannelLevel;
use std::error::Error;
use std::io::{BufRead, BufWriter, Write};

/// Snapshot order, matching the overlay.
const ZONE_LABELS: [&str; ZONE_COUNT] = ["FL", "C", "FR", "SL", "SR", "BL", "BR"];

struct Args {
    csv: String,
    params: CueParams,
    rate_hz: f32,
    timeline: Option<String>,
}

fn parse_args() -> Result<Args, Box<dyn Error>> {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let mut csv = None;
    let mut params = CueParams::default();
    let mut rate_hz = DeliveryParams::default().max_hz;
    let mut timeline = None;
    let mut i = 0;
    while i < raw.len() {
        let flag = raw[i].as_str();
        if !flag.starts_with("--") {
            csv = Some(raw[i].clone());
            i += 1;
            continue;
        }
        let value = raw.get(i + 1).ok_or(format!("{flag} needs a value"))?;
        let num = || value.parse::<f32>();
        match flag {
            "--floor" => params.floor_dbfs = num()?,
            "--threshold" => params.threshold_db = num()?,
            "--center-offset" => params.center_offset_db = num()?,
            "--front-offset" => params.front_offset_db = num()?,
            "--side-offset" => params.side_offset_db = num()?,
            "--rear-offset" => params.rear_offset_db = num()?,
            "--surround-offset" => params.surround_offset_db = num()?,
            "--relevance" => params.relevance_db = num()?,
            "--smoothing" => params.smoothing_ms = num()?,
            "--range" => params.range_db = num()?,
            "--background" => params.background_secs = num()?,
            "--recovery" => params.recovery_secs = num()?,
            "--hold" => params.hold_ms = num()?,
            "--fade" => params.fade_ms = num()?,
            "--rate" => {
                rate_hz = num()?;
                if !rate_hz.is_finite() || rate_hz < 1.0 {
                    return Err("--rate must be finite and at least 1 Hz".into());
                }
            }
            "--timeline" => timeline = Some(value.clone()),
            _ => return Err(format!("unknown flag {flag}").into()),
        }
        i += 2;
    }
    Ok(Args {
        csv: csv.ok_or("usage: directional_replay <capture.csv> [flags]")?,
        params,
        rate_hz,
        timeline,
    })
}

/// Per-channel RMS levels of every window.
type Windows = Vec<Vec<ChannelLevel>>;

/// The capture's windows, and the channel map its header implies.
fn load(path: &str) -> Result<(ChannelMap, Windows), Box<dyn Error>> {
    let file = std::io::BufReader::new(std::fs::File::open(path)?);
    let mut lines = file.lines();
    let header = lines.next().ok_or("empty capture")??;
    let cols: Vec<&str> = header.split(',').collect();
    let rms_cols: Vec<(usize, Speaker)> = cols
        .iter()
        .enumerate()
        .filter_map(|(i, c)| {
            let label = c.strip_suffix("_rms")?;
            Some((i, Speaker::from_short_label(label)?))
        })
        .collect();
    if rms_cols.is_empty() {
        return Err("no <speaker>_rms columns in the header".into());
    }
    let mask = rms_cols
        .iter()
        .map(|(_, s)| s.mask_bit())
        .fold(0, |a, b| a | b);
    let map = ChannelMap::from_mask(rms_cols.len(), mask);

    let mut windows = Vec::new();
    for line in lines {
        let line = line?;
        let fields: Vec<&str> = line.split(',').collect();
        let mut levels = Vec::with_capacity(rms_cols.len());
        for (i, _) in &rms_cols {
            let db: f32 = fields.get(*i).ok_or("short row")?.parse()?;
            let a = 10f32.powf(db / 20.0);
            levels.push(ChannelLevel { rms: a, peak: a });
        }
        windows.push(levels);
    }
    Ok((map, windows))
}

/// Count each dark-to-lit transition separately, even if several zones
/// light in the same snapshot. A delayed peak can outlive the input pulse.
#[derive(Default)]
struct DeliveryStats {
    sends: u64,
    early_sends: u64,
    pending: [Option<f64>; ZONE_COUNT],
    delays: Vec<f64>,
}

impl DeliveryStats {
    fn offer(&mut self, scheduler: &mut CueScheduler, t: f64, levels: &ZoneLevels) {
        for (i, &level) in levels.iter().enumerate() {
            if level > 0.0 && scheduler.sent()[i] == 0 {
                self.pending[i].get_or_insert(t);
            }
        }
        if let Some(snapshot) = scheduler.offer(t, levels) {
            self.sends += 1;
            self.early_sends += u64::from(scheduler.last_was_early());
            for (i, value) in snapshot.into_iter().enumerate() {
                if value > 0 {
                    if let Some(start) = self.pending[i].take() {
                        self.delays.push(t - start);
                    }
                }
            }
        }
    }
}

#[derive(Default, Clone)]
struct ZoneStats {
    onsets: u32,
    lit_windows: u64,
    episodes_ms: Vec<f32>,
    current_ms: f32,
}

fn main() -> Result<(), Box<dyn Error>> {
    let args = parse_args()?;
    let (map, windows) = load(&args.csv)?;
    let p = args.params;
    let labels = map.labels();
    let mut analyzer = CueAnalyzer::new(&map, p);
    let zones = ZoneMap::new(&map);
    let mut scheduler = CueScheduler::new(DeliveryParams {
        max_hz: args.rate_hz,
        ..DeliveryParams::default()
    });
    let mut delivery = DeliveryStats::default();

    let mut stats = vec![ZoneStats::default(); ZONE_COUNT];
    let mut any_lit = 0u64;
    let mut multi_lit = 0u64;

    let mut timeline = match &args.timeline {
        Some(path) => {
            let mut w = BufWriter::new(std::fs::File::create(path)?);
            writeln!(w, "t_ms,{}", labels.join(","))?;
            Some(w)
        }
        None => None,
    };

    let mut analysis_time = std::time::Duration::ZERO;
    let mut prev = Snapshot::default();
    for (wi, levels) in windows.iter().enumerate() {
        let t = wi as f64 * p.window_ms as f64;
        let started = std::time::Instant::now();
        let out = analyzer.process_window(levels);
        analysis_time += started.elapsed();
        let zone_levels = zones.apply(out, &[false; ZONE_COUNT]);
        delivery.offer(&mut scheduler, t, &zone_levels);
        let shown = *scheduler.sent();

        let mut lit_now = 0;
        for ch in 0..ZONE_COUNT {
            let z = &mut stats[ch];
            if shown[ch] > 0 {
                lit_now += 1;
                z.lit_windows += 1;
                z.current_ms += p.window_ms;
                if prev[ch] == 0 {
                    z.onsets += 1;
                }
            } else if prev[ch] > 0 {
                z.episodes_ms.push(z.current_ms);
                z.current_ms = 0.0;
            }
        }
        if lit_now > 0 {
            any_lit += 1;
        }
        if lit_now > 1 {
            multi_lit += 1;
        }

        if let Some(w) = timeline.as_mut() {
            let row: Vec<String> = out.iter().map(|v| format!("{v:.3}")).collect();
            writeln!(w, "{t},{}", row.join(","))?;
        }
        prev = shown;
    }
    if let Some(mut w) = timeline {
        w.flush()?;
    }

    let secs = windows.len() as f32 * p.window_ms / 1000.0;
    println!(
        "{} - {} windows, {:.1} s, layout {}",
        args.csv,
        windows.len(),
        secs,
        map.layout.label()
    );
    println!(
        "params: floor {} dBFS, threshold {} dB (centre +{}), relevance {} dB, range {} dB, \
         smoothing {} ms, background {} s, recovery {} s, hold {} ms, fade {} ms",
        p.floor_dbfs,
        p.threshold_db,
        p.center_offset_db,
        p.relevance_db,
        p.range_db,
        p.smoothing_ms,
        p.background_secs,
        p.recovery_secs,
        p.hold_ms,
        p.fade_ms
    );
    println!("\nZone   cues/min  lit %  median lit ms  p90 lit ms");
    for (ch, label) in ZONE_LABELS.iter().enumerate() {
        let z = &mut stats[ch];
        if z.current_ms > 0.0 {
            z.episodes_ms.push(z.current_ms);
        }
        z.episodes_ms.sort_by(|a, b| a.total_cmp(b));
        let pct = |q: f32| -> f32 {
            if z.episodes_ms.is_empty() {
                0.0
            } else {
                z.episodes_ms[((z.episodes_ms.len() - 1) as f32 * q) as usize]
            }
        };
        println!(
            "{label:>4}   {:8.1}  {:5.1}  {:13.0}  {:10.0}",
            z.onsets as f32 / secs * 60.0,
            100.0 * z.lit_windows as f32 / windows.len() as f32,
            pct(0.5),
            pct(0.9)
        );
    }
    let total = windows.len() as f32;
    println!(
        "\nAny zone lit {:.1}% of the time; two or more at once {:.1}%.",
        100.0 * any_lit as f32 / total,
        100.0 * multi_lit as f32 / total
    );
    delivery.delays.sort_by(f64::total_cmp);
    let delay = |q: f64| -> f64 {
        if delivery.delays.is_empty() {
            0.0
        } else {
            delivery.delays[((delivery.delays.len() - 1) as f64 * q) as usize]
        }
    };
    println!(
        "Border updates at a {} Hz cap: {:.1}/s on average ({} total, {} early for new cues). \
         New cue to send: median {:.0} ms, p95 {:.0} ms, max {:.0} ms (scheduler only).",
        args.rate_hz,
        delivery.sends as f32 / secs,
        delivery.sends,
        delivery.early_sends,
        delay(0.5),
        delay(0.95),
        delay(1.0)
    );
    println!(
        "Analysis cost: {:.2} us per 10 ms window ({:.4}% of one core).",
        analysis_time.as_secs_f64() * 1e6 / windows.len() as f64,
        100.0 * analysis_time.as_secs_f64() / secs as f64
    );
    if let Some(path) = &args.timeline {
        println!("Wrote per-window intensities to {path}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delivery_tracks_simultaneous_onsets_and_a_buffered_pulse() {
        let mut stats = DeliveryStats::default();
        let mut scheduler = CueScheduler::new(DeliveryParams::default());
        let mut levels = [0.0; ZONE_COUNT];
        levels[0] = 0.001;
        levels[1] = 0.5;
        stats.offer(&mut scheduler, 0.0, &levels);
        assert_eq!(scheduler.sent()[0], 1);
        levels[2] = 0.5;
        stats.offer(&mut scheduler, 10.0, &levels);
        levels[3] = 1.0;
        stats.offer(&mut scheduler, 20.0, &levels);
        levels[3] = 0.0;
        stats.offer(&mut scheduler, 50.0, &levels);
        assert_eq!(stats.sends, 3);
        assert_eq!(stats.early_sends, 1);
        assert_eq!(stats.delays, [0.0, 0.0, 0.0, 30.0]);
    }
}
