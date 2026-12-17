//! From per-channel cue intensities to what the border actually draws.
//!
//! Platform-neutral. Two parts:
//!
//! - [`ZoneMap`] folds channels into the seven fixed border zones, so the
//!   overlay never needs to know the device layout.
//! - [`CueScheduler`] decides when a snapshot is worth sending: quantized so
//!   imperceptible changes are never sent, capped at a sustained rate, with
//!   one early send so a new cue isn't held back by the cap, and silent once
//!   everything has settled.

use serde::Serialize;

use super::layout::{ChannelMap, Layout, Speaker};

/// Border zones, in snapshot order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Zone {
    FrontLeft,
    FrontCenter,
    FrontRight,
    SideLeft,
    SideRight,
    BackLeft,
    BackRight,
}

pub const ZONE_COUNT: usize = 7;

pub const ZONES: [Zone; ZONE_COUNT] = [
    Zone::FrontLeft,
    Zone::FrontCenter,
    Zone::FrontRight,
    Zone::SideLeft,
    Zone::SideRight,
    Zone::BackLeft,
    Zone::BackRight,
];

impl Zone {
    pub fn index(self) -> usize {
        self as usize
    }

    pub fn is_front(self) -> bool {
        matches!(self, Zone::FrontLeft | Zone::FrontCenter | Zone::FrontRight)
    }
}

/// Intensity per zone, `0.0..=1.0`.
pub type ZoneLevels = [f32; ZONE_COUNT];

/// Quantized intensity per zone, `0..=steps`. What is sent to the UI.
pub type Snapshot = [u8; ZONE_COUNT];

/// Which zones each channel lights.
#[derive(Debug, Clone)]
pub struct ZoneMap {
    per_channel: Vec<Vec<Zone>>,
}

impl ZoneMap {
    /// 7.1 maps every speaker to its own zone. 5.1 has one surround per
    /// side, which lights both the side and the back of the border on that
    /// side: it can't say which of the two the sound is nearer.
    pub fn new(map: &ChannelMap) -> Self {
        let five_one = matches!(map.layout, Layout::Surround51Back | Layout::Surround51Side);
        let per_channel = map
            .channels
            .iter()
            .map(|speaker| match speaker {
                Some(Speaker::FrontLeft) | Some(Speaker::FrontLeftOfCenter) => {
                    vec![Zone::FrontLeft]
                }
                Some(Speaker::FrontRight) | Some(Speaker::FrontRightOfCenter) => {
                    vec![Zone::FrontRight]
                }
                Some(Speaker::FrontCenter) => vec![Zone::FrontCenter],
                Some(Speaker::SideLeft) | Some(Speaker::BackLeft) if five_one => {
                    vec![Zone::SideLeft, Zone::BackLeft]
                }
                Some(Speaker::SideRight) | Some(Speaker::BackRight) if five_one => {
                    vec![Zone::SideRight, Zone::BackRight]
                }
                Some(Speaker::SideLeft) => vec![Zone::SideLeft],
                Some(Speaker::SideRight) => vec![Zone::SideRight],
                Some(Speaker::BackLeft) => vec![Zone::BackLeft],
                Some(Speaker::BackRight) => vec![Zone::BackRight],
                Some(Speaker::BackCenter) => vec![Zone::BackLeft, Zone::BackRight],
                _ => Vec::new(),
            })
            .collect();
        Self { per_channel }
    }

    /// Folds channel intensities into zones, keeping the strongest channel
    /// for each zone. Zones in `hidden` stay dark.
    pub fn apply(&self, intensities: &[f32], hidden: &[bool; ZONE_COUNT]) -> ZoneLevels {
        let mut out = [0.0; ZONE_COUNT];
        for (zones, &value) in self.per_channel.iter().zip(intensities) {
            for zone in zones {
                let i = zone.index();
                if !hidden[i] && value > out[i] {
                    out[i] = value;
                }
            }
        }
        out
    }
}

/// Hidden-zone mask for the "surround only" option: fronts dark.
pub fn surround_only_mask() -> [bool; ZONE_COUNT] {
    ZONES.map(Zone::is_front)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DeliveryParams {
    /// Visible intensity steps. 16 is finer than opacity changes a player
    /// can see at a glance.
    pub steps: u8,
    /// Sustained snapshot rate cap.
    pub max_hz: f32,
}

impl Default for DeliveryParams {
    fn default() -> Self {
        Self {
            steps: 16,
            max_hz: 30.0,
        }
    }
}

/// Decides which snapshots to send.
///
/// Call [`offer`](Self::offer) after every analysis window (and while a
/// fade is finishing without audio); it returns a snapshot when one should
/// go out. A zone that rises above what is showing keeps its peak until the
/// next send, so a pulse that starts and ends inside one interval is still
/// delivered; a zone that falls sends its latest value.
#[derive(Debug, Clone)]
pub struct CueScheduler {
    params: DeliveryParams,
    interval_ms: f64,
    sent: Snapshot,
    /// Highest quantized value per zone since the last send.
    peak: Snapshot,
    latest: Snapshot,
    /// When the next regular send is allowed. Advanced by whole intervals,
    /// so 10 ms windows don't round a 33 ms interval up to 40.
    next_due_ms: Option<f64>,
    /// The last send went out early; the next must wait a full interval.
    last_was_early: bool,
}

impl CueScheduler {
    pub fn new(params: DeliveryParams) -> Self {
        Self {
            params,
            interval_ms: 1000.0 / params.max_hz.max(1.0) as f64,
            sent: [0; ZONE_COUNT],
            peak: [0; ZONE_COUNT],
            latest: [0; ZONE_COUNT],
            next_due_ms: None,
            last_was_early: false,
        }
    }

    pub fn params(&self) -> &DeliveryParams {
        &self.params
    }

    /// The last snapshot sent.
    pub fn sent(&self) -> &Snapshot {
        &self.sent
    }

    /// Whether the most recent snapshot used the early-onset allowance.
    pub fn last_was_early(&self) -> bool {
        self.last_was_early
    }

    /// Whether a change is waiting for the rate cap. Keep offering (on a
    /// short timer if no audio is arriving) until this is false.
    pub fn has_pending(&self) -> bool {
        self.pending() != self.sent
    }

    /// Offers the current zone levels at `now_ms` (any monotonic clock).
    pub fn offer(&mut self, now_ms: f64, levels: &ZoneLevels) -> Option<Snapshot> {
        let current = self.quantize(levels);
        let mut onset = false;
        for ((&now, &sent), peak) in current.iter().zip(&self.sent).zip(&mut self.peak) {
            if now > 0 && sent == 0 {
                onset = true;
            }
            *peak = (*peak).max(now);
        }
        self.latest = current;

        let snapshot = self.pending();
        if snapshot == self.sent {
            return None;
        }
        let due = self.next_due_ms.is_none_or(|t| now_ms >= t);
        let early = !due && onset && !self.last_was_early;
        if !(due || early) {
            return None;
        }

        self.next_due_ms = Some(match self.next_due_ms {
            // On schedule: keep the phase, unless the schedule fell behind
            // during a quiet spell.
            Some(t) if !early && now_ms - t < self.interval_ms => t + self.interval_ms,
            _ => now_ms + self.interval_ms,
        });
        self.last_was_early = early;
        self.sent = snapshot;
        self.peak = current;
        Some(snapshot)
    }

    /// Clears to dark at once (device loss, stop, disable). Returns the
    /// clearing snapshot if anything was showing.
    pub fn clear(&mut self, now_ms: f64) -> Option<Snapshot> {
        let was_lit = self.sent.iter().any(|&v| v > 0);
        self.peak = [0; ZONE_COUNT];
        self.latest = [0; ZONE_COUNT];
        if was_lit {
            self.sent = [0; ZONE_COUNT];
            self.next_due_ms = Some(now_ms + self.interval_ms);
            self.last_was_early = false;
            Some(self.sent)
        } else {
            None
        }
    }

    /// What would be sent now: the peak for zones that rose above what is
    /// showing, the latest value for the rest.
    fn pending(&self) -> Snapshot {
        std::array::from_fn(|i| {
            if self.peak[i] > self.sent[i] {
                self.peak[i]
            } else {
                self.latest[i]
            }
        })
    }

    fn quantize(&self, levels: &ZoneLevels) -> Snapshot {
        let steps = self.params.steps as f32;
        levels.map(|v| {
            if v <= 0.0 {
                0
            } else {
                // Round up so any visible intensity shows at least one step.
                (v.min(1.0) * steps).ceil() as u8
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::directional_audio::layout::{MASK_5_1_BACK, MASK_5_1_SIDE, MASK_7_1};

    const NONE: [bool; ZONE_COUNT] = [false; ZONE_COUNT];

    fn levels(pairs: &[(Zone, f32)]) -> ZoneLevels {
        let mut out = [0.0; ZONE_COUNT];
        for (z, v) in pairs {
            out[z.index()] = *v;
        }
        out
    }

    #[test]
    fn seven_one_maps_each_speaker_to_its_own_zone() {
        // FL FR C LFE BL BR SL SR
        let map = ZoneMap::new(&ChannelMap::from_mask(8, MASK_7_1));
        let out = map.apply(&[0.1, 0.2, 0.3, 1.0, 0.4, 0.5, 0.6, 0.7], &NONE);
        assert_eq!(out, [0.1, 0.3, 0.2, 0.6, 0.7, 0.4, 0.5]);
    }

    #[test]
    fn five_one_surrounds_light_side_and_back_together() {
        for mask in [MASK_5_1_BACK, MASK_5_1_SIDE] {
            // FL FR C LFE SurL SurR
            let map = ZoneMap::new(&ChannelMap::from_mask(6, mask));
            let out = map.apply(&[0.0, 0.0, 0.0, 0.0, 0.8, 0.3], &NONE);
            assert_eq!(out[Zone::SideLeft.index()], 0.8, "{mask:#x}");
            assert_eq!(out[Zone::BackLeft.index()], 0.8, "{mask:#x}");
            assert_eq!(out[Zone::SideRight.index()], 0.3, "{mask:#x}");
            assert_eq!(out[Zone::BackRight.index()], 0.3, "{mask:#x}");
        }
    }

    #[test]
    fn surround_only_hides_the_fronts() {
        let map = ZoneMap::new(&ChannelMap::from_mask(8, MASK_7_1));
        let out = map.apply(&[1.0; 8], &surround_only_mask());
        assert_eq!(out, [0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0]);
    }

    #[test]
    fn nothing_is_sent_while_everything_stays_dark() {
        let mut s = CueScheduler::new(DeliveryParams::default());
        for t in 0..100 {
            assert_eq!(s.offer(t as f64 * 10.0, &[0.0; ZONE_COUNT]), None);
        }
    }

    #[test]
    fn a_new_cue_goes_out_immediately() {
        let mut s = CueScheduler::new(DeliveryParams::default());
        let out = s.offer(0.0, &levels(&[(Zone::BackLeft, 1.0)]));
        assert_eq!(out.unwrap()[Zone::BackLeft.index()], 16);
    }

    #[test]
    fn a_second_onset_inside_the_interval_may_go_early_once() {
        let mut s = CueScheduler::new(DeliveryParams::default());
        // Regular send at t=0.
        assert!(s.offer(0.0, &levels(&[(Zone::FrontLeft, 0.5)])).is_some());
        // New zone 10 ms later: one early send allowed.
        assert!(s
            .offer(
                10.0,
                &levels(&[(Zone::FrontLeft, 0.5), (Zone::BackLeft, 1.0)])
            )
            .is_some());
        // Another new zone 10 ms after that: must wait for the interval.
        let three = levels(&[
            (Zone::FrontLeft, 0.5),
            (Zone::BackLeft, 1.0),
            (Zone::SideRight, 1.0),
        ]);
        assert_eq!(s.offer(20.0, &three), None);
        assert!(s.has_pending());
        // Due a full interval after the early send.
        assert_eq!(s.offer(40.0, &three), None);
        let out = s.offer(44.0, &three).unwrap();
        assert_eq!(out[Zone::SideRight.index()], 16);
    }

    #[test]
    fn sustained_change_is_capped_at_the_rate() {
        let mut s = CueScheduler::new(DeliveryParams::default());
        let mut sends = 0;
        // A level that changes every 10 ms window for 10 s.
        for i in 0..1000 {
            let v = 0.1 + 0.8 * ((i % 7) as f32 / 7.0);
            if s.offer(i as f64 * 10.0, &levels(&[(Zone::FrontLeft, v)]))
                .is_some()
            {
                sends += 1;
            }
        }
        // 30 Hz over 10 s, plus the first send; not 25 Hz from rounding each
        // interval up to the next 10 ms window.
        assert!(sends <= 301, "{sends}");
        assert!(sends >= 280, "{sends}");
    }

    #[test]
    fn a_pulse_between_sends_is_still_delivered() {
        let mut s = CueScheduler::new(DeliveryParams::default());
        assert!(s.offer(0.0, &levels(&[(Zone::FrontLeft, 0.25)])).is_some());
        // Use up the early send.
        assert!(s
            .offer(
                5.0,
                &levels(&[(Zone::FrontLeft, 0.25), (Zone::FrontRight, 0.25)])
            )
            .is_some());
        // A 10 ms pulse that is gone by the next window.
        assert_eq!(
            s.offer(
                10.0,
                &levels(&[
                    (Zone::FrontLeft, 0.25),
                    (Zone::FrontRight, 0.25),
                    (Zone::BackRight, 1.0)
                ])
            ),
            None
        );
        let after = levels(&[(Zone::FrontLeft, 0.25), (Zone::FrontRight, 0.25)]);
        assert_eq!(s.offer(20.0, &after), None);
        let out = s.offer(40.0, &after).unwrap();
        assert_eq!(out[Zone::BackRight.index()], 16, "{out:?}");
        // And it clears at the next interval.
        let out = s.offer(80.0, &after).unwrap();
        assert_eq!(out[Zone::BackRight.index()], 0, "{out:?}");
        assert!(!s.has_pending());
    }

    #[test]
    fn settling_sends_a_final_clear_then_goes_quiet() {
        let mut s = CueScheduler::new(DeliveryParams::default());
        s.offer(0.0, &levels(&[(Zone::SideLeft, 1.0)]));
        let mut last = None;
        let mut t = 0.0;
        // Fade over 250 ms in 10 ms steps, then silence.
        for i in 1..=60 {
            t = i as f64 * 10.0;
            let v = (1.0 - i as f32 * 0.04).max(0.0);
            if let Some(out) = s.offer(t, &levels(&[(Zone::SideLeft, v)])) {
                last = Some(out);
            }
        }
        assert_eq!(last.unwrap(), [0; ZONE_COUNT]);
        assert!(!s.has_pending());
        for i in 1..100 {
            assert_eq!(s.offer(t + i as f64 * 10.0, &[0.0; ZONE_COUNT]), None);
        }
    }

    #[test]
    fn a_falling_zone_sends_its_latest_value_not_an_old_peak() {
        let mut s = CueScheduler::new(DeliveryParams::default());
        s.offer(0.0, &levels(&[(Zone::BackLeft, 1.0)]));
        s.offer(10.0, &levels(&[(Zone::BackLeft, 0.75)]));
        let out = s.offer(34.0, &levels(&[(Zone::BackLeft, 0.5)])).unwrap();
        assert_eq!(out[Zone::BackLeft.index()], 8);
    }

    #[test]
    fn unchanged_steady_levels_send_nothing() {
        let mut s = CueScheduler::new(DeliveryParams::default());
        let steady = levels(&[(Zone::BackLeft, 0.5)]);
        assert!(s.offer(0.0, &steady).is_some());
        for i in 1..100 {
            assert_eq!(s.offer(i as f64 * 10.0, &steady), None);
        }
    }

    #[test]
    fn clear_darkens_at_once_and_only_when_something_showed() {
        let mut s = CueScheduler::new(DeliveryParams::default());
        assert_eq!(s.clear(0.0), None);
        s.offer(0.0, &levels(&[(Zone::BackLeft, 1.0)]));
        assert_eq!(s.clear(1.0), Some([0; ZONE_COUNT]));
        assert!(!s.has_pending());
    }

    #[test]
    fn any_visible_intensity_shows_at_least_one_step() {
        let mut s = CueScheduler::new(DeliveryParams::default());
        let out = s.offer(0.0, &levels(&[(Zone::BackLeft, 0.001)])).unwrap();
        assert_eq!(out[Zone::BackLeft.index()], 1);
    }
}
