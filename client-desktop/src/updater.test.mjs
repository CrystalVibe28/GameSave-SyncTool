// 執行：node --test src/updater.test.mjs（Node 22.18 以上可直接載入 TypeScript）
import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import { test } from "node:test";

registerHooks({
  resolve: (name, context, next) => next(/^\.\/\w+$/.test(name) ? `${name}.ts` : name, context),
});
const { renderUpdater } = await import("./updater.ts");

class FakeElement extends EventTarget {
  children = [];
  attributes = {};
  returnValue = "";
  checked = false;
  disabled = false;
  value = "";
  max = "";
  textContent = "";
  constructor(tag) {
    super();
    this.tag = tag;
  }
  setAttribute(name, value) {
    this.attributes[name] = value;
    this[name] = value;
    if (name === "checked") this.checked = true;
    if (name === "disabled") this.disabled = true;
  }
  removeAttribute(name) {
    delete this.attributes[name];
    if (name === "value") this.value = "";
  }
  append(...children) {
    this.children.push(...children);
  }
  replaceChildren(...children) {
    this.children = children;
  }
  showModal() {}
  remove() {}
  closest() {
    return this.tag === "dialog" ? this : null;
  }
  querySelectorAll() {
    return [];
  }
  get text() {
    return [this.textContent, ...this.children.map((c) => c.text ?? c)].join("");
  }
}

function enabledStatus(extra = {}) {
  return {
    supportedPlatform: true,
    enabled: true,
    currentVersion: "0.0.2",
    reason: null,
    syncing: false,
    busy: false,
    available: null,
    checkOnStart: false,
    autoDownload: false,
    phase: "idle",
    downloaded: 0,
    total: null,
    readyToInstall: false,
    lastError: null,
    ...extra,
  };
}

async function setup(initial) {
  const calls = [];
  let status = initial;
  const body = new FakeElement("body");
  globalThis.document = {
    body,
    createElement: (tag) => new FakeElement(tag),
    activeElement: null,
  };
  globalThis.window = {
    __TAURI_INTERNALS__: {
      invoke: async (command, args) => {
        calls.push({ command, args });
        if (command === "plugin:event|listen") return 1;
        if (command === "updater_status") return status;
        if (command === "updater_set_prefs") {
          status = { ...status, checkOnStart: args.checkOnStart, autoDownload: args.autoDownload };
          return status;
        }
        if (command === "updater_check") {
          status = {
            ...status,
            available: {
              version: "0.0.3",
              currentVersion: "0.0.2",
              date: "2026-12-31T00:00:00Z",
              notes: "修正同步",
            },
          };
          return status.available;
        }
        if (command === "updater_download") {
          status = { ...status, readyToInstall: true, phase: "ready", downloaded: 8, total: 8 };
          return;
        }
        if (command === "updater_install") return;
        throw new Error(`未預期的指令 ${command}`);
      },
      transformCallback: () => 1,
    },
  };
  const errors = [];
  const box = new FakeElement("section");
  await renderUpdater(box, (message) => errors.push(message));
  return {
    calls,
    body,
    box,
    errors,
    setStatus(next) {
      status = next;
    },
    get status() {
      return status;
    },
  };
}

function find(node, tag) {
  if (node.tag === tag) return node;
  for (const child of node.children ?? []) {
    const found = find(child, tag);
    if (found) return found;
  }
  return null;
}

function findAll(node, tag, out = []) {
  if (node.tag === tag) out.push(node);
  for (const child of node.children ?? []) findAll(child, tag, out);
  return out;
}

test("未啟用時只顯示停用原因，不提供檢查或偏好", async () => {
  const { box, calls } = await setup({
    ...enabledStatus(),
    enabled: false,
    reason: "此建置未配置受信任 HTTPS 更新端點與簽章公鑰，已停用簽章更新。",
  });
  assert.match(box.text, /已停用簽章更新/);
  assert.equal(find(box, "button"), null);
  assert.equal(find(box, "input"), null);
  assert.equal(calls.some((c) => c.command === "updater_status"), true);
  assert.equal(calls.some((c) => c.command.startsWith("updater_") && c.command !== "updater_status"), false);
});

test("偏好預設關閉，勾選後寫入並在自動下載開啟時接著下載", async () => {
  const env = await setup(enabledStatus({
    available: { version: "0.0.3", currentVersion: "0.0.2", date: null, notes: null },
  }));
  const boxes = findAll(env.box, "input").filter((el) => el.attributes.type === "checkbox" || el.type === "checkbox");
  assert.equal(boxes.length, 2);
  assert.equal(boxes[0].checked, false);
  assert.equal(boxes[1].checked, false);

  boxes[1].checked = true;
  boxes[1].dispatchEvent(new Event("change"));
  await new Promise((resolve) => setTimeout(resolve, 20));
  assert.equal(env.calls.some((c) => c.command === "updater_set_prefs" && c.args.autoDownload === true), true);
  assert.equal(env.calls.some((c) => c.command === "updater_download"), true);
});

test("安裝前一定跳出確認，取消不會呼叫安裝", async () => {
  const env = await setup(enabledStatus({
    available: { version: "0.0.3", currentVersion: "0.0.2", date: null, notes: "修正同步" },
    readyToInstall: true,
    phase: "ready",
  }));
  const install = findAll(env.box, "button").find((el) => String(el.text).includes("安裝 v0.0.3"));
  assert.ok(install);
  const pending = install.dispatchEvent(new Event("click"));
  await new Promise((resolve) => setTimeout(resolve, 20));
  const dialog = env.body.children.at(-1);
  assert.equal(dialog.tag, "dialog");
  assert.match(dialog.text, /確認安裝並重新啟動/);
  dialog.returnValue = "";
  dialog.dispatchEvent(new Event("close"));
  await pending;
  assert.equal(env.calls.some((c) => c.command === "updater_install"), false);
});

test("確認後才安裝，同步中則拒絕", async () => {
  const env = await setup(enabledStatus({
    available: { version: "0.0.3", currentVersion: "0.0.2", date: null, notes: null },
    readyToInstall: true,
    phase: "ready",
    syncing: true,
  }));
  const install = findAll(env.box, "button").find((el) => String(el.text).includes("安裝 v0.0.3"));
  install.dispatchEvent(new Event("click"));
  await new Promise((resolve) => setTimeout(resolve, 20));
  assert.equal(env.body.children.length, 0);
  assert.match(env.errors.join(""), /正在同步/);
  assert.equal(env.calls.some((c) => c.command === "updater_install"), false);

  env.setStatus(enabledStatus({
    available: { version: "0.0.3", currentVersion: "0.0.2", date: null, notes: null },
    readyToInstall: true,
    phase: "ready",
  }));
  await renderUpdater(env.box, (message) => env.errors.push(message));
  const again = findAll(env.box, "button").find((el) => String(el.text).includes("安裝 v0.0.3"));
  const pending = again.dispatchEvent(new Event("click"));
  await new Promise((resolve) => setTimeout(resolve, 20));
  const dialog = env.body.children.at(-1);
  dialog.returnValue = "yes";
  dialog.dispatchEvent(new Event("close"));
  await pending;
  await new Promise((resolve) => setTimeout(resolve, 20));
  assert.equal(env.calls.some((c) => c.command === "updater_install" && c.args.version === "0.0.3"), true);
});

test("下載中顯示進度，未完成驗證前不提供安裝", async () => {
  const { box } = await setup(enabledStatus({
    available: { version: "0.0.3", currentVersion: "0.0.2", date: null, notes: null },
    busy: true,
    phase: "downloading",
    downloaded: 512,
    total: 1024,
  }));
  const bar = find(box, "progress");
  assert.ok(bar);
  assert.equal(Number(bar.value), 512);
  assert.equal(Number(bar.max), 1024);
  assert.match(box.text, /已下載/);
  assert.equal(findAll(box, "button").some((el) => String(el.text).includes("安裝")), false);
});
