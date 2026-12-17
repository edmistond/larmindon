//! Multichannel loopback on a Windows playback endpoint.
//!
//! Opens shared-mode WASAPI loopback on a render device at the device's own
//! rate, channel count and speaker mask, and hands interleaved `f32` frames to
//! a callback on a dedicated capture thread. This is separate from the caption
//! path: captions use per-process loopback and a mono buffer
//! ([`crate::audio_capture::wasapi_process`]), neither of which can carry
//! direction.
//!
//! Nothing here records audio. Frames are lent to the callback and the buffer
//! is reused for the next packet.

use super::layout::ChannelMap;
use serde::Serialize;
use std::error::Error;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::Duration;

use wasapi::{DeviceEnumerator, Direction, SampleType, StreamMode, WasapiError, WaveFormat};
use windows::Win32::Media::Audio::AUDCLNT_E_DEVICE_INVALIDATED;

/// How long the capture thread waits for a packet before re-checking its stop
/// flag, when the callback asks for [`Pace::Relaxed`]. Loopback delivers
/// nothing while the endpoint is idle.
const RELAXED_WAIT_MS: u32 = 100;

/// The wait for [`Pace::Prompt`]: short enough to finish a fade smoothly at
/// the display rate when no audio is arriving.
const PROMPT_WAIT_MS: u32 = 15;

/// What the callback needs next: how soon it must hear back if no packet
/// arrives. Returned from every event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pace {
    /// Nothing time-sensitive is pending.
    Relaxed,
    /// Something (a fade) must advance even without audio: report
    /// [`LoopbackEvent::Idle`] after a short wait.
    Prompt,
}

/// A playback endpoint as Windows reports it.
#[derive(Debug, Clone, Serialize)]
pub struct RenderEndpoint {
    /// Stable Windows endpoint ID; persist this, not the name.
    pub id: String,
    pub name: String,
    pub is_default: bool,
    /// The shared-mode mix format, or why it could not be read.
    pub format: Result<EndpointFormat, String>,
}

/// The shared-mode mix format of an endpoint.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EndpointFormat {
    pub sample_rate: u32,
    pub channels: usize,
    pub channel_mask: u32,
    pub map: ChannelMap,
}

impl EndpointFormat {
    fn from_wave_format(format: &WaveFormat) -> Self {
        let channels = format.get_nchannels() as usize;
        // For a WAVEFORMATEXTENSIBLE mix format this is the device's own mask.
        // A plain WAVEFORMATEX has none, and `wasapi` synthesizes one from the
        // channel count; Windows reports multichannel mix formats as
        // extensible, so only mono and stereo can arrive that way.
        let channel_mask = format.get_dwchannelmask();
        Self {
            sample_rate: format.get_samplespersec(),
            channels,
            channel_mask,
            map: ChannelMap::from_mask(channels, channel_mask),
        }
    }
}

/// Lists active playback endpoints with their mix formats.
///
/// Runs on its own thread so the caller's COM apartment doesn't matter, and is
/// bounded by a timeout so a wedged audio service can't hang the caller.
pub fn list_render_endpoints() -> Result<Vec<RenderEndpoint>, Box<dyn Error>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = wasapi::initialize_mta();
        let _ = tx.send(enumerate().map_err(|e| e.to_string()));
    });
    match rx.recv_timeout(Duration::from_secs(2)) {
        Ok(result) => result.map_err(Into::into),
        Err(_) => Err("Timed out listing playback devices".into()),
    }
}

fn enumerate() -> Result<Vec<RenderEndpoint>, Box<dyn Error>> {
    let enumerator = DeviceEnumerator::new()?;
    let default_id = enumerator
        .get_default_device(&Direction::Render)
        .and_then(|d| d.get_id())
        .ok();
    let collection = enumerator.get_device_collection(&Direction::Render)?;
    let mut endpoints = Vec::new();
    for i in 0..collection.get_nbr_devices()? {
        let device = collection.get_device_at_index(i)?;
        let id = device.get_id()?;
        let name = device
            .get_friendlyname()
            .unwrap_or_else(|_| "(unnamed device)".to_string());
        let format = device
            .get_iaudioclient()
            .and_then(|client| client.get_mixformat())
            .map(|f| EndpointFormat::from_wave_format(&f))
            .map_err(|e| e.to_string());
        endpoints.push(RenderEndpoint {
            is_default: default_id.as_deref() == Some(id.as_str()),
            id,
            name,
            format,
        });
    }
    Ok(endpoints)
}

/// What the capture thread reports.
#[derive(Debug)]
pub enum LoopbackEvent<'a> {
    /// The stream is open in this format. Sent once, before any frames.
    Started(&'a EndpointFormat),
    /// One packet of interleaved frames. `discontinuity` means samples were
    /// lost before this packet; windowed analysis should reset.
    Frames {
        samples: &'a [f32],
        discontinuity: bool,
    },
    /// No packet arrived within the wait the last [`Pace`] asked for. Time
    /// has passed without audio; use it to advance fades.
    Idle,
    /// The stream has ended. Sent once; no events follow. Its [`Pace`] is
    /// ignored.
    Ended(LoopbackEnd),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoopbackEnd {
    /// [`LoopbackCapture::stop`] was called.
    Stopped,
    /// The device was removed or disabled, or its format changed. Revalidate
    /// the selected endpoint; never switch to another device silently.
    DeviceInvalidated,
    Error(String),
}

/// A running loopback capture. Stops on [`stop`](Self::stop) or drop.
pub struct LoopbackCapture {
    stop_flag: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
    format: EndpointFormat,
}

impl LoopbackCapture {
    /// Opens loopback on the endpoint with Windows ID `endpoint_id` and starts
    /// delivering events to `on_event` on a capture thread.
    ///
    /// Returns once the stream is running, or with the reason it could not
    /// start.
    pub fn start<F>(endpoint_id: &str, on_event: F) -> Result<Self, Box<dyn Error>>
    where
        F: FnMut(LoopbackEvent<'_>) -> Pace + Send + 'static,
    {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let (init_tx, init_rx) = mpsc::channel::<Result<EndpointFormat, String>>();
        let id = endpoint_id.to_string();
        let thread_stop = Arc::clone(&stop_flag);
        let handle = thread::spawn(move || capture_thread(&id, thread_stop, init_tx, on_event));

        match init_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(format)) => Ok(Self {
                stop_flag,
                thread: Some(handle),
                format,
            }),
            Ok(Err(message)) => {
                let _ = handle.join();
                Err(message.into())
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                stop_flag.store(true, Ordering::Relaxed);
                Err("Loopback capture initialization timed out".into())
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                let _ = handle.join();
                Err("Loopback capture thread exited during initialization".into())
            }
        }
    }

    pub fn format(&self) -> &EndpointFormat {
        &self.format
    }

    /// Stops the stream and waits for the capture thread to finish.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for LoopbackCapture {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct Stream {
    client: wasapi::AudioClient,
    capture: wasapi::AudioCaptureClient,
    event: wasapi::Handle,
    format: EndpointFormat,
    block_align: usize,
}

fn capture_thread<F>(
    endpoint_id: &str,
    stop_flag: Arc<AtomicBool>,
    init_tx: mpsc::Sender<Result<EndpointFormat, String>>,
    mut on_event: F,
) where
    F: FnMut(LoopbackEvent<'_>) -> Pace,
{
    let _ = wasapi::initialize_mta();

    let stream = match open_stream(endpoint_id) {
        Ok(stream) => {
            let _ = init_tx.send(Ok(stream.format.clone()));
            stream
        }
        Err(e) => {
            let _ = init_tx.send(Err(e.to_string()));
            return;
        }
    };

    let pace = on_event(LoopbackEvent::Started(&stream.format));
    let end = pump(&stream, &stop_flag, pace, &mut on_event);
    let _ = stream.client.stop_stream();
    on_event(LoopbackEvent::Ended(end));
}

/// Finds an active render endpoint by its Windows ID.
///
/// Not `DeviceEnumerator::get_device`: in `wasapi` 0.23 it passes a pointer to
/// a temporary `HSTRING` that is dropped before `IMMDeviceEnumerator::GetDevice`
/// reads it, so the lookup fails with "file not found" (0x80070002).
fn find_render_device(
    enumerator: &DeviceEnumerator,
    endpoint_id: &str,
) -> Result<wasapi::Device, Box<dyn Error>> {
    let collection = enumerator.get_device_collection(&Direction::Render)?;
    for i in 0..collection.get_nbr_devices()? {
        let device = collection.get_device_at_index(i)?;
        if device.get_id()? == endpoint_id {
            return Ok(device);
        }
    }
    Err(format!("No active playback device with ID {endpoint_id}").into())
}

fn open_stream(endpoint_id: &str) -> Result<Stream, Box<dyn Error>> {
    let enumerator = DeviceEnumerator::new()?;
    let device = find_render_device(&enumerator, endpoint_id)?;
    let mut client = device.get_iaudioclient()?;
    let mix = client.get_mixformat()?;
    let format = EndpointFormat::from_wave_format(&mix);

    // The device's own rate, channels and mask, but always 32-bit float
    // rather than assuming the mix format is float.
    let request = WaveFormat::new(
        32,
        32,
        &SampleType::Float,
        format.sample_rate as usize,
        format.channels,
        Some(format.channel_mask),
    );
    let mode = StreamMode::EventsShared {
        autoconvert: true,
        buffer_duration_hns: 0,
    };
    // Capture direction on a render device is loopback in `wasapi`.
    client.initialize_client(&request, &Direction::Capture, &mode)?;
    let event = client.set_get_eventhandle()?;
    let capture = client.get_audiocaptureclient()?;
    client.start_stream()?;

    Ok(Stream {
        client,
        capture,
        event,
        block_align: request.get_blockalign() as usize,
        format,
    })
}

fn pump<F>(stream: &Stream, stop_flag: &AtomicBool, mut pace: Pace, on_event: &mut F) -> LoopbackEnd
where
    F: FnMut(LoopbackEvent<'_>) -> Pace,
{
    let mut bytes: Vec<u8> = Vec::new();
    let mut samples: Vec<f32> = Vec::new();

    while !stop_flag.load(Ordering::Relaxed) {
        let wait = match pace {
            Pace::Relaxed => RELAXED_WAIT_MS,
            Pace::Prompt => PROMPT_WAIT_MS,
        };
        // A timeout only means the endpoint is idle.
        if stream.event.wait_for_event(wait).is_err() {
            pace = on_event(LoopbackEvent::Idle);
            continue;
        }
        loop {
            let frames = match stream.capture.get_next_packet_size() {
                Ok(Some(frames)) if frames > 0 => frames as usize,
                Ok(_) => break,
                Err(e) => return classify(e),
            };
            bytes.resize(frames * stream.block_align, 0);
            let (read, info) = match stream.capture.read_from_device(&mut bytes) {
                Ok(result) => result,
                Err(e) => return classify(e),
            };
            let read_bytes = read as usize * stream.block_align;

            samples.clear();
            if info.flags.silent {
                // The buffer contents are undefined for a silent packet.
                samples.resize(read_bytes / 4, 0.0);
            } else {
                samples.extend(
                    bytes[..read_bytes]
                        .chunks_exact(4)
                        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])),
                );
            }
            pace = on_event(LoopbackEvent::Frames {
                samples: &samples,
                discontinuity: info.flags.data_discontinuity,
            });
        }
    }
    LoopbackEnd::Stopped
}

fn classify(error: WasapiError) -> LoopbackEnd {
    match &error {
        WasapiError::Windows(e) if e.code() == AUDCLNT_E_DEVICE_INVALIDATED => {
            LoopbackEnd::DeviceInvalidated
        }
        _ => LoopbackEnd::Error(error.to_string()),
    }
}
