import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import DirectionalBorder from "./DirectionalBorder";
import "./Preferences.css";
import "./Directional.css";

/** Mirrors `DirectionalSettings` in larmindon-core's settings.rs. */
interface DirectionalSettings {
  enabled: boolean;
  device_id: string;
  threshold_db: number;
  center_offset_db: number;
  front_offset_db: number;
  side_offset_db: number;
  rear_offset_db: number;
  surround_offset_db: number;
  color: string;
  hold_ms: number;
  fade_ms: number;
  surround_only: boolean;
}

type ZoneOffsetKey =
  | "front_offset_db"
  | "side_offset_db"
  | "rear_offset_db"
  | "surround_offset_db";

interface PlaybackDevice {
  id: string;
  name: string;
  is_default: boolean;
  layout: string | null;
  channels: number | null;
  supported: boolean;
  error: string | null;
}

type Status =
  | { state: "unsupported" }
  | { state: "off" }
  | { state: "standby" }
  | {
      state: "running";
      device: string;
      layout: string;
      channels: number;
      sample_rate: number;
      labels: string[];
    }
  | { state: "error"; message: string };

/** Overall threshold bounds, in dB (lower is more sensitive). */
const THRESHOLD_MIN = 3;
const THRESHOLD_MAX = 24;
/** Per-direction offset bounds, in dB, matching the backend's validation. */
const ZONE_OFFSET_MAX = 12;
/** The level meter shows this range, in dBFS. */
const METER_FLOOR_DB = -60;
/** Saves follow edits after this pause, so dragging a slider saves once. */
const SAVE_DELAY_MS = 250;

/** Quick picks that stay readable on different maps. */
const COLOR_PRESETS = [
  { name: "Amber", value: "#ffb830" },
  { name: "Cyan", value: "#3cdcff" },
  { name: "Magenta", value: "#ff4fd8" },
  { name: "Lime", value: "#8dff4f" },
  { name: "Red", value: "#ff4b4b" },
  { name: "White", value: "#ffffff" },
];

const ZONES_7_1: { key: ZoneOffsetKey; label: string }[] = [
  { key: "front_offset_db", label: "Front" },
  { key: "side_offset_db", label: "Sides" },
  { key: "rear_offset_db", label: "Rear" },
];
const ZONES_5_1: { key: ZoneOffsetKey; label: string }[] = [
  { key: "front_offset_db", label: "Front" },
  { key: "surround_offset_db", label: "Surround" },
];

async function applyTheme(themeMode: string) {
  let theme = themeMode;
  if (themeMode === "system") {
    theme = window.matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";
  }
  document.documentElement.setAttribute("data-theme", theme);
}

function deviceLabel(d: PlaybackDevice): string {
  if (d.error) return `${d.name} (unavailable)`;
  const layout = d.layout ?? "unknown layout";
  return d.supported ? `${d.name} (${layout})` : `${d.name} (${layout}, no direction)`;
}

function statusText(status: Status | null): string {
  switch (status?.state) {
    case undefined:
      return "";
    case "unsupported":
      return "Directional cues are available on Windows only.";
    case "off":
      return "Off.";
    case "standby":
      return "On. Capture starts when the caption overlay or this window is showing.";
    case "running":
      return `Listening to ${status.device}: ${status.layout}, ${status.channels} channels at ${status.sample_rate / 1000} kHz.`;
    case "error":
      return status.message;
  }
}

/** A zone offset as the player reads it: positive offsets mean fewer cues. */
function describeOffset(offset: number): string {
  if (offset === 0) return "default";
  return offset < 0 ? `${-offset} dB more sensitive` : `${offset} dB less sensitive`;
}

interface SliderRowProps {
  label: string;
  /** Text after the label, describing the current value. */
  valueText: string;
  /** The slider's own position; callers map settings to and from it. */
  position: number;
  min: number;
  max: number;
  step: number;
  onChange: (position: number) => void;
  /** Disabled while the value is already the default. */
  onReset: () => void;
  atDefault: boolean;
  scale?: [string, string];
}

function SliderRow(props: SliderRowProps) {
  return (
    <div className="prefs-label dir-slider">
      <span className="dir-slider-heading">
        <span>{props.label}</span>
        <span className="dir-slider-tools">
          <span className="dir-value">{props.valueText}</span>
          <button
            type="button"
            className="dir-reset"
            onClick={props.onReset}
            disabled={props.atDefault}
            title={`Reset ${props.label.toLowerCase()} to default`}
            aria-label={`Reset ${props.label.toLowerCase()} to default`}
          >
            ↺
          </button>
        </span>
      </span>
      <input
        type="range"
        aria-label={props.label}
        min={props.min}
        max={props.max}
        step={props.step}
        value={props.position}
        onChange={(e) => props.onChange(Number(e.target.value))}
      />
      {props.scale && (
        <span className="dir-scale">
          <span>{props.scale[0]}</span>
          <span>{props.scale[1]}</span>
        </span>
      )}
    </div>
  );
}

/**
 * Directional cue setup, in its own window so it can stay open while
 * playing. Changes apply and save as they are made; there is no Save button.
 */
function Directional() {
  const [settings, setSettings] = useState<DirectionalSettings | null>(null);
  const [defaults, setDefaults] = useState<DirectionalSettings | null>(null);
  const [devices, setDevices] = useState<PlaybackDevice[]>([]);
  const [status, setStatus] = useState<Status | null>(null);
  const [error, setError] = useState("");
  const [testing, setTesting] = useState(false);
  const pendingSave = useRef<number | null>(null);
  const latest = useRef<DirectionalSettings | null>(null);
  const meterBars = useRef<(HTMLDivElement | null)[]>([]);

  useEffect(() => {
    (async () => {
      try {
        const [s, d] = await Promise.all([
          invoke<{ theme_mode: string; directional: DirectionalSettings }>("get_settings"),
          invoke<{ directional: DirectionalSettings }>("get_default_settings"),
        ]);
        await applyTheme(s.theme_mode);
        latest.current = s.directional;
        setSettings(s.directional);
        setDefaults(d.directional);
        setStatus(await invoke<Status>("get_directional_status"));
      } catch (e) {
        setError(String(e));
      }
      loadDevices();
    })();

    const unlistenStatus = listen<Status>("directional-status", (event) => {
      setStatus(event.payload);
    });
    const unlistenSettings = listen<{ theme_mode: string }>("settings-changed", (event) => {
      applyTheme(event.payload.theme_mode);
    });
    const unlistenTest = listen<{ active: boolean }>("directional-test", (event) => {
      setTesting(event.payload.active);
    });

    // Meter writes go straight to the bars, once per frame at most.
    let meterLevels: number[] = [];
    let meterFrame: number | null = null;
    const paintMeter = () => {
      meterFrame = null;
      meterLevels.forEach((db, i) => {
        const bar = meterBars.current[i];
        if (!bar) return;
        const t = Math.min(1, Math.max(0, (db - METER_FLOOR_DB) / -METER_FLOOR_DB));
        bar.style.transform = `scaleX(${t})`;
      });
    };
    const unlistenLevels = listen<{ levels: number[] }>("directional-levels", (event) => {
      meterLevels = event.payload.levels;
      if (meterFrame === null) meterFrame = window.requestAnimationFrame(paintMeter);
    });

    return () => {
      unlistenStatus.then((fn) => fn());
      unlistenSettings.then((fn) => fn());
      unlistenTest.then((fn) => fn());
      unlistenLevels.then((fn) => fn());
      if (meterFrame !== null) window.cancelAnimationFrame(meterFrame);
      if (pendingSave.current !== null) {
        window.clearTimeout(pendingSave.current);
        // Don't lose the last change if the window closes mid-drag.
        if (latest.current) {
          invoke("save_directional_settings", { directional: latest.current });
        }
      }
    };
  }, []);

  async function loadDevices() {
    try {
      setDevices(await invoke<PlaybackDevice[]>("list_playback_devices"));
    } catch (e) {
      setError(String(e));
    }
  }

  function update(patch: Partial<DirectionalSettings>) {
    if (!latest.current) return;
    const next = { ...latest.current, ...patch };
    latest.current = next;
    setSettings(next);
    if (pendingSave.current !== null) window.clearTimeout(pendingSave.current);
    pendingSave.current = window.setTimeout(async () => {
      pendingSave.current = null;
      try {
        await invoke("save_directional_settings", { directional: latest.current });
        setError("");
      } catch (e) {
        setError(String(e));
      }
    }, SAVE_DELAY_MS);
  }

  async function retry() {
    setError("");
    try {
      await invoke("retry_directional");
    } catch (e) {
      setError(String(e));
    }
  }

  async function testBorder() {
    setTesting(true);
    try {
      await invoke("directional_test_border");
    } catch (e) {
      setTesting(false);
      setError(String(e));
    }
  }

  if (status?.state === "unsupported") {
    return (
      <div className="prefs-container">
        <h2>Directional Cues</h2>
        <p className="prefs-note">{statusText(status)}</p>
      </div>
    );
  }
  if (!settings || !defaults) {
    return <div className="prefs-container">{error || "Loading..."}</div>;
  }

  const running = status?.state === "running" ? status : null;
  const fiveOne = running?.layout.startsWith("5.1") ?? false;
  const zones = fiveOne ? ZONES_5_1 : ZONES_7_1;
  const defaultDevice = devices.find((d) => d.is_default);
  const selectedMissing =
    settings.device_id !== "" && !devices.some((d) => d.id === settings.device_id);
  const tuningKeys: (keyof DirectionalSettings)[] = [
    "threshold_db",
    "center_offset_db",
    "front_offset_db",
    "side_offset_db",
    "rear_offset_db",
    "surround_offset_db",
    "hold_ms",
    "fade_ms",
    "surround_only",
    "color",
  ];
  const allDefault = tuningKeys.every((k) => settings[k] === defaults[k]);
  const resetTo = (...keys: (keyof DirectionalSettings)[]) =>
    update(Object.fromEntries(keys.map((k) => [k, defaults[k]])));

  return (
    <div className="prefs-container dir-container">
      <h2>Directional Cues</h2>

      <div className="prefs-form">
        <label className="prefs-label prefs-checkbox-label">
          <input
            type="checkbox"
            checked={settings.enabled}
            onChange={(e) => update({ enabled: e.target.checked })}
          />
          Show sound direction on the caption border
        </label>

        <div className={`dir-status dir-status-${status?.state ?? "loading"}`} role="status">
          <span>{statusText(status)}</span>
          {status?.state === "error" && (
            <button className="prefs-browse-btn" onClick={retry}>
              Retry
            </button>
          )}
        </div>

        <div className="dir-preview-row">
          <div className={`dir-preview${testing ? " dir-preview-testing" : ""}`}>
            <DirectionalBorder color={settings.color} />
            <span className="dir-preview-label">{testing ? "Test" : "Live preview"}</span>
          </div>
          <button className="prefs-browse-btn" onClick={testBorder} disabled={testing}>
            Test border
          </button>
        </div>

        <label className="prefs-label">
          Game audio device
          <div className="prefs-row">
            <select
              className="prefs-select prefs-input-wide"
              value={settings.device_id}
              onChange={(e) => update({ device_id: e.target.value })}
            >
              <option value="">
                Default playback device
                {defaultDevice ? ` — ${deviceLabel(defaultDevice)}` : ""}
              </option>
              {selectedMissing && (
                <option value={settings.device_id}>Saved device (not connected)</option>
              )}
              {devices.map((d) => (
                <option key={d.id} value={d.id}>
                  {deviceLabel(d)}
                </option>
              ))}
            </select>
            <button className="prefs-browse-btn" onClick={loadDevices}>
              Refresh
            </button>
          </div>
        </label>
        <p className="prefs-hint">
          The device your game plays through, set to 5.1 or 7.1. Captions keep using their own
          source.
        </p>

        <h3 className="dir-section">Sensitivity</h3>

        <SliderRow
          label="Overall"
          valueText={`needs +${settings.threshold_db} dB over usual`}
          // Reversed so that right is more sensitive, like every slider here.
          position={THRESHOLD_MIN + THRESHOLD_MAX - settings.threshold_db}
          min={THRESHOLD_MIN}
          max={THRESHOLD_MAX}
          step={0.5}
          onChange={(p) => update({ threshold_db: THRESHOLD_MIN + THRESHOLD_MAX - p })}
          onReset={() => resetTo("threshold_db")}
          atDefault={settings.threshold_db === defaults.threshold_db}
          scale={["Fewer cues", "More cues"]}
        />

        {zones.map((zone) => (
          <SliderRow
            key={zone.key}
            label={zone.label}
            valueText={describeOffset(settings[zone.key])}
            position={-settings[zone.key]}
            min={-ZONE_OFFSET_MAX}
            max={ZONE_OFFSET_MAX}
            step={0.5}
            onChange={(p) => {
              const offset: Partial<DirectionalSettings> = {};
              // `-0` would read as off-default in the reset check.
              offset[zone.key] = p === 0 ? 0 : -p;
              update(offset);
            }}
            onReset={() => resetTo(zone.key)}
            atDefault={settings[zone.key] === defaults[zone.key]}
          />
        ))}

        <SliderRow
          label="Centre needs extra"
          valueText={`+${settings.center_offset_db} dB`}
          position={settings.center_offset_db}
          min={0}
          max={18}
          step={0.5}
          onChange={(p) => update({ center_offset_db: p })}
          onReset={() => resetTo("center_offset_db")}
          atDefault={settings.center_offset_db === defaults.center_offset_db}
        />
        <p className="prefs-hint">
          {fiveOne
            ? "Front includes the centre. Surround is kept separately from a 7.1 device's sides and rear."
            : "Front includes the centre. A 5.1 device shows Front and Surround instead."}
        </p>

        <label className="prefs-label prefs-checkbox-label">
          <input
            type="checkbox"
            checked={settings.surround_only}
            onChange={(e) => update({ surround_only: e.target.checked })}
          />
          {fiveOne ? "Surround only" : "Sides and rear only"}
        </label>

        <h3 className="dir-section">Timing</h3>

        <SliderRow
          label="Hold"
          valueText={`${settings.hold_ms} ms`}
          position={settings.hold_ms}
          min={0}
          max={500}
          step={10}
          onChange={(p) => update({ hold_ms: p })}
          onReset={() => resetTo("hold_ms")}
          atDefault={settings.hold_ms === defaults.hold_ms}
        />

        <SliderRow
          label="Fade"
          valueText={`${settings.fade_ms} ms`}
          position={settings.fade_ms}
          min={50}
          max={1000}
          step={10}
          onChange={(p) => update({ fade_ms: p })}
          onReset={() => resetTo("fade_ms")}
          atDefault={settings.fade_ms === defaults.fade_ms}
        />

        <h3 className="dir-section">Colour</h3>

        <div className="dir-colors">
          {COLOR_PRESETS.map((preset) => (
            <button
              key={preset.value}
              type="button"
              className="dir-swatch"
              style={{ background: preset.value }}
              aria-pressed={settings.color.toLowerCase() === preset.value}
              title={preset.name}
              aria-label={preset.name}
              onClick={() => update({ color: preset.value })}
            />
          ))}
          <label className="dir-custom-color" title="Custom colour">
            <input
              type="color"
              value={settings.color}
              onChange={(e) => update({ color: e.target.value })}
            />
            Custom
          </label>
          <button
            type="button"
            className="dir-reset"
            onClick={() => resetTo("color")}
            disabled={settings.color.toLowerCase() === defaults.color.toLowerCase()}
            title="Reset colour to default"
            aria-label="Reset colour to default"
          >
            ↺
          </button>
        </div>

        {running && (
          <div className="dir-meter" aria-label="Channel levels">
            {running.labels.map((label, i) => (
              <div className="dir-meter-row" key={`${label}-${i}`}>
                <span className="dir-meter-label">{label}</span>
                <div className="dir-meter-track">
                  <div
                    className="dir-meter-fill"
                    ref={(el) => {
                      meterBars.current[i] = el;
                    }}
                  />
                </div>
              </div>
            ))}
          </div>
        )}

        {error && <p className="prefs-error">{error}</p>}

        <div className="prefs-actions">
          <button
            className="prefs-btn prefs-btn-reset"
            onClick={() => resetTo(...tuningKeys)}
            disabled={allDefault}
          >
            Reset all to defaults
          </button>
        </div>
      </div>
    </div>
  );
}

export default Directional;
