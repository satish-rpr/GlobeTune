import { invoke } from "@tauri-apps/api/core";
import { useEffect, useMemo, useRef, useState } from "react";
import {
  disconnectedStatus,
  emptyAppState,
  emptyRadioStatus,
  formatFrequency,
  frequencyHzToMhz,
  makeEmptyStation,
  snapFmFrequency,
  type AppState,
  type ConnectionStatus,
  type RadioSignalStatus,
  type SeekDirection,
  type SeekStatus,
  type ServerProtocol,
  type Station,
  type TunerProfile,
} from "./radio";
import { RdsMarquee } from "./components/RdsMarquee";
import { RotaryKnob } from "./components/RotaryKnob";
import { VolumeSlider } from "./components/VolumeSlider";
import { StationEditor } from "./components/StationEditor";
import { FM_MAX_HZ, FM_MIN_HZ, FM_STEP_HZ } from "./radio";
import "./App.css";

function errorMessage(error: unknown): string {
  if (typeof error === "string") return error;
  if (error instanceof Error) return error.message;
  return "Something went wrong. Check your connection and try again.";
}

function stationLocation(station: Station): string {
  return [station.location.city, station.location.state, station.location.country].filter(Boolean).join(", ");
}

function App() {
  const [appState, setAppState] = useState<AppState>(emptyAppState);
  const [connection, setConnection] = useState<ConnectionStatus>(disconnectedStatus);
  const [signal, setSignal] = useState<RadioSignalStatus>(emptyRadioStatus);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [profileName, setProfileName] = useState("");
  const [profileHost, setProfileHost] = useState("");
  const [profilePort, setProfilePort] = useState(5555);
  const [profileProtocol, setProfileProtocol] = useState<ServerProtocol>("spyserver");
  const [newTunerName, setNewTunerName] = useState("");
  const [editingStation, setEditingStation] = useState<Station | null>(null);
  const [editingStationId, setEditingStationId] = useState<string | null>(null);
  const [stationEditorOpen, setStationEditorOpen] = useState(false);
  const [stationSearch, setStationSearch] = useState("");
  const [favoritesOnly, setFavoritesOnly] = useState(false);
  const [knobSyncToken, setKnobSyncToken] = useState(0);
  const [seeking, setSeeking] = useState<SeekDirection | null>(null);
  const [externallySeeking, setExternallySeeking] = useState(false);
  const [seekScanFrequencyHz, setSeekScanFrequencyHz] = useState<number | null>(null);
  const [systemVolume, setSystemVolume] = useState<number | null>(null);
  const stateQueue = useRef<Promise<unknown>>(Promise.resolve());

  const active = useMemo(
    () => appState.tuners.find((tuner) => tuner.id === appState.activeTunerId) ?? appState.tuners[0],
    [appState],
  );

  useEffect(() => {
    let cancelled = false;
    async function restore() {
      try {
        const [restored, currentConnection] = await Promise.all([
          invoke<AppState>("get_app_state"),
          invoke<ConnectionStatus>("connection_status"),
        ]);
        if (cancelled) return;
        setAppState(restored);
        setConnection(currentConnection);
      } catch (restoreError) {
        if (!cancelled) setError(errorMessage(restoreError));
      } finally {
        if (!cancelled) setLoading(false);
      }
    }
    void restore();
    return () => {
      cancelled = true;
    };
  }, []);

  useEffect(() => {
    if (connection.state !== "connected") {
      setSignal(emptyRadioStatus);
      return;
    }

    let cancelled = false;
    async function pollSignal() {
      try {
        const status = await invoke<RadioSignalStatus>("radio_status");
        if (!cancelled) setSignal(status);
      } catch {
        // A retune or disconnect can race the poll; the next tick recovers.
      }
    }

    void pollSignal();
    const timer = window.setInterval(() => void pollSignal(), 500);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [connection.state, connection.tunerId]);

  // Keep the volume slider in sync with the device media volume, including
  // changes made with the hardware volume rockers. Null on platforms without
  // a system-volume bridge, where the stored tuner volume is shown instead.
  useEffect(() => {
    let cancelled = false;
    async function pollSystemVolume() {
      try {
        const volume = await invoke<number | null>("get_system_volume");
        if (!cancelled) {
          setSystemVolume((current) => (current === volume ? current : volume));
        }
      } catch {
        if (!cancelled) setSystemVolume(null);
      }
    }

    void pollSystemVolume();
    const timer = window.setInterval(() => void pollSystemVolume(), 1000);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, []);

  useEffect(() => {
    if (connection.state !== "connected") return;

    let cancelled = false;
    async function pollConnection() {
      try {
        const status = await invoke<ConnectionStatus>("connection_status");
        if (cancelled) return;
        setConnection((current) => {
          if (
            current.state === status.state &&
            current.message === status.message &&
            current.tunerId === status.tunerId
          ) {
            return current;
          }
          return status;
        });
        if (status.state === "error") {
          setSignal(emptyRadioStatus);
          setKnobSyncToken((token) => token + 1);
          if (status.message) setError(status.message);
        }
      } catch {
        // Keep the current status; the next tick retries.
      }
    }

    const timer = window.setInterval(() => void pollConnection(), 1000);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [connection.state, connection.tunerId]);

  // While connected, poll backend seek + app state so seeks started
  // externally (lock screen / QS / media buttons, which bypass this UI)
  // still show live scan progress here and the latched frequency after.
  useEffect(() => {
    if (connection.state !== "connected") {
      setExternallySeeking(false);
      return;
    }
    let cancelled = false;
    async function pollBackend() {
      try {
        const [status, remoteState] = await Promise.all([
          invoke<SeekStatus>("seek_status"),
          invoke<AppState>("get_app_state"),
        ]);
        if (cancelled) return;
        setExternallySeeking(status.scanning && status.tunerId === active?.id);
        setSeekScanFrequencyHz(status.frequencyHz);
        setAppState((current) =>
          JSON.stringify(current) === JSON.stringify(remoteState) ? current : remoteState,
        );
      } catch {
        // Keep last known state; the next tick retries.
      }
    }
    void pollBackend();
    const timer = window.setInterval(
      () => void pollBackend(),
      seeking || externallySeeking ? 250 : 1000,
    );
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [connection.state, connection.tunerId, active?.id, seeking, externallySeeking]);

  useEffect(() => {
    if (!active) return;
    setProfileName(active.name);
    setProfileHost(active.host);
    setProfilePort(active.port);
    setProfileProtocol(active.protocol);
  }, [active?.id, active?.name, active?.host, active?.port, active?.protocol]);

  async function invokeState(command: string, arguments_: Record<string, unknown> = {}): Promise<AppState | null> {
    // State mutations do a read-modify-write on the backend. Run them one at a
    // time so a burst of knob detents cannot resolve (or commit) out of order.
    const run = async (): Promise<AppState | null> => {
      try {
        const updated = await invoke<AppState>(command, arguments_);
        setAppState(updated);
        setError(null);
        return updated;
      } catch (invokeError) {
        setError(errorMessage(invokeError));
        return null;
      }
    };
    const queued = stateQueue.current.then(run, run);
    stateQueue.current = queued;
    return queued;
  }

  function changeFrequency(tunerId: string, frequencyHz: number) {
    void invokeState("set_frequency", { tunerId, frequencyHz }).then((updated) => {
      if (!updated) setKnobSyncToken((token) => token + 1);
    });
  }

  async function runSeek(direction: SeekDirection) {
    if (!active || seeking || externallySeeking) return;
    setSeeking(direction);
    setSeekScanFrequencyHz(null);
    setError(null);
    try {
      // Deliberately NOT routed through invokeState's queue: the scan runs
      // for seconds and must not block other state commands (the backend
      // cancels it on manual tune/disconnect). It resolves with the
      // latched station's state, or throws "No station found…".
      const updated = await invoke<AppState>("seek", { tunerId: active.id, direction });
      setAppState(updated);
      setKnobSyncToken((token) => token + 1);
    } catch (seekError) {
      setError(errorMessage(seekError));
      setKnobSyncToken((token) => token + 1);
    } finally {
      setSeeking(null);
      setSeekScanFrequencyHz(null);
    }
  }

  async function stopSeek() {
    try {
      await invoke("cancel_seek");
    } catch {
      // The running seek resolves as cancelled either way.
    }
  }

  function changeVolume(tunerId: string, volume: number) {
    void invokeState("set_volume", { tunerId, volume }).then((updated) => {
      if (!updated) setKnobSyncToken((token) => token + 1);
    });
  }

  async function saveProfile() {
    if (!active) return;
    const name = profileName.trim();
    const host = profileHost.trim();
    if (!name) {
      setError("Tuner name is required");
      return;
    }
    if (!host) {
      setError("Server IP address or hostname is required");
      return;
    }
    if (!Number.isInteger(profilePort) || profilePort < 1 || profilePort > 65_535) {
      setError("Port must be between 1 and 65535");
      return;
    }

    const updatedTuner: TunerProfile = { ...active, name, host, port: profilePort, protocol: profileProtocol };
    await invokeState("save_tuner", { tuner: updatedTuner });
  }

  async function createTuner() {
    const name = newTunerName.trim();
    if (!name) {
      setError("Enter a name for the new tuner");
      return;
    }
    const updated = await invokeState("create_tuner", { name });
    if (updated) setNewTunerName("");
  }

  async function connectRadio() {
    if (!active) return;
    setError(null);
    setConnection((current) => ({ ...current, state: "connecting", message: `Connecting to ${active.host}:${active.port}` }));
    try {
      const result = await invoke<ConnectionStatus>("connect", { tunerId: active.id });
      setConnection(result);
    } catch (connectError) {
      const message = errorMessage(connectError);
      setError(message);
      setConnection({
        state: "error",
        message,
        tunerId: active.id,
        server: `${active.host}:${active.port}`,
        tunerType: null,
        tunerGainCount: null,
        iqSampleRateHz: null,
      });
    }
  }

  async function disconnectRadio() {
    try {
      const result = await invoke<ConnectionStatus>("disconnect");
      setConnection(result);
      setError(null);
    } catch (disconnectError) {
      setError(errorMessage(disconnectError));
    }
  }

  async function saveStation(station: Station) {
    if (!active) return;
    const updated = await invokeState("save_station", { tunerId: active.id, station });
    if (updated) {
      setStationEditorOpen(false);
      setEditingStation(null);
      setEditingStationId(null);
    }
  }

  async function deleteStation(stationId: string) {
    if (!active) return;
    const updated = await invokeState("delete_station", { tunerId: active.id, stationId });
    if (updated) {
      setStationEditorOpen(false);
      setEditingStation(null);
      setEditingStationId(null);
    }
  }

  async function toggleFavorite(station: Station) {
    if (!active) return;
    await invokeState("save_station", { tunerId: active.id, station: { ...station, favorite: !station.favorite } });
  }

  const visibleStations = useMemo(() => {
    if (!active) return [];
    const search = stationSearch.trim().toLocaleLowerCase();
    return active.stations
      .filter((station) => !favoritesOnly || station.favorite)
      .filter((station) => {
        if (!search) return true;
        return [station.name, station.genre, station.callSign, station.rdsName, stationLocation(station)]
          .join(" ")
          .toLocaleLowerCase()
          .includes(search);
      })
      .sort((a, b) => Number(b.favorite) - Number(a.favorite) || a.name.localeCompare(b.name));
  }, [active, stationSearch, favoritesOnly]);

  if (loading) {
    return <main className="app-shell loading-shell">Loading GlobeTune…</main>;
  }

  if (!active) {
    return <main className="app-shell loading-shell">No tuner profile is available.</main>;
  }

  const frequencyHz = snapFmFrequency(active.currentFrequencyHz);
  // During a seek scan the big display follows the sweeping frequency
  // (like a physical radio); RDS/stereo text stays frozen until latch.
  // `isSeeking` covers both UI-initiated and lock-screen/QS-initiated scans.
  const isSeeking = seeking !== null || externallySeeking;
  const displayFrequencyHz =
    isSeeking && seekScanFrequencyHz ? snapFmFrequency(seekScanFrequencyHz) : frequencyHz;
  const shownSignal = isSeeking ? emptyRadioStatus : signal;
  const isConnected = connection.state === "connected" && connection.tunerId === active.id;
  const isBusy = connection.state === "connecting" && connection.tunerId === active.id;
  const isPowered = isConnected || isBusy;
  const isStereo = isConnected && shownSignal.stereo;
  const tunedStation = active.stations.find((station) => station.frequencyHz === frequencyHz);
  const liveRdsText = shownSignal.rdsRadioText || shownSignal.rdsPs;
  const iqSampleRateLabel = connection.iqSampleRateHz
    ? `${Math.round(connection.iqSampleRateHz / 1000)} kHz IQ · 48 kHz audio`
    : active.protocol === "rtl_tcp"
      ? "250 kHz IQ · 48 kHz audio"
      : "SpyServer IQ · 48 kHz audio";
  const rdsFallback = !isConnected
    ? "Connect to receive RDS"
    : tunedStation?.rdsName || tunedStation?.name || "Waiting for RDS data";

  return (
    <main className="app-shell">
      <header className="app-header">
        <div className="brand">
          <div className="brand-mark" aria-hidden="true">
            <span />
            <span />
            <span />
          </div>
          <div>
            <h1>GlobeTune</h1>
            <p>SDR FM RADIO</p>
          </div>
        </div>
        <div className="header-controls">
          <button
            type="button"
            role="switch"
            aria-checked={isPowered}
            aria-label={isPowered ? "Turn radio off" : "Turn radio on"}
            className={`power-switch ${isPowered ? "power-switch-on" : ""} ${isBusy ? "power-switch-busy" : ""}`}
            onClick={() => {
              if (isPowered) {
                void disconnectRadio();
              } else {
                void connectRadio();
              }
            }}
          >
            <span className="power-switch-track" aria-hidden="true">
              <span className="power-switch-thumb" />
            </span>
            <span className="power-switch-text">{isPowered ? "ON" : "OFF"}</span>
          </button>
        </div>
      </header>

      {connection.state === "error" && (
        <div className="connection-alert" role="alert">
          <strong>Connection lost.</strong>{" "}
          {connection.message ?? "The SDR stream stopped. Turn the radio off and on to reconnect."}
        </div>
      )}

      <section className={`radio-panel${isSeeking ? " radio-panel-seeking" : ""}`} aria-label="FM radio receiver">
        <div className="radio-topline">
          <span className="badge">FM</span>
          <span className={`badge ${shownSignal.rdsAvailable ? "badge-live" : ""}`}>RDS</span>
          <span className="band-range">87.5 — 108.0 MHz</span>
        </div>

        <div className="frequency-display" aria-live="polite">
          <div className="frequency-status">
            <span className="frequency-label">
              {isSeeking ? "SEEKING" : (tunedStation?.name ?? (shownSignal.rdsPs || "FM"))}
            </span>
            <span
              className={`stereo-chip ${isStereo ? "stereo-chip-on" : ""}`}
              title={isStereo ? "Stereo pilot detected" : "Mono or no stereo pilot"}
            >
              <span className="stereo-chip-dot" />
              {isStereo ? "STEREO" : "MONO"}
            </span>
            <span
              className="signal-meter"
              role="img"
              aria-label={`Signal strength ${Math.round(signal.signalStrength * 100)} percent`}
              title={`Signal ${Math.round(signal.signalStrength * 100)}%`}
            >
              {[0.2, 0.4, 0.6, 0.8, 1].map((threshold) => (
                <span
                  key={threshold}
                  className={`signal-bar${isConnected && signal.signalStrength >= threshold ? " signal-bar-on" : ""}`}
                />
              ))}
            </span>
          </div>
          <div className="frequency-main">
            <span className="frequency-number">{frequencyHzToMhz(displayFrequencyHz)}</span>
            <span className="frequency-unit">MHz</span>
          </div>
          <div className="rds-line">
            <span className={`rds-tag ${shownSignal.rdsAvailable ? "rds-tag-live" : ""}`}>RDS</span>
            <RdsMarquee text={liveRdsText} fallback={rdsFallback} active={shownSignal.rdsAvailable} />
          </div>
          {(shownSignal.rdsPi || shownSignal.rdsPtyName) && (
            <span className="rds-meta">
              {[shownSignal.rdsPi ? `PI ${shownSignal.rdsPi}` : "", shownSignal.rdsPtyName].filter(Boolean).join(" · ")}
            </span>
          )}
        </div>

        <div className="seek-row">
          <button
            type="button"
            className="seek-button"
            disabled={!isConnected || isSeeking}
            aria-label="Seek previous station"
            title="Seek to the previous strong station"
            onClick={() => void runSeek("prev")}
          >
            ◀◀ Prev
          </button>
          {isSeeking ? (
            <button type="button" className="seek-button seek-stop" onClick={() => void stopSeek()}>
              ■ Stop
            </button>
          ) : (
            <span className="seek-status">Seek</span>
          )}
          <button
            type="button"
            className="seek-button"
            disabled={!isConnected || isSeeking}
            aria-label="Seek next station"
            title="Seek to the next strong station"
            onClick={() => void runSeek("next")}
          >
            Next ▶▶
          </button>
        </div>

        <div className="knob-row">
          <VolumeSlider
            value={systemVolume ?? active.volume}
            onChange={(volume) => changeVolume(active.id, volume)}
          />
          <RotaryKnob
            label="Tune"
            value={frequencyHz}
            minimum={FM_MIN_HZ}
            maximum={FM_MAX_HZ}
            step={FM_STEP_HZ}
            rangePerRevolution={1_000_000}
            syncToken={knobSyncToken}
            onChange={(nextFrequency) => changeFrequency(active.id, nextFrequency)}
            formatValue={formatFrequency}
            showValue={false}
          />
        </div>

        <div className="agc-panel">
          <label className="checkbox-line">
            <input
              type="checkbox"
              checked={active.rtlAgc}
              onChange={(event) => void invokeState("set_rtl_agc", { tunerId: active.id, enabled: event.target.checked })}
            />
            RTL AGC
          </label>
          <label className="checkbox-line">
            <input
              type="checkbox"
              checked={active.tunerAgc}
              onChange={(event) => void invokeState("set_tuner_agc", { tunerId: active.id, enabled: event.target.checked })}
            />
            Tuner AGC
          </label>
          {active.protocol === "spyserver" && (
            <span className="muted">RTL AGC n/a on SpyServer (server initial_gain applies)</span>
          )}
          <span className="sample-rate">{iqSampleRateLabel}</span>
        </div>
      </section>

      <section className="panel tuner-panel" aria-labelledby="tuner-heading">
        <div className="section-heading">
          <h2 id="tuner-heading">RTL-SDR tuner</h2>
          <span className="muted">Settings saved per tuner</span>
        </div>

        <label className="profile-selector">
          Saved tuner
          <select value={active.id} onChange={(event) => void invokeState("select_tuner", { tunerId: event.target.value })}>
            {appState.tuners.map((tuner) => (
              <option value={tuner.id} key={tuner.id}>
                {tuner.name}
              </option>
            ))}
          </select>
        </label>

        <div className="profile-fields">
          <label>
            Tuner name
            <input value={profileName} onChange={(event) => setProfileName(event.target.value)} maxLength={120} />
          </label>
          <label>
            Server IP / hostname
            <input value={profileHost} onChange={(event) => setProfileHost(event.target.value)} placeholder="192.168.0.101" />
          </label>
          <label>
            Port
            <input
              type="number"
              min={1}
              max={65_535}
              value={profilePort}
              onChange={(event) => setProfilePort(Number(event.target.value))}
            />
          </label>
          <label>
            Server protocol
            <select
              value={profileProtocol}
              onChange={(event) => {
                const protocol = event.target.value as ServerProtocol;
                setProfileProtocol(protocol);
                setProfilePort(protocol === "spyserver" ? 5555 : 1234);
              }}
            >
              <option value="spyserver">SpyServer</option>
              <option value="rtl_tcp">rtl_tcp</option>
            </select>
          </label>
        </div>

        <div className="button-row">
          <button type="button" className="primary-button" onClick={() => void saveProfile()}>
            Save tuner
          </button>
          {isConnected || isBusy ? (
            <button type="button" className="secondary-button" onClick={() => void disconnectRadio()}>
              Disconnect
            </button>
          ) : (
            <button type="button" className="primary-button" onClick={() => void connectRadio()}>
              Connect
            </button>
          )}
          <button
            type="button"
            className="danger-button"
            disabled={appState.tuners.length <= 1 || isConnected}
            onClick={() => void invokeState("delete_tuner", { tunerId: active.id })}
          >
            Delete tuner
          </button>
        </div>

        <div className="button-row">
          <button
            type="button"
            className="secondary-button"
            onClick={() => void invoke("open_battery_settings").catch(() => {})}
          >
            Battery & background settings
          </button>
        </div>

        {(connection.message || error) && (
          <p className={error || connection.state === "error" ? "error-message" : "status-message"} role="status">
            {error ?? connection.message}
          </p>
        )}

        {isConnected && (
          <p className="muted server-details">
            {connection.server} · server {connection.tunerType ?? "unknown"} · {connection.tunerGainCount ?? 0} gain steps
          </p>
        )}

        <div className="create-tuner">
          <label>
            Add another tuner
            <input
              value={newTunerName}
              onChange={(event) => setNewTunerName(event.target.value)}
              placeholder="e.g. Bedroom RTL-SDR"
              maxLength={120}
            />
          </label>
          <button type="button" className="secondary-button" onClick={() => void createTuner()}>
            Add
          </button>
        </div>
      </section>

      <section className="panel stations-panel" aria-labelledby="stations-heading">
        <div className="section-heading">
          <h2 id="stations-heading">Saved FM stations</h2>
          <button
            type="button"
            className="primary-button"
            onClick={() => {
              setEditingStation(makeEmptyStation(frequencyHz));
              setEditingStationId(null);
              setStationEditorOpen(true);
            }}
          >
            + Add station
          </button>
        </div>

        <div className="station-tools">
          <label>
            Search
            <input value={stationSearch} onChange={(event) => setStationSearch(event.target.value)} placeholder="Name, call sign, location…" />
          </label>
          <label className="checkbox-line">
            <input type="checkbox" checked={favoritesOnly} onChange={(event) => setFavoritesOnly(event.target.checked)} />
            Favorites only
          </label>
          <button
            type="button"
            className="secondary-button"
            onClick={() => {
              const name = `FM ${frequencyHzToMhz(frequencyHz)}`;
              setEditingStation({ ...makeEmptyStation(frequencyHz), name });
              setEditingStationId(null);
              setStationEditorOpen(true);
            }}
          >
            Save current FM
          </button>
        </div>

        {visibleStations.length === 0 ? (
          <div className="empty-stations">
            <p>No saved stations{favoritesOnly || stationSearch ? " match this filter" : " yet"}.</p>
            <span>Tune an FM station, then save it for one-touch selection.</span>
          </div>
        ) : (
          <ul className="station-list">
            {visibleStations.map((station) => (
              <li className={station.id === active.activeStationId ? "station-row station-active" : "station-row"} key={station.id}>
                <button
                  type="button"
                  className="station-select"
                  onClick={() => void invokeState("select_station", { tunerId: active.id, stationId: station.id })}
                >
                  <span className="station-logo">
                    {station.logoUrl ? (
                      <img src={station.logoUrl} alt="" onError={(event) => (event.currentTarget.style.display = "none")} />
                    ) : (
                      <span aria-hidden="true">{station.name.charAt(0).toUpperCase()}</span>
                    )}
                  </span>
                  <span className="station-main">
                    <strong>{station.name}</strong>
                    <span className="station-meta">
                      {[station.genre, station.callSign, stationLocation(station)].filter(Boolean).join(" · ") || "FM station"}
                    </span>
                    {station.rdsName && <span className="station-rds">RDS: {station.rdsName}</span>}
                  </span>
                  <span className="station-frequency">{frequencyHzToMhz(station.frequencyHz)} MHz</span>
                </button>
                <button
                  type="button"
                  className="favorite-button"
                  aria-label={station.favorite ? `Remove ${station.name} from favorites` : `Mark ${station.name} as favorite`}
                  onClick={() => void toggleFavorite(station)}
                >
                  {station.favorite ? "★" : "☆"}
                </button>
                <button
                  type="button"
                  className="icon-button"
                  aria-label={`Edit ${station.name}`}
                  onClick={() => {
                    setEditingStation(station);
                    setEditingStationId(station.id);
                    setStationEditorOpen(true);
                  }}
                >
                  Edit
                </button>
              </li>
            ))}
          </ul>
        )}

        {stationEditorOpen && editingStation && (
          <StationEditor
            key={editingStationId ?? "new-station"}
            initialStation={editingStation}
            initialFrequencyHz={frequencyHz}
            onSave={(station) => void saveStation(station)}
            onCancel={() => {
              setStationEditorOpen(false);
              setEditingStation(null);
              setEditingStationId(null);
            }}
            onDelete={editingStationId ? () => void deleteStation(editingStationId) : undefined}
          />
        )}
      </section>

      <footer>
        <span>FM only · 87.5–108.0 MHz · 100 kHz steps</span>
        <span>SpyServer / rtl_tcp · stereo FM · 50 µs de-emphasis</span>
      </footer>
    </main>
  );
}

export default App;
