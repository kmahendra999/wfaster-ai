// Build a signed Windows installer and publish it to the public releases repo, like Kovasis.
//
//   npm run release -- patch "What changed"     bump x.y.Z, build, sign, write release/<ver>/latest.json
//   npm run release -- minor "What changed"     bump x.Y.0
//   npm run release -- major "What changed"     bump X.0.0
//   npm run release -- none  "What changed"     build the current version without bumping
//   npm run release -- publish                  upload release/<ver>/ to github.com/kmahendra999/wfaster-ai-releases
//
// Installed copies read latest.json from that repo when the user clicks "Check for updates". The installer is
// verified against the public key in tauri.conf.json, so only builds signed with the private key below install.
// Needs: the signing key at %USERPROFILE%\.tauri\wfaster-ai.key, and `gh` signed in for publish.
import fs from "node:fs";
import path from "node:path";
import os from "node:os";
import { execFileSync, execSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = "kmahendra999/wfaster-ai-releases";
const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const keyPath = path.join(os.homedir(), ".tauri", "wfaster-ai.key");
const pkgPath = path.join(root, "package.json");
const confPath = path.join(root, "src-tauri", "tauri.conf.json");
const cargoPath = path.join(root, "src-tauri", "Cargo.toml");

const [cmd = "", ...rest] = process.argv.slice(2);
const notes = rest.join(" ").trim();
const readJson = (p) => JSON.parse(fs.readFileSync(p, "utf8"));
const current = () => readJson(pkgPath).version;
const outDir = (v) => path.join(root, "release", v);
const exeName = (v) => `wfaster-${v}-Windows-x64-setup.exe`;

function bump(kind) {
  const [a, b, c] = current().split(".").map(Number);
  const next = kind === "major" ? `${a + 1}.0.0` : kind === "minor" ? `${a}.${b + 1}.0` : `${a}.${b}.${c + 1}`;
  const pkg = readJson(pkgPath);
  pkg.version = next;
  fs.writeFileSync(pkgPath, JSON.stringify(pkg, null, 2) + "\n");
  const conf = readJson(confPath);
  conf.version = next;
  fs.writeFileSync(confPath, JSON.stringify(conf, null, 2) + "\n");
  const cargo = fs.readFileSync(cargoPath, "utf8").replace(/^version = "[^"]+"/m, `version = "${next}"`);
  fs.writeFileSync(cargoPath, cargo);
  return next;
}

function build(version) {
  if (!fs.existsSync(keyPath)) throw new Error(`Signing key not found at ${keyPath}`);
  execFileSync(process.execPath, [path.join(root, "scripts", "setup-offline.mjs"), "--engines"], { stdio: "inherit" });
  const env = {
    ...process.env,
    TAURI_SIGNING_PRIVATE_KEY: fs.readFileSync(keyPath, "utf8"),
    TAURI_SIGNING_PRIVATE_KEY_PASSWORD: process.env.TAURI_SIGNING_PRIVATE_KEY_PASSWORD ?? "",
  };
  execSync("npx tauri build", { cwd: root, stdio: "inherit", env });

  const nsisDir = path.join(root, "src-tauri", "target", "release", "bundle", "nsis");
  const exe = fs.readdirSync(nsisDir).find((f) => f.includes(`_${version}_`) && f.endsWith("-setup.exe"));
  if (!exe || !fs.existsSync(path.join(nsisDir, exe + ".sig"))) throw new Error(`Installer or signature for ${version} not found in ${nsisDir}`);

  const out = outDir(version);
  fs.mkdirSync(out, { recursive: true });
  fs.copyFileSync(path.join(nsisDir, exe), path.join(out, exeName(version)));
  const signature = fs.readFileSync(path.join(nsisDir, exe + ".sig"), "utf8").trim();
  const feed = {
    version,
    notes: notes || `wfaster ${version}`,
    pub_date: new Date().toISOString(),
    platforms: {
      "windows-x86_64": {
        signature,
        url: `https://github.com/${REPO}/releases/download/v${version}/${exeName(version)}`,
      },
    },
  };
  fs.writeFileSync(path.join(out, "latest.json"), JSON.stringify(feed, null, 2) + "\n");
  console.log(`\nBuilt ${path.join(out, exeName(version))}\nUpdate feed ${path.join(out, "latest.json")}\nTo publish: npm run release -- publish`);
}

function publish() {
  const version = current();
  const out = outDir(version);
  const feedPath = path.join(out, "latest.json");
  if (!fs.existsSync(feedPath)) throw new Error(`Nothing built for ${version}. Run a release build first.`);
  const feed = readJson(feedPath);
  execFileSync(
    "gh",
    ["release", "create", `v${version}`, path.join(out, exeName(version)), feedPath, "--repo", REPO, "--title", `wfaster ${version}`, "--notes", feed.notes, "--latest"],
    { stdio: "inherit" },
  );
  console.log(`Published: https://github.com/${REPO}/releases/tag/v${version}`);
}

if (cmd === "publish") publish();
else if (["patch", "minor", "major", "none"].includes(cmd)) build(cmd === "none" ? current() : bump(cmd));
else {
  console.error('Usage: npm run release -- <patch|minor|major|none> "notes"   |   npm run release -- publish');
  process.exit(1);
}
