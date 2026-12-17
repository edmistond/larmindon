//! Turns per-channel levels into directional cue intensities.
//!
//! Platform-neutral and allocation-free once built. Fed one analysis window at
//! a time (normally 10 ms), it yields an intensity in `0.0..=1.0` per channel.
//!
//! The measure is *prominence*: how much louder a channel is, relative to
//! the rest of the mix, than it usually is.
//!
//! 1. **Contrast.** A channel's level minus the power sum of every *other*
//!    non-LFE channel. Sound spread evenly across all speakers (ambience beds,
//!    music) leaves every contrast unchanged, and so does overall loudness.
//!    Against the rest rather than the total, so it has no ceiling: a channel
//!    that normally dominates the mix (the fronts) can still stand out.
//! 2. **Baseline.** A slow running average of each channel's contrast. Games
//!    mix surrounds well below the front (in Helldivers 2, 11–14 dB at the
//!    median), so comparing against each channel's own typical contrast keeps
//!    a real rear event from looking weaker than routine front activity.
//! 3. **Prominence** = contrast − baseline, after smoothing the contrast over
//!    `smoothing_ms` so 10 ms jitter in a busy mix doesn't read as events.
//!    Above `threshold_db` it lights the channel, reaching full intensity
//!    `range_db` higher.
//! 4. **Relevance.** A channel cues only while its contrast is at least
//!    `relevance_db`: it has to be a real part of what the player hears, not
//!    a usually-silent channel twitching. On a Helldivers 2 capture this, more
//!    than the threshold, is what separates rear events from noise.
//! 5. **Display.** Instant attack, a short hold, then a linear fade measured in
//!    elapsed time, so 30–50 ms impacts stay visible long enough to see.
//!
//! A steady source raises its own baseline and fades from view; how long that
//! takes is `background_secs`, deliberately a tunable rather than a side
//! effect.

use super::layout::{ChannelMap, Layout, Speaker};
use super::levels::{to_dbfs, ChannelLevel, DBFS_FLOOR};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CueParams {
    /// Duration of one analysis window.
    pub window_ms: f32,
    /// A channel quieter than this never cues: too quiet to matter, and its
    /// share is dominated by noise.
    pub floor_dbfs: f32,
    /// Prominence at which a cue starts to show.
    pub threshold_db: f32,
    /// Added to the threshold for the front centre channel. The centre
    /// carries what is in front of the player (and dialogue), so it needs
    /// more to stand out than a direction the player can't see.
    pub center_offset_db: f32,
    /// Added to the threshold for the front pair and the centre. Negative
    /// is more sensitive. Front, side, rear and surround offsets let a
    /// player turn down busy directions while keeping others visible.
    pub front_offset_db: f32,
    /// Added to the threshold for the 7.1 side pair.
    pub side_offset_db: f32,
    /// Added to the threshold for the 7.1 back pair (and a back centre).
    pub rear_offset_db: f32,
    /// Added to the threshold for the 5.1 surround pair, whichever way the
    /// device labels it. Separate from side and rear so switching between a
    /// 5.1 and a 7.1 device keeps both settings.
    pub surround_offset_db: f32,
    /// Minimum contrast (channel minus the rest of the mix) for a channel to
    /// cue at all.
    pub relevance_db: f32,
    /// Time constant of the contrast smoothing. 0 disables it.
    pub smoothing_ms: f32,
    /// Prominence above the threshold that reaches full intensity.
    pub range_db: f32,
    /// Time constant of the baseline while a channel's share is rising: about
    /// how long a steady source takes to be absorbed into the background.
    pub background_secs: f32,
    /// Time constant while the share is falling, so the baseline recovers
    /// quickly after loud passages.
    pub recovery_secs: f32,
    /// How long a cue stays at its peak before fading.
    pub hold_ms: f32,
    /// How long a full-intensity cue takes to fade to nothing.
    pub fade_ms: f32,
}

impl Default for CueParams {
    fn default() -> Self {
        Self {
            window_ms: 10.0,
            floor_dbfs: -60.0,
            // Provisional, from one Helldivers 2 mission capture; tune with
            // `examples/directional_replay`.
            threshold_db: 9.0,
            center_offset_db: 6.0,
            front_offset_db: 0.0,
            side_offset_db: 0.0,
            rear_offset_db: 0.0,
            surround_offset_db: 0.0,
            relevance_db: -6.0,
            smoothing_ms: 30.0,
            range_db: 12.0,
            background_secs: 8.0,
            recovery_secs: 2.0,
            hold_ms: 100.0,
            fade_ms: 250.0,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ChannelState {
    /// Running baseline of this channel's contrast, in dB.
    baseline: f32,
    /// Smoothed contrast, in dB.
    smoothed: f32,
    /// Windows that have contributed to the baseline, for warm-up.
    observed: u32,
    display: f32,
    hold_left_ms: f32,
}

pub struct CueAnalyzer {
    params: CueParams,
    /// Whether each channel can cue (false for LFE and unassigned channels).
    directional: Vec<bool>,
    /// Which threshold offsets apply to each channel.
    roles: Vec<Role>,
    state: Vec<ChannelState>,
    out: Vec<f32>,
}

impl CueAnalyzer {
    pub fn new(map: &ChannelMap, params: CueParams) -> Self {
        let directional: Vec<bool> = map
            .channels
            .iter()
            .map(|s| matches!(s, Some(sp) if *sp != Speaker::LowFrequency))
            .collect();
        let n = directional.len();
        let five_one = matches!(map.layout, Layout::Surround51Back | Layout::Surround51Side);
        let roles = map
            .channels
            .iter()
            .map(|s| Role::of(*s, five_one))
            .collect();
        Self {
            params,
            directional,
            roles,
            state: vec![
                ChannelState {
                    baseline: 0.0,
                    smoothed: 0.0,
                    observed: 0,
                    display: 0.0,
                    hold_left_ms: 0.0,
                };
                n
            ],
            out: vec![0.0; n],
        }
    }

    pub fn params(&self) -> &CueParams {
        &self.params
    }

    /// Changes the parameters without disturbing baselines or showing cues,
    /// so sensitivity and fade can be adjusted live. `window_ms` is fixed by
    /// the meter feeding the analyzer and is kept.
    pub fn set_params(&mut self, params: CueParams) {
        let window_ms = self.params.window_ms;
        self.params = CueParams {
            window_ms,
            ..params
        };
    }

    /// Current intensities, in channel order.
    pub fn intensities(&self) -> &[f32] {
        &self.out
    }

    /// Whether any cue is showing.
    pub fn any_active(&self) -> bool {
        self.out.iter().any(|&v| v > 0.0)
    }

    /// Analyses one window and returns the intensities, in channel order.
    pub fn process_window(&mut self, levels: &[ChannelLevel]) -> &[f32] {
        debug_assert_eq!(levels.len(), self.state.len());
        let p = self.params;

        // Power sum of the directional channels; each channel is compared
        // with this minus its own power.
        let total_power: f64 = levels
            .iter()
            .zip(&self.directional)
            .filter(|(_, d)| **d)
            .map(|(l, _)| power(l))
            .sum();

        let up_alpha = alpha(p.window_ms, p.background_secs);
        let down_alpha = alpha(p.window_ms, p.recovery_secs);
        let smooth_alpha = alpha(p.window_ms, p.smoothing_ms / 1000.0);

        for (ch, level) in levels.iter().enumerate() {
            let target = if !self.directional[ch] {
                0.0
            } else {
                let level_db = to_dbfs(level.rms);
                let st = &mut self.state[ch];
                if level_db < p.floor_dbfs {
                    0.0
                } else {
                    let rest_power = (total_power - power(level)).max(0.0);
                    let rest_db = if rest_power > 0.0 {
                        (10.0 * rest_power.log10()) as f32
                    } else {
                        DBFS_FLOOR
                    };
                    // Bounded so a lone channel over digital silence can't
                    // drag its baseline to an absurd value.
                    let raw = (level_db - rest_db).clamp(-MAX_CONTRAST_DB, MAX_CONTRAST_DB);
                    st.smoothed = if st.observed == 0 {
                        raw
                    } else {
                        st.smoothed + smooth_alpha * (raw - st.smoothed)
                    };
                    let contrast = st.smoothed;
                    let prominence = if st.observed == 0 {
                        0.0
                    } else {
                        contrast - st.baseline
                    };
                    // Warm-up: a plain running mean until the time constant
                    // takes over, so the first seconds don't cue on whatever
                    // happens to be loud at startup.
                    st.observed = st.observed.saturating_add(1);
                    let a = if contrast > st.baseline {
                        up_alpha
                    } else {
                        down_alpha
                    }
                    .max(1.0 / st.observed as f32);
                    st.baseline += a * (contrast - st.baseline);
                    if contrast < p.relevance_db {
                        0.0
                    } else {
                        let threshold = self.roles[ch].threshold(&p);
                        ((prominence - threshold) / p.range_db).clamp(0.0, 1.0)
                    }
                }
            };
            self.out[ch] = self.state[ch].advance(target, p.window_ms, &p);
        }
        &self.out
    }

    /// Advances the fade by `elapsed_ms` with no new audio, e.g. while the
    /// endpoint is idle and delivers no packets. Baselines are left alone.
    pub fn idle(&mut self, elapsed_ms: f32) -> &[f32] {
        let p = self.params;
        for (ch, st) in self.state.iter_mut().enumerate() {
            self.out[ch] = st.advance(0.0, elapsed_ms, &p);
        }
        &self.out
    }

    /// Clears every cue at once, e.g. on device loss or stop.
    pub fn clear(&mut self) {
        for st in &mut self.state {
            st.display = 0.0;
            st.hold_left_ms = 0.0;
        }
        self.out.iter_mut().for_each(|v| *v = 0.0);
    }
}

impl ChannelState {
    fn advance(&mut self, target: f32, elapsed_ms: f32, p: &CueParams) -> f32 {
        if target >= self.display && target > 0.0 {
            self.display = target;
            self.hold_left_ms = p.hold_ms;
        } else if self.hold_left_ms > 0.0 {
            self.hold_left_ms -= elapsed_ms;
            if self.hold_left_ms < 0.0 {
                // Spend the overshoot on the fade.
                let over = -self.hold_left_ms;
                self.hold_left_ms = 0.0;
                self.display = fade(self.display, over, p).max(target);
            }
        } else {
            self.display = fade(self.display, elapsed_ms, p).max(target);
        }
        self.display
    }
}

/// Which group of offsets a channel's threshold takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Front,
    Center,
    Side,
    Rear,
    Surround,
    /// LFE, height and unassigned channels: never cue, so no threshold.
    Other,
}

impl Role {
    fn of(speaker: Option<Speaker>, five_one: bool) -> Self {
        match speaker {
            Some(Speaker::FrontLeft)
            | Some(Speaker::FrontRight)
            | Some(Speaker::FrontLeftOfCenter)
            | Some(Speaker::FrontRightOfCenter) => Role::Front,
            Some(Speaker::FrontCenter) => Role::Center,
            Some(Speaker::SideLeft)
            | Some(Speaker::SideRight)
            | Some(Speaker::BackLeft)
            | Some(Speaker::BackRight)
                if five_one =>
            {
                Role::Surround
            }
            Some(Speaker::SideLeft) | Some(Speaker::SideRight) => Role::Side,
            Some(Speaker::BackLeft) | Some(Speaker::BackRight) | Some(Speaker::BackCenter) => {
                Role::Rear
            }
            _ => Role::Other,
        }
    }

    /// The prominence at which this channel starts to cue. Never below
    /// `MIN_THRESHOLD_DB`, however the offsets combine: a cue must always be
    /// a rise above the usual mix.
    fn threshold(self, p: &CueParams) -> f32 {
        let offset = match self {
            Role::Front => p.front_offset_db,
            Role::Center => p.front_offset_db + p.center_offset_db,
            Role::Side => p.side_offset_db,
            Role::Rear => p.rear_offset_db,
            Role::Surround => p.surround_offset_db,
            Role::Other => 0.0,
        };
        (p.threshold_db + offset).max(MIN_THRESHOLD_DB)
    }
}

/// Lowest effective threshold, in dB of prominence.
const MIN_THRESHOLD_DB: f32 = 1.0;

/// Contrast is clamped to ±this many dB.
const MAX_CONTRAST_DB: f32 = 40.0;

fn power(level: &ChannelLevel) -> f64 {
    (level.rms as f64) * (level.rms as f64)
}

fn fade(value: f32, elapsed_ms: f32, p: &CueParams) -> f32 {
    if p.fade_ms <= 0.0 {
        return 0.0;
    }
    (value - elapsed_ms / p.fade_ms).max(0.0)
}

/// EMA coefficient for a time constant of `secs` at `window_ms` per step.
fn alpha(window_ms: f32, secs: f32) -> f32 {
    if secs <= 0.0 {
        return 1.0;
    }
    1.0 - (-window_ms / (secs * 1000.0)).exp()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::directional_audio::layout::{ChannelMap, MASK_7_1};

    // 7.1 channel order: FL FR C LFE BL BR SL SR
    const BL: usize = 4;
    const SR: usize = 7;

    fn db(level_db: f32) -> ChannelLevel {
        let a = 10f32.powf(level_db / 20.0);
        ChannelLevel { rms: a, peak: a }
    }

    /// A typical game bed: fronts at `front`, centre a little lower,
    /// surrounds 12 dB under the fronts, LFE silent.
    fn bed(front: f32) -> [ChannelLevel; 8] {
        let s = front - 12.0;
        [
            db(front),
            db(front),
            db(front - 3.0),
            db(-120.0),
            db(s),
            db(s),
            db(s),
            db(s),
        ]
    }

    fn analyzer() -> CueAnalyzer {
        CueAnalyzer::new(&ChannelMap::from_mask(8, MASK_7_1), CueParams::default())
    }

    fn run(a: &mut CueAnalyzer, frame: &[ChannelLevel], windows: usize) -> Vec<f32> {
        let mut last = Vec::new();
        for _ in 0..windows {
            last = a.process_window(frame).to_vec();
        }
        last
    }

    #[test]
    fn a_steady_bed_with_quiet_surrounds_raises_no_cue() {
        let mut a = analyzer();
        let out = run(&mut a, &bed(-30.0), 1000);
        assert!(out.iter().all(|&v| v == 0.0), "{out:?}");
    }

    #[test]
    fn overall_loudness_changes_do_not_cue() {
        let mut a = analyzer();
        run(&mut a, &bed(-40.0), 500);
        // The whole mix jumps 15 dB: every share is unchanged.
        let out = run(&mut a, &bed(-25.0), 1);
        assert!(out.iter().all(|&v| v == 0.0), "{out:?}");
    }

    #[test]
    fn a_burst_behind_lights_only_that_channel() {
        let mut a = analyzer();
        run(&mut a, &bed(-30.0), 500);
        let mut burst = bed(-30.0);
        burst[BL] = db(-24.0); // 18 dB above its usual -42
        let out = run(&mut a, &burst, 10);
        assert!(out[BL] > 0.5, "{out:?}");
        for (ch, v) in out.iter().enumerate() {
            if ch != BL {
                assert!(*v < 0.1, "channel {ch} lit: {out:?}");
            }
        }
    }

    #[test]
    fn a_short_impact_holds_then_fades_in_fade_ms() {
        let mut a = analyzer();
        let base = bed(-30.0);
        run(&mut a, &base, 500);
        let mut impact = base;
        impact[SR] = db(-12.0); // far above the threshold: full intensity
        assert_eq!(run(&mut a, &impact, 10)[SR], 1.0);

        // Hold 100 ms, then fade 250 ms: still lit at 300 ms, gone by 360 ms.
        let after_300 = run(&mut a, &base, 30)[SR];
        assert!(after_300 > 0.0 && after_300 < 0.5, "{after_300}");
        assert_eq!(run(&mut a, &base, 6)[SR], 0.0);
    }

    #[test]
    fn a_steady_rear_source_stays_visible_then_is_absorbed() {
        let mut a = analyzer();
        let base = bed(-30.0);
        run(&mut a, &base, 1000);
        let mut steady = base;
        steady[BL] = db(-26.0);
        assert!(
            run(&mut a, &steady, 200)[BL] > 0.0,
            "still visible after 2 s"
        );
        assert_eq!(run(&mut a, &steady, 6000)[BL], 0.0, "absorbed after 60 s");
    }

    #[test]
    fn a_front_channel_that_usually_dominates_can_still_cue() {
        let mut a = analyzer();
        run(&mut a, &bed(-30.0), 500);
        let mut left = bed(-30.0);
        left[0] = db(-16.0); // FL 14 dB up, nothing else changes
        let out = run(&mut a, &left, 10);
        assert!(out[0] > 0.0, "{out:?}");
        assert!(out[1..].iter().all(|&v| v == 0.0), "{out:?}");
    }

    #[test]
    fn a_rise_that_stays_minor_in_the_mix_is_not_relevant() {
        // BL normally sits 30 dB under the fronts, so a 20 dB rise is very
        // prominent for BL, yet it is still ~11 dB under the rest of the mix.
        let mut quiet_bl = bed(-30.0);
        quiet_bl[BL] = db(-60.0 + 0.5);
        let mut a = analyzer();
        run(&mut a, &quiet_bl, 500);
        let mut twitch = quiet_bl;
        twitch[BL] = db(-37.0);
        assert_eq!(run(&mut a, &twitch, 20)[BL], 0.0, "gated as irrelevant");

        // The same rise with the gate opened all the way does cue: it is the
        // relevance gate, not the threshold, that holds it back.
        let mut open = CueAnalyzer::new(
            &ChannelMap::from_mask(8, MASK_7_1),
            CueParams {
                relevance_db: -40.0,
                ..CueParams::default()
            },
        );
        run(&mut open, &quiet_bl, 500);
        assert!(run(&mut open, &twitch, 20)[BL] > 0.0);
    }

    #[test]
    fn smoothing_delays_a_sharp_onset_only_slightly() {
        let mut a = analyzer();
        run(&mut a, &bed(-30.0), 500);
        let mut impact = bed(-30.0);
        impact[SR] = db(-12.0);
        let windows_to_cue = (1..=10)
            .find(|_| a.process_window(&impact)[SR] > 0.0)
            .expect("cues within 100 ms");
        assert!(windows_to_cue <= 3, "took {windows_to_cue} windows");
    }

    /// The same rise lights a front speaker but not the centre, which needs
    /// `center_offset_db` more.
    #[test]
    fn the_centre_needs_more_prominence_than_other_fronts() {
        const FL: usize = 0;
        const C: usize = 2;
        let mut a = analyzer();
        run(&mut a, &bed(-30.0), 1000);
        // A 14 dB jump clears the 9 dB threshold but not 9 + 6.
        for ch in [FL, C] {
            let mut b = analyzer();
            run(&mut b, &bed(-30.0), 1000);
            let mut frame = bed(-30.0);
            frame[ch] = db(to_dbfs(frame[ch].rms) + 14.0);
            let out = run(&mut b, &frame, 10);
            if ch == FL {
                assert!(out[FL] > 0.0, "{out:?}");
            } else {
                assert_eq!(out[C], 0.0, "{out:?}");
            }
        }
        // With the offset removed the centre behaves like the other fronts.
        let mut frame = bed(-30.0);
        frame[C] = db(to_dbfs(frame[C].rms) + 14.0);
        a.set_params(CueParams {
            center_offset_db: 0.0,
            ..CueParams::default()
        });
        let out = run(&mut a, &frame, 10);
        assert!(out[C] > 0.0, "{out:?}");
    }

    /// A 14 dB rise in `ch` after a settled bed, under `params`.
    fn lights_after_rise(params: CueParams, ch: usize) -> bool {
        let mut a = CueAnalyzer::new(&ChannelMap::from_mask(8, MASK_7_1), params);
        run(&mut a, &bed(-30.0), 1000);
        let mut frame = bed(-30.0);
        frame[ch] = db(to_dbfs(frame[ch].rms) + 14.0);
        run(&mut a, &frame, 10)[ch] > 0.0
    }

    #[test]
    fn zone_offsets_apply_only_to_their_own_zone() {
        const FL: usize = 0;
        const C: usize = 2;
        const SL: usize = 6;
        // Default: a 14 dB rise clears 9 dB everywhere but the centre.
        let p = CueParams::default();
        assert!(lights_after_rise(p, FL));
        assert!(lights_after_rise(p, SL));
        assert!(lights_after_rise(p, BL));
        // Rear made 6 dB less sensitive: only the rear goes dark.
        let rear_down = CueParams {
            rear_offset_db: 6.0,
            ..p
        };
        assert!(!lights_after_rise(rear_down, BL));
        assert!(lights_after_rise(rear_down, SL));
        assert!(lights_after_rise(rear_down, FL));
        // Front made more sensitive carries the centre with it.
        let front_up = CueParams {
            front_offset_db: -3.0,
            ..p
        };
        assert!(lights_after_rise(front_up, C));
        // The 5.1 surround offset doesn't touch a 7.1 side pair.
        let surround_down = CueParams {
            surround_offset_db: 12.0,
            ..p
        };
        assert!(lights_after_rise(surround_down, SL));
    }

    #[test]
    fn surround_offset_drives_a_five_one_surround_pair() {
        use crate::directional_audio::layout::MASK_5_1_SIDE;
        // FL FR C LFE SL SR
        let map = ChannelMap::from_mask(6, MASK_5_1_SIDE);
        let bed6 = |front: f32| {
            let b = bed(front);
            [b[0], b[1], b[2], b[3], b[6], b[7]]
        };
        for (offset, expect) in [(0.0, true), (6.0, false)] {
            let params = CueParams {
                surround_offset_db: offset,
                // The 7.1 side offset must not apply here.
                side_offset_db: 12.0,
                ..CueParams::default()
            };
            let mut a = CueAnalyzer::new(&map, params);
            let quiet = bed6(-30.0);
            run(&mut a, &quiet, 1000);
            let mut frame = quiet;
            frame[4] = db(to_dbfs(frame[4].rms) + 14.0);
            let lit = run(&mut a, &frame, 10)[4] > 0.0;
            assert_eq!(lit, expect, "surround offset {offset}");
        }
    }

    #[test]
    fn offsets_never_push_the_threshold_below_the_minimum() {
        let p = CueParams {
            threshold_db: 3.0,
            rear_offset_db: -12.0,
            ..CueParams::default()
        };
        assert_eq!(Role::Rear.threshold(&p), MIN_THRESHOLD_DB);
        // A steady bed still raises nothing.
        let mut a = CueAnalyzer::new(&ChannelMap::from_mask(8, MASK_7_1), p);
        let out = run(&mut a, &bed(-30.0), 1000);
        assert!(out.iter().all(|&v| v == 0.0), "{out:?}");
    }

    #[test]
    fn set_params_keeps_the_window_length() {
        let mut a = analyzer();
        a.set_params(CueParams {
            window_ms: 50.0,
            fade_ms: 500.0,
            ..CueParams::default()
        });
        assert_eq!(a.params().window_ms, 10.0);
        assert_eq!(a.params().fade_ms, 500.0);
    }

    #[test]
    fn quiet_sounds_below_the_floor_never_cue() {
        let mut a = analyzer();
        let mut quiet = [db(-120.0); 8];
        run(&mut a, &quiet, 100);
        quiet[BL] = db(-70.0);
        assert_eq!(run(&mut a, &quiet, 10)[BL], 0.0);
    }

    #[test]
    fn lfe_is_never_a_direction() {
        let mut a = analyzer();
        run(&mut a, &bed(-30.0), 500);
        let mut rumble = bed(-30.0);
        rumble[3] = db(-6.0);
        let out = run(&mut a, &rumble, 5);
        assert_eq!(out[3], 0.0);
        assert!(out.iter().all(|&v| v == 0.0), "{out:?}");
    }

    #[test]
    fn idle_finishes_the_fade_without_audio() {
        let mut a = analyzer();
        let base = bed(-30.0);
        run(&mut a, &base, 500);
        let mut impact = base;
        impact[BL] = db(-12.0);
        run(&mut a, &impact, 2);
        assert!(a.any_active());
        a.idle(100.0 + 250.0 + 10.0);
        assert!(!a.any_active());
    }

    #[test]
    fn clear_drops_every_cue_immediately() {
        let mut a = analyzer();
        run(&mut a, &bed(-30.0), 500);
        let mut impact = bed(-30.0);
        impact[BL] = db(-12.0);
        run(&mut a, &impact, 2);
        a.clear();
        assert!(!a.any_active());
    }
}
