type Child = Node | string | null | false | undefined;
type Props = Record<string, string | number | boolean | EventListener | undefined>;

/** 建立元素。文字一律成為文字節點，檔名與裝置名稱不會被當成 HTML。 */
export function h<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  props: Props = {},
  ...children: Child[]
): HTMLElementTagNameMap[K] {
  const el = document.createElement(tag);
  for (const [name, value] of Object.entries(props)) {
    if (typeof value === "function") el.addEventListener(name, value);
    else if (value === true) el.setAttribute(name, "");
    else if (value !== undefined && value !== false) el.setAttribute(name, String(value));
  }
  el.append(...children.filter((c): c is Node | string => !!c));
  return el;
}

/** 替換全部內容，並把焦點與游標放回同一順位的同類控制項，鍵盤操作不會中斷。 */
export function replaceKeepingFocus(root: HTMLElement, ...children: Child[]) {
  const controls = () => [...root.querySelectorAll<HTMLElement>("button, input, select, textarea, summary")];
  const active = document.activeElement;
  const index = controls().findIndex((el) => el === active);
  const isText = (el: unknown) => el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement;
  const caret = isText(active) ? [active.selectionStart, active.selectionEnd] : null;
  root.replaceChildren(...children.filter((c): c is Node | string => !!c));
  const next = index < 0 ? undefined : controls()[index];
  if (!next || next.tagName !== active?.tagName) return;
  next.focus();
  // checkbox、number 等欄位沒有游標，selectionStart 為 null
  if (caret && caret[0] !== null && isText(next)) next.setSelectionRange(caret[0], caret[1]);
}

const dateFormat = new Intl.DateTimeFormat("zh-TW", { dateStyle: "medium", timeStyle: "short" });

export function time(value: string | null): string {
  return value ? dateFormat.format(new Date(value)) : "無";
}

export function size(bytes: number): string {
  const units = ["B", "KB", "MB", "GB", "TB"];
  let i = 0;
  while (bytes >= 1024 && i < units.length - 1) {
    bytes /= 1024;
    i++;
  }
  return `${i && bytes < 10 ? bytes.toFixed(1) : Math.round(bytes)} ${units[i]}`;
}

/** 顯示對話框，回傳按下的按鈕；按 Esc 為空字串。`swaps` 的按鈕會替換存檔，確認遊戲已關閉前不能按。 */
export function ask(
  title: string,
  body: Child[],
  actions: { value: string; label: string; primary?: boolean; swaps?: boolean }[],
  signal?: AbortSignal,
) {
  const closed = h("input", { type: "checkbox" });
  const buttons = actions.map((a) => {
    const el = h("button", { value: a.value, class: a.primary && "primary", disabled: a.swaps }, a.label);
    if (a.swaps) closed.addEventListener("change", () => (el.disabled = !closed.checked));
    return el;
  });
  const swaps = actions.filter((a) => a.swaps).map((a) => a.label);
  const cancel = h("button", { value: "", autofocus: true }, "取消");
  return open(title, [
    ...body,
    swaps.length > 0 && h("label", { class: "check" }, closed, `我已完全關閉這款遊戲，可以替換存檔（勾選後才能按「${swaps.join("」「")}」）`),
    h("form", { method: "dialog", class: "actions" }, cancel, ...buttons),
  ], signal);
}

/** 取消不改排程。「稍後決定」不能當作選取任何一方的回傳值。 */
export async function askVersion(
  title: string,
  body: Child[],
  actions: Parameters<typeof ask>[2],
  defer: () => Promise<void>,
  signal?: AbortSignal,
) {
  const answer = await ask(title, body, [...actions, { value: "defer", label: "保留兩份，稍後決定" }], signal);
  if (answer !== "defer") return answer;
  await defer();
  return "";
}

/** 顯示含表單的對話框；`submit` 失敗時留在原畫面並顯示錯誤。 */
export function edit(title: string, fields: Child[], label: string, submit: (data: FormData) => Promise<unknown>) {
  const error = h("p", { role: "alert", class: "error" });
  const save = h("button", { class: "primary" }, label);
  const form = h("form", {}, ...fields, error);
  const cancel = h("button", { type: "button", click: () => form.closest("dialog")?.close() }, "取消");
  form.append(h("div", { class: "actions" }, cancel, save));
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    save.disabled = true;
    error.textContent = "";
    try {
      await submit(new FormData(form));
      form.closest("dialog")?.close();
    } catch (e) {
      error.textContent = String(e);
    } finally {
      save.disabled = false;
    }
  });
  return open(title, [form]);
}

function open(title: string, body: Child[], signal?: AbortSignal): Promise<string> {
  if (signal?.aborted) return Promise.resolve("");
  const dialog = h("dialog", { "aria-labelledby": "dialog-title" }, h("h1", { id: "dialog-title" }, title), ...body);
  document.body.append(dialog);
  dialog.showModal();
  return new Promise((resolve) => {
    const cancel = () => dialog.close("");
    signal?.addEventListener("abort", cancel, { once: true });
    dialog.addEventListener("close", () => {
      signal?.removeEventListener("abort", cancel);
      dialog.remove();
      resolve(signal?.aborted ? "" : dialog.returnValue);
    });
  });
}
