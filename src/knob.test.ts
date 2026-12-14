import { describe, expect, it } from "vitest";
import { KnobAccumulator, KnobEncoder, knobTickAngles, snapKnobValue } from "./knob";
import { FM_MAX_HZ, FM_MIN_HZ, FM_STEP_HZ } from "./radio";

describe("snapKnobValue", () => {
  it("snaps to absolute steps and clamps to the range", () => {
    expect(snapKnobValue(98_540_000, FM_STEP_HZ, FM_MIN_HZ, FM_MAX_HZ)).toBe(98_500_000);
    expect(snapKnobValue(98_560_000, FM_STEP_HZ, FM_MIN_HZ, FM_MAX_HZ)).toBe(98_600_000);
    expect(snapKnobValue(FM_MIN_HZ - 500_000, FM_STEP_HZ, FM_MIN_HZ, FM_MAX_HZ)).toBe(FM_MIN_HZ);
    expect(snapKnobValue(FM_MAX_HZ + 500_000, FM_STEP_HZ, FM_MIN_HZ, FM_MAX_HZ)).toBe(FM_MAX_HZ);
  });
});

describe("knobTickAngles", () => {
  it("spaces tuner ticks uniformly around the full circle, one per 36 degree detent", () => {
    const ticks = knobTickAngles(FM_STEP_HZ, 1_000_000);
    expect(ticks).toHaveLength(10);
    expect(ticks[0]).toBe(0);
    for (let index = 1; index < ticks.length; index += 1) {
      expect(ticks[index] - ticks[index - 1]).toBeCloseTo(36, 9);
    }
  });

  it("keeps the 11-tick layout for sweep knobs", () => {
    expect(knobTickAngles(0.01, 1, 270)).toEqual([
      -135, -108, -81, -54, -27, 0, 27, 54, 81, 108, 135,
    ]);
  });
});

describe("KnobAccumulator", () => {
  it("accumulates small tuning movements until a whole 100 kHz step is crossed", () => {
    const knob = new KnobAccumulator(98_500_000, FM_STEP_HZ, FM_MIN_HZ, FM_MAX_HZ);

    // Tenth-of-a-step movements must not be discarded event by event.
    for (let index = 0; index < 4; index += 1) {
      expect(knob.advance(10_000)).toBeNull();
    }
    expect(knob.advance(10_000)).toBe(98_600_000);
    expect(knob.value).toBe(98_600_000);
  });

  it("preserves the remainder in both directions", () => {
    const up = new KnobAccumulator(98_500_000, FM_STEP_HZ, FM_MIN_HZ, FM_MAX_HZ);
    expect(up.advance(40_000)).toBeNull();
    expect(up.advance(10_000)).toBe(98_600_000);

    const down = new KnobAccumulator(98_600_000, FM_STEP_HZ, FM_MIN_HZ, FM_MAX_HZ);
    expect(down.advance(-40_000)).toBeNull();
    expect(down.advance(-20_000)).toBe(98_500_000);
  });

  it("emits only when the snapped value changes", () => {
    const knob = new KnobAccumulator(98_500_000, FM_STEP_HZ, FM_MIN_HZ, FM_MAX_HZ);
    expect(knob.advance(100_000)).toBe(98_600_000);
    expect(knob.advance(1_000)).toBeNull();
    expect(knob.advance(-1_000)).toBeNull();
  });

  it("clamps volume to real 0% and 100% endpoints", () => {
    const volume = new KnobAccumulator(0.2, 0.01, 0, 1);
    expect(volume.advance(-10)).toBe(0);
    expect(volume.advance(-1)).toBeNull();
    expect(volume.advance(10)).toBe(1);
    expect(volume.advance(1)).toBeNull();
    expect(volume.advance(-0.5)).toBe(0.5);
  });
});

describe("KnobEncoder", () => {
  it("crosses exactly one 100 kHz tuning step per 36 degrees", () => {
    const knob = new KnobEncoder(98_500_000, FM_STEP_HZ, FM_MIN_HZ, FM_MAX_HZ, 1_000_000);
    expect(knob.degreesPerStep).toBeCloseTo(36, 6);

    expect(knob.advanceAngle((Math.PI / 180) * 17)).toBeNull();
    expect(knob.advanceAngle((Math.PI / 180) * 19)).toBe(98_600_000);
    expect(knob.current).toBe(98_600_000);
  });

  it("turns down in 100 kHz steps counter-clockwise", () => {
    const knob = new KnobEncoder(98_500_000, FM_STEP_HZ, FM_MIN_HZ, FM_MAX_HZ, 1_000_000);
    expect(knob.advanceAngle((-Math.PI / 180) * 36)).toBe(98_400_000);
    expect(knob.advanceAngle((-Math.PI / 180) * 72)).toBe(98_200_000);
  });

  it("accumulates rotation across pointer events without rounding loss", () => {
    const knob = new KnobEncoder(98_500_000, FM_STEP_HZ, FM_MIN_HZ, FM_MAX_HZ, 1_000_000);
    expect(knob.advanceAngle((Math.PI / 180) * 20)).toBeNull();
    // A 20 degree turn through the seam still only finishes the first detent.
    expect(knob.advanceAngle((Math.PI / 180) * 20)).toBe(98_600_000);
  });

  it("uses the same detent model for the 1% volume steps", () => {
    const volume = new KnobEncoder(0.5, 0.01, 0, 1, 1);
    expect(volume.degreesPerStep).toBeCloseTo(3.6, 6);
    expect(volume.advanceAngle((Math.PI / 180) * 3.6)).toBe(0.51);
    expect(volume.advanceAngle((Math.PI / 180) * -3.6)).toBe(0.5);
  });

  it("stops cleanly at the frequency range endpoints", () => {
    const top = new KnobEncoder(FM_MAX_HZ, FM_STEP_HZ, FM_MIN_HZ, FM_MAX_HZ, 1_000_000);
    expect(top.advanceAngle((Math.PI / 180) * 36)).toBeNull();
    expect(top.current).toBe(FM_MAX_HZ);
    expect(top.advanceAngle((Math.PI / 180) * -36)).toBe(FM_MAX_HZ - FM_STEP_HZ);

    const bottom = new KnobEncoder(FM_MIN_HZ, FM_STEP_HZ, FM_MIN_HZ, FM_MAX_HZ, 1_000_000);
    expect(bottom.advanceAngle((Math.PI / 180) * -36)).toBeNull();
    expect(bottom.current).toBe(FM_MIN_HZ);
    expect(bottom.advanceAngle((Math.PI / 180) * 36)).toBe(FM_MIN_HZ + FM_STEP_HZ);
  });
});
