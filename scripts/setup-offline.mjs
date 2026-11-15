// One-time setup, run on a machine WITH internet:
//   node scripts/setup-offline.mjs            -> engines + all models
//   node scripts/setup-offline.mjs --engines  -> engines only
//
// After this, the app itself never touches the network.
//  - Engines (whisper-server, llama-server) go to src-tauri/resources/engines and are bundled into the installer.
//  - Models go to %LOCALAPPDATA%\com.wfaster.app\models (the app's model folder). To install on another
//    offline PC, copy that folder (or put a "models" folder next to wfaster-ai.exe).
import fs from "node:fs";
import path from "node:path";
import os from "node:os";
import { execFileSync } from "node:child_process";
import { pipeline } from "node:stream/promises";
import { Readable } from "node:stream";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const enginesDir = path.join(root, "src-tauri", "resources", "engines");
const modelsDir = path.join(process.env.LOCALAPPDATA ?? path.join(os.homedir(), "AppData", "Local"), "com.wfaster.app", "models");

// Pinned versions so builds are reproducible.
const ENGINES = [
  {
    name: "whisper",
    url: "https://github.com/ggml-org/whisper.cpp/releases/download/b5454/whisper-bin-x64.zip",
    keep: [/^whisper-server\.exe$/i, /\.dll$/i],
  },
  {
    name: "llama",
    url: "https://github.com/ggml-org/llama.cpp/releases/download/b12405/llama-b12405-bin-win-cpu-x64.zip",
    keep: [/^llama-server\.exe$/i, /\.dll$/i],
  },
];

const MODELS = [
  { file: "ggml-small-q5_1.bin", url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-small-q5_1.bin" },
  { file: "ggml-large-v3-turbo-q5_0.bin", url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-large-v3-turbo-q5_0.bin" },
  { file: "Qwen3-4B-Instruct-2507-Q4_K_M.gguf", url: "https://huggingface.co/unsloth/Qwen3-4B-Instruct-2507-GGUF/resolve/main/Qwen3-4B-Instruct-2507-Q4_K_M.gguf" },
  // Small, fast model for dictation grammar cleanup (answers in ~0.4-2 s on a CPU).
  { file: "Qwen3-1.7B-Q4_K_M.gguf", url: "https://huggingface.co/unsloth/Qwen3-1.7B-GGUF/resolve/main/Qwen3-1.7B-Q4_K_M.gguf" },
];

async function download(url, dest) {
  const res = await fetch(url, { redirect: "follow" });
  if (!res.ok) throw new Error(`${res.status} ${res.statusText} for ${url}`);
  const total = Number(res.headers.get("content-length") ?? 0);
  let done = 0, lastPct = -1;
  const tmp = dest + ".part";
  const body = Readable.fromWeb(res.body);
  body.on("data", (c) => {
    done += c.length;
    const pct = total ? Math.floor((done / total) * 100) : 0;
    if (pct !== lastPct && pct % 10 === 0) { lastPct = pct; console.log(`  ${path.basename(dest)} ${pct}%`); }
  });
  await pipeline(body, fs.createWriteStream(tmp));
  fs.renameSync(tmp, dest);
}

function walk(dir) {
  return fs.readdirSync(dir, { withFileTypes: true }).flatMap((e) =>
    e.isDirectory() ? walk(path.join(dir, e.name)) : [path.join(dir, e.name)]);
}

async function setupEngines() {
  for (const e of ENGINES) {
    const out = path.join(enginesDir, e.name);
    const exe = path.join(out, `${e.name}-server.exe`);
    if (fs.existsSync(exe)) { console.log(`engine ${e.name}: already present`); continue; }
    console.log(`engine ${e.name}: downloading ${e.url}`);
    const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), `wf-${e.name}-`));
    const zip = path.join(tmpDir, "engine.zip");
    await download(e.url, zip);
    const ex = path.join(tmpDir, "x");
    fs.mkdirSync(ex);
    // Use Windows' bsdtar (handles .zip and drive letters); GNU tar from Git Bash treats "C:" as a remote host.
    const tar = path.join(process.env.SystemRoot ?? "C:\\Windows", "System32", "tar.exe");
    execFileSync(fs.existsSync(tar) ? tar : "tar", ["-xf", zip, "-C", ex]);
    fs.mkdirSync(out, { recursive: true });
    for (const f of walk(ex)) {
      if (e.keep.some((re) => re.test(path.basename(f)))) fs.copyFileSync(f, path.join(out, path.basename(f)));
    }
    fs.rmSync(tmpDir, { recursive: true, force: true });
    if (!fs.existsSync(exe)) throw new Error(`${exe} not found in archive`);
    console.log(`engine ${e.name}: ok -> ${out}`);
  }
}

async function setupModels() {
  fs.mkdirSync(modelsDir, { recursive: true });
  for (const m of MODELS) {
    const dest = path.join(modelsDir, m.file);
    if (fs.existsSync(dest)) { console.log(`model ${m.file}: already present`); continue; }
    console.log(`model ${m.file}: downloading`);
    await download(m.url, dest);
  }
  console.log(`models ok -> ${modelsDir}`);
}

await setupEngines();
if (!process.argv.includes("--engines")) await setupModels();
console.log("Setup complete. The app now runs fully offline.");
