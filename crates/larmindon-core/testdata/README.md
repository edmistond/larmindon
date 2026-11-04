# ASR regression fixtures

`processing_loop` has no unit-test seam — it owns a capture buffer, a model and
a thread. These fixtures are the only thing that catches a change in transcript
output, so run them after touching anything in `src/asr/`, `src/audio_engine.rs`,
`src/vad.rs` or `src/agc.rs`.

```sh
bash testdata/check_regression.sh
```

## What is here

| File | What it is |
| --- | --- |
| `baseline_speech.wav` | 33 s of 16 kHz mono speech, synthesized with Windows SAPI so it is reproducible and carries no third-party audio |
| `golden_baseline.txt` | Emissions + transcript for the ordinary path |
| `golden_reset.txt` | Same, with `--empty-reset 1` |
| `golden_reset_diag.txt` | Drain-invariant diagnostics rows for that run |
| `dump_diag.py` | Normalizes a diagnostics DB for diffing |
| `check_regression.sh` | Runs both fixtures and diffs all three goldens |
| `two_speaker.wav` | 75 s, 10 alternating turns across two voices, for the Soniox diarization check |
| `two_speaker_short.wav` | 29 s, first 4 turns of the same script, for fast iteration |
| `make_two_speaker.ps1` | Regenerates both. Windows-only; see below |
| `spanish_speech.wav` | 14 s of Spanish (macOS `say`, voice Mónica, es_ES) for Nemotron 3.5 |
| `make_spanish.sh` | Regenerates it. macOS-only; the output is committed |
| `golden_ml_*.txt` | Nemotron 3.5 goldens: baseline speech with `en-US` and `auto`, Spanish with `es-ES` and `auto` |

## Multilingual (Nemotron 3.5) goldens

These run only when you point the gate at a 3.5 model, so the gate still works
on a machine that has only the English one:

```sh
bash testdata/check_regression.sh --model-ml ~/models/nemotron-3.5-asr
# or LARMINDON_MODEL_ML=~/models/nemotron-3.5-asr bash testdata/check_regression.sh
```

Each fixture is replayed with an explicit locale and with `auto`. Diffing the
pair shows how much the language hint matters. On the current fixtures it
changes almost nothing. English: the same words, with one chunk boundary moving
earlier. Spanish: byte-identical.

The gate first checks that the model loaded as multilingual. If
`--model-ml` points at the English model, it fails with that message instead of
failing every diff.

`--model` pins the model for fixtures 1 and 2. Use it once `model_path` in your
saved settings points at 3.5. Otherwise the English goldens are diffed against
3.5 output:

```sh
bash testdata/check_regression.sh --model ~/projects/nemotron-03-2026 \
  --model-ml ~/models/nemotron-3.5-asr
```

Things these goldens record, which are not bugs in the harness:

- On the English fixture, 3.5 emits casing and commas but no sentence periods,
  so the punctuation reset never fires there.
- On the Spanish fixture, the question's opening word ("¿Alguien") is lost.
  The `¿` shows up on the exclamation that follows. The loss happens with
  `PUNCTUATION_RESET=0` too, so the punctuation reset is not the cause.
  **No longer reproduces — see below.**

## TODO: the Spanish 3.5 goldens are stale

`golden_ml_spanish_es-ES.txt` and `golden_ml_spanish_auto.txt` still record the
dropped word above, and the current code does not drop it. Checked 2026-11-04
against `~/models/nemotron-3.5-asr`:

```text
golden: grados.   sabe si va a llover el fin de semana espero que no
now:    grados.  Alguien sabe si va a llover el fin de semana, espero que no
```

23 emissions in the golden against 25 now. The word and a comma come back; the
misplaced `¿` on the following exclamation is unchanged. So the gate flags the
improvement as a regression, and these two goldens need re-capturing along with
the bullet above. Nothing in `src/` is at fault — the two multilingual
*baseline speech* fixtures pass, so the harness and engine are fine.

Fixtures 1 and 2 fail on a machine that has only the 3.5 model, for the reason
`--model` exists above: there is no English model to pin them to. That is not a
stale golden, and `golden_baseline.txt` cannot be judged either way until an
English model is installed. It does predate the parakeet-rs 0.3.8 / ort rc.13
bump (`e06b946`), so it may need re-capturing too.

## The two-speaker fixtures

These exercise diarization: Soniox's, and the Sortformer diarizer beside
Nemotron. No golden is attached to either — a cloud model's output is not
reproducible — so they are **not** part of `check_regression.sh`.

Both use SSML voice switching, so the two speakers share one continuous stream
rather than being concatenated files. Turn boundaries then look like a
conversation to the diarizer rather than like hard cuts.

```sh
SONIOX_API_KEY=... cargo run --release --example replay_wav -- \
  testdata/two_speaker.wav --provider soniox --endpoint-detection off
```

Use `two_speaker_short.wav` while iterating: a run costs its own duration, since
anything faster than 1x stops resembling a live stream to a remote service.

For Nemotron with the Sortformer diarizer (`~/models/nemotron3_diar_v3.onnx`
by default):

```sh
cargo run --release --example replay_wav -- \
  testdata/two_speaker.wav --provider nemotron --diarization on
```

Each chunk's text appears in `=== SEGMENTS ===` twice: first `final=false`
with the last settled speaker, then `final=true` with its own. The emissions and
transcript are built from finals only, so they match a `--diarization off` run
of the same model byte for byte. With both the English model and 3.5, all 10
turn changes land on the right chunk.

**The generator is Windows-only (SAPI), but its output is committed.** That is
deliberate — the fixtures have to work on macOS and Linux, where there is no
SAPI, so a platform-specific generator must not make the testing
platform-specific. Regenerate only on Windows, and only when changing the script:

```sh
powershell -ExecutionPolicy Bypass -File testdata/make_two_speaker.ps1
powershell -ExecutionPolicy Bypass -File testdata/make_two_speaker.ps1 -Short
```

It fails loudly if the named voices are not installed. The generated
`two_speaker.wav` is 2.3 MB and is tracked directly in Git.

Read the `=== SEGMENTS ===` block: each line carries `speaker=`. What is being
checked is that a label arrives, stays stable within a turn, and changes at turn
boundaries.

> **This is a weak test of diarization *accuracy*.** Diarization models are
> trained on human speech, and these are synthetic voices. It is a strong test
> of the *plumbing* — that a speaker label flows wire → accumulator →
> `TranscriptUpdate` → UI. If speakers come back merged, suspect the fixture
> before the code, and confirm against real two-person audio.

Soniox's own documentation notes that endpoint detection finalizes earlier,
which raises WER, splits long speech into more endpoints **and reduces
diarization accuracy** — hence `--endpoint-detection off` above. Run it both
ways to see the difference.

The two transcript goldens are currently byte-identical: forcing the reset makes
the decoder replay buffered chunks, but those replays yield no new text. That is
the point of the second fixture — the replay path must not *add* or *corrupt*
output. Its distinctive coverage lives in `golden_reset_diag.txt`, which
contains the four `mid_speech_reset` rows and their replay statistics. Ordinary
speech almost never triggers that path (2 occurrences in 44 speech starts of
real recorded usage), hence the `--empty-reset 1` lever.

## Why this is reproducible

The transcript is invariant to drain boundaries: `asr_buffer` accumulates across
loop iterations and chunks at fixed offsets anchored at speech onset, so
scheduling jitter changes *when* work happens but not which samples land in
which chunk. A diff therefore means a real behaviour change, not flakiness.

`dump_diag.py` excludes every timing-dependent column for the same reason.

## Things that legitimately change the goldens

These are not regressions; regenerate if you change one deliberately.

- **A different Nemotron model or version.** The goldens were captured against
  the model at the `model_path` in `~/.config/larmindon/settings.json`.
- **DSP-relevant settings**, because the harness starts from your saved
  settings: `chunk_ms`, `punctuation_reset`, `empty_reset_threshold`,
  `vad_threshold_start` / `_end`, and all `agc_*` fields. The goldens were taken
  with AGC **enabled** and `chunk_ms: 560`.
- **Execution provider** (`--features directml` / `webgpu`) — different kernels,
  slightly different numerics.

Pass `--model <path>` to pin the model without editing settings.

## Regenerating

Only after confirming the change is intended:

```sh
cargo run --release --example replay_wav -- testdata/baseline_speech.wav \
  | sed -n '/=== EMISSIONS/,$p' > testdata/golden_baseline.txt

cargo run --release --example replay_wav -- testdata/baseline_speech.wav \
  --empty-reset 1 --diag /tmp/r.sqlite | sed -n '/=== EMISSIONS/,$p' \
  > testdata/golden_reset.txt
python testdata/dump_diag.py /tmp/r.sqlite > testdata/golden_reset_diag.txt

ML=~/models/nemotron-3.5-asr
for pair in baseline:en-US baseline:auto spanish:es-ES spanish:auto; do
  f=${pair%%:*}; l=${pair#*:}
  wav=testdata/${f}_speech.wav
  cargo run --release --example replay_wav -- $wav --provider nemotron \
    --model $ML --lang $l | sed -n '/=== EMISSIONS/,$p' \
    > testdata/golden_ml_${f}_$l.txt
done
```

## Two traps worth knowing

`check_regression.sh` pins `--provider nemotron`. The harness otherwise starts
from your saved settings, so once `asr_provider` is set to anything else — which
it will be, the moment you use the app with a cloud backend — the gate silently
runs that backend and diffs its output against Nemotron goldens. The failure
looks like a catastrophic transcript regression (254 emissions against 88) and
is nothing of the sort. Do not remove that flag.

It pins `--diarization off` for the same reason. `nemotron_diarization`
defaults to on, so without the pin the gate would run the Sortformer diarizer
whenever its model is installed, and diarized output is emitted as provisional
segments that are later finalized with a speaker — a different stream of
updates, even though the text is the same.


`replay_wav` runs a warm-up session with its audio feeder gated off, purely to
populate the engine's model cache. Without it, a cold load of the ~2.4 GB
encoder takes long enough to overrun the 10-second capture buffer, silently
dropping the head of the file and producing a *different transcript that looks
exactly like a regression*. Do not remove that pass.
