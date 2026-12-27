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
}

export type Status =
  | { state: "noTargets" | "synced" | "held" }
  | { state: "syncing"; done: number; total: number }
  | { state: "offline"; pending: boolean }
  | { state: "conflict"; conflictId: string }
  | { state: "choose"; keys: string[] }
  | { state: "confirmEmpty"; keys: string[]; token: string }
  | { state: "interrupted"; backupId: string | null }
  | { state: "missingBlobs"; message: string }
  | { state: "error"; message: string };

export interface Game {
  id: string;
  name: string;
  configVersion: number;
  latest: Summary | null;
  openConflictCount: number;
  hasMissingBlobs?: boolean;
  status: Status | null;
  autoSync: boolean;
  backupKeep: number;
  /** 歷史版本或同步目標收到變更提示時遞增。 */
  revision: number;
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
}

export interface AppState {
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

export interface FileEntry {
  path: string;
  size: number;
}

export type Diffs = Record<string, { added: FileEntry[]; changed: FileEntry[]; removed: FileEntry[] }>;
export type Source = { type: "snapshot" | "backup"; id: string };

export interface Preview {
  token: string;
  targets: Diffs;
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
  reason: "download" | "restore";
  pinned: boolean;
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
  setAutostart: (enabled: boolean) => invoke<void>("set_autostart", { enabled }),
  exportDiagnostics: () => invoke<boolean>("export_diagnostics"),
  createGame: (name: string) => invoke<Game>("create_game", { name }),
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
  sync: (gameId: string, confirmEmpty?: string) => invoke<Status>("sync", { gameId, confirmEmpty }),
  repair: (gameId: string) => invoke<Status>("repair", { gameId }),
  keepInterrupted: (gameId: string, token: string) => invoke<Status>("keep_interrupted", { gameId, token }),
  uploadHeld: (gameId: string) => invoke<Status>("upload_held", { gameId }),
  setOptions: (gameId: string, autoSync: boolean, backupKeep: number) =>
    invoke<void>("set_options", { gameId, autoSync, backupKeep }),
  retention: (gameId: string) => invoke<Retention>("retention", { gameId }),
  setRetention: (gameId: string, value: Retention) => invoke<Retention>("set_retention", { gameId, value }),
  history: (gameId: string, page: number, status: HistoryStatus = "completed") =>
    invoke<{ snapshots: Summary[]; meta: { totalPages: number } }>("history", { gameId, page, status }),
  backups: (gameId: string) => invoke<Backup[]>("backups", { gameId }),
  pin: (source: Source, pinned: boolean) => invoke<void>("pin", { source, pinned }),
  preview: (gameId: string, source: Source) => invoke<Preview>("preview", { gameId, source }),
  /** 沒有版本可比較時，列出目前的本機檔案。 */
  previewCurrent: (gameId: string) => invoke<Preview>("preview_current", { gameId }),
  restore: (gameId: string, source: Source, token: string) =>
    invoke<Status>("restore", { gameId, source, token }),
  choose: (gameId: string, keys: string[], useRemote: boolean, snapshotId: string, token: string) =>
    invoke<Status>("choose", { gameId, keys, useRemote, snapshotId, token }),
  publish: (gameId: string, snapshotId: string, expectedLatest: string) =>
    invoke<Status>("publish", { gameId, snapshotId, expectedLatest }),
  conflicts: (gameId: string) =>
    invoke<{ localConflictId: string | null; conflicts: Conflict[] }>("conflicts", { gameId }),
  resolve: (gameId: string, conflictId: string, keepLocal: boolean, expectedLatest: string) =>
    invoke<Status>("resolve", { gameId, conflictId, keepLocal, expectedLatest }),
};
