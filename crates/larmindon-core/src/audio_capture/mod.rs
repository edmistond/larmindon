use serde::Serialize;
use std::any::Any;
use std::collections::VecDeque;
use std::error::Error;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

const DEFAULT_CAPTURE_BUFFER_SECONDS: usize = 10;

/// Device type for UI organization
#[derive(Serialize, Clone, Debug, PartialEq)]
pub enum DeviceType {
    /// Per-application audio capture (highest priority, PipeWire only)
    #[allow(dead_code)]
    Application,
    /// Physical input devices (microphones)
    Input,
    /// System audio monitors
    Monitor,
}

/// Audio device information
#[derive(Serialize, Clone, Debug)]
pub struct AudioDevice {
    pub id: String,
    pub name: String,
    pub device_type: DeviceType,
    pub is_default: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub application_name: Option<String>,
}

/// Shared state describing the currently active capture session.
/// Written by AudioEngine, read by the PipeWire watcher for reconnect logic.
#[derive(Default)]
pub struct ActiveSessionInfo {
    pub device_id: Option<String>,
    pub application_name: Option<String>,
    pub device_type: Option<DeviceType>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioStreamMetadata {
    pub sample_rate: usize,
    pub channels: usize,
    pub sample_format: String,
    /// True only for the macOS Core Audio process tap path: an output device
    /// with no input streams of its own, read through a tap plus a private
    /// aggregate device.
    ///
    /// Worth distinguishing from "the source is a monitor", because a denial of
    /// that tap is indistinguishable from silence (see
    /// [`macos_tap`](macos_tap)) while an output device that also exposes input
    /// streams — a virtual loopback driver, say — is captured directly and
    /// needs no permission at all.
    pub uses_system_audio_tap: bool,
}

pub struct StartedAudioStream {
    pub stream: Box<dyn AudioStream>,
    pub metadata: AudioStreamMetadata,
}

/// Bounded mono PCM buffer shared by the capture callback and processing loop.
pub struct CaptureBuffer {
    samples: VecDeque<f32>,
    capacity: usize,
    dropped_samples: u64,
    pushed_samples: u64,
    nonzero_samples: u64,
}

impl CaptureBuffer {
    pub fn for_sample_rate(sample_rate: usize) -> Self {
        Self::with_capacity(sample_rate * DEFAULT_CAPTURE_BUFFER_SECONDS)
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            samples: VecDeque::with_capacity(capacity),
            capacity,
            dropped_samples: 0,
            pushed_samples: 0,
            nonzero_samples: 0,
        }
    }

    pub fn push_sample(&mut self, sample: f32) {
        // Counted before the capacity check and never reset by a drain: these
        // answer "did capture deliver anything, and did any of it carry
        // signal?" for the whole session, which is how a macOS tap denied by
        // TCC is told apart from a healthy one. A denied tap delivers samples
        // that are exactly zero, so an exact comparison is the right test.
        self.pushed_samples = self.pushed_samples.saturating_add(1);
        if sample != 0.0 {
            self.nonzero_samples = self.nonzero_samples.saturating_add(1);
        }
        if self.capacity == 0 {
            self.dropped_samples += 1;
            return;
        }
        if self.samples.len() == self.capacity {
            self.samples.pop_front();
            self.dropped_samples += 1;
        }
        self.samples.push_back(sample);
    }

    /// Append a contiguous packet. Count and copy in bulk on the common path.
    pub fn push_slice(&mut self, samples: &[f32]) {
        if samples.len() > self.capacity - self.samples.len() {
            // Keep the same eviction and accounting rules even for packets
            // larger than the entire buffer.
            self.extend_samples(samples.iter().copied());
            return;
        }
        let nonzero = samples.iter().filter(|&&s| s != 0.0).count();
        self.pushed_samples = self.pushed_samples.saturating_add(samples.len() as u64);
        self.nonzero_samples = self.nonzero_samples.saturating_add(nonzero as u64);
        self.samples.extend(samples.iter().copied());
    }

    pub fn extend_samples<I>(&mut self, samples: I)
    where
        I: IntoIterator<Item = f32>,
    {
        for sample in samples {
            self.push_sample(sample);
        }
    }

    pub fn drain_all(&mut self) -> (Vec<f32>, u64) {
        let drained = self.samples.drain(..).collect();
        let dropped = self.dropped_samples;
        self.dropped_samples = 0;
        (drained, dropped)
    }

    pub fn len(&self) -> usize {
        self.samples.len()
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    pub fn dropped_samples(&self) -> u64 {
        self.dropped_samples
    }

    /// Every sample capture has pushed this session, including ones later
    /// dropped or drained.
    pub fn pushed_samples(&self) -> u64 {
        self.pushed_samples
    }

    /// How many of those samples were not exactly zero.
    pub fn nonzero_samples(&self) -> u64 {
        self.nonzero_samples
    }

    pub fn set_capacity(&mut self, capacity: usize) {
        self.capacity = capacity;
        while self.samples.len() > self.capacity {
            self.samples.pop_front();
            self.dropped_samples += 1;
        }
    }
}

/// Trait for audio capture backends
pub trait AudioCapture: Send {
    /// Enumerate available audio devices
    fn enumerate_devices(&self) -> Result<Vec<AudioDevice>, Box<dyn Error>>;

    /// Start capturing audio from a device
    ///
    /// # Arguments
    /// * `device_id` - ID of the device to capture from, or None for default
    /// * `buffer` - Shared buffer to push audio samples into
    /// * `stop_flag` - Atomic flag to signal capture should stop
    fn start(
        &self,
        device_id: Option<String>,
        buffer: Arc<Mutex<CaptureBuffer>>,
        stop_flag: Arc<AtomicBool>,
    ) -> Result<StartedAudioStream, Box<dyn Error>>;

    /// Get the name of this backend
    fn name(&self) -> &'static str;

    /// Downcast support for backend-specific features (e.g., PipeWire watcher)
    #[allow(dead_code)]
    fn as_any(&self) -> Option<&dyn Any> {
        None
    }
}

/// Trait for active audio streams
pub trait AudioStream: Send {
    /// Stop the stream and clean up resources
    fn stop(self: Box<Self>);
}

/// Select a default device from the list
/// Priority: Monitor > Input > Application
pub fn select_default_device(devices: &[AudioDevice]) -> Option<String> {
    // Priority 1: The system default monitor
    devices
        .iter()
        .find(|d| d.device_type == DeviceType::Monitor && d.is_default)
        .map(|d| d.id.clone())
        // Priority 2: Any monitor
        .or_else(|| {
            devices
                .iter()
                .find(|d| d.device_type == DeviceType::Monitor)
                .map(|d| d.id.clone())
        })
        // Priority 3: Any input device
        .or_else(|| {
            devices
                .iter()
                .find(|d| d.device_type == DeviceType::Input)
                .map(|d| d.id.clone())
        })
}

/// Sort devices by priority: Applications first, then Inputs, then Monitors
pub fn sort_devices_by_priority(mut devices: Vec<AudioDevice>) -> Vec<AudioDevice> {
    devices.sort_by(|a, b| {
        use DeviceType::*;
        let priority = |t: &DeviceType| match t {
            Application => 0,
            Input => 1,
            Monitor => 2,
        };
        priority(&a.device_type).cmp(&priority(&b.device_type))
    });
    devices
}

#[cfg(all(target_os = "linux", feature = "pipewire"))]
pub mod pipewire;

#[cfg(target_os = "macos")]
pub mod macos_tap;

#[cfg(feature = "cpal")]
pub mod cpal;

#[cfg(target_os = "windows")]
pub mod wasapi_process;

#[cfg(all(target_os = "windows", feature = "cpal"))]
pub mod windows_composite;

#[cfg(test)]
mod tests {
    use super::*;

    fn make_device(id: &str, device_type: DeviceType, is_default: bool) -> AudioDevice {
        AudioDevice {
            id: id.to_string(),
            name: id.to_string(),
            device_type,
            is_default,
            application_name: None,
        }
    }

    // -----------------------------------------------------------------------
    // select_default_device tests
    // -----------------------------------------------------------------------

    #[test]
    fn select_default_prefers_default_monitor() {
        let devices = vec![
            make_device("input1", DeviceType::Input, true),
            make_device("monitor1", DeviceType::Monitor, false),
            make_device("monitor2", DeviceType::Monitor, true),
        ];
        assert_eq!(select_default_device(&devices), Some("monitor2".into()));
    }

    #[test]
    fn select_default_falls_back_to_any_monitor() {
        let devices = vec![
            make_device("input1", DeviceType::Input, true),
            make_device("monitor1", DeviceType::Monitor, false),
        ];
        assert_eq!(select_default_device(&devices), Some("monitor1".into()));
    }

    #[test]
    fn select_default_falls_back_to_input() {
        let devices = vec![
            make_device("input1", DeviceType::Input, false),
            make_device("app1", DeviceType::Application, false),
        ];
        assert_eq!(select_default_device(&devices), Some("input1".into()));
    }

    #[test]
    fn select_default_returns_none_for_only_apps() {
        let devices = vec![make_device("app1", DeviceType::Application, false)];
        assert_eq!(select_default_device(&devices), None);
    }

    #[test]
    fn select_default_returns_none_for_empty_list() {
        assert_eq!(select_default_device(&[]), None);
    }

    // -----------------------------------------------------------------------
    // sort_devices_by_priority tests
    // -----------------------------------------------------------------------

    #[test]
    fn sort_orders_application_input_monitor() {
        let devices = vec![
            make_device("monitor1", DeviceType::Monitor, false),
            make_device("input1", DeviceType::Input, false),
            make_device("app1", DeviceType::Application, false),
        ];
        let sorted = sort_devices_by_priority(devices);
        assert_eq!(sorted[0].id, "app1");
        assert_eq!(sorted[1].id, "input1");
        assert_eq!(sorted[2].id, "monitor1");
    }

    #[test]
    fn sort_preserves_order_within_same_type() {
        let devices = vec![
            make_device("input2", DeviceType::Input, false),
            make_device("input1", DeviceType::Input, true),
        ];
        let sorted = sort_devices_by_priority(devices);
        // Both are Input, original order preserved (stable sort)
        assert_eq!(sorted[0].id, "input2");
        assert_eq!(sorted[1].id, "input1");
    }

    #[test]
    fn sort_empty_list() {
        let sorted = sort_devices_by_priority(vec![]);
        assert!(sorted.is_empty());
    }

    #[test]
    fn packet_push_matches_individual_samples() {
        for capacity in [0, 2, 5, 10] {
            let mut buffer = CaptureBuffer::with_capacity(capacity);
            let mut reference = CaptureBuffer::with_capacity(capacity);
            for packet in [&[0.0, -0.0, 0.25][..], &[], &[-1.0, 0.5], &[0.0, 1.0]] {
                buffer.push_slice(packet);
                reference.extend_samples(packet.iter().copied());
                assert_eq!(buffer.pushed_samples(), reference.pushed_samples());
                assert_eq!(buffer.nonzero_samples(), reference.nonzero_samples());
                assert_eq!(buffer.dropped_samples(), reference.dropped_samples());
            }
            assert_eq!(buffer.drain_all(), reference.drain_all());
        }
    }

    #[test]
    fn capture_buffer_drops_oldest_samples_when_full() {
        let mut buffer = CaptureBuffer::with_capacity(3);
        buffer.extend_samples([1.0, 2.0, 3.0, 4.0]);

        assert_eq!(buffer.len(), 3);
        assert_eq!(buffer.dropped_samples(), 1);
        let (samples, dropped) = buffer.drain_all();
        assert_eq!(samples, vec![2.0, 3.0, 4.0]);
        assert_eq!(dropped, 1);
        assert_eq!(buffer.dropped_samples(), 0);
    }

    #[test]
    fn capture_buffer_counts_every_pushed_sample_past_a_drain() {
        let mut buffer = CaptureBuffer::with_capacity(2);
        buffer.extend_samples([0.0, 0.5, 0.0, 0.0]);
        buffer.drain_all();
        buffer.extend_samples([0.0]);

        assert_eq!(buffer.pushed_samples(), 5);
        assert_eq!(buffer.nonzero_samples(), 1);
    }

    #[test]
    fn capture_buffer_reports_digital_silence_as_no_nonzero_samples() {
        let mut buffer = CaptureBuffer::with_capacity(4);
        buffer.extend_samples([0.0; 4]);

        assert_eq!(buffer.pushed_samples(), 4);
        assert_eq!(buffer.nonzero_samples(), 0);
    }

    #[test]
    fn capture_buffer_counts_samples_it_cannot_store() {
        let mut buffer = CaptureBuffer::with_capacity(0);
        buffer.extend_samples([0.0, -0.25]);

        assert_eq!(buffer.pushed_samples(), 2);
        assert_eq!(buffer.nonzero_samples(), 1);
    }

    #[test]
    fn capture_buffer_set_capacity_drops_oldest_samples() {
        let mut buffer = CaptureBuffer::with_capacity(5);
        buffer.extend_samples([1.0, 2.0, 3.0, 4.0, 5.0]);

        buffer.set_capacity(2);

        let (samples, dropped) = buffer.drain_all();
        assert_eq!(samples, vec![4.0, 5.0]);
        assert_eq!(dropped, 3);
    }
}
