//! Directional cues from a multichannel playback device.
//!
//! Analysis-only and separate from transcription: it reads the device carrying
//! game audio, never the caption source, and nothing it captures is recorded
//! or sent anywhere. See `directional-audio-plan.md`.
//!
//! [`layout`], [`levels`] and [`cues`] are platform-neutral so their tests run
//! everywhere and a later PipeWire port can reuse them. Only the capture
//! worker is Windows-specific.

pub mod cues;
pub mod layout;
pub mod levels;

#[cfg(target_os = "windows")]
pub mod wasapi_loopback;
