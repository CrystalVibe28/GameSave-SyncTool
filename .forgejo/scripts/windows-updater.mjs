import fs from "node:fs";
import path from "node:path";

const DISALLOWED_HOSTS = new Set([
  "localhost",
  "127.0.0.1",
  "::1",
  "0.0.0.0",
  "example.com",
  "example.org",
  "example.net",
]);

const DISALLOWED_SUFFIXES = [
  ".localhost",
  ".local",
  ".example",
  ".example.com",
  ".example.org",
  ".example.net",
  ".invalid",
  ".test",
];

function fail(message) {
  console.error(message);
  process.exit(1);
}

function validateHttpsUrl(raw, label) {
  const value = (raw ?? "").trim();
  if (!value || /[\s\u0000-\u001f\u007f]/.test(value)) {
    fail(`${label} 不可為空或包含空白或控制字元`);
  }
  let parsed;
  try {
    parsed = new URL(value);
  } catch {
    fail(`${label} 不是有效的網址`);
  }
  if (parsed.protocol !== "https:") {
    fail(`${label} 必須使用 https://`);
  }
  if (parsed.username || parsed.password) {
    fail(`${label} 不可包含帳號密碼資訊`);
  }
  const host = parsed.hostname.replace(/^\[|\]$/g, "").replace(/\.+$/, "").toLowerCase();
  if (!host || DISALLOWED_HOSTS.has(host) || DISALLOWED_SUFFIXES.some((s) => host.endsWith(s))) {
    fail(`${label} 不可使用本機位址或範例網域`);
  }
  return value;
}

/** 與執行期相同：Base64 內是 minisign 的 .pub 檔，第二行解碼後為 2 位元組演算法、8 位元組 key ID 與 32 位元組公鑰。 */
function validatePubkey(raw) {
  const key = (raw ?? "").trim();
  const line = Buffer.from(key, "base64").toString("utf8").split(/\r?\n/)[1] ?? "";
  const bytes = Buffer.from(line, "base64");
  if (!/^[A-Za-z0-9+/]+={0,2}$/.test(key) || bytes.length !== 42 || !/^E[dD]$/.test(bytes.toString("latin1", 0, 2))) {
    fail("SAVEHUB_UPDATER_PUBKEY 不是有效的 minisign 公鑰（tauri signer generate 產生的 .pub 內容）");
  }
  return key;
}

function prepareConfig(outPath, signDuringBuild) {
  if (!outPath) fail("缺少輸出設定檔路徑");
  if (signDuringBuild && !(process.env.TAURI_SIGNING_PRIVATE_KEY ?? "").trim()) {
    fail("啟用 Windows 簽章更新時，必須在 runner secret 設定 TAURI_SIGNING_PRIVATE_KEY");
  }
  const pubkey = validatePubkey(process.env.SAVEHUB_UPDATER_PUBKEY ?? "");
  const endpoint = validateHttpsUrl(process.env.SAVEHUB_UPDATER_ENDPOINT ?? "", "windows_updater_endpoint");
  if (signDuringBuild) validateHttpsUrl(process.env.SAVEHUB_UPDATER_DOWNLOAD_BASE_URL ?? "", "windows_updater_download_base_url");

  const config = {
    bundle: {
      createUpdaterArtifacts: signDuringBuild,
    },
    plugins: {
      updater: {
        pubkey,
        endpoints: [endpoint],
        requireSignedVersion: true,
        windows: {
          installMode: "passive",
        },
      },
    },
  };

  const resolved = path.resolve(outPath);
  fs.mkdirSync(path.dirname(resolved), { recursive: true });
  fs.writeFileSync(resolved, `${JSON.stringify(config, null, 2)}\n`, { mode: 0o600 });
  console.log(`已產生建置期 Tauri updater 覆寫設定：${resolved}`);
}

function writeManifest(nsisDir, distDir) {
  if (!nsisDir || !distDir) fail("用法：write-manifest <nsis-dir> <dist-dir>");
  const version = fs.readFileSync(path.resolve("VERSION"), "utf8").trim();
  if (!version) fail("VERSION 檔案不可為空");

  const baseUrl = validateHttpsUrl(
    process.env.SAVEHUB_UPDATER_DOWNLOAD_BASE_URL ?? "",
    "windows_updater_download_base_url",
  ).replace(/\/+$/, "");
  const notes = (process.env.SAVEHUB_UPDATER_NOTES ?? "").trim();

  const srcDir = path.resolve(nsisDir);
  const outDir = path.resolve(distDir);
  fs.mkdirSync(outDir, { recursive: true });

  const entries = fs.readdirSync(srcDir, { withFileTypes: true }).filter((e) => e.isFile());
  const exes = entries.map((e) => e.name).filter((name) => name.toLowerCase().endsWith(".exe"));
  if (exes.length !== 1) {
    fail(`預期 NSIS 目錄只包含 1 個 .exe 安裝檔，實際找到 ${exes.length} 個`);
  }

  const exeName = exes[0];
  if (!exeName.includes(`_${version}_`)) {
    fail(`安裝檔 ${exeName} 的版本與 VERSION (${version}) 不一致`);
  }
  const sigName = `${exeName}.sig`;
  const sigPath = path.join(srcDir, sigName);
  if (!fs.existsSync(sigPath)) {
    fail(`找不到對應的簽章檔：${sigName}`);
  }
  const signature = fs.readFileSync(sigPath, "utf8").trim();
  if (!signature) {
    fail(`簽章檔內容為空：${sigName}`);
  }

  fs.copyFileSync(path.join(srcDir, exeName), path.join(outDir, exeName));
  fs.copyFileSync(sigPath, path.join(outDir, sigName));

  const platformEntry = {
    signature,
    url: `${baseUrl}/${encodeURIComponent(exeName)}`,
  };
  const manifest = {
    version,
    notes,
    pub_date: new Date().toISOString(),
    platforms: {
      "windows-x86_64": platformEntry,
      "windows-x86_64-nsis": platformEntry,
    },
  };

  fs.writeFileSync(path.join(outDir, "latest.json"), `${JSON.stringify(manifest, null, 2)}\n`);
  console.log(`已收集 Windows NSIS 簽章產物並產生 latest.json（version=${version}，installer=${exeName}）`);
}

const [command, ...args] = process.argv.slice(2);
if (command === "prepare-config") {
  prepareConfig(args[0], true);
} else if (command === "prepare-external-signing") {
  // GitHub 的 Windows 建置環境只拿公鑰，另由受限的 Linux job 簽署 NSIS。
  prepareConfig(args[0], false);
} else if (command === "write-manifest") {
  writeManifest(args[0], args[1]);
} else {
  fail("未知子命令；請使用 prepare-config、prepare-external-signing 或 write-manifest");
}
