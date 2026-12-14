export const FM_MIN_HZ = 87_500_000;
export const FM_MAX_HZ = 108_000_000;
export const FM_STEP_HZ = 100_000;
export const DEFAULT_FREQUENCY_HZ = 98_500_000;

export interface StationLocation {
  city: string;
  state: string;
  country: string;
}

export interface Station {
  id: string;
  name: string;
  frequencyHz: number;
  notes: string;
  genre: string;
  callSign: string;
  rdsName: string;
  location: StationLocation;
  logoUrl: string;
  websiteUrl: string;
  streamUrl: string;
  favorite: boolean;
}

export type ServerProtocol = "spyserver" | "rtl_tcp";

export interface TunerProfile {
  id: string;
  name: string;
  host: string;
  port: number;
  protocol: ServerProtocol;
  currentFrequencyHz: number;
  volume: number;
  rtlAgc: boolean;
  tunerAgc: boolean;
  activeStationId: string | null;
  stations: Station[];
}

export interface AppState {
  schemaVersion: number;
  activeTunerId: string;
  tuners: TunerProfile[];
}

export type ConnectionState = "disconnected" | "connecting" | "connected" | "error";

export interface ConnectionStatus {
  state: ConnectionState;
  message: string | null;
  tunerId: string | null;
  server: string | null;
  tunerType: number | null;
  tunerGainCount: number | null;
  iqSampleRateHz: number | null;
}

export type SeekDirection = "next" | "prev";

export interface SeekStatus {
  scanning: boolean;
  tunerId: string | null;
  direction: SeekDirection | null;
  frequencyHz: number | null;
  foundFrequencyHz: number | null;
}

export interface RadioSignalStatus {
  stereo: boolean;
  stereoBlend: number;
  signalStrength: number;
  samplesSinceTune: number;
  iqMagRms: number;
  mpxRms: number;
  rdsAvailable: boolean;
  rdsPi: string;
  rdsPs: string;
  rdsRadioText: string;
  rdsPty: number | null;
  rdsPtyName: string;
}

export const emptyRadioStatus: RadioSignalStatus = {
  stereo: false,
  stereoBlend: 0,
  signalStrength: 0,
  samplesSinceTune: 0,
  iqMagRms: 0,
  mpxRms: 0,
  rdsAvailable: false,
  rdsPi: "",
  rdsPs: "",
  rdsRadioText: "",
  rdsPty: null,
  rdsPtyName: "",
};

export const disconnectedStatus: ConnectionStatus = {
  state: "disconnected",
  message: null,
  tunerId: null,
  server: null,
  tunerType: null,
  tunerGainCount: null,
  iqSampleRateHz: null,
};

export const emptyAppState: AppState = {
  schemaVersion: 1,
  activeTunerId: "tuner-1",
  tuners: [
    {
      id: "tuner-1",
      name: "Living room RTL-SDR",
      host: "192.168.0.101",
      port: 5555,
      protocol: "spyserver",
      currentFrequencyHz: DEFAULT_FREQUENCY_HZ,
      volume: 0.65,
      rtlAgc: true,
      tunerAgc: true,
      activeStationId: null,
      stations: [],
    },
  ],
};

export function clamp(value: number, minimum: number, maximum: number): number {
  return Math.min(maximum, Math.max(minimum, value));
}

export function snapFmFrequency(frequencyHz: number): number {
  if (!Number.isFinite(frequencyHz)) return DEFAULT_FREQUENCY_HZ;
  const clamped = clamp(Math.round(frequencyHz), FM_MIN_HZ, FM_MAX_HZ);
  const snapped = Math.round(clamped / FM_STEP_HZ) * FM_STEP_HZ;
  return clamp(snapped, FM_MIN_HZ, FM_MAX_HZ);
}

export function isFmFrequency(frequencyHz: number): boolean {
  return Number.isInteger(frequencyHz) && frequencyHz >= FM_MIN_HZ && frequencyHz <= FM_MAX_HZ;
}

export function mhzToFrequencyHz(mhz: string | number): number | null {
  if (typeof mhz === "string" && mhz.trim() === "") return null;
  const numeric = typeof mhz === "number" ? mhz : Number(mhz.trim());
  if (!Number.isFinite(numeric)) return null;
  const frequencyHz = Math.round(numeric * 1_000_000);
  if (!isFmFrequency(frequencyHz)) return null;
  return snapFmFrequency(frequencyHz);
}

export function frequencyHzToMhz(frequencyHz: number): string {
  return (frequencyHz / 1_000_000).toFixed(2);
}

export function formatFrequency(frequencyHz: number): string {
  return `${frequencyHzToMhz(frequencyHz)} MHz FM`;
}

export function validateOptionalHttpUrl(value: string, fieldName: string): string | null {
  if (value.trim() === "") return null;
  try {
    const url = new URL(value.trim());
    if (url.protocol !== "http:" && url.protocol !== "https:") {
      return `${fieldName} must be an http:// or https:// URL`;
    }
    return null;
  } catch {
    return `${fieldName} is not a valid URL`;
  }
}

export function makeEmptyStation(frequencyHz = DEFAULT_FREQUENCY_HZ): Station {
  return {
    id: "",
    name: "",
    frequencyHz: snapFmFrequency(frequencyHz),
    notes: "",
    genre: "",
    callSign: "",
    rdsName: "",
    location: { city: "", state: "", country: "" },
    logoUrl: "",
    websiteUrl: "",
    streamUrl: "",
    favorite: false,
  };
}
