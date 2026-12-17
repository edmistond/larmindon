//! Per-channel level metering over fixed analysis windows.
//!
//! Platform-neutral. Capture packets rarely line up with analysis windows, so
//! [`WindowMeter`] accumulates interleaved frames across calls and reports a
//! level for every channel each time a window fills. Buffers are allocated
//! once; feeding audio allocates nothing.

/// Level of one channel over one analysis window, as linear amplitude
/// (full scale = 1.0).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ChannelLevel {
    pub rms: f32,
    pub peak: f32,
}

/// Floor reported for digital silence, so dB values stay finite.
pub const DBFS_FLOOR: f32 = -120.0;

pub fn to_dbfs(amplitude: f32) -> f32 {
    if amplitude <= 0.0 {
        return DBFS_FLOOR;
    }
    (20.0 * amplitude.log10()).max(DBFS_FLOOR)
}

pub struct WindowMeter {
    channels: usize,
    window_frames: usize,
    filled_frames: usize,
    sum_sq: Vec<f64>,
    peak: Vec<f32>,
    out: Vec<ChannelLevel>,
}

impl WindowMeter {
    pub fn new(channels: usize, window_frames: usize) -> Self {
        assert!(channels > 0, "a meter needs at least one channel");
        assert!(
            window_frames > 0,
            "an analysis window needs at least one frame"
        );
        Self {
            channels,
            window_frames,
            filled_frames: 0,
            sum_sq: vec![0.0; channels],
            peak: vec![0.0; channels],
            out: vec![ChannelLevel::default(); channels],
        }
    }

    /// A meter with `window_ms` windows at `sample_rate` (10 ms at 48 kHz is
    /// 480 frames).
    pub fn for_rate(channels: usize, sample_rate: u32, window_ms: u32) -> Self {
        let frames = (sample_rate as u64 * window_ms as u64 / 1000).max(1) as usize;
        Self::new(channels, frames)
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    pub fn window_frames(&self) -> usize {
        self.window_frames
    }

    /// Feeds interleaved samples and calls `on_window` once per completed
    /// window, in order. A partial window carries over to the next call.
    /// Samples past the last whole frame are ignored; capture always delivers
    /// whole frames.
    pub fn push_interleaved(
        &mut self,
        samples: &[f32],
        mut on_window: impl FnMut(&[ChannelLevel]),
    ) {
        debug_assert_eq!(samples.len() % self.channels, 0, "partial frame");
        for frame in samples.chunks_exact(self.channels) {
            for (ch, &s) in frame.iter().enumerate() {
                self.sum_sq[ch] += (s as f64) * (s as f64);
                let a = s.abs();
                if a > self.peak[ch] {
                    self.peak[ch] = a;
                }
            }
            self.filled_frames += 1;
            if self.filled_frames == self.window_frames {
                for ch in 0..self.channels {
                    self.out[ch] = ChannelLevel {
                        rms: (self.sum_sq[ch] / self.window_frames as f64).sqrt() as f32,
                        peak: self.peak[ch],
                    };
                }
                on_window(&self.out);
                self.clear_window();
            }
        }
    }

    /// Drops any partial window, e.g. after a discontinuity or format change.
    pub fn reset(&mut self) {
        self.clear_window();
    }

    fn clear_window(&mut self) {
        self.filled_frames = 0;
        self.sum_sq.iter_mut().for_each(|v| *v = 0.0);
        self.peak.iter_mut().for_each(|v| *v = 0.0);
    }
}

/// Pearson correlation of two equal-length series, or `None` when it is
/// undefined (fewer than two points, or either series is constant).
///
/// Used on per-window dB envelopes to tell whether two channels carry the
/// same signal — a 7.1 device whose back pair only duplicates the side pair
/// gives no separate rear cue.
pub fn correlation(a: &[f32], b: &[f32]) -> Option<f32> {
    if a.len() != b.len() || a.len() < 2 {
        return None;
    }
    let n = a.len() as f64;
    let mean_a = a.iter().map(|&v| v as f64).sum::<f64>() / n;
    let mean_b = b.iter().map(|&v| v as f64).sum::<f64>() / n;
    let (mut cov, mut var_a, mut var_b) = (0.0, 0.0, 0.0);
    for (&x, &y) in a.iter().zip(b) {
        let dx = x as f64 - mean_a;
        let dy = y as f64 - mean_b;
        cov += dx * dy;
        var_a += dx * dx;
        var_b += dy * dy;
    }
    if var_a <= f64::EPSILON || var_b <= f64::EPSILON {
        return None;
    }
    Some((cov / (var_a * var_b).sqrt()) as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn interleave(channels: &[Vec<f32>]) -> Vec<f32> {
        let frames = channels[0].len();
        (0..frames)
            .flat_map(|f| channels.iter().map(move |c| c[f]))
            .collect()
    }

    #[test]
    fn levels_are_per_channel() {
        let mut meter = WindowMeter::new(3, 4);
        let samples = interleave(&[vec![0.5; 4], vec![0.0; 4], vec![-1.0, 1.0, -1.0, 1.0]]);
        let mut windows = Vec::new();
        meter.push_interleaved(&samples, |w| windows.push(w.to_vec()));
        assert_eq!(windows.len(), 1);
        let w = &windows[0];
        assert!((w[0].rms - 0.5).abs() < 1e-6);
        assert_eq!(w[0].peak, 0.5);
        assert_eq!(
            w[1],
            ChannelLevel {
                rms: 0.0,
                peak: 0.0
            }
        );
        assert!((w[2].rms - 1.0).abs() < 1e-6);
        assert_eq!(w[2].peak, 1.0);
    }

    #[test]
    fn windows_span_packet_boundaries() {
        // 10 ms windows at 48 kHz, fed in awkward packet sizes.
        let mut meter = WindowMeter::for_rate(2, 48_000, 10);
        assert_eq!(meter.window_frames(), 480);
        let frames = 480 * 3 + 100;
        let samples = interleave(&[vec![0.25; frames], vec![0.0; frames]]);
        let mut count = 0;
        for packet in samples.chunks(2 * 333) {
            meter.push_interleaved(packet, |w| {
                count += 1;
                assert!((w[0].rms - 0.25).abs() < 1e-6);
                assert_eq!(w[1].rms, 0.0);
            });
        }
        assert_eq!(count, 3, "the trailing 100 frames are a partial window");
    }

    #[test]
    fn reset_discards_the_partial_window() {
        let mut meter = WindowMeter::new(1, 4);
        meter.push_interleaved(&[1.0, 1.0], |_| panic!("not a full window yet"));
        meter.reset();
        let mut windows = Vec::new();
        meter.push_interleaved(&[0.0; 4], |w| windows.push(w[0]));
        assert_eq!(
            windows,
            vec![ChannelLevel {
                rms: 0.0,
                peak: 0.0
            }]
        );
    }

    #[test]
    fn dbfs_is_finite_for_silence() {
        assert_eq!(to_dbfs(0.0), DBFS_FLOOR);
        assert_eq!(to_dbfs(1.0), 0.0);
        assert!((to_dbfs(0.5) - -6.0206).abs() < 1e-3);
    }

    #[test]
    fn correlation_tells_duplicated_from_independent_envelopes() {
        let a = [-60.0, -20.0, -40.0, -10.0, -55.0];
        let same_shape: Vec<f32> = a.iter().map(|v| v - 3.0).collect();
        assert!((correlation(&a, &same_shape).unwrap() - 1.0).abs() < 1e-6);

        let opposite: Vec<f32> = a.iter().map(|v| -v).collect();
        assert!((correlation(&a, &opposite).unwrap() + 1.0).abs() < 1e-6);

        assert_eq!(correlation(&a, &[-30.0; 5]), None, "constant series");
        assert_eq!(correlation(&[1.0], &[1.0]), None, "too short");
    }
}
