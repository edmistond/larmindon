import { useEffect, useRef, type CSSProperties } from "react";
import { listen } from "@tauri-apps/api/event";
import "./DirectionalBorder.css";

/** Zone order of every snapshot from the backend. */
export const ZONES = [
  { key: "fl", label: "Front left", axis: "y" },
  { key: "c", label: "Centre", axis: "y" },
  { key: "fr", label: "Front right", axis: "y" },
  { key: "sl", label: "Side left", axis: "x" },
  { key: "sr", label: "Side right", axis: "x" },
  { key: "bl", label: "Back left", axis: "y" },
  { key: "br", label: "Back right", axis: "y" },
] as const;

/** Snapshot values run 0..STEPS. */
const STEPS = 16;

/** `#rrggbb` to the "r, g, b" the stylesheet's gradients take. */
export function hexToRgbTriple(hex: string): string | null {
  const m = /^#([0-9a-f]{2})([0-9a-f]{2})([0-9a-f]{2})$/i.exec(hex);
  if (!m) return null;
  return m.slice(1).map((h) => parseInt(h, 16)).join(", ");
}

interface TestPayload {
  levels: number[];
  active: boolean;
}

/**
 * The directional cue layer: seven fixed segments around the edge of its
 * positioned parent, pointer-transparent.
 *
 * Updates bypass React. Each snapshot is written straight to the segments'
 * opacity and transform, at most once per animation frame and only for
 * segments that changed, so a still border costs nothing and captions never
 * re-render for it. Test border snapshots take precedence while a test runs.
 */
function DirectionalBorder({ color }: { color?: string }) {
  const segments = useRef<(HTMLDivElement | null)[]>([]);

  useEffect(() => {
    let live: number[] = new Array(ZONES.length).fill(0);
    let test: number[] | null = null;
    const shown: number[] = new Array(ZONES.length).fill(0);
    let frame: number | null = null;

    const paint = () => {
      frame = null;
      const levels = test ?? live;
      ZONES.forEach((zone, i) => {
        const value = levels[i] ?? 0;
        if (value === shown[i]) return;
        shown[i] = value;
        const el = segments.current[i];
        if (!el) return;
        const t = Math.min(1, Math.max(0, value / STEPS));
        // Brightness and thickness both follow intensity; a faint cue is
        // still clearly visible.
        el.style.opacity = t > 0 ? String(0.35 + 0.65 * t) : "0";
        const scale = 0.4 + 0.6 * t;
        el.style.transform = zone.axis === "y" ? `scaleY(${scale})` : `scaleX(${scale})`;
      });
    };
    const schedule = () => {
      if (frame === null) frame = window.requestAnimationFrame(paint);
    };

    const unlistenCues = listen<number[]>("directional-cues", (event) => {
      live = event.payload;
      schedule();
    });
    const unlistenTest = listen<TestPayload>("directional-test", (event) => {
      test = event.payload.active ? event.payload.levels : null;
      schedule();
    });

    return () => {
      unlistenCues.then((fn) => fn());
      unlistenTest.then((fn) => fn());
      if (frame !== null) window.cancelAnimationFrame(frame);
    };
  }, []);

  // Changing it repaints the segments once; it is not per-cue work.
  const rgb = color ? hexToRgbTriple(color) : null;
  const style = rgb ? ({ "--dir-color": rgb } as CSSProperties) : undefined;

  return (
    <div className="dir-border" aria-hidden="true" style={style}>
      {ZONES.map((zone, i) => (
        <div
          key={zone.key}
          className={`dir-seg dir-seg-${zone.key}`}
          ref={(el) => {
            segments.current[i] = el;
          }}
        />
      ))}
    </div>
  );
}

export default DirectionalBorder;
