# GlobeTune

<p align="center">
  <img src="src-tauri/icons/icon.png" alt="GlobeTune icon" width="128">
</p>

**GlobeTune** is an Android + iOS **FM-only radio** app for a **SpyServer** (default) or **`rtl_tcp`** SDR server.

The app is built with:

- **Rust** for the SDR server protocols, FM/stereo DSP, audio output, validation, and persistence
- **TypeScript + React** for an accessible radio-style interface
- **Vite**
- **Tauri v2** for Android and iOS
- **CPAL** for mobile/desktop audio output
- **RTRB** bounded real-time audio buffering

The original project is licensed under **MIT**. Check licenses of any third-party services, artwork, station logos, or DSP components added later.

## Screenshots

<p align="center">
  <img src="assets/screenshot.jpg" alt="GlobeTune on air at 101.30 MHz with live RDS" width="300">
</p>

---

## Radio features

- FM broadcast tuning: **87.5–108.0 MHz**
- **100 kHz** tuning and station spacing
- **One knob revolution = 1 MHz**, snapped to 100 kHz
- **Seek Prev/Next** buttons scan in the chosen direction (100 kHz steps, wrapping at the band edges) and latch onto the first strong station peak — measured by IQ magnitude + FM quieting against the scan's own noise floor — then tune to its exact centre. Stop button, manual tuning, tuner switch, or power-off cancels a scan; a live signal-strength meter sits next to the STEREO chip
- Large tuned-frequency display
- Circular **Tune** knob with 10 uniform full-circle ticks (one per 36° detent)
- **Volume** slider (0–100%) on the left with a triangular wedge ramp; on Android it drives the device media volume — the same volume the hardware rockers control — follows rocker changes, and connecting adopts the phone's current level instead of forcing a stored one
- **Stereo FM with mono fallback**
- **Live RDS** decoding: PI, PS station name, RadioText, and program type (PTY)
- Red **STEREO** / yellow **MONO** indicator
- Scrolling RDS marquee that holds short text still
- **50 µs FM de-emphasis**
- **RTL AGC** checkbox
- **Tuner AGC** checkbox
- Both AGC checkboxes default to checked
- Conservative mid-range manual tuner gain when **Tuner AGC** is off
- Per-tuner server protocol: **SpyServer** (default port `5555`) or **rtl_tcp** (default port `1234`), plus server IP/hostname + port
- Multiple named **tuner profiles**
- Per-tuner saved state:
  - Current FM frequency
  - Volume
  - RTL AGC
  - Tuner AGC
  - Connection host + port
  - Tuner name
  - Active station
  - Saved stations
- Saved station details:
  - Required station name + FM frequency
  - Notes
  - Genre / category
  - Call sign
  - RDS name
  - City
  - State
  - Country
  - Station logo image URL
  - Website URL
  - Streaming URL
  - Favorite flag
- Saved-station search, favorites, editing, deletion, and one-touch tuning
- **Save current FM**
- **Add station**
- Selecting a station sends `SET_FREQUENCY`
- Keyboard, pointer, and touch controls
- Versioned local persistence
- Explicit **Connect / Disconnect**; no auto-connect or auto-reconnect

### FM DSP

```text
SpyServer / rtl_tcp u8 IQ
    → complex float
    → FM quadrature discriminator
    → FM multiplex
        ├─ L+R, low-pass 15 kHz
        ├─ 19 kHz pilot recovery
        ├─ 38 kHz L-R recovery, low-pass 15 kHz
        └─ 57 kHz RDS
            → pilot-locked mix → 3 kHz low-pass I/Q
            → 10 kHz decimation → 9.5 kHz resampling
            → 8-sample biphase correlation → differential decode
            → 26-bit block sync + single-bit correction
    → stereo reconstruction
    → stereo + mono fallback
    → independent left/right 50 µs de-emphasis
    → resampling
    → volume
    → stereo audio output
```

A stereo stream requires a sufficiently strong/recoverable **19 kHz pilot**. Without it, output falls back toward mono. Single-channel output devices receive downmixed audio.

### SpyServer protocol (default)

GlobeTune speaks the Airspy SpyServer protocol (protocol version 2.0.1700) over a raw TCP connection — like `rtl_tcp`, this is a binary protocol, not HTTP. All integers are little-endian. Client commands are `u32 commandType, u32 bodySize` + body; server messages are a 20-byte header (`protocolID, messageType, streamType, sequenceNumber, bodySize`) + body. The `messageType` low 16 bits select the payload; the high 16 bits of IQ messages carry the server-side digital gain in dB.

On connecting, GlobeTune sends `HELLO` (protocol version + the name `GlobeTune`), waits for the server's `DEVICE_INFO` message (device type `3` = RTL-SDR, maximum sample rate, decimation range, gain range), then sends `SET_SETTING` commands to select:

```text
IQ_FORMAT (100)        UINT8 (1)
IQ_DECIMATION (102)    chosen from DEVICE_INFO (see below)
IQ_FREQUENCY (101)     center frequency in Hz — retuning sends this again
STREAMING_MODE (0)     IQ-only (1)
GAIN (2)               tuner AGC mapping (see below)
IQ_DIGITAL_GAIN (103)  0 dB (compensation clips strong carriers into uint8 — measured pilot/RDS SNR collapse; server decimation preserves carrier amplitude)
STREAMING_ENABLED (1)  1
```

The IQ sample rate is `MaximumSampleRate / 2^decimation`, preferring an exact **250 kHz**, otherwise the smallest rate ≥ 250 kHz (a default 2.4 MHz RTL-SDR therefore streams at **300 kHz**), otherwise the largest available. GlobeTune feeds the FM pipeline at the negotiated rate; the UI shows it while connected. IQ arrives as `UINT8_IQ` messages; if a server forces the int16 format, samples are handled the same way. The digital gain the server reports in each IQ message header is divided back out while converting samples to float, matching the rtl_tcp amplitude range at full precision.

SpyServer has no RTL/tuner AGC toggles — only a gain index — so the profile checkboxes map as follows (the RTL AGC checkbox is kept for rtl_tcp tuners and is a no-op for SpyServer):

```text
Tuner AGC checked      → GAIN = MaximumGainIndex (maximum gain)
Tuner AGC unchecked    → GAIN = MaximumGainIndex / 2 (conservative midpoint)
```

Verified caveat (RTL-SDR Blog V4 + current SpyServer build): the server reports `GainStageCount` 0 and **ignores client `GAIN` settings** — its `CLIENT_SYNC` messages kept reporting the server-side `initial_gain` config value (default 5, which makes FM nearly silent). `tools/install-spyserver.sh` therefore writes `initial_gain = 29`; on an already-installed server, append that line to `/opt/spyserver/spyserver.config` and restart the service. The app still sends the mapped gain value, which other SpyServer devices/backends do honor.

### `rtl-tcp` protocol

GlobeTune reads the canonical 12-byte `RTL0` server header:

```text
4 bytes   magic "RTL0"
4 bytes   tuner type, unsigned big-endian u32
4 bytes   tuner gain count, unsigned big-endian u32
```

It then reads unsigned 8-bit interleaved I/Q samples. Commands are packed **5-byte** packets:

```text
1 byte    command ID
4 bytes   unsigned big-endian u32 argument
```

Used commands:

```text
0x01 SET_FREQUENCY       center frequency in Hz
0x02 SET_SAMPLE_RATE     250,000 Hz
0x03 SET_GAIN_MODE       0 = tuner AGC, 1 = manual
0x04 SET_GAIN            tenths of dB, fallback only
0x08 SET_AGC_MODE        RTL AGC 0/1
0x0d SET_GAIN_BY_INDEX   conservative midpoint gain when Tuner AGC is off
```

```text
RTL AGC checked      → SET_AGC_MODE 1
RTL AGC unchecked    → SET_AGC_MODE 0

Tuner AGC checked    → SET_GAIN_MODE 0
Tuner AGC unchecked  → SET_GAIN_MODE 1
```

A 250 kHz sample rate is sent when connecting. Output audio is resampled to the device output rate; 48 kHz is the intended output target where available.

### Persistence

Settings are stored locally in **app data**, not cloud storage. The current JSON file is `globetune-radio.json`, with `schemaVersion`. The app restores saved profiles/stations and current per-tuner settings on launch. Connection status itself is not restored as “connected”; use **Connect**.

### Scope not in MVP

- No non-FM modes
- No automatic internet-station or RDS logo lookup
- No internet streaming playback
- Website and streaming URLs are saved metadata, not automatically opened
- RDS displays PI/PS/RadioText/PTY; traffic/clock-time groups, alternative frequencies, and RDS auto-tuning are not implemented
- No per-station stereo preference
- No automatic reconnect
- No station logo upload; user-provided image URLs are supported
- Region-specific FM bands, Japanese FM, OIRT, 50 kHz spacing, 75 µs de-emphasis, scanning, squelch, and a tuner-gain knob are future work

---

## Development

### Prerequisites

- Node.js 24+ (or a recent LTS)
- npm
- Stable Rust
- Tauri v2 system prerequisites: https://tauri.app/start/prerequisites/
- WebView2 on Windows, WebKitGTK on Linux, or the platform web view on mobile

**Android**

- Android Studio / Android SDK
- Android NDK
- JDK 17
- Minimum device/emulator API: **Android 8.0 (API 26)**, required by CPAL AAudio
- Rust Android targets
- Required Rust Android targets include `aarch64-linux-android`, `armv7-linux-androideabi`, `i686-linux-android`, and `x86_64-linux-android`

```sh
rustup target add aarch64-linux-android armv7-linux-androideabi i686-linux-android x86_64-linux-android
```

**iOS (macOS only)**

- macOS + Xcode + Xcode command-line tools
- CocoaPods where required
- Rust Apple targets

```sh
rustup target add aarch64-apple-ios aarch64-apple-ios-sim x86_64-apple-ios aarch64-apple-darwin
```

### Run / test

```sh
npm install
npm test
npm run build

npm run tauri dev
npm run tauri build -- --no-bundle
```

Rust checks:

```sh
cd src-tauri
cargo test
cargo check
```

### Android

GlobeTune requires **Android 8.0 (API 26)** or newer because CPAL uses AAudio. The minimum is declared in `src-tauri/tauri.conf.json` under `bundle.android.minSdkVersion`; keep it aligned with the generated Gradle `minSdk` if you regenerate the Android project.

```sh
npm run tauri android init
npm run tauri android dev
npm run tauri android build
```

Release output (unsigned):

- APK: `src-tauri/gen/android/app/build/outputs/apk/universal/release/app-universal-release-unsigned.apk`
- AAB: `src-tauri/gen/android/app/build/outputs/bundle/universalRelease/app-universal-release.aab`

Use `npm run tauri android build -- --target aarch64` to build only ARM64, which covers most modern phones. Sign the release APK/AAB with your own keystore before installing or publishing; `npm run tauri android dev` builds a debug APK signed with the local debug key.

If the Gradle wrapper cannot download its distribution (for example, an intermittent network), download the matching `gradle-<version>-bin.zip` manually, place it in the wrapper cache under `%USERPROFILE%\.gradle\wrapper\dists\gradle-<version>-bin\<hash>\`, and retry.

### iOS (on macOS)

```sh
npm run tauri ios init
npm run tauri ios dev
npm run tauri ios build
```

### Mobile permissions

**Android** requests `android.permission.INTERNET`. Starting with Android 17 (API 37), apps that target SDK 37 must also hold `android.permission.ACCESS_LOCAL_NETWORK` to reach a SpyServer/rtl_tcp server on the LAN; the generated `MainActivity` requests it at startup. If you regenerate the Android project with `tauri android init`, re-apply the permission entry in `src-tauri/gen/android/app/src/main/AndroidManifest.xml` and the request in `MainActivity.kt`. No microphone permission is needed. Android local-network access still depends on device/firewall policy. The volume slider controls Android's media volume through a small JNI bridge (`src-tauri/src/android_volume.rs`): `MainActivity.kt` hands the application `Context` to Rust via `initNativeContext` at startup — re-apply that call too if you regenerate the Android project. While connected, a media foreground service (`GlobeTuneService.kt`, declared in the manifest with `mediaPlayback` type plus `FOREGROUND_SERVICE`/`POST_NOTIFICATIONS`/`WAKE_LOCK` permissions, and `MainActivity`'s `nativeSeek`/`nativeToggle`/`nativeDisconnect`/`nativeAudioFocusChanged` callbacks) keeps playback alive with the screen off and publishes a MediaSession for notification‑shade, lock‑screen, and OEM island controls (Prev/Next seek, pause/resume, stop); audio‑focus loss (e.g. a phone call) duck‑pauses and resumes on regain. These service/manifest/MainActivity pieces are likewise hand‑maintained patches to re‑apply on regeneration. If an OEM battery saver (e.g. OnePlus) still kills the app in the background, use the in‑app **Battery & background settings** button to exempt it.

**iOS** needs `NSLocalNetworkUsageDescription`, especially for servers such as `192.168.0.101`. Audio output uses `AVAudioSession` playback; no microphone permission is needed. iOS packaging is prepared but has not been verified on macOS/Xcode.

---

## Test SpyServer (recommended)

Official SpyServer builds for the Raspberry Pi (arm64/arm32, with `device_type = RTL-SDR`) can be installed with the helper script in this repo. On the Pi:

```sh
sudo bash tools/install-spyserver.sh
```

The script downloads the official Airspy SpyServer for the Pi's architecture, writes `/opt/spyserver/spyserver.config` (`bind_host 0.0.0.0`, port `5555`, up to 5 clients, control allowed, RTL-SDR device, not listed in the public Airspy directory), installs a `spyserver` systemd service running as a dedicated `plugdev` user, blacklists the kernel DVB driver for the dongle, and stops/disables any `rtl_tcp` service (the dongle serves one server at a time). It deliberately does **not** uninstall the `rtl_tcp` package yet.

Verify SpyServer from any machine on the LAN before touching GlobeTune:

```sh
python3 tools/probe_spyserver.py --host 192.168.0.101 --port 5555
```

The probe prints the `DEVICE_INFO` fields, the IQ rate GlobeTune would negotiate, and sample statistics for live IQ messages (mean near 128 = healthy). Then in GlobeTune: add a tuner named **Living room RTL-SDR**, set protocol **SpyServer**, host `192.168.0.101`, port `5555`, press **Connect**, and tune a known FM station.

Only after SpyServer is verified working, remove the old server:

```sh
sudo bash tools/uninstall-rtl-tcp.sh
```

This purges the `rtl-sdr` package (the `rtl_tcp` binary) while keeping the `librtlsdr` runtime library if the SpyServer binary links against it. GlobeTune's built-in `rtl_tcp` client protocol remains available for other/legacy servers.

### Test `rtl-tcp` server (alternative)

Run a canonical `rtl_tcp` server on a machine on the same network, for example at **`192.168.0.101:1234`**.

```sh
rtl_tcp -a 0.0.0.0 -p 1234 -s 250000
```

Then:

1. Ensure no other client/server is using the tuner; canonical `rtl_tcp` serves one client at a time.
2. Confirm the server can access its RTL-SDR tuner.
3. Confirm server firewalls allow TCP `5555` (SpyServer) or `1234` (rtl_tcp).
4. Confirm your phone/computer can reach `192.168.0.101` on the same LAN.
5. Add a tuner named **Living room RTL-SDR**.
6. Set protocol, host `192.168.0.101`, and the matching port (`5555` or `1234`).
7. Select both AGC checkboxes according to reception needs (on SpyServer, Tuner AGC selects max/midpoint gain and RTL AGC is a no-op).
8. Press **Connect**.
9. Tune an FM station known to be active in your area.
10. Adjust Volume.
11. Save the station with a name + frequency + optional rich details.
12. Disconnect and reconnect; verify station/profile persistence and reapplied settings.

### Synthetic RDS verification (no station required)

Many FM stations do not transmit RDS, and the hardware `rtl_tcp` server serves one client at a time. To verify the complete stereo + RDS chain, generate a 20-second capture and serve it as a synthetic server:

```sh
cd src-tauri
cargo test generate_synthetic_rds_iq_capture -- --ignored --nocapture
# writes synthetic-rds-250k.iq (10 MB) in the current directory

cd ..
python tools/synthetic_rtl_tcp.py src-tauri/synthetic-rds-250k.iq --port 12345
# …or serve the same capture as SpyServer and use a SpyServer-protocol tuner:
python tools/synthetic_spyserver.py src-tauri/synthetic-rds-250k.iq --port 12345
```

The generator asserts that the Rust pipeline recovers PI `1234`, PS `RDS TEST`, PTY 10 (Pop Music), and stereo before writing the file. On a USB-connected Android device:

```sh
adb reverse tcp:12345 tcp:12345
```

Point a tuner at host `127.0.0.1`, port `12345`, and press **Connect**. The LCD should show red **STEREO**, `RDS TEST`, `PI 1234`, and `POP MUSIC`. The capture carries a continuous 440 Hz left / 880 Hz right tone, so keep the volume low. Restore the real server host and remove the tunnel when finished:

```sh
adb reverse --remove tcp:12345
```

### Troubleshooting: connected but no IQ samples arrived

GlobeTune waits for the first IQ chunk after connecting and fails the connection if none arrives within 5 seconds (`Connected to <server>, but no IQ samples arrived; the SpyServer/rtl-tcp stream ended or read failed…`). For SpyServer it additionally waits up to 5 seconds for the initial `DEVICE_INFO` message after the `HELLO` handshake. Either way the server accepted TCP but never streamed samples — the radio/SDR side is at fault, not the app's audio path. On the server host, check that the RTL-SDR is enumerated (`lsusb`), that no other process (dump1090, rtl_ais, a leftover rtl_tcp/SpyServer instance, …) holds the dongle, and inspect the service log (`journalctl -u spyserver -f`, or the rtl_tcp service log) and kernel ring buffer (`dmesg`) for USB errors. Unplug and replug the dongle (on a powered hub if the host brown-outs under USB load), restart the SDR service, and verify with `tools/probe_spyserver.py` (SpyServer) or any rtl_tcp client — e.g. confirm raw IQ bytes arrive after the handshake/header — before blaming GlobeTune. A common SpyServer cause is `allow_control = 0` in `spyserver.config`, which makes the server ignore client tuning/streaming settings.

### Mock tests

`cargo test` includes canonical protocol tests for both servers, mock `rtl-tcp` and mock SpyServer server tests (including SpyServer decimation/gain-selection and legacy-profile migration tests), FM discriminator tests, stereo/mono tests, de-emphasis tests, RDS biphase/block-sync/PS/RadioText tests, a full synthetic MPX stereo + RDS pipeline test, persistence tests, FM validation, and profile/station persistence checks. The two ignored tests generate or probe raw 250 kHz IQ captures.

Frontend tests:

```sh
npm test
```

---

## References

- SDRPlusPlus `rtl_tcp_source`
- SDRPlusPlus `rtl_tcp_client`
- SDRPlusPlus `spyserver_source` (`spyserver_protocol.h`, `spyserver_client`)
- SDRPlusPlus `BroadcastFM`
- SDRPlusPlus `WFM`
- Osmocom `rtl-sdr` `rtl_tcp.c`
- Airspy SpyServer (official Raspberry Pi builds, `device_type = RTL-SDR`)
- Tauri v2
- CPAL

No SDRPlusPlus source is required at runtime.
