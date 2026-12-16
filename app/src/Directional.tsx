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
  hold_ms: number;
  fade_ms: number;
  surround_only: boolean;
}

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

const DEFAULTS: DirectionalSettings = {
  enabled: false,
  device_id: "",
  threshold_db: 9,
  center_offset_db: 6,
  hold_ms: 100,
  fade_ms: 250,
  surround_only: false,
};

/** Sensitivity slider bounds, as threshold dB (lower is more sensitive). */
const THRESHOLD_MIN = 3;
const THRESHOLD_MAX = 24;
/** The level meter shows this range, in dBFS. */
const METER_FLOOR_DB = -60;
/** Saves follow edits after this pause, so dragging a slider saves once. */
const SAVE_DELAY_MS = 250;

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

/**
 * Directional cue setup, in its own window so it can stay open while
 * playing. Changes apply and save as they are made; there is no Save button.
 */
function Directional() {
  const [settings, setSettings] = useState<DirectionalSettings | null>(null);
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
        const s = await invoke<{ theme_mode: string; directional: DirectionalSettings }>(
          "get_settings",
        );
        await applyTheme(s.theme_mode);
        latest.current = s.directional;
        setSettings(s.directional);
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
  if (!settings) {
    return <div className="prefs-container">{error || "Loading..."}</div>;
  }

  const running = status?.state === "running" ? status : null;
  const fiveOne = running?.layout.startsWith("5.1") ?? false;
  const defaultDevice = devices.find((d) => d.is_default);
  const selectedMissing =
    settings.device_id !== "" && !devices.some((d) => d.id === settings.device_id);
  const sensitivity = THRESHOLD_MIN + THRESHOLD_MAX - settings.threshold_db;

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
            <DirectionalBorder />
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

        <label className="prefs-label">
          <span className="dir-slider-heading">
            Sensitivity
            <span className="dir-value">needs +{settings.threshold_db} dB over usual</span>
          </span>
          <input
            type="range"
            min={THRESHOLD_MIN}
            max={THRESHOLD_MAX}
            step={0.5}
            value={sensitivity}
            onChange={(e) =>
              update({ threshold_db: THRESHOLD_MIN + THRESHOLD_MAX - Number(e.target.value) })
            }
          />
          <span className="dir-scale">
            <span>Fewer cues</span>
            <span>More cues</span>
          </span>
        </label>

        <label className="prefs-label">
          <span className="dir-slider-heading">
            Centre needs extra
            <span className="dir-value">+{settings.center_offset_db} dB</span>
          </span>
          <input
            type="range"
            min={0}
            max={18}
            step={0.5}
            value={settings.center_offset_db}
            onChange={(e) => update({ center_offset_db: Number(e.target.value) })}
          />
        </label>

        <label className="prefs-label">
          <span className="dir-slider-heading">
            Hold
            <span className="dir-value">{settings.hold_ms} ms</span>
          </span>
          <input
            type="range"
            min={0}
            max={500}
            step={10}
            value={settings.hold_ms}
            onChange={(e) => update({ hold_ms: Number(e.target.value) })}
          />
        </label>

        <label className="prefs-label">
          <span className="dir-slider-heading">
            Fade
            <span className="dir-value">{settings.fade_ms} ms</span>
          </span>
          <input
            type="range"
            min={50}
            max={1000}
            step={10}
            value={settings.fade_ms}
            onChange={(e) => update({ fade_ms: Number(e.target.value) })}
          />
        </label>

        <label className="prefs-label prefs-checkbox-label">
          <input
            type="checkbox"
            checked={settings.surround_only}
            onChange={(e) => update({ surround_only: e.target.checked })}
          />
          {fiveOne ? "Surround only" : "Sides and rear only"}
        </label>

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
            onClick={() =>
              update({
                ...DEFAULTS,
                enabled: settings.enabled,
                device_id: settings.device_id,
              })
            }
          >
            Reset tuning
          </button>
        </div>
      </div>
    </div>
  );
}

export default Directional;
