# Tech Stack

## GUI

- **Tauri** — desktop application framework

## Audio

- **CPAL** — cross-platform audio I/O
- **Rubato** — sample rate conversion
- **pipewire** — PipeWire integration (Linux) - https://crates.io/crates/pipewire

## Transcription

- **parakeet-rs** — local speech-to-text (Nemotron streaming ASR) and speaker diarization (Sortformer v3)
- **Soniox** — optional cloud speech-to-text over the realtime WebSocket API (`tokio-tungstenite`)
- **VAD** — based on silero-vad: voice activity detection (via ONNX Runtime / `ort` + `ndarray`)
