import { useEffect, useState } from "react";
import { api, on, type ModelsInfo } from "./api";

const gb = (bytes: number) => `${(bytes / 1e9).toFixed(1)} GB`;

/**
 * "Download models": a fresh install from GitHub has no AI models. This fetches the missing ones once (from
 * Hugging Face, only when clicked); after that wfaster works offline.
 */
export default function ModelDownload({ models, onDone, onToast }: { models: ModelsInfo | null; onDone: (m: ModelsInfo) => void; onToast: (msg: string) => void }) {
  const [busy, setBusy] = useState(false);
  const [progress, setProgress] = useState<{ done: number; total: number; index?: number; count?: number } | null>(null);

  useEffect(() => on<{ done: number; total: number; index?: number; count?: number }>("models-download", setProgress), []);

  if (!models || models.downloadable.length === 0) return null;
  const pct = progress && progress.total ? Math.floor((progress.done / progress.total) * 100) : 0;

  return (
    <div className="model-download">
      <button
        className="primary"
        disabled={busy}
        onClick={async () => {
          setBusy(true);
          try {
            await api.downloadModels();
            onToast("Models downloaded. wfaster is ready and works offline from now on.");
          } catch (e) {
            onToast(String(e));
          } finally {
            setBusy(false);
            setProgress(null);
            onDone(await api.models());
          }
        }}
      >
        {busy ? `Downloading… ${pct}%` : `Download models (${gb(models.downloadBytes)})`}
      </button>
      <span className="row-hint">
        {busy && progress
          ? `${gb(progress.done)} of ${gb(progress.total)}${progress.count ? ` · file ${progress.index} of ${progress.count}` : ""}. You can keep working; it continues where it stopped if interrupted.`
          : "One-time download from Hugging Face. After this, wfaster never needs the internet."}
      </span>
    </div>
  );
}
