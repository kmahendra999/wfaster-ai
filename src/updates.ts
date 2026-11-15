import { check } from "@tauri-apps/plugin-updater";
import { relaunch } from "@tauri-apps/plugin-process";

/**
 * The only place the app goes online: it reads latest.json from the public releases repo
 * (kmahendra999/wfaster-ai-releases). The download is verified against the signing key built into the app.
 * Returns a message for the user, or null when silent and nothing to report.
 */
export async function checkForUpdates(silent = false, onProgress?: (pct: number) => void): Promise<string | null> {
  try {
    const update = await check();
    if (!update) return silent ? null : "You have the latest version.";
    if (silent) return `Version ${update.version} is available. Open Settings > Updates to install it.`;
    let total = 0;
    let done = 0;
    await update.downloadAndInstall((e) => {
      if (e.event === "Started") total = e.data.contentLength ?? 0;
      if (e.event === "Progress") {
        done += e.data.chunkLength;
        if (total) onProgress?.(Math.round((done / total) * 100));
      }
    });
    await relaunch();
    return null;
  } catch (e) {
    return silent ? null : `Could not check for updates: ${String(e)}`;
  }
}
