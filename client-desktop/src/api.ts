import { invoke } from "@tauri-apps/api/core";

export type Kind = "file" | "directory";

export interface Summary {
  id: string;
  deviceId: string;
  deviceName: string;
  /** completed、conflicted 等伺服器端版本狀態。 */
  status: string;
  pinned: boolean;
  fileCount: number;
  totalBytes: number;
  latestFileModifiedAt: string | null;
  createdAt: string;
  completedAt: string | null;
  /** 寬限期版本預定永久刪除的時間；未進入寬限期時為 null。 */
  purgeAt: string | null;
  /** 沒有備註時為空字串；較舊的伺服器可能沒有這個欄位。 */
  note?: string;
}

export type Status =
  /** `awaitingStart` 表示套用過清單規則，要由使用者明確開始首次同步。 */
  | { state: "noTargets" | "awaitingStart" | "synced" | "held" }
  | { state: "recoveryRequired" }
  | { state: "historyChanged" }
  | { state: "playing"; localOnly: boolean }
  | { state: "syncing"; phase?: "checking" | "upload" | "download" | "applying"; done: number; total: number }
  | { state: "offline"; pending: boolean }
  | { state: "conflict"; conflictId: string }
  /** 伺服器新版已下載到暫存區並驗證，確認遊戲關閉後才以 `choose` 套用。 */
  | { state: "staged"; keys: string[] }
  | { state: "choose"; keys: string[] }
  | { state: "confirmEmpty"; keys: string[]; token: string }
  | { state: "interrupted"; backupId: string | null }
  | { state: "missingBlobs"; message: string }
  /** `pending` 表示這台電腦有還沒同步的內容。 */
  | { state: "archived"; pending: boolean }
  | { state: "error"; message: string };

export interface Game {
  id: string;
  name: string;
  configVersion: number;
  latest: Summary | null;
  openConflictCount: number;
  hasMissingBlobs?: boolean;
  status: Status | null;
  /** 遠端清單已沒有這款遊戲，保留本機遊玩入口直到手動結束。 */
  remoteMissing?: boolean;
  transferId?: string | null;
  autoSync: boolean;
  backupKeep: number;
  /** 封存時間；未封存或伺服器較舊時為 null。 */
  archivedAt: string | null;
  /** 這台電腦目前是只還原到本機、還沒決定上傳的內容。 */
  held: boolean;
  fixed: boolean;
  deferred: boolean;
  progressBackupFailed: boolean;
  lastPlayed: string | null;
  lastCompared: string | null;
  firstOffline: string | null;
  boundTargets: number;
  backupCount: number;
  baseId: string | null;
  /** 歷史版本或同步目標收到變更提示時遞增。 */
  revision: number;
}

export type LibraryFilter = "all" | "recent" | "attention" | "archived";

export function overdue(game: Game, now = Date.now()): boolean {
  const since = game.lastCompared ?? game.firstOffline;
  return game.autoSync && !!since && now - Date.parse(since) > 86_400_000;
}

export function filterGames(games: Game[], filter: LibraryFilter, now = Date.now()): Game[] {
  const archived = (g: Game) => !!g.archivedAt || g.status?.state === "archived";
  if (filter === "archived") return games.filter(archived);
  if (filter === "recent") return games.filter(g => !archived(g) && g.lastPlayed)
    .sort((a, b) => Date.parse(b.lastPlayed!) - Date.parse(a.lastPlayed!));
  if (filter === "attention") return games.filter(g => {
    const status = g.status?.state;
    if (g.remoteMissing || g.progressBackupFailed || status === "recoveryRequired" || status === "interrupted") return true;
    return !archived(g) && (g.deferred || g.boundTargets === 0 || g.openConflictCount > 0 ||
      g.hasMissingBlobs || overdue(g, now) || (g.status?.state === "offline" && g.status.pending) ||
      ["historyChanged", "conflict", "choose", "staged", "confirmEmpty", "missingBlobs", "error", "awaitingStart"].includes(status ?? ""));
  });
  return [...games].sort((a, b) => Number(archived(a)) - Number(archived(b)));
}

export interface DeletedGame {
  id: string;
  name: string;
  deletedAt: string;
}

export interface Device {
  id: string;
  name: string;
  platform: "windows" | "linux" | "android";
  lastSeenAt: string;
}

export interface Storage {
  status: "ok" | "low_space" | "unavailable";
  usedBytes: number;
  freeBytes: number;
  totalBytes: number;
  /** 配額上限，null 為無限制；較舊的伺服器沒有這兩個欄位。 */
  quotaBytes?: number | null;
  quotaUsedBytes?: number;
}

export function backgroundLimit(text: string): number {
  if (!/^\d+$/.test(text) || Number(text) > 0xffff_ffff) throw new Error("背景限速請輸入非負整數（KiB/s），0 表示不限速。");
  return Number(text);
}

export interface AppState {
  backgroundKib: number;
  loggedIn: boolean;
  server: string;
  username: string;
  deviceId: string;
  deviceName: string;
  offline: string | null;
  watcherError: string | null;
  games: Game[];
}

export interface Target {
  id: string;
  key: string;
  kind: Kind;
  includePatterns: string[];
  excludePatterns: string[];
  path: string | null;
}

export function setupTargets(targets: Target[]): Target[] {
  return [...targets].sort((a, b) => Number(!!a.path) - Number(!!b.path));
}

export interface FileEntry {
  path: string;
  modifiedAt: string;
  size: number;
}

export type Diffs = Record<string, { added: FileEntry[]; changed: FileEntry[]; removed: FileEntry[] }>;

/** 相反方向的變動：改以這台電腦為準時，伺服器會有的變動。 */
export const reverseDiffs = (targets: Diffs): Diffs =>
  Object.fromEntries(
    Object.entries(targets).map(([key, d]) => [key, { added: d.removed, changed: d.changed, removed: d.added }]),
  );

export type Source = { type: "snapshot" | "backup"; id: string };
/** 版本中的一個檔案；`path` 必須是該版本清單中的原字串，單一檔案的目標為 `.`。 */
export type FileSource = { snapshotId: string; targetKey: string; path: string };

export interface Preview {
  token: string;
  targets: Diffs;
}

/** previewCurrent 把每個本機檔案列在 added，不能拿伺服器版本的差異數代替本機檔案總數。 */
export function localSummary(current: Preview, shown: string, keys: string[]) {
  // 選版的完整確認碼另綁定來源。這裡只核對本機摘要，送出時仍傳完整確認碼。
  if (shown.split(":", 1)[0] !== current.token || keys.some(key => !Object.hasOwn(current.targets, key))) {
    throw new Error("本機存檔或位置已改變，請重新比對。");
  }
  let count = 0;
  let bytes = 0;
  let saved: string | null = null;
  for (const key of keys) {
    for (const file of current.targets[key].added) {
      count++;
      bytes += file.size;
      if (saved === null || Date.parse(saved) < Date.parse(file.modifiedAt)) saved = file.modifiedAt;
    }
  }
  return { count, bytes, saved };
}

export type FirstSyncAction = "none" | "upload" | "download" | "choose" | "confirmEmpty" | "conflict";

/** 開始首次同步前給使用者看的內容；取得它不代表同意開始。 */
export interface FirstSync {
  token: string;
  targets: { key: string; path: string; files: number; bytes: number; action: FirstSyncAction }[];
  /** 這台電腦還沒設定位置的目標，不包含在這次同步。 */
  unbound: string[];
  /** 目前為本機還原保留狀態；解除等待後不會立即傳輸，會回到保留狀態由使用者決定。 */
  held: boolean;
}

export interface Conflict {
  id: string;
  local: Summary;
  latest: Summary;
  targets: Diffs;
}

export interface Backup {
  id: string;
  createdAt: string;
  reason: "download" | "restore" | "play";
  pinned: boolean;
}

export function backupMatchLabel(match: boolean | null | undefined) {
  if (match === undefined) return "尚未核對";
  if (match === null) return "無法核對";
  return match ? "與最新版相符" : "與最新版不同，可能含未上傳進度";
}

// 清單由新到舊。只有存檔核心才能在清理時驗證另一份副本是否真的可還原。
export function retentionCandidates(backups: Backup[], keep: number): Backup[] {
  return backups.filter(backup => !backup.pinned).slice(keep);
}

export function checkRetentionPreview(backups: Backup[], keep: number, shown: Backup[]) {
  const current = retentionCandidates(backups, keep);
  if (current.length !== shown.length || current.some((row, index) => row.id !== shown[index].id)) {
    throw new Error("本機備份已變更，請重新確認保留清單。");
  }
}

export interface Retention {
  maxSnapshots: number;
  keepDailyDays: number;
}

export type HistoryStatus = "completed" | "conflicted" | "trashed";

/** 對應 src-tauri/src/main.rs 的命令。 */
export const api = {
  state: () => invoke<AppState>("state"),
  login: (server: string, username: string, password: string, deviceName: string) =>
    invoke<void>("login", { server, username, password, deviceName }),
  logout: () => invoke<void>("logout"),
  changePassword: (current: string, next: string) => invoke<void>("change_password", { current, new: next }),
  devices: () => invoke<{ devices: Device[] }>("devices"),
  revokeDevice: (deviceId: string) => invoke<void>("revoke_device", { deviceId }),
  storage: () => invoke<Storage>("storage"),
  autostart: () => invoke<boolean>("autostart"),
  setBackgroundLimit: (kib: number) => invoke<void>("set_background_limit", { kib }),
  setAutostart: (enabled: boolean) => invoke<void>("set_autostart", { enabled }),
  exportDiagnostics: () => invoke<boolean>("export_diagnostics"),
  createGame: (name: string) => invoke<Game>("create_game", { name }),
  updateGame: (gameId: string, name: string) => invoke<Game>("update_game", { gameId, name }),
  deleteGame: (gameId: string) => invoke<void>("delete_game", { gameId }),
  deletedGames: () => invoke<DeletedGame[]>("deleted_games"),
  restoreGame: (gameId: string) => invoke<void>("restore_game", { gameId }),
  targets: (gameId: string) => invoke<Target[]>("targets", { gameId }),
  pickPath: (kind: Kind) => invoke<string | null>("pick_path", { kind }),
  addTarget: (gameId: string, key: string, kind: Kind, path: string) =>
    invoke<void>("add_target", { gameId, key, kind, path }),
  bindTarget: (gameId: string, target: Target, path: string) =>
    invoke<void>("bind_target", { gameId, target, path }),
  unbindTarget: (gameId: string, targetId: string) => invoke<void>("unbind_target", { gameId, targetId }),
  updateTarget: (gameId: string, targetId: string, include: string[], exclude: string[]) =>
    invoke<void>("update_target", { gameId, targetId, include, exclude }),
  deleteTarget: (gameId: string, targetId: string) => invoke<void>("delete_target", { gameId, targetId }),
  /** `confirmEmpty` 是畫面上 `confirmEmpty` 狀態的 token。 */
  cancelTransfer: (gameId: string, transferId: string) => invoke<boolean>("cancel_transfer", { gameId, transferId }),
  sync: (gameId: string, confirmEmpty?: string) => invoke<Status>("sync", { gameId, confirmEmpty }),
  repair: (gameId: string) => invoke<Status>("repair", { gameId }),
  recoverConfirmed: (gameId: string) => invoke<Status>("recover_confirmed", { gameId }),
  keepInterrupted: (gameId: string, token: string) => invoke<Status>("keep_interrupted", { gameId, token }),
  previewHeld: (gameId: string) => invoke<Preview & { latestId: string | null }>("preview_held", { gameId }),
  uploadHeld: (gameId: string, token: string) => invoke<Status>("upload_held", { gameId, token }),
  setOptions: (gameId: string, autoSync: boolean, backupKeep: number) =>
    invoke<void>("set_options", { gameId, autoSync, backupKeep }),
  retention: (gameId: string) => invoke<Retention>("retention", { gameId }),
  setRetention: (gameId: string, value: Retention) => invoke<Retention>("set_retention", { gameId, value }),
  history: (gameId: string, page: number, status: HistoryStatus = "completed") =>
    invoke<{ snapshots: Summary[]; meta: { totalPages: number } }>("history", { gameId, page, status }),
  compareBackups: (gameId: string) => invoke<Record<string, boolean | null>>("compare_backups", { gameId }),
  backups: (gameId: string) => invoke<Backup[]>("backups", { gameId }),
  pin: (source: Source, pinned: boolean) => invoke<void>("pin", { source, pinned }),
  preview: (gameId: string, source: Source) => invoke<Preview>("preview", { gameId, source }),
  /** 沒有版本可比較時，列出目前的本機檔案。 */
  previewCurrent: (gameId: string) => invoke<Preview>("preview_current", { gameId }),
  restore: (gameId: string, source: Source, token: string) =>
    invoke<Status>("restore", { gameId, source, token }),
  previewHistory: (gameId: string) =>
    invoke<Preview & { latestId: string | null }>("preview_history", { gameId }),
  chooseHistory: (gameId: string, token: string, useRemote: boolean) =>
    invoke<Status>("choose_history", { gameId, token, useRemote }),
  setDeferred: (gameId: string, deferred: true) => invoke<void>("set_deferred", { gameId, deferred }),
  reviewResume: (gameId: string, token: string | null) =>
    invoke<(Preview & { latestId: string | null }) | null>("review_resume", { gameId, token }),
  setFixed: (gameId: string, fixed: boolean) => invoke<void>("set_fixed", { gameId, fixed }),
  previewPlay: (gameId: string) => invoke<{
    token: string; offline: boolean; differs: boolean; revision: number | null;
    occupant: { deviceName: string; expiresAt: string } | null;
  }>("preview_play", { gameId }),
  startPlay: (gameId: string, token: string, takeOver: boolean) =>
    invoke<void>("start_play", { gameId, token, takeOver }),
  endPlay: (gameId: string) => invoke<Status>("end_play", { gameId }),
  backupPlayLocal: (gameId: string) => invoke<void>("backup_play_local", { gameId }),
  endPlayLocal: (gameId: string) => invoke<void>("end_play_local", { gameId }),
  exportPlayBackup: (gameId: string, backupId: string) => invoke<boolean>("export_play_backup", { gameId, backupId }),
  firstSync: (gameId: string) => invoke<FirstSync>("first_sync", { gameId }),
  startFirstSync: (gameId: string, token: string) => invoke<Status>("start_first_sync", { gameId, token }),
  choose: (gameId: string, keys: string[], useRemote: boolean, snapshotId: string, token: string) =>
    invoke<Status>("choose", { gameId, keys, useRemote, snapshotId, token }),
  publish: (gameId: string, snapshotId: string, expectedLatest: string) =>
    invoke<Status>("publish", { gameId, snapshotId, expectedLatest }),
  /** 關閉自動同步的遊戲只解除封存、不同步，回傳 null。 */
  setArchived: (gameId: string, archived: boolean) => invoke<Status | null>("set_archived", { gameId, archived }),
  setNote: (snapshotId: string, note: string) => invoke<void>("set_note", { snapshotId, note }),
  /** 回傳匯出內容涵蓋的目標；取消選擇位置時為 null。 */
  exportSnapshot: (snapshotId: string, fileName: string) =>
    invoke<string[] | null>("export_snapshot", { snapshotId, fileName }),
  snapshotFiles: (snapshotId: string) => invoke<Record<string, FileEntry[]>>("snapshot_files", { snapshotId }),
  previewFile: (gameId: string, source: FileSource) => invoke<Preview>("preview_file", { gameId, source }),
  /** `token` 必須來自同一個 `source` 的 `previewFile`。 */
  restoreFile: (gameId: string, source: FileSource, token: string) =>
    invoke<Status>("restore_file", { gameId, source, token }),
  conflicts: (gameId: string) =>
    invoke<{ localConflictId: string | null; conflicts: Conflict[] }>("conflicts", { gameId }),
  resolve: (gameId: string, conflictId: string, keepLocal: boolean, expectedLatest: string) =>
    invoke<Status>("resolve", { gameId, conflictId, keepLocal, expectedLatest }),
};
