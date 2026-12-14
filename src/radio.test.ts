import { describe, expect, it } from "vitest";
import {
  FM_MAX_HZ,
  FM_MIN_HZ,
  formatFrequency,
  frequencyHzToMhz,
  isFmFrequency,
  mhzToFrequencyHz,
  snapFmFrequency,
  validateOptionalHttpUrl,
} from "./radio";

describe("FM frequency validation and formatting", () => {
  it("clamps to FM band and snaps to absolute 100 kHz steps", () => {
    expect(snapFmFrequency(0)).toBe(FM_MIN_HZ);
    expect(snapFmFrequency(FM_MAX_HZ + 1)).toBe(FM_MAX_HZ);
    expect(snapFmFrequency(98_549_999)).toBe(98_500_000);
    expect(snapFmFrequency(98_550_000)).toBe(98_600_000);
    expect(snapFmFrequency(88_000_000)).toBe(88_000_000);
    expect(snapFmFrequency(88_100_000)).toBe(88_100_000);
  });

  it("converts user MHz input only for valid FM frequencies", () => {
    expect(mhzToFrequencyHz("98.5")).toBe(98_500_000);
    expect(mhzToFrequencyHz("88.1")).toBe(88_100_000);
    expect(mhzToFrequencyHz("108")).toBe(108_000_000);
    expect(mhzToFrequencyHz("87.5")).toBe(87_500_000);
    expect(mhzToFrequencyHz("108.01")).toBeNull();
    expect(mhzToFrequencyHz("87.4")).toBeNull();
    expect(mhzToFrequencyHz("not-a-number")).toBeNull();
    expect(mhzToFrequencyHz("")).toBeNull();
  });

  it("formats display and station frequency", () => {
    expect(frequencyHzToMhz(98_500_000)).toBe("98.50");
    expect(formatFrequency(88_100_000)).toBe("88.10 MHz FM");
  });

  it("checks integer FM bounds", () => {
    expect(isFmFrequency(FM_MIN_HZ)).toBe(true);
    expect(isFmFrequency(FM_MAX_HZ)).toBe(true);
    expect(isFmFrequency(98_500_000.5)).toBe(false);
    expect(isFmFrequency(108_000_001)).toBe(false);
  });
});

describe("station links", () => {
  it("allows blank links and http(s) URLs only", () => {
    expect(validateOptionalHttpUrl("", "Logo")).toBeNull();
    expect(validateOptionalHttpUrl("https://example.com/a.png", "Logo")).toBeNull();
    expect(validateOptionalHttpUrl("http://example.com", "Logo")).toBeNull();
    expect(validateOptionalHttpUrl("javascript:alert(1)", "Logo")).toMatch(/http/);
    expect(validateOptionalHttpUrl("not a url", "Logo")).toMatch(/valid URL/);
  });
});
