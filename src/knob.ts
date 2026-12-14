import { clamp } from "./radio";

export function snapKnobValue(value: number, step: number, minimum: number, maximum: number): number {
  if (!Number.isFinite(value)) return minimum;
  const snapped = Math.round(value / step) * step;
  return clamp(Number(snapped.toFixed(10)), minimum, maximum);
}

/**
 * Tick angles (degrees clockwise from top) for a knob face.
 *
 * Endless knobs (no sweep) get one tick per detent, evenly spaced around the
 * full 360°: the tuner steps 0.1 MHz per 36° detent, so it shows 10 uniform
 * ticks and the pointer lands on a tick at every detent. Sweep knobs keep the
 * classic 11 ticks across their sweep arc.
 */
export function knobTickAngles(step: number, rangePerRevolution: number, sweepDegrees?: number): number[] {
  if (sweepDegrees !== undefined) {
    const spacing = sweepDegrees / 10;
    return Array.from({ length: 11 }, (_, index) => -sweepDegrees / 2 + index * spacing);
  }
  const stepsPerRevolution = Math.abs(rangePerRevolution) / Math.max(Math.abs(step), Number.EPSILON);
  const tickCount = Math.max(1, Math.round(stepsPerRevolution));
  return Array.from({ length: tickCount }, (_, index) => (index * 360) / tickCount);
}

/**
 * Keeps the unsnapped knob position so small pointer movements accumulate
 * instead of being rounded away on every event.
 */
export class KnobAccumulator {
  private continuousValue: number;
  private displayedValue: number;
  private readonly step: number;
  private readonly minimum: number;
  private readonly maximum: number;

  constructor(value: number, step: number, minimum: number, maximum: number) {
    this.step = Math.max(step, Number.EPSILON);
    this.minimum = minimum;
    this.maximum = maximum;
    this.continuousValue = snapKnobValue(value, this.step, minimum, maximum);
    this.displayedValue = this.continuousValue;
  }

  get value(): number {
    return this.displayedValue;
  }

  reset(value: number): number {
    this.continuousValue = snapKnobValue(value, this.step, this.minimum, this.maximum);
    this.displayedValue = this.continuousValue;
    return this.displayedValue;
  }

  /** Returns the new snapped value, or null when sub-step motion has not crossed a step. */
  advance(deltaValue: number): number | null {
    if (!Number.isFinite(deltaValue)) return null;
    this.continuousValue = clamp(this.continuousValue + deltaValue, this.minimum, this.maximum);
    const next = snapKnobValue(this.continuousValue, this.step, this.minimum, this.maximum);
    if (next === this.displayedValue) return null;
    this.displayedValue = next;
    return next;
  }
}

/**
 * A true detent encoder: clockwise angle adds exactly one step each time the
 * accumulated rotation crosses the step arc, with no half-step rounding and no
 * dead zones between pointer events.
 */
export class KnobEncoder {
  private value: number;
  private remainder = 0;
  private readonly step: number;
  private readonly minimum: number;
  private readonly maximum: number;
  private readonly stepAngle: number;

  constructor(
    value: number,
    step: number,
    minimum: number,
    maximum: number,
    rangePerRevolution: number,
  ) {
    this.step = Math.max(step, Number.EPSILON);
    this.minimum = minimum;
    this.maximum = maximum;
    this.stepAngle =
      (Math.PI * 2 * this.step) / Math.max(Math.abs(rangePerRevolution), Number.EPSILON);
    this.value = snapKnobValue(value, this.step, minimum, maximum);
  }

  get current(): number {
    return this.value;
  }

  get degreesPerStep(): number {
    return (this.stepAngle * 180) / Math.PI;
  }

  reset(value: number) {
    this.value = snapKnobValue(value, this.step, this.minimum, this.maximum);
    this.remainder = 0;
  }

  /**
   * Adds pointer rotation in radians. Positive is clockwise.
   * Returns the new value when a detent is crossed, otherwise null.
   */
  advanceAngle(angleDelta: number): number | null {
    if (!Number.isFinite(angleDelta)) return null;
    this.remainder += angleDelta;

    let steps = 0;
    while (this.remainder >= this.stepAngle) {
      this.remainder -= this.stepAngle;
      steps += 1;
    }
    while (this.remainder <= -this.stepAngle) {
      this.remainder += this.stepAngle;
      steps -= 1;
    }

    if (steps === 0) return null;
    const next = snapKnobValue(this.value + steps * this.step, this.step, this.minimum, this.maximum);
    if (next === this.value) return null;
    this.value = next;
    return next;
  }
}
