// 執行：node --test src/swap.test.mjs（Node 22.18 以上可直接載入 TypeScript）
import assert from "node:assert/strict";
import { test } from "node:test";
import { reverseDiffs } from "./api.ts";
import { ask } from "./dom.ts";

/** 只實作 `h` 與 `ask` 用到的 DOM。 */
class FakeElement extends EventTarget {
  children = [];
  disabled = false;
  checked = false;
  returnValue = "";
  constructor(tag) {
    super();
    this.tag = tag;
  }
  setAttribute(name, value) {
    this[name] = name === "disabled" ? true : value;
  }
  append(...children) {
    this.children.push(...children);
  }
  showModal() {}
  remove() {}
  all(tag) {
    return this.children.flatMap((c) => (c instanceof FakeElement ? [...(c.tag === tag ? [c] : []), ...c.all(tag)] : []));
  }
}

test("會換檔的按鈕要先勾選遊戲已關閉，其他選項不受影響", () => {
  const body = new FakeElement("body");
  globalThis.document = { body, createElement: (tag) => new FakeElement(tag) };
  void ask("選擇", [], [
    { value: "local", label: "使用這台電腦的存檔" },
    { value: "remote", label: "使用伺服器的存檔", swaps: true },
  ]);
  const [local, remote] = ["local", "remote"].map((v) => body.all("button").find((b) => b.value === v));
  const [closed] = body.all("input");
  assert.equal(closed.type, "checkbox");
  assert.deepEqual([local.disabled, remote.disabled], [false, true]);
  closed.checked = true;
  closed.dispatchEvent(new Event("change"));
  assert.equal(remote.disabled, false);
  closed.checked = false;
  closed.dispatchEvent(new Event("change"));
  assert.equal(remote.disabled, true);
});

test("不換檔的對話框不詢問遊戲是否關閉", () => {
  const body = new FakeElement("body");
  globalThis.document = { body, createElement: (tag) => new FakeElement(tag) };
  void ask("登出？", [], [{ value: "yes", label: "登出" }]);
  assert.equal(body.all("input").length, 0);
});

test("選本機時，只存在伺服器的檔案列為移除", () => {
  const file = (path) => ({ path, size: 1 });
  const targets = { save: { added: [file("remote")], changed: [file("both")], removed: [file("local")] } };
  assert.deepEqual(reverseDiffs(targets), {
    save: { added: [file("local")], changed: [file("both")], removed: [file("remote")] },
  });
});

test("稍後決定只暫停這款遊戲，取消和明確選版都不觸發暫停", async () => {
  const { askVersion } = await import("./dom.ts");
  const body = new FakeElement("body");
  globalThis.document = { body, createElement: (tag) => new FakeElement(tag) };
  let pauses = 0;
  for (const answer of ["", "remote", "defer"]) {
    const result = askVersion("選版", [], [{ value: "remote", label: "套用", swaps: true }], async () => { pauses++; });
    const dialog = body.children.at(-1);
    const buttons = dialog.all("button");
    assert.ok(buttons.find((b) => b.value === "remote").disabled);
    assert.equal(buttons.find((b) => b.value === "defer").disabled, false);
    dialog.returnValue = answer;
    dialog.dispatchEvent(new Event("close"));
    assert.equal(await result, answer === "remote" ? answer : "");
    assert.equal(pauses, answer === "defer" ? 1 : 0);
  }
});
