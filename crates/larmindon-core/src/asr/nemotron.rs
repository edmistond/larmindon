//! On-device streaming ASR via `parakeet-rs` (Nemotron).
//!
//! Without diarization, append-only: every segment is emitted already final,
//! each id once, and the speaker is always `None`. Moved out of
//! `audio_engine.rs` unchanged — the chunking, the replay buffer and all four
//! decoder-reset mechanisms behave exactly as they did inline.
//!
//! With `nemotron_diarization` on, a Sortformer diarizer is fed the same live
//! chunks (see [`diarizer`]), and each chunk's text is emitted non-final, then
//! final once the diarizer has labelled it (see [`attribution`]). The text
//! itself is unchanged.

mod attribution;
#[cfg(feature = "diarization")]
mod diarizer;

use std::collections::VecDeque;
use std::time::Instant;

#[cfg(any(feature = "webgpu", feature = "directml", feature = "migraphx"))]
use parakeet_rs::ExecutionProvider;
use parakeet_rs::{ExecutionConfig, Nemotron, NemotronMode};

use super::{
    ActivitySource, AsrBackend, AsrCapabilities, AsrContext, AsrError, AudioGating, SessionContext,
    TranscriptUpdate, SENTENCE_TERMINATORS,
};
use crate::diag::{
    AsrErrorRow, MidSpeechResetRow, PunctuationResetRow, SpeechEndRow, TranscribeRow,
};
#[cfg(feature = "diarization")]
use crate::diag::{DiagSink, DiarizeRow};
use crate::settings::{self, Settings, NEMOTRON_LANGUAGE_AUTO};
use crate::vad::VadState;

/// Samples per encoder step for the 560 ms exports the chunking and reset
/// heuristics were tuned on. Both the English model and Nemotron 3.5 use it.
const EXPECTED_ENCODER_CHUNK_SAMPLES: usize = 8960;

/// Recent chunks kept so they can be re-run through a freshly reset decoder.
struct ReplayBuffer {
    chunks: VecDeque<ReplayChunk>,
    max_chunks: usize,
}

/// A live chunk and where it sits on the session's sample clock, so replayed
/// text is attributed to the audio it came from, not to when it was re-run.
#[derive(Debug, Clone, PartialEq)]
struct ReplayChunk {
    start: u64,
    samples: Vec<f32>,
}

struct PendingSpeechEndReset {
    reset_after_samples: usize,
    uptime_ms: i64,
    speech_duration_ms: f64,
}

impl ReplayBuffer {
    fn new(max_chunks: usize) -> Self {
        Self {
            chunks: VecDeque::with_capacity(max_chunks),
            max_chunks,
        }
    }

    fn update_capacity(&mut self, max_chunks: usize) {
        self.max_chunks = max_chunks;
        self.truncate_to_capacity();
    }

    fn push(&mut self, start: u64, chunk: &[f32]) {
        if self.max_chunks == 0 {
            return;
        }
        self.chunks.push_back(ReplayChunk {
            start,
            samples: chunk.to_vec(),
        });
        self.truncate_to_capacity();
    }

    fn clear(&mut self) {
        self.chunks.clear();
    }

    fn snapshot(&self) -> Vec<ReplayChunk> {
        self.chunks.iter().cloned().collect()
    }

    /// Start of the oldest chunk a replay could still re-run.
    #[cfg_attr(not(feature = "diarization"), allow(dead_code))]
    fn oldest_start(&self) -> Option<u64> {
        self.chunks.front().map(|c| c.start)
    }

    fn truncate_to_capacity(&mut self) {
        while self.chunks.len() > self.max_chunks {
            self.chunks.pop_front();
        }
    }
}

pub struct NemotronBackend {
    model: Option<Nemotron>,
    asr_buffer: Vec<f32>,
    chunk_size: usize,
    chunk_num: u64,
    consecutive_empty: u32,
    chunks_since_decoder_reset: u64,
    punctuation_reset_enabled: bool,
    empty_reset_threshold: u32,
    replay_buffer: ReplayBuffer,
    pending_speech_end_resets: VecDeque<PendingSpeechEndReset>,
    /// Live samples consumed this session: the clock chunk ranges, and the
    /// diarizer's segments, are measured on.
    samples_consumed: u64,
    /// Language in effect on a multilingual model; `None` on the English-only
    /// one, which takes no language.
    target_lang: Option<String>,
    /// Loaded while diarization is on, and kept across sessions with the ASR
    /// model; reloaded only if its path changes.
    #[cfg(feature = "diarization")]
    diarizer: Option<diarizer::Diarizer>,
    /// Present exactly while a diarizer is running this session. `None` keeps
    /// the append-only output path byte for byte.
    attribution: Option<attribution::Attribution>,
}

impl NemotronBackend {
    pub fn new() -> Self {
        Self {
            model: None,
            asr_buffer: Vec::new(),
            chunk_size: 0,
            chunk_num: 0,
            consecutive_empty: 0,
            chunks_since_decoder_reset: 0,
            punctuation_reset_enabled: true,
            empty_reset_threshold: 1,
            replay_buffer: ReplayBuffer::new(0),
            pending_speech_end_resets: VecDeque::new(),
            samples_consumed: 0,
            target_lang: None,
            #[cfg(feature = "diarization")]
            diarizer: None,
            attribution: None,
        }
    }

    /// Loads, reuses or drops the diarizer to match this session's settings,
    /// and resets its state so speaker ids start again from 0.
    ///
    /// Diarization is on by default, so it never fails the session: without a
    /// usable diarizer, Nemotron runs exactly as it does with it off.
    #[cfg(feature = "diarization")]
    fn begin_diarization(&mut self, ctx: &SessionContext) {
        if let Err(message) = self.try_begin_diarization(ctx.settings) {
            self.diarizer = None;
            let message = format!("{message}; continuing without speaker labels");
            eprintln!("[asr] {message}");
            ctx.diag
                .backend_error(ctx.uptime_ms(), "transient", &message);
        }
        self.attribution = self
            .diarizer
            .is_some()
            .then(attribution::Attribution::default);
    }

    #[cfg(feature = "diarization")]
    fn try_begin_diarization(&mut self, settings: &Settings) -> Result<(), String> {
        if !settings.nemotron_diarization {
            // Frees ~380 MB; re-enabling reloads it.
            self.diarizer = None;
            return Ok(());
        }
        let path = settings::expand_tilde(&settings.diarization_model_path);
        if !path.is_file() {
            return Err(format!("Diarization model {} not found", path.display()));
        }
        if self.diarizer.as_ref().is_some_and(|d| d.path() != path) {
            self.diarizer = None;
        }
        let diarizer = match self.diarizer.as_mut() {
            Some(d) => {
                println!("Using cached diarization model (skipping reload)");
                d
            }
            None => {
                println!("Loading diarization model from {}...", path.display());
                let d = diarizer::Diarizer::load(&path, execution_config(settings))?;
                println!("Diarization model loaded.");
                self.diarizer.insert(d)
            }
        };
        diarizer.begin(diarizer::profile_for(&settings.diarization_latency))?;
        println!(
            "Diarization on, latency preset: {}",
            settings.diarization_latency
        );
        Ok(())
    }
}

/// Threads and execution provider, shared by the ASR model and the diarizer.
fn execution_config(settings: &Settings) -> ExecutionConfig {
    #[allow(unused_mut)]
    let mut config = ExecutionConfig::new()
        .with_intra_threads(settings.intra_threads)
        .with_inter_threads(settings.inter_threads);

    #[cfg(feature = "webgpu")]
    {
        config = config.with_execution_provider(ExecutionProvider::WebGPU);
    }

    #[cfg(feature = "directml")]
    {
        config = config.with_execution_provider(ExecutionProvider::DirectML);
    }

    config
}

impl Default for NemotronBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl AsrBackend for NemotronBackend {
    fn id(&self) -> &'static str {
        "nemotron"
    }

    /// Reflects the session in progress: labelled output is revised once, from
    /// provisional to final.
    fn capabilities(&self) -> AsrCapabilities {
        let diarizing = self.attribution.is_some();
        AsrCapabilities {
            revises_output: diarizing,
            diarization: diarizing,
            audio_gating: AudioGating::VadGated,
            activity_source: ActivitySource::Vad,
        }
    }

    fn is_cacheable(&self) -> bool {
        true
    }

    fn begin_session(&mut self, ctx: &SessionContext) -> Result<(), AsrError> {
        let settings = ctx.settings;

        // A model surviving from a previous session is reset rather than
        // reloaded, exactly as the engine's model cache did inline.
        if let Some(model) = self.model.as_mut() {
            println!("Using cached Nemotron model (skipping reload)");
            model.reset();
        } else {
            let model_path = settings::expand_tilde(&settings.model_path);
            println!(
                "Loading Nemotron model from {} (intra_threads={}, inter_threads={})...",
                model_path.display(),
                settings.intra_threads,
                settings.inter_threads
            );
            #[cfg(feature = "webgpu")]
            println!("WebGPU feature enabled — using WebGPU (Metal) execution provider");
            #[cfg(feature = "directml")]
            println!("DirectML feature enabled - using DirectML execution provider");

            let m = Nemotron::from_pretrained(&model_path, Some(execution_config(settings)))
                .map_err(|e| AsrError::Fatal(format!("Failed to load Nemotron model: {e}")))?;
            println!("Model loaded.");
            self.model = Some(m);
        }

        // Variant detection happens at load, so this is also what confirms
        // which model a path actually pointed at.
        let model = self.model.as_mut().expect("loaded or cached above");
        let mode = model.mode();
        if model.chunk_samples() != EXPECTED_ENCODER_CHUNK_SAMPLES {
            eprintln!(
                "Warning: Nemotron encoder step is {} samples, expected {}; \
                 chunking and reset heuristics were tuned for 560 ms",
                model.chunk_samples(),
                EXPECTED_ENCODER_CHUNK_SAMPLES
            );
        }
        // The language is applied on every session, not only on load: a cached
        // model keeps the previous session's language across `reset()`.
        self.target_lang = match mode {
            NemotronMode::Multilingual => {
                let (lang, fallback) = apply_target_lang(model, &settings.nemotron_language);
                if let Some(message) = fallback {
                    eprintln!("[asr] {message}");
                    ctx.diag
                        .backend_error(ctx.uptime_ms(), "transient", &message);
                }
                Some(lang)
            }
            NemotronMode::EnglishOnly => {
                if settings.nemotron_language != NEMOTRON_LANGUAGE_AUTO {
                    println!(
                        "nemotron_language={} ignored: the English-only model takes no language",
                        settings.nemotron_language
                    );
                }
                None
            }
        };
        println!(
            "Nemotron mode: {}, language: {}",
            mode_label(mode),
            self.target_lang.as_deref().unwrap_or("n/a")
        );
        ctx.diag
            .session_model(mode_label(mode), self.target_lang.as_deref());

        self.chunk_size = settings::chunk_ms_to_samples(settings.chunk_ms);
        self.punctuation_reset_enabled = settings.punctuation_reset;
        self.empty_reset_threshold = settings.empty_reset_threshold;
        self.replay_buffer = ReplayBuffer::new(settings.empty_reset_threshold as usize);
        self.pending_speech_end_resets.clear();
        self.asr_buffer = Vec::with_capacity(self.chunk_size * 2);
        self.chunk_num = 0;
        self.consecutive_empty = 0;
        self.chunks_since_decoder_reset = 0;
        self.samples_consumed = 0;

        #[cfg(feature = "diarization")]
        self.begin_diarization(ctx);
        Ok(())
    }

    fn push_audio(&mut self, samples: &[f32]) {
        self.asr_buffer.extend_from_slice(samples);
    }

    fn mark_speech_start(&mut self) {
        self.consecutive_empty = 0;
        self.replay_buffer.clear();
    }

    fn mark_speech_end(&mut self, uptime_ms: i64, speech_duration_ms: f64) {
        pad_to_chunk_boundary(&mut self.asr_buffer, self.chunk_size);
        self.pending_speech_end_resets
            .push_back(PendingSpeechEndReset {
                reset_after_samples: self.asr_buffer.len(),
                uptime_ms,
                speech_duration_ms,
            });
    }

    fn chunks_processed(&self) -> u64 {
        self.chunk_num
    }

    fn update_settings(&mut self, settings: &Settings) -> Result<(), AsrError> {
        self.punctuation_reset_enabled = settings.punctuation_reset;
        self.empty_reset_threshold = settings.empty_reset_threshold;
        self.replay_buffer
            .update_capacity(self.empty_reset_threshold as usize);

        // Only a multilingual model has a language to change, and it changes
        // without a reload: the engine's model cache is keyed on path and
        // threads, never on language.
        let (Some(model), Some(current)) = (self.model.as_mut(), self.target_lang.as_deref())
        else {
            return Ok(());
        };
        if settings.nemotron_language == current {
            return Ok(());
        }
        let (lang, fallback) = apply_target_lang(model, &settings.nemotron_language);
        // parakeet-rs applies the language from the next encoder call; reset
        // so the new prompt starts a fresh utterance instead of conditioning
        // one decoded half in the old language.
        model.reset();
        self.chunks_since_decoder_reset = 0;
        self.consecutive_empty = 0;
        self.replay_buffer.clear();
        println!("Nemotron language changed: {current} -> {lang}");
        self.target_lang = Some(lang);
        match fallback {
            Some(message) => Err(AsrError::Transient(message)),
            None => Ok(()),
        }
    }

    /// Stopping mid-utterance discards whatever sits in `asr_buffer` below one
    /// chunk. That is existing behaviour and is deliberately preserved —
    /// flushing the tail here would change Nemotron's output.
    ///
    /// With diarization, every provisional segment is finalized here with the
    /// best label available.
    fn end_session(&mut self, ctx: &SessionContext) -> Result<Vec<TranscriptUpdate>, AsrError> {
        #[cfg(feature = "diarization")]
        if let Some(diarizer) = self.diarizer.as_mut() {
            match diarizer.flush() {
                Ok(step) => {
                    log_diarize(ctx.diag, ctx.uptime_ms(), "flush", diarizer, &step);
                    if let Some(attribution) = self.attribution.as_mut() {
                        attribution.add_segments(step.spans());
                    }
                }
                Err(message) => report_diarizer_error(ctx.diag, ctx.uptime_ms(), &message),
            }
            println!("Diarization: {}", diarizer.summary());
        }
        #[cfg(not(feature = "diarization"))]
        let _ = ctx;
        Ok(self
            .attribution
            .as_mut()
            .map(attribution::Attribution::finalize_all)
            .unwrap_or_default())
    }

    fn process(&mut self, ctx: &AsrContext) -> Result<Vec<TranscriptUpdate>, AsrError> {
        let Self {
            model,
            asr_buffer,
            chunk_size,
            chunk_num,
            consecutive_empty,
            chunks_since_decoder_reset,
            punctuation_reset_enabled,
            empty_reset_threshold,
            replay_buffer,
            pending_speech_end_resets,
            samples_consumed,
            target_lang: _,
            #[cfg(feature = "diarization")]
            diarizer,
            attribution,
        } = self;

        let model = model
            .as_mut()
            .ok_or_else(|| AsrError::Fatal("Nemotron model not loaded".to_string()))?;
        let chunk_size = *chunk_size;
        let punctuation_reset_enabled = *punctuation_reset_enabled;
        let empty_reset_threshold = *empty_reset_threshold;

        let diag = ctx.session.diag;
        let ids = ctx.session.ids;
        let stats = ctx.stats;
        let iter_start = stats.iter_start;
        let drain_count = stats.drain_samples;
        let drain_audio_ms = stats.drain_audio_ms;
        let vad_ms = stats.vad_ms;
        let resample_ms = stats.resample_ms;
        let vad_state_str = match stats.vad_state {
            VadState::Silence => "silence",
            VadState::Speech => "speech",
        };

        let mut out: Vec<TranscriptUpdate> = Vec::new();

        let mut asr_consumed = 0;
        while asr_buffer.len().saturating_sub(asr_consumed) >= chunk_size {
            let chunk = &asr_buffer[asr_consumed..asr_consumed + chunk_size];
            asr_consumed += chunk_size;
            let chunk_start = *samples_consumed;
            *samples_consumed += chunk_size as u64;
            let vad_is_speech = stats.vad_state == VadState::Speech;
            if vad_is_speech {
                replay_buffer.push(chunk_start, chunk);
            }
            *chunks_since_decoder_reset += 1;
            let infer_start = Instant::now();
            match model.transcribe_chunk(chunk) {
                Ok(text) => {
                    let infer_ms = infer_start.elapsed().as_millis() as i64;
                    *chunk_num += 1;
                    let is_empty = text.is_empty();
                    let preview = text_preview(&text, 200);

                    if is_empty && vad_is_speech {
                        *consecutive_empty += 1;
                    } else {
                        *consecutive_empty = 0;
                    }

                    let iteration_ms = iter_start.elapsed().as_millis() as i64;
                    diag.transcribe(&TranscribeRow {
                        uptime_ms: ctx.session.uptime_ms(),
                        chunk_num: *chunk_num,
                        inference_ms: infer_ms,
                        drain_samples: drain_count,
                        drain_audio_ms,
                        asr_buf_len: asr_buffer.len().saturating_sub(asr_consumed),
                        is_empty,
                        preview: &preview,
                        vad_state: vad_state_str,
                        vad_ms,
                        resample_ms,
                        iteration_ms,
                        chunk_source: "live",
                    });

                    // Punctuation-based decoder reset
                    if punctuation_reset_enabled
                        && !is_empty
                        && ends_with_sentence_punctuation(&text)
                    {
                        diag.punctuation_reset(&PunctuationResetRow {
                            uptime_ms: ctx.session.uptime_ms(),
                            consecutive_empty: *consecutive_empty,
                            chunks_since_decoder_reset: *chunks_since_decoder_reset,
                        });
                        model.reset();
                        *chunks_since_decoder_reset = 0;
                        *consecutive_empty = 0;
                        replay_buffer.clear();
                    }

                    if !is_empty {
                        out.push(text_update(
                            attribution.as_mut(),
                            ids.next(),
                            chunk_start,
                            chunk_size,
                            text,
                        ));
                    }

                    // Mid-speech reset heuristic
                    if *consecutive_empty >= empty_reset_threshold && vad_is_speech {
                        let consecutive_empty_at_reset = *consecutive_empty;
                        let reset_uptime = ctx.session.uptime_ms();
                        let chunks_at_reset = *chunks_since_decoder_reset;
                        let replay_chunks = replay_buffer.snapshot();
                        let replay_chunk_count = replay_chunks.len() as u64;

                        model.reset();
                        *chunks_since_decoder_reset = 0;
                        *consecutive_empty = 0;
                        replay_buffer.clear();

                        let mut replay_nonempty_chunks = 0i64;
                        let mut replay_inference_ms = 0i64;

                        for replay_chunk in &replay_chunks {
                            *chunks_since_decoder_reset += 1;
                            let infer_start = Instant::now();
                            match model.transcribe_chunk(&replay_chunk.samples) {
                                Ok(text) => {
                                    let infer_ms = infer_start.elapsed().as_millis() as i64;
                                    replay_inference_ms += infer_ms;
                                    *chunk_num += 1;
                                    let is_empty = text.is_empty();
                                    let preview = text_preview(&text, 200);
                                    let iteration_ms = iter_start.elapsed().as_millis() as i64;

                                    // Replay rows record vad_state as a literal
                                    // "speech" rather than the sampled state;
                                    // preserved as-is.
                                    diag.transcribe(&TranscribeRow {
                                        uptime_ms: ctx.session.uptime_ms(),
                                        chunk_num: *chunk_num,
                                        inference_ms: infer_ms,
                                        drain_samples: drain_count,
                                        drain_audio_ms,
                                        asr_buf_len: asr_buffer.len().saturating_sub(asr_consumed),
                                        is_empty,
                                        preview: &preview,
                                        vad_state: "speech",
                                        vad_ms,
                                        resample_ms,
                                        iteration_ms,
                                        chunk_source: "replay",
                                    });

                                    if !is_empty {
                                        replay_nonempty_chunks += 1;
                                        out.push(text_update(
                                            attribution.as_mut(),
                                            ids.next(),
                                            replay_chunk.start,
                                            replay_chunk.samples.len(),
                                            text,
                                        ));
                                    }
                                }
                                Err(e) => {
                                    diag.asr_error(&AsrErrorRow {
                                        uptime_ms: ctx.session.uptime_ms(),
                                        chunk_num: *chunk_num,
                                        inference_ms: infer_start.elapsed().as_millis() as i64,
                                        error_msg: &e.to_string(),
                                        vad_state: "speech",
                                        chunk_source: "replay",
                                    });
                                }
                            }
                        }

                        diag.mid_speech_reset(&MidSpeechResetRow {
                            uptime_ms: reset_uptime,
                            consecutive_empty: consecutive_empty_at_reset,
                            chunks_since_decoder_reset: chunks_at_reset,
                            replay_chunks: replay_chunk_count,
                            replay_nonempty_chunks,
                            replay_inference_ms,
                        });
                    }
                }
                Err(e) => {
                    diag.asr_error(&AsrErrorRow {
                        uptime_ms: ctx.session.uptime_ms(),
                        chunk_num: *chunk_num,
                        inference_ms: infer_start.elapsed().as_millis() as i64,
                        error_msg: &e.to_string(),
                        vad_state: vad_state_str,
                        chunk_source: "live",
                    });
                }
            }

            // The diarizer hears every live chunk, and only live chunks: replays
            // above re-run old audio and would advance its clock twice. Decoder
            // resets never touch it, so speaker ids stay stable.
            #[cfg(feature = "diarization")]
            if let Some(diarizer) = diarizer.as_mut() {
                let uptime_ms = ctx.session.uptime_ms();
                match diarizer.feed(chunk) {
                    Ok(step) => {
                        log_diarize(diag, uptime_ms, "feed", diarizer, &step);
                        if let Some(attribution) = attribution.as_mut() {
                            attribution.add_segments(step.spans());
                        }
                    }
                    Err(message) => report_diarizer_error(diag, uptime_ms, &message),
                }
            }

            #[cfg(feature = "diarization")]
            let mut speech_ended = false;
            while pending_speech_end_resets
                .front()
                .is_some_and(|reset| asr_consumed >= reset.reset_after_samples)
            {
                let reset = pending_speech_end_resets
                    .pop_front()
                    .expect("front checked above");

                diag.speech_end(&SpeechEndRow {
                    uptime_ms: reset.uptime_ms,
                    speech_duration_ms: reset.speech_duration_ms,
                    consecutive_empty: *consecutive_empty,
                    chunks_since_decoder_reset: *chunks_since_decoder_reset,
                });

                *consecutive_empty = 0;
                model.reset();
                *chunks_since_decoder_reset = 0;
                replay_buffer.clear();
                #[cfg(feature = "diarization")]
                {
                    speech_ended = true;
                }
            }

            #[cfg(feature = "diarization")]
            if let (Some(diarizer), Some(attribution)) = (diarizer.as_mut(), attribution.as_mut()) {
                // VAD gating means the diarizer hears nothing more until the
                // next utterance, so its horizon would stall here and leave
                // this one's tail provisional through the pause. Diarize the
                // tail now; the clock and speaker ids carry on.
                if speech_ended {
                    let uptime_ms = ctx.session.uptime_ms();
                    match diarizer.flush() {
                        Ok(step) => {
                            log_diarize(diag, uptime_ms, "speech_end", diarizer, &step);
                            attribution.add_segments(step.spans());
                        }
                        Err(message) => report_diarizer_error(diag, uptime_ms, &message),
                    }
                }
                let keep_from = replay_buffer.oldest_start().unwrap_or(*samples_consumed);
                out.extend(attribution.finalize_until(diarizer.horizon(), keep_from));
            }
        }
        if asr_consumed > 0 {
            asr_buffer.drain(..asr_consumed);
        }

        Ok(out)
    }
}

/// The update for non-empty text from samples `[start, start + len)`: final
/// and unlabelled without a diarizer, as Nemotron has always emitted it;
/// otherwise provisional until the diarizer has labelled that range.
fn text_update(
    attribution: Option<&mut attribution::Attribution>,
    segment_id: u64,
    start: u64,
    len: usize,
    text: String,
) -> TranscriptUpdate {
    match attribution {
        Some(attribution) => attribution.push(segment_id, start, start + len as u64, text),
        None => TranscriptUpdate {
            segment_id,
            is_final: true,
            text,
            speaker: None,
        },
    }
}

#[cfg(feature = "diarization")]
fn log_diarize(
    diag: &DiagSink,
    uptime_ms: i64,
    step_name: &str,
    diarizer: &diarizer::Diarizer,
    step: &diarizer::Step,
) {
    diag.diarize(&DiarizeRow {
        uptime_ms,
        step: step_name,
        samples_fed: diarizer.samples_fed(),
        windows: step.windows,
        inference_ms: step.inference_ms,
        segment_count: step.segments.len(),
        speakers_seen: diarizer.speakers_seen(),
        segments: &diarizer::format_segments(&step.segments),
    });
}

/// A failed diarizer step costs speaker labels, not captions: it is logged and
/// the session carries on.
#[cfg(feature = "diarization")]
fn report_diarizer_error(diag: &DiagSink, uptime_ms: i64, message: &str) {
    eprintln!("[asr] {message}");
    diag.backend_error(uptime_ms, "transient", message);
}

/// Sets `requested` on a multilingual model. If parakeet-rs rejects it, falls
/// back to auto-detection rather than failing the session. Returns the language
/// now in effect and, on fallback, a message to report.
fn apply_target_lang(model: &mut Nemotron, requested: &str) -> (String, Option<String>) {
    match model.set_target_lang(requested) {
        Ok(()) => (requested.to_string(), None),
        Err(e) => {
            let message =
                format!("Nemotron rejected language '{requested}' ({e}); using auto-detect");
            // "auto" is always in the prompt dictionary, so this cannot fail on
            // a multilingual model.
            let _ = model.set_target_lang(NEMOTRON_LANGUAGE_AUTO);
            (NEMOTRON_LANGUAGE_AUTO.to_string(), Some(message))
        }
    }
}

fn mode_label(mode: NemotronMode) -> &'static str {
    match mode {
        NemotronMode::EnglishOnly => "english",
        NemotronMode::Multilingual => "multilingual",
    }
}

fn pad_to_chunk_boundary(buffer: &mut Vec<f32>, chunk_size: usize) {
    if buffer.is_empty() || chunk_size == 0 {
        return;
    }
    let remainder = buffer.len() % chunk_size;
    if remainder != 0 {
        buffer.resize(buffer.len() + chunk_size - remainder, 0.0);
    }
}

fn text_preview(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }

    let end = text
        .char_indices()
        .map(|(idx, _)| idx)
        .take_while(|&idx| idx <= max_bytes)
        .last()
        .unwrap_or(0);
    text[..end].to_string()
}

/// Check if text ends with sentence-ending punctuation (`.`, `?`, `!`, and the
/// full-width `。`, `？`, `！` that Nemotron 3.5 emits for CJK), filtering out
/// ellipsis and decimal-looking patterns.
pub fn ends_with_sentence_punctuation(text: &str) -> bool {
    let trimmed = text.trim_end();
    let Some(last) = trimmed.chars().last() else {
        return false;
    };
    if !SENTENCE_TERMINATORS.contains(&last) {
        return false;
    }
    if last != '.' {
        return true;
    }
    // Filter out ellipsis ("...")
    if trimmed.ends_with("...") {
        return false;
    }
    // Filter out decimal-looking patterns (digit before ".")
    let before_dot = &trimmed[..trimmed.len() - 1];
    let last_char = before_dot.trim_end().bytes().last();
    !matches!(last_char, Some(b'0'..=b'9'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn period_is_sentence_punctuation() {
        assert!(ends_with_sentence_punctuation("Hello."));
    }

    #[test]
    fn question_mark_is_sentence_punctuation() {
        assert!(ends_with_sentence_punctuation("Hello?"));
    }

    #[test]
    fn exclamation_is_sentence_punctuation() {
        assert!(ends_with_sentence_punctuation("Hello!"));
    }

    #[test]
    fn ellipsis_is_not_sentence_punctuation() {
        assert!(!ends_with_sentence_punctuation("Hello..."));
    }

    #[test]
    fn digit_before_period_is_not_sentence_punctuation() {
        assert!(!ends_with_sentence_punctuation("3."));
        assert!(!ends_with_sentence_punctuation("The value is 3.14."));
    }

    #[test]
    fn word_before_period_is_sentence_punctuation() {
        assert!(ends_with_sentence_punctuation("end."));
        assert!(ends_with_sentence_punctuation("The end."));
    }

    #[test]
    fn empty_string_is_not_sentence_punctuation() {
        assert!(!ends_with_sentence_punctuation(""));
    }

    #[test]
    fn whitespace_only_is_not_sentence_punctuation() {
        assert!(!ends_with_sentence_punctuation("   "));
    }

    #[test]
    fn trailing_whitespace_is_trimmed() {
        assert!(ends_with_sentence_punctuation("Hello.  "));
        assert!(ends_with_sentence_punctuation("Hello?  "));
    }

    #[test]
    fn no_punctuation_is_not_sentence_ending() {
        assert!(!ends_with_sentence_punctuation("Hello"));
        assert!(!ends_with_sentence_punctuation("Hello,"));
        assert!(!ends_with_sentence_punctuation("Hello;"));
    }

    #[test]
    fn full_width_terminators_are_sentence_punctuation() {
        assert!(ends_with_sentence_punctuation("今日は晴れです。"));
        assert!(ends_with_sentence_punctuation("你好吗？"));
        assert!(ends_with_sentence_punctuation("太好了！"));
        assert!(ends_with_sentence_punctuation("今日は晴れです。 "));
    }

    #[test]
    fn full_width_comma_is_not_sentence_punctuation() {
        assert!(!ends_with_sentence_punctuation("今日は、"));
        assert!(!ends_with_sentence_punctuation("今日は"));
    }

    #[test]
    fn pad_to_chunk_boundary_pads_partial_chunk() {
        let mut buffer = vec![1.0, 2.0, 3.0, 4.0, 5.0];

        pad_to_chunk_boundary(&mut buffer, 4);

        assert_eq!(buffer, vec![1.0, 2.0, 3.0, 4.0, 5.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn pad_to_chunk_boundary_preserves_aligned_buffer() {
        let mut buffer = vec![1.0, 2.0, 3.0, 4.0];

        pad_to_chunk_boundary(&mut buffer, 4);

        assert_eq!(buffer, vec![1.0, 2.0, 3.0, 4.0]);
    }

    #[test]
    fn pad_to_chunk_boundary_preserves_empty_buffer() {
        let mut buffer = Vec::new();

        pad_to_chunk_boundary(&mut buffer, 4);

        assert!(buffer.is_empty());
    }

    #[test]
    fn text_preview_does_not_split_utf8() {
        assert_eq!(text_preview("abcédef", 4), "abc");
        assert_eq!(text_preview("abcédef", 5), "abcé");
    }

    #[test]
    fn full_text_punctuation_can_differ_from_preview() {
        let long_text = format!("{}.", "word ".repeat(60));
        let preview = text_preview(&long_text, 200);

        assert!(!ends_with_sentence_punctuation(&preview));
        assert!(ends_with_sentence_punctuation(&long_text));
    }

    #[test]
    fn replay_buffer_keeps_latest_chunks() {
        let mut buffer = ReplayBuffer::new(2);

        buffer.push(0, &[1.0]);
        buffer.push(1, &[2.0]);
        buffer.push(2, &[3.0]);

        assert_eq!(
            buffer.snapshot(),
            vec![
                ReplayChunk {
                    start: 1,
                    samples: vec![2.0]
                },
                ReplayChunk {
                    start: 2,
                    samples: vec![3.0]
                },
            ]
        );
        assert_eq!(buffer.oldest_start(), Some(1));
    }

    #[test]
    fn replay_buffer_capacity_update_truncates_old_chunks() {
        let mut buffer = ReplayBuffer::new(3);

        buffer.push(0, &[1.0]);
        buffer.push(1, &[2.0]);
        buffer.push(2, &[3.0]);
        buffer.update_capacity(1);

        assert_eq!(
            buffer.snapshot(),
            vec![ReplayChunk {
                start: 2,
                samples: vec![3.0]
            }]
        );
    }

    #[test]
    fn replay_buffer_zero_capacity_keeps_no_chunks() {
        let mut buffer = ReplayBuffer::new(0);

        buffer.push(0, &[1.0]);

        assert!(buffer.snapshot().is_empty());
        assert_eq!(buffer.oldest_start(), None);
    }

    #[test]
    fn capabilities_are_append_only_and_vad_gated() {
        let caps = NemotronBackend::new().capabilities();
        assert!(!caps.revises_output);
        assert!(!caps.diarization);
        assert_eq!(caps.audio_gating, AudioGating::VadGated);
        assert_eq!(caps.activity_source, ActivitySource::Vad);
        assert!(caps.needs_local_vad());
    }

    #[test]
    fn capabilities_follow_an_active_diarizer() {
        let mut backend = NemotronBackend::new();
        backend.attribution = Some(attribution::Attribution::default());
        let caps = backend.capabilities();
        assert!(caps.revises_output);
        assert!(caps.diarization);
        assert_eq!(caps.audio_gating, AudioGating::VadGated);
    }

    #[test]
    fn without_a_diarizer_text_is_final_and_unlabelled() {
        let update = text_update(None, 7, 0, 8960, "hello".into());
        assert_eq!(update.segment_id, 7);
        assert!(update.is_final);
        assert_eq!(update.text, "hello");
        assert_eq!(update.speaker, None);
    }

    #[test]
    fn with_a_diarizer_text_waits_for_a_label() {
        let mut attribution = attribution::Attribution::default();
        let update = text_update(Some(&mut attribution), 7, 8960, 8960, "hello".into());
        assert!(!update.is_final);
        assert!(attribution.finalize_until(17_919, 0).is_empty());
        let finals = attribution.finalize_until(17_920, 0);
        assert_eq!(finals.len(), 1);
        assert_eq!(finals[0].segment_id, 7);
    }
}
