import fs from "node:fs";
import path from "node:path";

const SEMVER_RE = /^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$/;

function readText(relPath) {
  return fs.readFileSync(path.resolve(relPath), "utf8");
}

function readCargoPackageVersion(relPath) {
  const lines = readText(relPath).split(/\r?\n/);
  let inPackage = false;
  for (const line of lines) {
    const trimmed = line.trim();
    if (trimmed.startsWith("[")) {
      inPackage = trimmed === "[package]";
      continue;
    }
    if (inPackage) {
      const match = trimmed.match(/^version\s*=\s*"([^"]+)"/);
      if (match) return match[1];
    }
  }
  return null;
}

/** 只看本倉庫的套件；鎖檔未隨版本更新時 `--locked` 會失敗，未鎖定的建置則會悄悄改寫鎖檔。 */
function readCargoLockVersion(relPath, name) {
  const block = readText(relPath)
    .split("[[package]]")
    .find((text) => text.includes(`\nname = "${name}"`));
  return block?.match(/\nversion = "([^"]+)"/)?.[1] ?? null;
}

function readOpenApiVersion(relPath) {
  const lines = readText(relPath).split(/\r?\n/);
  let inInfo = false;
  for (const line of lines) {
    if (/^info:\s*$/.test(line)) {
      inInfo = true;
      continue;
    }
    if (inInfo) {
      if (line.length > 0 && !/^[ \t]/.test(line)) break;
      const match = line.match(/^[ \t]+version:\s*["']?([^"'\s#]+)["']?/);
      if (match) return match[1];
    }
  }
  return null;
}

function readGoServerVersion(relPath) {
  const match = readText(relPath).match(/\bVersion\s*=\s*"([^"]+)"/);
  return match ? match[1] : null;
}

function readAndroidVersions(relPath) {
  const text = readText(relPath);
  const nameMatch = text.match(/\bversionName\s*=\s*"([^"]+)"/);
  const codeMatch = text.match(/\bversionCode\s*=\s*(\d+)/);
  return {
    versionName: nameMatch ? nameMatch[1] : null,
    versionCode: codeMatch ? Number(codeMatch[1]) : null,
  };
}

const version = readText("VERSION").trim();
if (!SEMVER_RE.test(version)) {
  console.error(`VERSION 格式無效：${JSON.stringify(version)}（須為不含 v 前綴的 SemVer）`);
  process.exit(1);
}

const errors = [];
const expected = (process.env.EXPECTED_VERSION ?? "").trim();
if (expected && expected !== version) {
  errors.push(`輸入的發行版本號 (${expected}) 與 VERSION (${version}) 不一致`);
}

const desktopPkg = JSON.parse(readText("client-desktop/package.json"));
const desktopLock = JSON.parse(readText("client-desktop/package-lock.json"));
const tauriConf = JSON.parse(readText("client-desktop/src-tauri/tauri.conf.json"));
const android = readAndroidVersions("client-android/app/build.gradle.kts");

const targets = [
  ["api/openapi.yaml (info.version)", readOpenApiVersion("api/openapi.yaml")],
  ["server/internal/server/server.go (Version)", readGoServerVersion("server/internal/server/server.go")],
  ["crates/savehub-core/Cargo.toml (package.version)", readCargoPackageVersion("crates/savehub-core/Cargo.toml")],
  ["client-cli/Cargo.toml (package.version)", readCargoPackageVersion("client-cli/Cargo.toml")],
  ["Cargo.lock (savehub-core)", readCargoLockVersion("Cargo.lock", "savehub-core")],
  ["Cargo.lock (savehub-cli)", readCargoLockVersion("Cargo.lock", "savehub-cli")],
  ["client-desktop/package.json (version)", desktopPkg.version ?? null],
  ["client-desktop/package-lock.json (version)", desktopLock.version ?? null],
  ["client-desktop/package-lock.json (packages[''].version)", desktopLock.packages?.[""]?.version ?? null],
  ["client-desktop/src-tauri/Cargo.toml (package.version)", readCargoPackageVersion("client-desktop/src-tauri/Cargo.toml")],
  ["client-desktop/src-tauri/Cargo.lock (savehub-desktop)", readCargoLockVersion("client-desktop/src-tauri/Cargo.lock", "savehub-desktop")],
  ["client-desktop/src-tauri/Cargo.lock (savehub-core)", readCargoLockVersion("client-desktop/src-tauri/Cargo.lock", "savehub-core")],
  ["client-desktop/src-tauri/tauri.conf.json (version)", tauriConf.version ?? null],
  ["client-android/app/build.gradle.kts (versionName)", android.versionName],
];

for (const [label, actual] of targets) {
  if (actual !== version) {
    errors.push(`${label}: 預期 ${version}，實際 ${actual ?? "<缺少>"}`);
  }
}

if (!Number.isInteger(android.versionCode) || android.versionCode < 1) {
  errors.push(`client-android/app/build.gradle.kts (versionCode): 須為正整數，實際 ${android.versionCode}`);
}

if (errors.length > 0) {
  console.error("單一版本對齊檢查失敗：");
  for (const err of errors) {
    console.error(`- ${err}`);
  }
  process.exit(1);
}

console.log(`單一版本對齊檢查通過：${version}（已核對 ${targets.length} 處與 Android versionCode=${android.versionCode}）`);
