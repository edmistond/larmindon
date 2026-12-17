//! Interleaved frames in, border snapshots out.
//!
//! Platform-neutral glue between capture and the UI: windowed levels, cue
//! analysis, zones and delivery scheduling, plus an optional slow level
//! meter for a setup view. The capture worker feeds it packets and idle
//! ticks; everything here runs on the capture thread without allocating
//! per window.

use super::cues::{CueAnalyzer, CueParams};
use super::delivery::{
    surround_only_mask, CueScheduler, DeliveryParams, Snapshot, ZoneMap, ZONE_COUNT,
};
use super::layout::ChannelMap;
use super::levels::{to_dbfs, WindowMeter, DBFS_FLOOR};

/// Settings that can change while running, without reopening the device.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Tuning {
    pub cue: CueParams,
    /// Keep the front zones dark.
    pub surround_only: bool,
    /// Report per-channel levels for a setup meter.
    pub meter: bool,
}

/// Analysis window length.
const WINDOW_MS: u32 = 10;
/// Windows per level-meter report (100 ms, 10 reports a second).
const METER_WINDOWS: u32 = 10;

#[derive(Debug, Clone, PartialEq)]
pub enum PipelineOutput<'a> {
    /// A border snapshot to deliver.
    Cues(Snapshot),
    /// Loudest window per channel over the last 100 ms, in dBFS, in channel
    /// order. Only while [`Tuning::meter`] is set.
    Levels(&'a [f32]),
}

pub struct CuePipeline {
    meter: WindowMeter,
    analyzer: CueAnalyzer,
    zones: ZoneMap,
    scheduler: CueScheduler,
    hidden: [bool; ZONE_COUNT],
    show_meter: bool,
    meter_peak_db: Vec<f32>,
    meter_windows: u32,
    /// The last meter report left a bar lit, even if the bucket is empty.
    meter_needs_clear: bool,
    /// When audio or an idle tick was last accounted for.
    last_ms: Option<f64>,
}

impl CuePipeline {
    pub fn new(map: &ChannelMap, sample_rate: u32, tuning: Tuning) -> Self {
        let channels = map.channels.len();
        let cue = CueParams {
            window_ms: WINDOW_MS as f32,
            ..tuning.cue
        };
        let mut pipeline = Self {
            meter: WindowMeter::for_rate(channels, sample_rate, WINDOW_MS),
            analyzer: CueAnalyzer::new(map, cue),
            zones: ZoneMap::new(map),
            scheduler: CueScheduler::new(DeliveryParams::default()),
            hidden: [false; ZONE_COUNT],
            show_meter: false,
            meter_peak_db: vec![DBFS_FLOOR; channels],
            meter_windows: 0,
            meter_needs_clear: false,
            last_ms: None,
        };
        pipeline.retune(tuning);
        pipeline
    }

    pub fn retune(&mut self, tuning: Tuning) {
        self.analyzer.set_params(tuning.cue);
        self.hidden = if tuning.surround_only {
            surround_only_mask()
        } else {
            [false; ZONE_COUNT]
        };
        if tuning.meter != self.show_meter {
            self.show_meter = tuning.meter;
            self.reset_meter();
            self.meter_needs_clear = false;
        }
    }

    /// Processes one captured packet received at `now_ms`.
    pub fn push(
        &mut self,
        samples: &[f32],
        discontinuity: bool,
        now_ms: f64,
        mut out: impl FnMut(PipelineOutput<'_>),
    ) {
        if discontinuity {
            self.meter.reset();
        }
        self.last_ms = Some(now_ms);
        let Self {
            meter,
            analyzer,
            zones,
            scheduler,
            hidden,
            show_meter,
            meter_peak_db,
            meter_windows,
            meter_needs_clear,
            ..
        } = self;
        meter.push_interleaved(samples, |levels| {
            let intensities = analyzer.process_window(levels);
            let zone_levels = zones.apply(intensities, hidden);
            if let Some(snapshot) = scheduler.offer(now_ms, &zone_levels) {
                out(PipelineOutput::Cues(snapshot));
            }
            if *show_meter {
                for (peak, level) in meter_peak_db.iter_mut().zip(levels) {
                    *peak = peak.max(to_dbfs(level.rms));
                }
                *meter_windows += 1;
                if *meter_windows >= METER_WINDOWS {
                    out(PipelineOutput::Levels(meter_peak_db));
                    *meter_needs_clear = meter_peak_db.iter().any(|&db| db > DBFS_FLOOR);
                    meter_peak_db.iter_mut().for_each(|v| *v = DBFS_FLOOR);
                    *meter_windows = 0;
                }
            }
        });
    }

    /// Advances fades when no audio has arrived since the last call.
    pub fn idle(&mut self, now_ms: f64, mut out: impl FnMut(PipelineOutput<'_>)) {
        let elapsed = self.last_ms.map_or(0.0, |t| (now_ms - t).max(0.0));
        self.last_ms = Some(now_ms);
        let intensities = self.analyzer.idle(elapsed as f32);
        let zone_levels = self.zones.apply(intensities, &self.hidden);
        if let Some(snapshot) = self.scheduler.offer(now_ms, &zone_levels) {
            out(PipelineOutput::Cues(snapshot));
        }
        if self.show_meter && (self.meter_windows > 0 || self.meter_needs_clear) {
            // Flush a partial bucket once. The next idle tick sends the
            // floor, just as it does after a complete 100 ms report.
            out(PipelineOutput::Levels(&self.meter_peak_db));
            self.meter_needs_clear = self.meter_peak_db.iter().any(|&db| db > DBFS_FLOOR);
            self.reset_meter();
        }
    }

    /// Whether something must advance soon even without audio: a cue is
    /// fading or a change is waiting for the rate cap.
    pub fn needs_prompt_tick(&self) -> bool {
        self.analyzer.any_active() || self.scheduler.has_pending()
    }

    /// Darkens everything at once. Returns the clearing snapshot if anything
    /// was showing.
    pub fn clear(&mut self, now_ms: f64) -> Option<Snapshot> {
        self.analyzer.clear();
        self.scheduler.clear(now_ms)
    }

    fn reset_meter(&mut self) {
        self.meter_peak_db.iter_mut().for_each(|v| *v = DBFS_FLOOR);
        self.meter_windows = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::directional_audio::delivery::Zone;
    use crate::directional_audio::layout::MASK_7_1;

    const RATE: u32 = 48_000;
    const FRAMES_PER_WINDOW: usize = 480;
    // 7.1 channel order: FL FR C LFE BL BR SL SR
    const BL: usize = 4;

    /// One 10 ms packet: a tone at `amps[ch]` per channel.
    fn packet(amps: [f32; 8]) -> Vec<f32> {
        let mut out = Vec::with_capacity(FRAMES_PER_WINDOW * 8);
        for i in 0..FRAMES_PER_WINDOW {
            let s = (i as f32 * 0.13).sin();
            for a in amps {
                out.push(a * s);
            }
        }
        out
    }

    fn bed() -> [f32; 8] {
        // Fronts at about -30 dBFS, surrounds 12 dB lower, LFE silent.
        let f = 0.045;
        let s = f / 4.0;
        [f, f, f * 0.7, 0.0, s, s, s, s]
    }

    struct Run {
        pipeline: CuePipeline,
        t: f64,
        cues: Vec<Snapshot>,
        meters: usize,
    }

    impl Run {
        fn new(tuning: Tuning) -> Self {
            Self {
                pipeline: CuePipeline::new(&ChannelMap::from_mask(8, MASK_7_1), RATE, tuning),
                t: 0.0,
                cues: Vec::new(),
                meters: 0,
            }
        }

        fn feed(&mut self, amps: [f32; 8], windows: usize) {
            let p = packet(amps);
            for _ in 0..windows {
                self.t += 10.0;
                let (cues, meters) = (&mut self.cues, &mut self.meters);
                self.pipeline.push(&p, false, self.t, |o| match o {
                    PipelineOutput::Cues(s) => cues.push(s),
                    PipelineOutput::Levels(_) => *meters += 1,
                });
            }
        }

        fn idle(&mut self, ms: f64) {
            self.t += ms;
            let cues = &mut self.cues;
            self.pipeline.idle(self.t, |o| {
                if let PipelineOutput::Cues(s) = o {
                    cues.push(s)
                }
            });
        }
    }

    #[test]
    fn a_rear_burst_reaches_the_border_and_fades_without_audio() {
        let mut r = Run::new(Tuning::default());
        r.feed(bed(), 1000);
        assert!(r.cues.is_empty(), "{:?}", r.cues);

        let mut burst = bed();
        burst[BL] = 0.2;
        r.feed(burst, 5);
        let lit = r.cues.last().expect("a cue was sent");
        assert!(lit[Zone::BackLeft.index()] > 0, "{lit:?}");
        assert!(r.pipeline.needs_prompt_tick());

        // The game falls silent: loopback delivers nothing, only idle ticks.
        for _ in 0..40 {
            r.idle(15.0);
        }
        assert_eq!(r.cues.last().unwrap(), &[0; ZONE_COUNT]);
        assert!(!r.pipeline.needs_prompt_tick());
    }

    #[test]
    fn surround_only_keeps_a_front_burst_dark() {
        let mut r = Run::new(Tuning {
            surround_only: true,
            ..Tuning::default()
        });
        r.feed(bed(), 1000);
        let mut burst = bed();
        burst[0] = 0.5;
        r.feed(burst, 5);
        assert!(r.cues.is_empty(), "{:?}", r.cues);
    }

    #[test]
    fn the_meter_reports_ten_times_a_second_only_when_asked() {
        let mut r = Run::new(Tuning::default());
        r.feed(bed(), 100);
        assert_eq!(r.meters, 0);
        r.pipeline.retune(Tuning {
            meter: true,
            ..Tuning::default()
        });
        r.feed(bed(), 100);
        assert_eq!(r.meters, 10);
    }

    #[test]
    fn idle_meter_clears_once_after_complete_and_partial_reports() {
        for windows in [3, 10, 13] {
            let mut r = Run::new(Tuning {
                meter: true,
                ..Tuning::default()
            });
            r.feed(bed(), windows);
            let mut reports = Vec::new();
            for _ in 0..5 {
                r.t += 100.0;
                r.pipeline.idle(r.t, |out| {
                    if let PipelineOutput::Levels(levels) = out {
                        reports.push(levels.to_vec());
                    }
                });
            }
            assert_eq!(reports.pop().unwrap(), [DBFS_FLOOR; 8]);
            if windows % 10 != 0 {
                assert!(reports.pop().unwrap()[0] > DBFS_FLOOR);
            }
            assert!(reports.is_empty());
        }
    }

    #[test]
    fn clear_darkens_a_showing_cue() {
        let mut r = Run::new(Tuning::default());
        r.feed(bed(), 1000);
        let mut burst = bed();
        burst[BL] = 0.2;
        r.feed(burst, 5);
        assert_eq!(r.pipeline.clear(r.t), Some([0; ZONE_COUNT]));
        assert!(!r.pipeline.needs_prompt_tick());
    }
}
