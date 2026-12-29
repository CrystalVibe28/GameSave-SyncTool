import { invoke } from "@tauri-apps/api/core";
import { api } from "./api";
import { ask, h } from "./dom";

/** 對應 src-tauri/src/backups.rs。 */
interface BackupLocation {
  /** null 表示無法設定，備份仍放在各存檔位置的 `.savehub`。 */
  path: string | null;
  isDefault: boolean;
  error: string | null;
  outside: number;
  leftovers: number;
}

/** 顯示目前設定的位置。是否需要備份和磁碟能否使用仍由核心在換檔時重新判斷。 */
export async function backupLocationHint() {
  try {
    const { path, error } = await invoke<BackupLocation>("backup_location");
    return h("p", { class: "hint path" },
      "本機備份位置　", path ?? "各存檔位置的 .savehub 資料夾",
      error && h("span", { class: "error" }, "　", error),
    );
  } catch {
    return h("p", { class: "error" }, "無法讀取本機備份位置。需要備份時，若無法建立備份就會停止換檔。");
  }
}

type Button = (label: string, action: () => Promise<unknown>) => HTMLElement;

/** 設定頁的本機備份位置。`button` 執行期間停用按鈕，並顯示失敗原因。 */
export async function renderBackupLocation(box: HTMLElement, button: Button, failed: string[] = []): Promise<void> {
  const title = h("h2", {}, "這台電腦的備份位置");
  let location: BackupLocation;
  try {
    location = await invoke<BackupLocation>("backup_location");
  } catch (e) {
    box.replaceChildren(title, h("p", { class: "error" }, String(e)));
    return;
  }
  const run = (command: string, args?: { path: string | null }) => async () => {
    let result: string[] = [];
    try {
      result = await invoke<string[]>(command, args);
    } finally {
      await renderBackupLocation(box, button, result);
    }
  };
  const change = async () => {
    const path = await api.pickPath("directory");
    if (path) await run("set_backup_location", { path })();
  };
  const clear = async () => {
    const answer = await ask(
      "刪除原位置的舊備份？",
      [
        h("p", {}, `會刪除 ${location.leftovers} 份已複製到新位置的舊備份，無法復原。遊戲存檔與新位置的備份不受影響。`),
        h("p", {}, "刪除前會重新驗證新位置的備份，有問題的會保留。"),
      ],
      [{ value: "yes", label: "刪除舊備份" }],
    );
    if (answer === "yes") await run("clear_old_backups")();
  };
  const parts = [
    title,
    h("p", {}, location.path ?? "各遊戲的存檔位置", location.isDefault && h("span", { class: "tag" }, "預設")),
    location.error && h("p", { class: "error" }, location.error),
    location.outside > 0 &&
      h("p", {}, `還有 ${location.outside} 份備份在原本的位置，仍然可以還原。`, button("複製到這個位置", run("collect_backups"))),
    location.leftovers > 0 &&
      h("p", {}, `原位置還保留 ${location.leftovers} 份已複製的舊備份。`, button("刪除舊備份…", clear)),
    failed.length > 0 &&
      h("div", { role: "alert", class: "error" }, "部分備份無法處理，已保留在原位置：", h("ul", {}, ...failed.map((why) => h("li", {}, why)))),
    h(
      "div",
      { class: "actions start" },
      button("更換位置…", change),
      !location.isDefault && button("改回預設位置", run("set_backup_location", { path: null })),
    ),
    h("p", { class: "hint" }, "更換位置會複製並驗證現有的備份，原位置的檔案由你確認後才刪除。使用外接磁碟時，沒有連接就不會下載或還原存檔，上傳不受影響。"),
  ];
  box.replaceChildren(...parts.filter((part) => !!part));
}
