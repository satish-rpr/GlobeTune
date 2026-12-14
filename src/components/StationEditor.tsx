import { useState } from "react";
import { makeEmptyStation, mhzToFrequencyHz, frequencyHzToMhz, validateOptionalHttpUrl, type Station } from "../radio";

interface StationEditorProps {
  initialStation?: Station;
  initialFrequencyHz?: number;
  onSave: (station: Station) => void;
  onCancel: () => void;
  onDelete?: () => void;
}

export function StationEditor({ initialStation, initialFrequencyHz, onSave, onCancel, onDelete }: StationEditorProps) {
  const [draft, setDraft] = useState<Station>(() => initialStation ?? makeEmptyStation(initialFrequencyHz));
  const [frequencyMhz, setFrequencyMhz] = useState(() => frequencyHzToMhz(initialStation?.frequencyHz ?? initialFrequencyHz ?? 98_500_000));
  const [error, setError] = useState<string | null>(null);

  function update<K extends keyof Station>(key: K, value: Station[K]) {
    setDraft((current) => ({ ...current, [key]: value }));
  }

  function updateLocation(key: keyof Station["location"], value: string) {
    setDraft((current) => ({ ...current, location: { ...current.location, [key]: value } }));
  }

  function submit(event: React.FormEvent) {
    event.preventDefault();
    const name = draft.name.trim();
    if (!name) {
      setError("Station name is required");
      return;
    }

    const frequencyHz = mhzToFrequencyHz(frequencyMhz);
    if (frequencyHz === null) {
      setError("Enter an FM frequency from 87.50 to 108.00 MHz");
      return;
    }

    const urlChecks = [
      validateOptionalHttpUrl(draft.logoUrl, "Logo URL"),
      validateOptionalHttpUrl(draft.websiteUrl, "Website URL"),
      validateOptionalHttpUrl(draft.streamUrl, "Streaming URL"),
    ].filter(Boolean);
    if (urlChecks.length > 0) {
      setError(urlChecks[0]);
      return;
    }

    setError(null);
    onSave({ ...draft, name, frequencyHz });
  }

  return (
    <form className="station-editor" onSubmit={submit}>
      <div className="editor-heading">
        <h3>{initialStation ? "Edit station" : "Add FM station"}</h3>
        {onDelete && (
          <button type="button" className="danger-button" onClick={onDelete}>
            Delete
          </button>
        )}
      </div>

      <div className="form-grid">
        <label>
          Station name *
          <input value={draft.name} onChange={(event) => update("name", event.target.value)} maxLength={120} required />
        </label>
        <label>
          FM frequency (MHz) *
          <input
            value={frequencyMhz}
            onChange={(event) => setFrequencyMhz(event.target.value)}
            inputMode="decimal"
            placeholder="98.50"
            required
          />
        </label>
        <label>
          Genre / category
          <input value={draft.genre} onChange={(event) => update("genre", event.target.value)} maxLength={120} />
        </label>
        <label>
          Call sign
          <input value={draft.callSign} onChange={(event) => update("callSign", event.target.value)} maxLength={120} />
        </label>
        <label>
          RDS name
          <input value={draft.rdsName} onChange={(event) => update("rdsName", event.target.value)} maxLength={120} />
        </label>
        <label>
          City
          <input
            value={draft.location.city}
            onChange={(event) => updateLocation("city", event.target.value)}
            maxLength={120}
          />
        </label>
        <label>
          State
          <input
            value={draft.location.state}
            onChange={(event) => updateLocation("state", event.target.value)}
            maxLength={120}
          />
        </label>
        <label>
          Country
          <input
            value={draft.location.country}
            onChange={(event) => updateLocation("country", event.target.value)}
            maxLength={120}
          />
        </label>
        <label className="wide-field">
          Station logo image URL
          <input
            value={draft.logoUrl}
            onChange={(event) => update("logoUrl", event.target.value)}
            placeholder="https://example.com/logo.png"
            inputMode="url"
          />
        </label>
        <label className="wide-field">
          Website URL
          <input value={draft.websiteUrl} onChange={(event) => update("websiteUrl", event.target.value)} inputMode="url" />
        </label>
        <label className="wide-field">
          Streaming URL <span className="muted">(saved only; FM comes from your SDR server)</span>
          <input value={draft.streamUrl} onChange={(event) => update("streamUrl", event.target.value)} inputMode="url" />
        </label>
        <label className="wide-field">
          Notes
          <textarea value={draft.notes} onChange={(event) => update("notes", event.target.value)} rows={3} maxLength={2000} />
        </label>
      </div>

      <label className="checkbox-line">
        <input type="checkbox" checked={draft.favorite} onChange={(event) => update("favorite", event.target.checked)} />
        Favorite station
      </label>

      {error && (
        <p className="error-message" role="alert">
          {error}
        </p>
      )}

      <div className="editor-actions">
        <button type="button" className="secondary-button" onClick={onCancel}>
          Cancel
        </button>
        <button type="submit" className="primary-button">
          Save station
        </button>
      </div>
    </form>
  );
}
