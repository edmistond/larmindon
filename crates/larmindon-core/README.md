# larmindon-core

Core audio/ASR engine for the Larmindon real-time speech-to-text application.

This crate contains the platform-independent transcription pipeline: audio capture, resampling, voice activity detection (VAD), and streaming ASR — locally via [parakeet-rs](https://github.com/altunenes/parakeet-rs) (Nemotron, with optional Sortformer speaker diarization) or through the Soniox realtime WebSocket API. It is designed to be consumed by different UI frontends through the `EngineEventSink` trait.

## Architecture

```
AudioEngine<E: EngineEventSink>
  ├── Audio capture (CPAL or PipeWire backend)
  ├── Resampling (48kHz → 16kHz via rubato)
  ├── VAD gating (Silero VAD v5 via ONNX Runtime)
  └── Streaming ASR backend (asr_provider)
        ├── Nemotron via parakeet-rs (+ Sortformer v3 diarizer)
        └── Soniox realtime WebSocket
```

### Key types

- **`EngineEventSink`** — Trait that frontends implement to receive transcription events. The Tauri app wraps `AppHandle::emit()`, a GTK app wraps `mpsc::Sender`, tests collect into a `Vec`.
- **`AudioEngine<E>`** — Main engine loop. Manages capture sessions, model caching, hot-reloadable settings, and diagnostics logging.
- **`VadProcessor`** / **`VadStateMachine`** — Voice activity detection with threshold hysteresis, leaky onset counting, and a pre-speech ring buffer.
- **`Settings`** — Configuration with file persistence, environment variable overrides, and validation.

## Usage

This crate lives in the larmindon workspace at `crates/larmindon-core`. A
frontend elsewhere in the workspace adds it as a path dependency (from
`app/src-tauri`, for example):

```toml
[dependencies]
larmindon-core = { path = "../../crates/larmindon-core" }
```

Implement `EngineEventSink` for your UI framework:

```rust
use larmindon_core::asr::TranscriptUpdate;
use larmindon_core::audio_capture::AudioDevice;
use larmindon_core::EngineEventSink;

#[derive(Clone)]
struct MyEventSink { /* ... */ }

impl EngineEventSink for MyEventSink {
    // Revised while is_final is false, then finalized once; `text` is always
    // the segment's full text, `speaker` is None when not (yet) attributed.
    fn on_transcript_update(&self, update: TranscriptUpdate) { /* display */ }
    fn on_error(&self, message: String) { /* show error */ }
    fn on_source_switched(&self, device_id: String) { /* update UI */ }
    fn on_devices_changed(&self, devices: Vec<AudioDevice>) { /* refresh list */ }
}
```

## Features

| Feature | Default | Description |
|---------|---------|-------------|
| `cpal` | Yes | Cross-platform audio capture via CPAL |
| `pipewire` | Yes | PipeWire audio capture (Linux only) |
| `asr-soniox` | Yes | Soniox realtime cloud ASR backend (`asr_provider = "soniox"`, needs `soniox_api_key`; the key is sent as an `Authorization: Bearer` header) |
| `diarization` | Yes | Sortformer v3 speaker labels for Nemotron (`nemotron_diarization`, on by default; without the model file Nemotron runs without speakers). The model is [`nemotron3_diar_v3.onnx`](https://huggingface.co/altunenes/parakeet-rs/tree/main/nemotron-3-diarization), read from `diarization_model_path` (default `~/models/nemotron3_diar_v3.onnx`). Text is emitted provisionally, then finalized with a speaker once the diarizer covers it. The diarizer (~380 MB) stays loaded beside the ASR model (~2.4 GB) |
| `webgpu` | No | WebGPU (Metal) execution provider for ASR |
| `directml` | No | DirectML execution provider for ASR (Windows) |
| `migraphx` | No | MIGraphX execution provider for ASR |

## Testing

```sh
cargo test          # Run all 193 tests
cargo test --lib    # Library tests only (no doc-tests)
```

Tests cover the VAD state machine, ring buffer, settings validation, punctuation detection, device selection logic, and the Soniox protocol, client and transcript accumulator. Integration tests exercise the Silero VAD model with the bundled `models/silero_vad.onnx`.

## License

GPL-3.0-only.

For commercial licensing terms outside the GPLv3, please contact David Edmiston.
