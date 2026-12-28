import { invoke } from "@tauri-apps/api/core";
import type { Kind } from "./api";

export type Platform = "windows" | "linux";
export type Runtime = "native" | "proton";
export type EntryKind = "game" | "engine";

export type SourceKind =
  | "official_support"
  | "official_wiki"
  | "official_forum"
  | "official_store"
  | "runtime_source"
  | "community_reference";

export type LocationBase =
  | "user_profile"
  | "documents"
  | "app_data"
  | "local_app_data"
  | "home"
  | "xdg_data_home"
  | "game_root"
  | "proton_user";

export interface SourceReference {
  url: string;
  title: string;
  kind: SourceKind;
  verifiedAt: string;
}

export interface TargetTemplate {
  key: string;
  kind: Kind;
  relativePath: string;
  includePatterns: string[];
  excludePatterns: string[];
}

export interface RuleProfile {
  id: string;
  platforms: Platform[];
  runtime: Runtime;
  base: LocationBase;
  anchorPath: string;
  markers: string[];
  installDirNames: string[];
  targets: TargetTemplate[];
  note?: string;
}

export interface CatalogGame {
  id: string;
  name: string;
  aliases: string[];
  engine?: string;
  kind: EntryKind;
  steamAppId?: number;
  sources: SourceReference[];
  profiles: RuleProfile[];
}

export type CatalogSource = "server_fresh" | "server_cache" | "builtin";

export type CatalogFallbackReason =
  | "not_logged_in"
  | "offline"
  | "server_unsupported"
  | "invalid_server_catalog"
  | "server_error";

export interface CatalogSummary {
  platform: Platform;
  source: CatalogSource;
  revision: number;
  gameCount: number;
  fallbackReason: CatalogFallbackReason | null;
  notice: string | null;
}

export interface PaginationMeta {
  total: number;
  page: number;
  perPage: number;
  totalPages: number;
}

export interface CatalogSearchItem {
  entryId: string | null;
  entryVersion: number | null;
  game: CatalogGame;
}

export interface CatalogSearchView {
  mode: "server" | "local";
  source: CatalogSource;
  revision: number;
  items: CatalogSearchItem[];
  meta: PaginationMeta;
  notice: string | null;
}

export interface DetectionWarning {
  path: string | null;
  message: string;
}

export interface SuggestedTarget {
  key: string;
  kind: Kind;
  localPath: string;
  includePatterns: string[];
  excludePatterns: string[];
  available: boolean;
  selected: boolean;
  matchedFiles: number;
  matchedBytes: number;
  scanTruncated: boolean;
  overlapPaths: string[];
  warnings: string[];
}

export interface GameSuggestion {
  catalogId: string;
  catalogRevision: number;
  catalogName: string;
  suggestedName: string;
  entryKind: EntryKind;
  engine: string | null;
  steamAppId: number | null;
  profileId: string;
  platform: Platform;
  runtime: Runtime;
  anchor: string;
  matchedMarkers: string[];
  missingMarkers: string[];
  sources: SourceReference[];
  note: string | null;
  targets: SuggestedTarget[];
}

export interface DetectionReport {
  platform: Platform;
  suggestions: GameSuggestion[];
  warnings: DetectionWarning[];
}

export interface CatalogDetectView {
  source: CatalogSource;
  revision: number;
  report: DetectionReport;
  notice: string | null;
}

export interface DraftTarget {
  key: string;
  kind: Kind;
  localPath: string;
  includePatterns: string[];
  excludePatterns: string[];
  selected: boolean;
}

export interface ConfirmationDraft {
  catalogId: string;
  catalogRevision: number;
  gameName: string;
  targets: DraftTarget[];
}

export interface TargetInspection {
  key: string;
  available: boolean;
  overlapPaths: string[];
  selected: boolean;
  /** 阻擋確認的問題。 */
  messages: string[];
  /** 依草稿目前的路徑與規則統計。 */
  matchedFiles: number;
  matchedBytes: number;
  scanTruncated: boolean;
  /** 不阻擋確認的提醒。 */
  warnings: string[];
}

export interface DraftInspectionView {
  targets: TargetInspection[];
  conflictingKeys: string[];
  existingGameBlocked: string | null;
  gameWarnings: string[];
  canConfirm: boolean;
}

export interface ConfirmedTarget {
  key: string;
  kind: Kind;
  localPath: string;
  includePatterns: string[];
  excludePatterns: string[];
}

export interface ConfirmedPlanView {
  token: string;
  catalogId: string;
  catalogRevision: number;
  gameName: string;
  existingGameId: string | null;
  existingGameName: string | null;
  targets: ConfirmedTarget[];
  /** 鎖定計劃時重新統計的結果，只含勾選的目標。 */
  inspections: TargetInspection[];
  requiresFirstLinkConfirmation: boolean;
}

export interface AppliedTarget {
  targetId: string;
  key: string;
  localPath: string;
}

export interface ApplyReport {
  gameId: string;
  createdGame: boolean;
  applied: AppliedTarget[];
  requiresFirstLinkConfirmation: boolean;
}

export type ApplyStage =
  | "validate"
  | "list_existing_targets"
  | "create_game"
  | "create_target"
  | "update_rules"
  | "bind_target";

export interface FailedTarget {
  key: string;
  localPath: string;
  remoteTargetId: string | null;
}

export interface ApplyFailureView {
  stage: ApplyStage;
  message: string;
  gameId: string | null;
  createdGame: boolean;
  partial: boolean;
  /** 建立請求已送出但沒有收到明確結果，伺服器可能已建立該項目。 */
  uncertain: boolean;
  /** 整款遊戲已停下來等使用者開始首次同步；為 false 時既有遊戲照常同步。 */
  awaitingStart: boolean;
  applied: AppliedTarget[];
  createdTargetIds: string[];
  failedTarget: FailedTarget | null;
  pending: string[];
}

export interface ApplyOutcomeView {
  ok: boolean;
  report: ApplyReport | null;
  failure: ApplyFailureView | null;
}

export type SubmissionStatus = "pending" | "approved" | "rejected";

export interface SubmissionPreview {
  game: CatalogGame;
  prettyJson: string;
  byteLen: number;
  maxBytes: number;
  privacyChecks: string[];
}

export interface CatalogSubmission {
  id: string;
  game: CatalogGame;
  status: SubmissionStatus;
  reviewNote: string;
  catalogEntryId: string | null;
  createdAt: string;
  reviewedAt: string | null;
}

export interface CatalogSubmissionPage {
  submissions: CatalogSubmission[];
  meta: PaginationMeta;
}

/** 對應 src-tauri/src/catalog_ui.rs 的 Tauri 命令。 */
export const catalogApi = {
  sync: (forceRefresh = false) => invoke<CatalogSummary>("catalog_sync", { forceRefresh }),
  search: (query: string, onlyCurrentPlatform = true, page = 1, perPage = 20) =>
    invoke<CatalogSearchView>("catalog_search", { query, onlyCurrentPlatform, page, perPage }),
  detect: (gameRoots: string[], libraryRoots: string[]) =>
    invoke<CatalogDetectView>("catalog_detect", { gameRoots, libraryRoots }),
  previewAnchor: (gameId: string, profileId: string, anchor: string | null) =>
    invoke<GameSuggestion>("catalog_preview_anchor", { gameId, profileId, anchor }),
  inspectDraft: (draft: ConfirmationDraft, existingGameId: string | null) =>
    invoke<DraftInspectionView>("catalog_inspect_draft", { draft, existingGameId }),
  confirmDraft: (draft: ConfirmationDraft, existingGameId: string | null, existingGameName: string | null) =>
    invoke<ConfirmedPlanView>("catalog_confirm_draft", { draft, existingGameId, existingGameName }),
  discardPlan: (token: string) => invoke<void>("catalog_discard_plan", { token }),
  applyPlan: (token: string) => invoke<ApplyOutcomeView>("catalog_apply_plan", { token }),
  previewSubmission: (game: CatalogGame) => invoke<SubmissionPreview>("catalog_preview_submission", { game }),
  submitGame: (game: CatalogGame) => invoke<CatalogSubmission>("catalog_submit_game", { game }),
  mySubmissions: (status: SubmissionStatus | null, page = 1, perPage = 20) =>
    invoke<CatalogSubmissionPage>("catalog_my_submissions", { status, page, perPage }),
};
