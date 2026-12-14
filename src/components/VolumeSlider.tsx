import { useEffect, useRef, useState } from "react";

interface VolumeSliderProps {
  /** Playback volume fraction 0..1 (device media volume when available). */
  value: number;
  onChange: (fraction: number) => void;
}

function clampPercent(fraction: number): number {
  if (!Number.isFinite(fraction)) return 0;
  return Math.min(100, Math.max(0, Math.round(fraction * 100)));
}

export function VolumeSlider({ value, onChange }: VolumeSliderProps) {
  const [displayPercent, setDisplayPercent] = useState(() => clampPercent(value));
  const scrubbing = useRef(false);

  // Follow the underlying volume (including hardware rocker changes) whenever
  // the user is not actively dragging the slider.
  useEffect(() => {
    if (!scrubbing.current) {
      setDisplayPercent(clampPercent(value));
    }
  }, [value]);

  function handleChange(nextPercent: number) {
    const clamped = Math.min(100, Math.max(0, nextPercent));
    setDisplayPercent(clamped);
    onChange(clamped / 100);
  }

  function endScrub() {
    scrubbing.current = false;
    setDisplayPercent(clampPercent(value));
  }

  return (
    <div className="volume-control">
      <span className="panel-screw panel-screw-bottom-left" aria-hidden="true" />
      <span className="panel-screw panel-screw-bottom-right" aria-hidden="true" />
      <div className="volume-slider-wrap">
        <input
          type="range"
          className="volume-slider"
          aria-label="Volume"
          aria-valuetext={`${displayPercent}%`}
          min={0}
          max={100}
          step={1}
          value={displayPercent}
          style={{ "--fill": displayPercent } as React.CSSProperties}
          onChange={(event) => handleChange(Number(event.target.value))}
          onPointerDown={() => {
            scrubbing.current = true;
          }}
          onPointerUp={endScrub}
          onPointerCancel={endScrub}
          onBlur={endScrub}
        />
        <div className="volume-ramp" aria-hidden="true">
          <svg viewBox="0 0 100 24" preserveAspectRatio="none">
            <polygon className="volume-ramp-dim" points="0,24 100,2 100,24" />
            <polygon
              className="volume-ramp-fill"
              points={`0,24 ${displayPercent},${24 - 22 * (displayPercent / 100)} ${displayPercent},24`}
            />
          </svg>
        </div>
      </div>
      <span className="knob-label">Volume</span>
      <output className="knob-value">{displayPercent}%</output>
    </div>
  );
}
