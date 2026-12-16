//! The running directional capture on Windows: loopback on one playback
//! endpoint feeding a [`CuePipeline`] on the capture thread.
//!
//! Independent of transcription. It never switches devices on its own: when
//! the endpoint goes away it reports [`LoopbackEnd::DeviceInvalidated`] and
//! stops, and the caller decides whether to try again.

use std::sync::mpsc;
use std::time::Instant;

use super::delivery::Snapshot;
use super::pipeline::{CuePipeline, PipelineOutput, Tuning};
use super::wasapi_loopback::{
    list_render_endpoints, EndpointFormat, LoopbackCapture, LoopbackEnd, LoopbackEvent, Pace,
    RenderEndpoint,
};

/// What the worker reports, on its capture thread. Keep handlers short.
#[derive(Debug)]
pub enum WorkerEvent<'a> {
    /// A border snapshot to deliver.
    Cues(Snapshot),
    /// Per-channel dBFS for a setup meter, while [`Tuning::meter`] is set.
    Levels(&'a [f32]),
    /// Capture has ended; a clearing snapshot has already been reported if
    /// anything was showing. Nothing follows.
    Ended(LoopbackEnd),
}

pub struct DirectionalWorker {
    capture: LoopbackCapture,
    tuning: mpsc::Sender<Tuning>,
}

impl DirectionalWorker {
    /// Starts directional capture on `endpoint_id`. Fails, without reporting
    /// any event, if the device can't be opened or its layout carries no
    /// direction.
    pub fn start<F>(endpoint_id: &str, tuning: Tuning, mut on_event: F) -> Result<Self, String>
    where
        F: FnMut(WorkerEvent<'_>) + Send + 'static,
    {
        let (tx, rx) = mpsc::channel::<Tuning>();
        let clock = Instant::now();
        let mut tuning = tuning;
        let mut pipeline: Option<CuePipeline> = None;

        let capture = LoopbackCapture::start(endpoint_id, move |event| {
            let now_ms = clock.elapsed().as_secs_f64() * 1000.0;
            while let Ok(t) = rx.try_recv() {
                tuning = t;
                if let Some(p) = pipeline.as_mut() {
                    p.retune(t);
                }
            }
            let mut forward = |out: PipelineOutput<'_>| match out {
                PipelineOutput::Cues(s) => on_event(WorkerEvent::Cues(s)),
                PipelineOutput::Levels(l) => on_event(WorkerEvent::Levels(l)),
            };
            match event {
                LoopbackEvent::Started(format) => {
                    // An unsupported layout gets no pipeline and reports
                    // nothing; `start` stops it and returns the error.
                    if format.map.layout.supports_direction() {
                        pipeline = Some(CuePipeline::new(&format.map, format.sample_rate, tuning));
                    }
                }
                LoopbackEvent::Frames {
                    samples,
                    discontinuity,
                } => {
                    if let Some(p) = pipeline.as_mut() {
                        p.push(samples, discontinuity, now_ms, &mut forward);
                    }
                }
                LoopbackEvent::Idle => {
                    if let Some(p) = pipeline.as_mut() {
                        p.idle(now_ms, &mut forward);
                    }
                }
                LoopbackEvent::Ended(end) => {
                    if let Some(mut p) = pipeline.take() {
                        if let Some(s) = p.clear(now_ms) {
                            on_event(WorkerEvent::Cues(s));
                        }
                        on_event(WorkerEvent::Ended(end));
                    }
                    return Pace::Relaxed;
                }
            }
            match pipeline.as_ref() {
                Some(p) if p.needs_prompt_tick() => Pace::Prompt,
                _ => Pace::Relaxed,
            }
        })
        .map_err(|e| e.to_string())?;

        let layout = capture.format().map.layout;
        if !layout.supports_direction() {
            capture.stop();
            return Err(format!(
                "This playback device is set up as {}, which carries no direction. \
                 Configure it for 5.1 or 7.1 in Windows sound settings.",
                layout.label()
            ));
        }
        Ok(Self {
            capture,
            tuning: tx,
        })
    }

    pub fn format(&self) -> &EndpointFormat {
        self.capture.format()
    }

    /// Applies new tuning from the next packet on, without reopening the
    /// device or disturbing what the analyzer has learned.
    pub fn retune(&self, tuning: Tuning) {
        let _ = self.tuning.send(tuning);
    }

    /// Stops capture. The final events (a clear, then `Ended(Stopped)`) are
    /// reported before this returns.
    pub fn stop(self) {
        self.capture.stop();
    }
}

/// The endpoint for a saved device ID, or the default playback device when
/// `device_id` is empty. Never substitutes another device for a saved one
/// that is missing.
pub fn resolve_endpoint(device_id: &str) -> Result<RenderEndpoint, String> {
    let endpoints = list_render_endpoints().map_err(|e| e.to_string())?;
    let found = if device_id.is_empty() {
        endpoints.into_iter().find(|e| e.is_default)
    } else {
        endpoints.into_iter().find(|e| e.id == device_id)
    };
    found.ok_or_else(|| {
        if device_id.is_empty() {
            "No default playback device".to_string()
        } else {
            "The selected playback device isn't available".to_string()
        }
    })
}
