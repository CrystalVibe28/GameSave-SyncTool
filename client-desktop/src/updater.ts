import { invoke } from "@tauri-apps/api/core";
import { ask, h, time } from "./dom";

export interface UpdateInfo {
  version: string;
  currentVersion: string;
  date: string | null;
  notes: string | null;
}

export interface UpdaterStatus {
  supportedPlatform: boolean;
  enabled: boolean;
  currentVersion: string;
  reason: string | null;
  syncing: boolean;
  busy: boolean;
  available: UpdateInfo | null;
}

const updaterApi = {
  status: () => invoke<UpdaterStatus>("updater_status"),
  check: () => invoke<UpdateInfo | null>("updater_check"),
  install: (version: string) => invoke<void>("updater_install", { version }),
};

function formatDate(value: string | null): string | null {
  if (!value) return null;
  return Number.isNaN(Date.parse(value)) ? value : time(value);
}

/** 渲染設定頁的選用簽章更新區塊；未配置時預設停用，安裝一律需使用者確認且避開同步中。 */
export async function renderUpdater(
  box: HTMLElement,
  isSyncing: () => boolean,
  onError: (message: string) => void,
): Promise<void> {
  const show = (status: UpdaterStatus, notice = "") => {
    const note = h("span", { role: "status" }, notice);
    const header = [
      h("h2", {}, "應用程式更新"),
      h("p", {}, `目前版本：v${status.currentVersion}`),
    ];

    if (!status.enabled) {
      box.replaceChildren(
        ...header,
        h("p", { class: "hint" }, status.reason ?? "此建置未啟用簽章更新。"),
      );
      return;
    }

    const syncing = status.syncing || isSyncing();
    const checkButton = h("button", { type: "button", disabled: status.busy }, "檢查更新");
    checkButton.addEventListener("click", async () => {
      onError("");
      checkButton.disabled = true;
      note.textContent = "正在檢查簽章更新…";
      try {
        const found = await updaterApi.check();
        const latest = await updaterApi.status();
        show(latest, found ? `發現可安裝的簽章版本 v${found.version}。` : "目前已經是最新版本。");
      } catch (e) {
        onError(String(e));
        const latest = await updaterApi.status().catch(() => null);
        if (latest) show(latest);
        else checkButton.disabled = false;
      }
    });

    const nodes: (Node | string)[] = [...header];
    const actions: Node[] = [checkButton];

    if (status.available) {
      const available = status.available;
      const published = formatDate(available.date);
      const installButton = h(
        "button",
        { type: "button", class: "primary", disabled: status.busy || syncing },
        `下載並安裝 v${available.version}`,
      );
      installButton.addEventListener("click", async () => {
        onError("");
        try {
          const current = await updaterApi.status();
          if (current.syncing || isSyncing()) {
            show(current);
            onError("目前有遊戲正在同步，請等待同步完成後再安裝更新。");
            return;
          }
          const body: (Node | string)[] = [
            h("p", {}, `目前版本為 v${available.currentVersion}，即將安裝經公鑰驗證的 v${available.version}。`),
            h("p", {}, "Windows 安裝程式啟動時會關閉 SaveHub 並套用更新；確認前請先確認沒有進行中的同步作業。"),
          ];
          if (published) body.push(h("p", { class: "quiet" }, `發行時間：${published}`));
          if (available.notes) body.push(h("p", {}, `更新說明：${available.notes}`));
          const answer = await ask(`下載並安裝 SaveHub v${available.version}？`, body, [
            { value: "yes", label: "確認下載並安裝", primary: true },
          ]);
          if (answer !== "yes") return;

          installButton.disabled = true;
          checkButton.disabled = true;
          note.textContent = "正在下載並驗證更新簽章…";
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
      if (syncing) {
        nodes.push(
          h(
            "p",
            { class: "error" },
            "目前有遊戲正在同步，同步完成後才可安裝更新。不會在同步期間自動安裝或重啟。",
          ),
        );
      }
    }

    nodes.push(
      h("div", { class: "actions start" }, ...actions, note),
      h("p", { class: "hint" }, "簽章更新僅由使用者主動檢查與確認安裝，不會在背景或同步期間自動套用。"),
    );
    box.replaceChildren(...nodes);
  };

  try {
    show(await updaterApi.status());
  } catch (e) {
    box.replaceChildren(h("h2", {}, "應用程式更新"), h("p", { class: "error" }, String(e)));
  }
}
