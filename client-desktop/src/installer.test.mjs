import { readFileSync } from "node:fs";
import { test } from "node:test";
import assert from "node:assert/strict";

const base = new URL("../src-tauri/", import.meta.url);
const config = JSON.parse(readFileSync(new URL("tauri.conf.json", base)));
function hook(name) {
  const file = config.bundle.windows?.nsis?.installerHooks;
  assert.ok(file, "安裝程式必須在關閉程序或移除本機資料前執行防護");
  const script = readFileSync(new URL(file, base), "utf8");
  return script.split("!macro NSIS_HOOK_" + name + "\n")[1].split("!macroend")[0];
}

test("安裝及解除安裝前確認 SaveHub 已安全退出", () => {
  for (const step of ["PREINSTALL", "PREUNINSTALL"]) assert.match(hook(step), /SAVEHUB_REQUIRE_EXIT/);
});
