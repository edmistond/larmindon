//! Speaker positions for multichannel playback formats.
//!
//! Platform-neutral. The channel mask uses the `WAVEFORMATEXTENSIBLE` bit
//! layout: channel `n` of an interleaved frame carries the speaker of the
//! `n`-th set bit, counting up from bit 0. A later PipeWire port can map its
//! channel positions onto the same [`Speaker`] values.

use serde::Serialize;

/// One loudspeaker position, in mask bit order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub enum Speaker {
    FrontLeft,
    FrontRight,
    FrontCenter,
    LowFrequency,
    BackLeft,
    BackRight,
    FrontLeftOfCenter,
    FrontRightOfCenter,
    BackCenter,
    SideLeft,
    SideRight,
    TopCenter,
    TopFrontLeft,
    TopFrontCenter,
    TopFrontRight,
    TopBackLeft,
    TopBackCenter,
    TopBackRight,
}

/// Bit `i` of a channel mask is `MASK_ORDER[i]`.
const MASK_ORDER: [Speaker; 18] = [
    Speaker::FrontLeft,
    Speaker::FrontRight,
    Speaker::FrontCenter,
    Speaker::LowFrequency,
    Speaker::BackLeft,
    Speaker::BackRight,
    Speaker::FrontLeftOfCenter,
    Speaker::FrontRightOfCenter,
    Speaker::BackCenter,
    Speaker::SideLeft,
    Speaker::SideRight,
    Speaker::TopCenter,
    Speaker::TopFrontLeft,
    Speaker::TopFrontCenter,
    Speaker::TopFrontRight,
    Speaker::TopBackLeft,
    Speaker::TopBackCenter,
    Speaker::TopBackRight,
];

pub const MASK_MONO: u32 = 0x4;
pub const MASK_STEREO: u32 = 0x3;
/// `KSAUDIO_SPEAKER_5POINT1`: front pair, center, LFE, back pair.
pub const MASK_5_1_BACK: u32 = 0x3F;
/// `KSAUDIO_SPEAKER_5POINT1_SURROUND`: front pair, center, LFE, side pair.
pub const MASK_5_1_SIDE: u32 = 0x60F;
/// `KSAUDIO_SPEAKER_7POINT1_SURROUND`: front pair, center, LFE, back and side pairs.
pub const MASK_7_1: u32 = 0x63F;

impl Speaker {
    pub fn mask_bit(self) -> u32 {
        let index = MASK_ORDER
            .iter()
            .position(|s| *s == self)
            .expect("every speaker is in MASK_ORDER");
        1 << index
    }

    /// The speaker whose [`short_label`](Self::short_label) is `label`.
    pub fn from_short_label(label: &str) -> Option<Speaker> {
        MASK_ORDER
            .iter()
            .copied()
            .find(|s| s.short_label() == label)
    }

    /// Compact label for meters and logs.
    pub fn short_label(self) -> &'static str {
        match self {
            Speaker::FrontLeft => "FL",
            Speaker::FrontRight => "FR",
            Speaker::FrontCenter => "C",
            Speaker::LowFrequency => "LFE",
            Speaker::BackLeft => "BL",
            Speaker::BackRight => "BR",
            Speaker::FrontLeftOfCenter => "FLC",
            Speaker::FrontRightOfCenter => "FRC",
            Speaker::BackCenter => "BC",
            Speaker::SideLeft => "SL",
            Speaker::SideRight => "SR",
            Speaker::TopCenter => "TC",
            Speaker::TopFrontLeft => "TFL",
            Speaker::TopFrontCenter => "TFC",
            Speaker::TopFrontRight => "TFR",
            Speaker::TopBackLeft => "TBL",
            Speaker::TopBackCenter => "TBC",
            Speaker::TopBackRight => "TBR",
        }
    }
}

/// What a channel map amounts to for directional cues.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Layout {
    Mono,
    Stereo,
    /// 5.1 whose surround pair is labelled back.
    Surround51Back,
    /// 5.1 whose surround pair is labelled side.
    Surround51Side,
    /// 7.1 with separate side and back pairs.
    Surround71,
    /// A consistent mask that is none of the above.
    Other,
    /// No mask, or a mask that disagrees with the channel count. Speaker
    /// positions cannot be trusted.
    Unverified,
}

impl Layout {
    pub fn label(self) -> &'static str {
        match self {
            Layout::Mono => "mono",
            Layout::Stereo => "stereo",
            Layout::Surround51Back => "5.1 (back)",
            Layout::Surround51Side => "5.1 (side)",
            Layout::Surround71 => "7.1",
            Layout::Other => "other",
            Layout::Unverified => "unverified",
        }
    }

    /// Whether the layout carries anything behind the listener.
    pub fn supports_direction(self) -> bool {
        matches!(
            self,
            Layout::Surround51Back | Layout::Surround51Side | Layout::Surround71
        )
    }
}

/// The speaker carried by each interleaved channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChannelMap {
    /// `None` for a channel the mask does not account for.
    pub channels: Vec<Option<Speaker>>,
    pub layout: Layout,
}

impl ChannelMap {
    pub fn from_mask(channel_count: usize, mask: u32) -> Self {
        let mut assigned = MASK_ORDER
            .iter()
            .enumerate()
            .filter(|(bit, _)| mask & (1 << bit) != 0)
            .map(|(_, speaker)| Some(*speaker));
        let channels: Vec<Option<Speaker>> = (0..channel_count)
            .map(|_| assigned.next().flatten())
            .collect();

        // Positions are trusted only when every channel has exactly one bit:
        // never inferred from the channel count alone.
        let consistent = mask != 0 && mask.count_ones() as usize == channel_count;
        let layout = if !consistent {
            Layout::Unverified
        } else {
            match mask {
                MASK_MONO => Layout::Mono,
                MASK_STEREO => Layout::Stereo,
                MASK_5_1_BACK => Layout::Surround51Back,
                MASK_5_1_SIDE => Layout::Surround51Side,
                MASK_7_1 => Layout::Surround71,
                _ => Layout::Other,
            }
        };

        Self { channels, layout }
    }

    /// The channel index carrying `speaker`, if any.
    pub fn index_of(&self, speaker: Speaker) -> Option<usize> {
        self.channels.iter().position(|s| *s == Some(speaker))
    }

    /// Labels in channel order; `ch<n>` for an unassigned channel.
    pub fn labels(&self) -> Vec<String> {
        self.channels
            .iter()
            .enumerate()
            .map(|(i, s)| match s {
                Some(speaker) => speaker.short_label().to_string(),
                None => format!("ch{i}"),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Speaker::*;

    #[test]
    fn seven_one_maps_channels_in_mask_bit_order() {
        let map = ChannelMap::from_mask(8, MASK_7_1);
        assert_eq!(map.layout, Layout::Surround71);
        assert_eq!(
            map.channels,
            [
                FrontLeft,
                FrontRight,
                FrontCenter,
                LowFrequency,
                BackLeft,
                BackRight,
                SideLeft,
                SideRight
            ]
            .map(Some)
            .to_vec()
        );
        assert_eq!(map.index_of(SideLeft), Some(6));
        assert_eq!(map.index_of(BackRight), Some(5));
    }

    #[test]
    fn both_five_one_variants_are_recognised() {
        let back = ChannelMap::from_mask(6, MASK_5_1_BACK);
        assert_eq!(back.layout, Layout::Surround51Back);
        assert_eq!(back.channels[4], Some(BackLeft));

        let side = ChannelMap::from_mask(6, MASK_5_1_SIDE);
        assert_eq!(side.layout, Layout::Surround51Side);
        assert_eq!(side.channels[4], Some(SideLeft));
        assert_eq!(side.channels[5], Some(SideRight));
    }

    #[test]
    fn stereo_and_mono_carry_no_direction() {
        let stereo = ChannelMap::from_mask(2, MASK_STEREO);
        assert_eq!(stereo.layout, Layout::Stereo);
        assert!(!stereo.layout.supports_direction());
        assert_eq!(ChannelMap::from_mask(1, MASK_MONO).layout, Layout::Mono);
    }

    #[test]
    fn a_mask_that_disagrees_with_the_channel_count_is_unverified() {
        // Eight channels but only a 5.1 mask: the last two are unaccounted for.
        let map = ChannelMap::from_mask(8, MASK_5_1_BACK);
        assert_eq!(map.layout, Layout::Unverified);
        assert_eq!(map.channels[5], Some(BackRight));
        assert_eq!(map.channels[6], None);
        assert_eq!(map.labels()[7], "ch7");

        // A mask with more speakers than channels.
        assert_eq!(
            ChannelMap::from_mask(6, MASK_7_1).layout,
            Layout::Unverified
        );
    }

    #[test]
    fn no_mask_is_never_guessed_from_the_channel_count() {
        let map = ChannelMap::from_mask(6, 0);
        assert_eq!(map.layout, Layout::Unverified);
        assert!(map.channels.iter().all(Option::is_none));
    }

    #[test]
    fn an_unusual_consistent_mask_is_other() {
        // Quad: front pair and back pair.
        let map = ChannelMap::from_mask(4, 0x33);
        assert_eq!(map.layout, Layout::Other);
        assert!(!map.layout.supports_direction());
    }

    #[test]
    fn short_labels_round_trip() {
        for s in MASK_ORDER {
            assert_eq!(Speaker::from_short_label(s.short_label()), Some(s));
        }
        assert_eq!(Speaker::from_short_label("ch3"), None);
    }

    #[test]
    fn mask_bits_round_trip() {
        assert_eq!(FrontLeft.mask_bit(), 0x1);
        assert_eq!(SideRight.mask_bit(), 0x400);
        assert_eq!(
            [
                FrontLeft,
                FrontRight,
                FrontCenter,
                LowFrequency,
                BackLeft,
                BackRight,
                SideLeft,
                SideRight
            ]
            .iter()
            .map(|s| s.mask_bit())
            .sum::<u32>(),
            MASK_7_1
        );
    }
}
