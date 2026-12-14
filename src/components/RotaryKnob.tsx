import { useEffect, useRef, useState } from "react";
import { KnobEncoder, knobTickAngles, snapKnobValue } from "../knob";

interface RotaryKnobProps {
  label: string;
  value: number;
  minimum: number;
  maximum: number;
  step: number;
  rangePerRevolution: number;
  /** When set, the knob pointer sweeps this many degrees from minimum to maximum. */
  sweepDegrees?: number;
  /** Bump to force the knob back to `value`, e.g. after a rejected command. */
  syncToken?: number;
  minimumLabel?: string;
  maximumLabel?: string;
  onChange: (value: number) => void;
  formatValue?: (value: number) => string;
  /** Hide the readout under the knob (value still shown via aria-valuetext). */
  showValue?: boolean;
  className?: string;
}

function shortestAngularDelta(current: number, previous: number): number {
  let delta = current - previous;
  while (delta > Math.PI) delta -= Math.PI * 2;
  while (delta < -Math.PI) delta += Math.PI * 2;
  return delta;
}

function angleFromPointer(event: React.PointerEvent<HTMLDivElement>): number {
  const bounds = event.currentTarget.getBoundingClientRect();
  const centerX = bounds.left + bounds.width / 2;
  const centerY = bounds.top + bounds.height / 2;
  return Math.atan2(event.clientY - centerY, event.clientX - centerX);
}

function radiusFromPointer(event: React.PointerEvent<HTMLDivElement>): number {
  const bounds = event.currentTarget.getBoundingClientRect();
  const centerX = bounds.left + bounds.width / 2;
  const centerY = bounds.top + bounds.height / 2;
  return Math.hypot(event.clientX - centerX, event.clientY - centerY);
}

export function RotaryKnob({
  label,
  value,
  minimum,
  maximum,
  step,
  rangePerRevolution,
  sweepDegrees,
  syncToken,
  minimumLabel,
  maximumLabel,
  onChange,
  formatValue = String,
  showValue = true,
  className = "",
}: RotaryKnobProps) {
  const pointerId = useRef<number | null>(null);
  const lastAngle = useRef<number | null>(null);
  const encoder = useRef<KnobEncoder | null>(null);
  const latestValue = useRef(value);
  const forceSync = useRef(false);
  const [displayValue, setDisplayValue] = useState(value);
  latestValue.current = value;

  if (encoder.current === null) {
    encoder.current = new KnobEncoder(value, step, minimum, maximum, rangePerRevolution);
  }

  useEffect(() => {
    if (pointerId.current === null) {
      encoder.current?.reset(value);
      setDisplayValue(value);
    }
  }, [value]);

  useEffect(() => {
    if (syncToken === undefined) return;
    if (pointerId.current === null) {
      encoder.current?.reset(latestValue.current);
      setDisplayValue(latestValue.current);
    } else {
      // Finish the current gesture, then snap back to the last committed value.
      forceSync.current = true;
    }
  }, [syncToken]);

  function emit(next: number | null) {
    if (next === null) return;
    setDisplayValue(next);
    onChange(next);
  }

  function beginDrag(event: React.PointerEvent<HTMLDivElement>) {
    if (event.button !== 0 || !event.isPrimary) return;
    event.preventDefault();
    pointerId.current = event.pointerId;
    forceSync.current = false;
    encoder.current?.reset(displayValue);
    const radius = radiusFromPointer(event);
    const bounds = event.currentTarget.getBoundingClientRect();
    lastAngle.current = radius > bounds.width * 0.12 ? angleFromPointer(event) : null;
    event.currentTarget.setPointerCapture(event.pointerId);
  }

  function onPointerMove(event: React.PointerEvent<HTMLDivElement>) {
    if (pointerId.current !== event.pointerId) return;
    // If the browser took the gesture back for a page scroll (or capture was
    // otherwise lost), never keep spinning from a stale pointer.
    if (!event.currentTarget.hasPointerCapture(event.pointerId)) {
      pointerId.current = null;
      lastAngle.current = null;
      return;
    }
    event.preventDefault();

    const bounds = event.currentTarget.getBoundingClientRect();
    const radius = radiusFromPointer(event);
    if (radius < bounds.width * 0.12) {
      // Too close to the centre: angle jitters wildly there. Wait until the
      // finger moves out to the rim before using its angle.
      lastAngle.current = null;
      return;
    }

    const angle = angleFromPointer(event);
    if (lastAngle.current === null) {
      lastAngle.current = angle;
      return;
    }

    // Screen angles increase clockwise, so a clockwise turn adds a detent.
    const angleDelta = shortestAngularDelta(angle, lastAngle.current);
    lastAngle.current = angle;
    emit(encoder.current?.advanceAngle(angleDelta) ?? null);
  }

  function endDrag(event: React.PointerEvent<HTMLDivElement>) {
    if (pointerId.current !== event.pointerId) return;
    pointerId.current = null;
    lastAngle.current = null;
    if (event.currentTarget.hasPointerCapture(event.pointerId)) {
      event.currentTarget.releasePointerCapture(event.pointerId);
    }
    if (forceSync.current) {
      forceSync.current = false;
      const settled = latestValue.current;
      encoder.current?.reset(settled);
      setDisplayValue(settled);
      return;
    }
    // Keep the last emitted value on screen until the parent state arrives.
    setDisplayValue(encoder.current?.current ?? displayValue);
  }

  function stepBy(delta: number) {
    const next = snapKnobValue(displayValue + delta, step, minimum, maximum);
    encoder.current?.reset(next);
    if (next !== displayValue) {
      setDisplayValue(next);
      onChange(next);
    }
  }

  function onKeyDown(event: React.KeyboardEvent<HTMLDivElement>) {
    let delta: number | null = null;
    switch (event.key) {
      case "ArrowUp":
      case "ArrowRight":
        delta = step;
        break;
      case "ArrowDown":
      case "ArrowLeft":
        delta = -step;
        break;
      case "PageUp":
        delta = step * 10;
        break;
      case "PageDown":
        delta = -step * 10;
        break;
      case "Home":
        delta = minimum - displayValue;
        break;
      case "End":
        delta = maximum - displayValue;
        break;
      default:
        return;
    }
    event.preventDefault();
    stepBy(delta);
  }

  const formattedValue = formatValue(displayValue);
  const normalized = (displayValue - minimum) / Math.max(maximum - minimum, Number.EPSILON);
  const visualRotation =
    sweepDegrees !== undefined
      ? -sweepDegrees / 2 + normalized * sweepDegrees
      : ((displayValue - minimum) / Math.max(rangePerRevolution, Number.EPSILON)) * 360;

  return (
    <div className={`rotary-control ${className}`}>
      <div
        role="slider"
        aria-label={label}
        aria-valuemin={minimum}
        aria-valuemax={maximum}
        aria-valuenow={displayValue}
        aria-valuetext={formattedValue}
        tabIndex={0}
        className="rotary-knob"
        onPointerDown={beginDrag}
        onPointerMove={onPointerMove}
        onPointerUp={endDrag}
        onPointerCancel={endDrag}
        onLostPointerCapture={(event) => {
          if (pointerId.current === event.pointerId) {
            pointerId.current = null;
            lastAngle.current = null;
          }
        }}
        onKeyDown={onKeyDown}
        onWheel={(event) => {
          event.preventDefault();
          stepBy(event.deltaY < 0 ? step : -step);
        }}
      >
        <span className="knob-pointer" style={{ transform: `rotate(${visualRotation}deg)` }} />
        {knobTickAngles(step, rangePerRevolution, sweepDegrees).map((angle, index) => (
          <span
            className={`knob-tick knob-tick-${index}`}
            style={{ transform: `rotate(${angle}deg) translateY(-58px)` }}
            key={index}
          />
        ))}
        <span className="knob-center" />
      </div>
      <span className="knob-label">{label}</span>
      {showValue && <output className="knob-value">{formattedValue}</output>}
      {(minimumLabel || maximumLabel) && (
        <span className="knob-range" aria-hidden="true">
          <span>{minimumLabel}</span>
          <span>{maximumLabel}</span>
        </span>
      )}
    </div>
  );
}
