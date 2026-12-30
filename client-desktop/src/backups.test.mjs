// 執行：node --test src/backups.test.mjs（Node 22.18 以上可直接載入 TypeScript）
import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import { test } from "node:test";

registerHooks({
  resolve: (name, context, next) => next(/^\.\/\w+$/.test(name) ? `${name}.ts` : name, context),
});
const { renderBackupLocation } = await import("./backups.ts");

/** 只實作設定區塊與對話框用到的 DOM。 */
class FakeElement extends EventTarget {
  children = [];
  returnValue = "";
  constructor(tag) {
    super();
    this.tag = tag;
  }
  setAttribute(name, value) {
    this[name] = value;
  }
  append(...children) {
    this.children.push(...children);
  }
  replaceChildren(...children) {
    this.children = children;
  }
  showModal() {}
  remove() {}
  get text() {
    return this.children.map((c) => c.text ?? c).join("");
  }
}

async function setup(location) {
  const calls = [];
  const body = new FakeElement("body");
  globalThis.document = { body, createElement: (tag) => new FakeElement(tag) };
  globalThis.window = {
    __TAURI_INTERNALS__: {
      invoke: async (command) => {
        calls.push(command);
        return command === "backup_location" ? location : ["b1：已損毀"];
      },
    },
  };
  const actions = {};
  const button = (label, action) => {
    actions[label] = action;
    return new FakeElement("button");
  };
  const box = new FakeElement("section");
  await renderBackupLocation(box, button);
  return { calls, body, actions, box };
}

test("舊備份要在對話框確認後才刪除，並顯示保留的原因", async () => {
  const location = { path: "D:\\SaveHub-Backups", isDefault: false, error: null, outside: 0, leftovers: 2 };
  const { calls, body, actions, box } = await setup(location);
  for (const [answer, cleared] of [["", false], ["yes", true]]) {
    const done = actions["刪除舊備份…"]();
    const dialog = body.children.at(-1);
    assert.match(dialog.text, /2 份/);
    dialog.returnValue = answer;
    dialog.dispatchEvent(new Event("close"));
    await done;
    assert.equal(calls.includes("clear_old_backups"), cleared);
  }
  assert.match(box.text, /b1：已損毀/);
});

test("磁碟離線時顯示原因，沒有舊備份就不提供刪除", async () => {
  const { box, actions } = await setup({ path: "E:\\b", isDefault: false, error: "磁碟沒有連接", outside: 1, leftovers: 0 });
  assert.match(box.text, /磁碟沒有連接/);
  assert.deepEqual(Object.keys(actions).sort(), ["複製到這個位置", "更換位置…", "改回預設位置"].sort());
  assert.doesNotMatch(box.text, /false|null/);
});
