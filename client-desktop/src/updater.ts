import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { ask, h, size, time } from "./dom";

export interface UpdateInfo {
  version: string;
  currentVersion: string;
  date: string | null;
  notes: string | null;
}

export interface DownloadProgress {
  version: string;
  downloaded: number;
  total: number | null;
}

export interface UpdaterStatus {
  supportedPlatform: boolean;
  enabled: boolean;
  currentVersion: string;
  reason: string | null;
  syncing: boolean;
  busy: boolean;
  available: UpdateInfo | null;
  checkOnStart: boolean;
  autoDownload: boolean;
  phase: "idle" | "checking" | "downloading" | "ready" | "installing" | string;
  downloaded: number;
  total: number | null;
  readyToInstall: boolean;
  lastError: string | null;
}

const updaterApi = {
  status: () => invoke<UpdaterStatus>("updater_status"),
  setPrefs: (checkOnStart: boolean, autoDownload: boolean) =>
    invoke<UpdaterStatus>("updater_set_prefs", { checkOnStart, autoDownload }),
  check: () => invoke<UpdateInfo | null>("updater_check"),
  download: (version: string) => invoke<void>("updater_download", { version }),
  install: (version: string) => invoke<void>("updater_install", { version }),
};

function formatDate(value: string | null): string | null {
  if (!value) return null;
  return Number.isNaN(Date.parse(value)) ? value : time(value);
}

function progressLabel(downloaded: number, total: number | null): string {
  if (total && total > 0) return `已下載 ${size(downloaded)} / ${size(total)}`;
  if (downloaded > 0) return `已下載 ${size(downloaded)}`;
  return "正在下載並驗證更新簽章…";
}

let watching = false;
let refreshCurrent: (() => Promise<void>) | null = null;
let progressCurrent: ((progress: DownloadProgress) => void) | null = null;

async function watchUpdater() {
  if (watching) return;
  watching = true;
  try {
    await listen("updater-changed", () => void refreshCurrent?.());
    await listen<DownloadProgress>("updater-progress", ({ payload }) => progressCurrent?.(payload));
  } catch {
    watching = false;
  }
}

/** 渲染設定頁的選用簽章更新區塊；未配置時預設停用，安裝一律需使用者確認且避開同步中。 */
export async function renderUpdater(
  box: HTMLElement,
  onError: (message: string) => void,
): Promise<void> {
  let progressBar: HTMLProgressElement | null = null;
  let progressText: HTMLElement | null = null;

  const applyProgress = (progress: DownloadProgress) => {
    if (!progressBar || !progressText) return;
    if (progress.total && progress.total > 0) {
      progressBar.max = progress.total;
      progressBar.value = Math.min(progress.downloaded, progress.total);
    } else {
      progressBar.removeAttribute("value");
    }
    progressText.textContent = progressLabel(progress.downloaded, progress.total);
  };

  const show = (status: UpdaterStatus, notice = "") => {
    const note = h("span", { role: "status" }, notice);
    const header = [
      h("h2", {}, "應用程式更新"),
      h("p", {}, `目前版本：v${status.currentVersion}`),
    ];

    if (!status.enabled) {
      progressBar = null;
      progressText = null;
      box.replaceChildren(
        ...header,
        h("p", { class: "hint" }, status.reason ?? "此建置未啟用簽章更新。"),
      );
      return;
    }

    const savePrefs = async (checkOnStart: boolean, autoDownload: boolean) => {
      onError("");
      try {
        const latest = await updaterApi.setPrefs(checkOnStart, autoDownload);
        if (latest.autoDownload && latest.available && !latest.readyToInstall && !latest.busy) {
          await updaterApi.download(latest.available.version);
        }
        show(await updaterApi.status());
      } catch (e) {
        onError(String(e));
        const latest = await updaterApi.status().catch(() => null);
        if (latest) show(latest);
      }
    };

    const checkOnStart = h("input", {
      type: "checkbox",
      checked: status.checkOnStart,
      disabled: status.busy,
    });
    checkOnStart.addEventListener("change", () => {
      void savePrefs(checkOnStart.checked, autoDownload.checked);
    });
    const autoDownload = h("input", {
      type: "checkbox",
      checked: status.autoDownload,
      disabled: status.busy,
    });
    autoDownload.addEventListener("change", () => {
      void savePrefs(checkOnStart.checked, autoDownload.checked);
    });

    const checkButton = h("button", { type: "button", disabled: status.busy }, "檢查更新");
    checkButton.addEventListener("click", async () => {
      onError("");
      checkButton.disabled = true;
      note.textContent = "正在檢查簽章更新…";
      try {
        const found = await updaterApi.check();
        const latest = await updaterApi.status();
        const message = found
          ? latest.readyToInstall
            ? `已下載並驗證簽章版本 v${found.version}，安裝前仍須確認。`
            : `發現可安裝的簽章版本 v${found.version}。`
          : "目前已經是最新版本。";
        show(latest, message);
      } catch (e) {
        onError(String(e));
        const latest = await updaterApi.status().catch(() => null);
        if (latest) show(latest);
        else checkButton.disabled = false;
      }
    });

    const nodes: (Node | string)[] = [
      ...header,
      h("label", { class: "check" }, checkOnStart, "啟動時自動檢查更新"),
      h("label", { class: "check" }, autoDownload, "發現更新後自動下載，安裝前仍須確認"),
    ];
    const actions: Node[] = [checkButton];

    if (status.available) {
      const available = status.available;
      const published = formatDate(available.date);
      nodes.push(
        h(
          "p",
          {},
          `可用更新：v${available.version}`,
          published ? `（發行於 ${published}）` : "",
        ),
      );
      if (available.notes) {
        nodes.push(h("p", { class: "hint" }, available.notes));
      }

      if (status.phase === "downloading" || (status.busy && !status.readyToInstall && status.phase !== "checking")) {
        progressBar = h("progress", { "aria-label": "下載更新進度" });
        progressText = h("p", { class: "hint", role: "status" }, progressLabel(status.downloaded, status.total));
        if (status.total && status.total > 0) {
          progressBar.max = status.total;
          progressBar.value = Math.min(status.downloaded, status.total);
        }
        nodes.push(progressBar, progressText);
      } else {
        progressBar = null;
        progressText = null;
      }

      if (!status.readyToInstall) {
        const downloadButton = h(
          "button",
          { type: "button", disabled: status.busy },
          `下載 v${available.version}`,
        );
        downloadButton.addEventListener("click", async () => {
          onError("");
          downloadButton.disabled = true;
          checkButton.disabled = true;
          note.textContent = "正在下載並驗證更新簽章…";
          try {
            await updaterApi.download(available.version);
            show(await updaterApi.status(), `已下載並驗證簽章版本 v${available.version}，安裝前仍須確認。`);
          } catch (e) {
            onError(String(e));
            const latest = await updaterApi.status().catch(() => null);
            if (latest) show(latest);
            else {
              downloadButton.disabled = false;
              checkButton.disabled = false;
            }
          }
        });
        actions.push(downloadButton);
      } else {
        const installButton = h(
          "button",
          { type: "button", class: "primary", disabled: status.busy },
          `安裝 v${available.version}`,
        );
        installButton.addEventListener("click", async () => {
          onError("");
          try {
            const current = await updaterApi.status();
            if (current.syncing) {
              show(current);
              onError("目前正在同步、匯出或變更同步設定，請等待完成後再安裝更新。");
              return;
            }
            if (!current.readyToInstall) {
              show(current);
              onError("請先下載並通過簽章驗證，再確認安裝。");
              return;
            }
            const body: (Node | string)[] = [
              h("p", {}, `目前版本為 v${available.currentVersion}，已下載並通過公鑰驗證的是 v${available.version}。`),
              h("p", {}, "確認後會暫停同步、關閉 SaveHub 並安裝，完成後自動重新啟動。若當時正在同步或匯出，就會取消安裝，不會中斷存檔寫入。"),
            ];
            if (published) body.push(h("p", { class: "quiet" }, `發行時間：${published}`));
            if (available.notes) body.push(h("p", {}, `更新說明：${available.notes}`));
            const answer = await ask(`安裝 SaveHub v${available.version}？`, body, [
              { value: "yes", label: "確認安裝並重新啟動", primary: true },
            ]);
            if (answer !== "yes") return;

            installButton.disabled = true;
            checkButton.disabled = true;
            note.textContent = "正在安裝已驗證的更新…";
            await updaterApi.install(available.version);
            note.textContent = "已驗證更新檔並啟動安裝程式。";
          } catch (e) {
            onError(String(e));
            const latest = await updaterApi.status().catch(() => null);
            if (latest) show(latest);
            else {
              installButton.disabled = false;
              checkButton.disabled = false;
            }
          }
        });
        actions.push(installButton);
        nodes.push(h("p", { class: "hint" }, "更新檔已下載並通過簽章驗證。安裝會關閉 SaveHub，請先確認沒有進行中的同步。"));
      }
    } else {
      progressBar = null;
      progressText = null;
    }

    if (status.lastError) onError(status.lastError);

    nodes.push(
      h("div", { class: "actions start" }, ...actions, note),
      h("p", { class: "hint" }, "可手動檢查更新。啟動檢查與自動下載可選擇開啟，預設關閉。安裝一律須確認，不會在背景自動套用，也不會中斷同步。"),
    );
    box.replaceChildren(...nodes);
  };

  const refresh = async () => {
    try {
      show(await updaterApi.status());
    } catch (e) {
      box.replaceChildren(h("h2", {}, "應用程式更新"), h("p", { class: "error" }, String(e)));
    }
  };

  refreshCurrent = refresh;
  progressCurrent = applyProgress;
  await watchUpdater();
  await refresh();
}
