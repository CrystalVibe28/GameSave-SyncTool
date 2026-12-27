//! 唯讀的平台存檔路徑偵測、清單搜尋後的手動路徑預覽與規則建議。
//!
//! 只讀取 `DetectionContext` 指定的基底與已授權搜尋根目錄，不跟隨子目錄 symlink，
//! 不建立目錄、不寫檔，也不建立或修改伺服器同步目標。

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::catalog::{
    Catalog, CatalogGame, EntryKind, LocationBase, Platform, RuleProfile, Runtime, SourceReference,
};
use crate::manifest::fold;
use crate::scanner::{Kind, Rules};
use crate::store::Store;
use crate::{Error, Result};

const MAX_LIBRARY_CHILDREN: usize = 4096;
const MAX_VDF_BYTES: u64 = 2 * 1024 * 1024;
const MAX_MEASURE_FILES: usize = 20_000;
const MAX_MEASURE_VISITED: usize = 50_000;
const MAX_MEASURE_DEPTH: usize = 16;

/// 執行偵測時使用的已授權路徑與環境資訊。所有欄位都可覆寫，方便 GUI 選擇資料夾與測試。
#[derive(Clone, Debug)]
pub struct DetectionContext {
    pub platform: Platform,
    pub user_profile: Option<PathBuf>,
    pub documents: Option<PathBuf>,
    pub app_data: Option<PathBuf>,
    pub local_app_data: Option<PathBuf>,
    pub home: Option<PathBuf>,
    pub xdg_data_home: Option<PathBuf>,
    /// Steam 安裝根目錄（底下有 `steamapps`）；會自動讀取其中的 `libraryfolders.vdf`。
    pub steam_roots: Vec<PathBuf>,
    /// 直接視為遊戲根目錄的候選（不再往下遞迴搜尋子資料夾名稱）。
    pub game_roots: Vec<PathBuf>,
    /// 只掃描其「第一層子目錄」作為遊戲根目錄候選的遊戲庫父目錄。
    pub library_roots: Vec<PathBuf>,
    pub include_proton: bool,
}

impl DetectionContext {
    pub fn for_platform(platform: Platform) -> Self {
        let home = env_abs_path("HOME");
        let user_profile = match platform {
            Platform::Windows => env_abs_path("USERPROFILE").or_else(|| home.clone()),
            Platform::Linux => home.clone(),
        };
        let documents = user_profile.as_ref().map(|p| p.join("Documents"));
        let app_data = if platform == Platform::Windows {
            env_abs_path("APPDATA")
                .or_else(|| user_profile.as_ref().map(|p| p.join("AppData").join("Roaming")))
        } else {
            None
        };
        let local_app_data = if platform == Platform::Windows {
            env_abs_path("LOCALAPPDATA")
                .or_else(|| user_profile.as_ref().map(|p| p.join("AppData").join("Local")))
        } else {
            None
        };
        let xdg_data_home = if platform == Platform::Linux {
            env_abs_path("XDG_DATA_HOME").or_else(|| home.as_ref().map(|p| p.join(".local").join("share")))
        } else {
            None
        };
        let mut steam_roots = Vec::new();
        if platform == Platform::Linux {
            if let Some(home) = &home {
                steam_roots.push(home.join(".local/share/Steam"));
                steam_roots.push(home.join(".steam/steam"));
                steam_roots.push(home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"));
            }
        } else if cfg!(target_os = "windows") {
            steam_roots.push(PathBuf::from(r"C:\Program Files (x86)\Steam"));
        }
        Self {
            platform,
            user_profile,
            documents,
            app_data,
            local_app_data,
            home,
            xdg_data_home,
            steam_roots,
            game_roots: Vec::new(),
            library_roots: Vec::new(),
            include_proton: platform == Platform::Linux,
        }
    }
}

impl Default for DetectionContext {
    fn default() -> Self {
        Self::for_platform(Platform::current())
    }
}

fn env_abs_path(name: &str) -> Option<PathBuf> {
    let value = std::env::var_os(name)?;
    if value.is_empty() {
        return None;
    }
    let path = PathBuf::from(value);
    path.is_absolute().then_some(path)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExistingBinding {
    pub game_id: Option<String>,
    pub target_id: Option<String>,
    pub path: PathBuf,
    pub kind: Kind,
}

/// 從本機 store 讀取目前已綁定的路徑，供建議階段標示重疊；綁定時 `Engine` 仍會再檢查一次。
pub fn local_existing_bindings(store: &Store) -> Result<Vec<ExistingBinding>> {
    #[derive(Deserialize)]
    struct StoredTarget {
        kind: Kind,
    }

    store
        .all_paths()?
        .into_iter()
        .map(|(game_id, row)| {
            let stored: StoredTarget = serde_json::from_str(&row.target)?;
            Ok(ExistingBinding {
                game_id: Some(game_id),
                target_id: Some(row.target_id),
                path: row.path,
                kind: stored.kind,
            })
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DetectionWarning {
    pub path: Option<PathBuf>,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SuggestedTarget {
    pub key: String,
    pub kind: Kind,
    pub local_path: PathBuf,
    pub include_patterns: Vec<String>,
    pub exclude_patterns: Vec<String>,
    /// 目前位置是否符合 `Engine` 的綁定條件（絕對路徑、類型相符、長度合法）。
    pub available: bool,
    /// 建議是否預設勾選；不代表已綁定，仍需使用者確認。
    pub selected: bool,
    pub matched_files: u64,
    pub matched_bytes: u64,
    pub scan_truncated: bool,
    pub overlap_paths: Vec<PathBuf>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GameSuggestion {
    pub catalog_id: String,
    pub catalog_revision: u64,
    pub catalog_name: String,
    pub suggested_name: String,
    pub entry_kind: EntryKind,
    pub engine: Option<String>,
    pub steam_app_id: Option<u32>,
    pub profile_id: String,
    pub platform: Platform,
    pub runtime: Runtime,
    pub anchor: PathBuf,
    pub matched_markers: Vec<String>,
    pub missing_markers: Vec<String>,
    pub sources: Vec<SourceReference>,
    pub note: Option<String>,
    pub targets: Vec<SuggestedTarget>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DetectionReport {
    pub platform: Platform,
    pub suggestions: Vec<GameSuggestion>,
    pub warnings: Vec<DetectionWarning>,
}

pub struct Detector<'a> {
    catalog: &'a Catalog,
}

impl<'a> Detector<'a> {
    /// 建立前再次驗證清單，確保直接以 struct 建構的外部清單也符合路徑與 glob 規範。
    pub fn new(catalog: &'a Catalog) -> Result<Self> {
        catalog.validate()?;
        Ok(Self { catalog })
    }

    pub fn catalog(&self) -> &'a Catalog {
        self.catalog
    }

    /// 自動偵測目前平台已存在的遊戲存檔位置並產生規則建議（純唯讀）。
    pub fn detect(&self, context: &DetectionContext, existing: &[ExistingBinding]) -> DetectionReport {
        let mut report = DetectionReport {
            platform: context.platform,
            suggestions: Vec::new(),
            warnings: Vec::new(),
        };
        let steam_libraries = steam_libraries(context, &mut report.warnings);

        for game in &self.catalog.games {
            for profile in &game.profiles {
                if !profile.platforms.contains(&context.platform) {
                    continue;
                }
                if profile.runtime == Runtime::Proton && (!context.include_proton || context.platform != Platform::Linux) {
                    continue;
                }
                for resolved in self.resolve_anchors(game, profile, context, &steam_libraries, &mut report.warnings) {
                    if let Ok(suggestion) = build_suggestion(
                        game,
                        self.catalog.revision,
                        profile,
                        context.platform,
                        &resolved.anchor,
                        resolved.game_root.as_deref(),
                        existing,
                    ) {
                        report.suggestions.push(suggestion);
                    }
                }
            }
        }

        report.suggestions.sort_by(|a, b| {
            a.suggested_name
                .cmp(&b.suggested_name)
                .then_with(|| a.catalog_id.cmp(&b.catalog_id))
                .then_with(|| a.profile_id.cmp(&b.profile_id))
                .then_with(|| a.anchor.cmp(&b.anchor))
        });
        report
    }

    /// 使用者在搜尋清單後手動指定目錄時產生預覽；缺少 marker 只顯示警告，不阻擋預覽。
    ///
    /// `game_root` 規則的 `anchor` 是遊戲資料夾，會接上 `anchorPath`，與自動偵測一致；
    /// 其他 base 的 `anchor` 就是存檔基準資料夾本身。
    pub fn preview_anchor(
        &self,
        game_id: &str,
        profile_id: &str,
        platform: Platform,
        anchor: &Path,
        existing: &[ExistingBinding],
    ) -> Result<GameSuggestion> {
        let game = self
            .catalog
            .game(game_id)
            .ok_or_else(|| Error::Invalid(format!("清單中找不到遊戲：{game_id}")))?;
        let profile = game
            .profile(profile_id)
            .ok_or_else(|| Error::Invalid(format!("遊戲 {game_id} 找不到規則 profile：{profile_id}")))?;
        if !profile.platforms.contains(&platform) {
            return Err(Error::Invalid(format!("profile {profile_id} 不適用於指定平台")));
        }
        if profile.runtime == Runtime::Proton && platform != Platform::Linux {
            return Err(Error::Invalid("Proton profile 只能用於 Linux".into()));
        }

        if profile.base == LocationBase::GameRoot {
            let resolved = join_rel(anchor, &profile.anchor_path);
            return build_suggestion(game, self.catalog.revision, profile, platform, &resolved, Some(anchor), existing);
        }
        build_suggestion(game, self.catalog.revision, profile, platform, anchor, None, existing)
    }

    fn resolve_anchors(
        &self,
        game: &CatalogGame,
        profile: &RuleProfile,
        context: &DetectionContext,
        steam_libraries: &[PathBuf],
        warnings: &mut Vec<DetectionWarning>,
    ) -> Vec<ResolvedAnchor> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();

        if profile.base == LocationBase::GameRoot {
            let mut candidates: BTreeMap<String, PathBuf> = BTreeMap::new();
            for root in &context.game_roots {
                add_existing_root(root, &mut candidates, warnings, true);
            }
            // 除了呼叫端指定的 library_roots，也掃描各 Steam 遊戲庫的 steamapps/common 第一層，
            // 讓 Steam 上已安裝的 MV / MZ 遊戲不需使用者逐一指定資料夾即可被發現。
            let mut library_scan_roots: BTreeMap<String, PathBuf> = BTreeMap::new();
            for root in &context.library_roots {
                library_scan_roots.insert(path_dedupe_key(root), root.clone());
            }
            for steam_lib in steam_libraries {
                let common = steam_lib.join("steamapps").join("common");
                if common.is_dir() {
                    library_scan_roots.entry(path_dedupe_key(&common)).or_insert(common);
                }
            }
            for library in library_scan_roots.into_values() {
                let library = &library;
                let entries = match fs::read_dir(library) {
                    Ok(entries) => entries,
                    Err(err) => {
                        warnings.push(DetectionWarning {
                            path: Some(library.clone()),
                            message: format!("無法讀取遊戲庫目錄：{err}"),
                        });
                        continue;
                    }
                };
                let mut children = Vec::new();
                for entry in entries {
                    match entry {
                        Ok(entry) => match entry.file_type() {
                            Ok(kind) if kind.is_dir() => children.push(entry.path()),
                            _ => {}
                        },
                        Err(err) => warnings.push(DetectionWarning {
                            path: Some(library.clone()),
                            message: format!("讀取遊戲庫項目失敗：{err}"),
                        }),
                    }
                }
                children.sort();
                if children.len() > MAX_LIBRARY_CHILDREN {
                    warnings.push(DetectionWarning {
                        path: Some(library.clone()),
                        message: format!("遊戲庫子目錄超過 {MAX_LIBRARY_CHILDREN} 個，已截斷掃描"),
                    });
                    children.truncate(MAX_LIBRARY_CHILDREN);
                }
                for child in children {
                    if let Ok(canon) = fs::canonicalize(&child) {
                        candidates.entry(path_dedupe_key(&canon)).or_insert(child);
                    }
                }
            }
            for steam_lib in steam_libraries {
                for install_name in &profile.install_dir_names {
                    let dir = steam_lib.join("steamapps").join("common").join(install_name);
                    add_existing_root(&dir, &mut candidates, warnings, false);
                }
            }

            for root in candidates.into_values() {
                let Ok(root_canon) = fs::canonicalize(&root) else {
                    continue;
                };
                let anchor = join_rel(&root, &profile.anchor_path);
                if !anchor_is_within_base(&anchor, &root_canon) {
                    continue;
                }
                let (_, missing) = marker_status(&anchor, &profile.markers);
                if !missing.is_empty() {
                    continue;
                }
                push_unique_anchor(&mut out, &mut seen, anchor, Some(root));
            }
            return out;
        }

        if profile.base == LocationBase::ProtonUser {
            let Some(app_id) = game.steam_app_id else {
                return out;
            };
            for steam_lib in steam_libraries {
                let user_dir = steam_lib
                    .join("steamapps")
                    .join("compatdata")
                    .join(app_id.to_string())
                    .join("pfx")
                    .join("drive_c")
                    .join("users")
                    .join("steamuser");
                let anchor = join_rel(&user_dir, &profile.anchor_path);
                let Ok(user_canon) = fs::canonicalize(&user_dir) else {
                    continue;
                };
                if anchor_is_within_base(&anchor, &user_canon) && marker_status(&anchor, &profile.markers).1.is_empty() {
                    push_unique_anchor(&mut out, &mut seen, anchor, None);
                }
            }
            return out;
        }

        let base = match profile.base {
            LocationBase::UserProfile => context.user_profile.as_ref(),
            LocationBase::Documents => context.documents.as_ref(),
            LocationBase::AppData => context.app_data.as_ref(),
            LocationBase::LocalAppData => context.local_app_data.as_ref(),
            LocationBase::Home => context.home.as_ref(),
            LocationBase::XdgDataHome => context.xdg_data_home.as_ref(),
            LocationBase::GameRoot | LocationBase::ProtonUser => None,
        };
        if let Some(base) = base {
            if let Ok(base_canon) = fs::canonicalize(base) {
                let anchor = join_rel(base, &profile.anchor_path);
                if anchor_is_within_base(&anchor, &base_canon)
                    && marker_status(&anchor, &profile.markers).1.is_empty()
                {
                    push_unique_anchor(&mut out, &mut seen, anchor, None);
                }
            }
        }
        out
    }
}

struct ResolvedAnchor {
    anchor: PathBuf,
    game_root: Option<PathBuf>,
}

fn push_unique_anchor(
    out: &mut Vec<ResolvedAnchor>,
    seen: &mut HashSet<String>,
    anchor: PathBuf,
    game_root: Option<PathBuf>,
) {
    let key = canonical_key(&anchor).unwrap_or_else(|| fold(&anchor.to_string_lossy()).to_string());
    if seen.insert(key) {
        out.push(ResolvedAnchor { anchor, game_root });
    }
}

fn add_existing_root(
    path: &Path,
    candidates: &mut BTreeMap<String, PathBuf>,
    warnings: &mut Vec<DetectionWarning>,
    report_missing: bool,
) {
    match fs::metadata(path) {
        Ok(meta) if meta.is_dir() => {
            if let Ok(canon) = fs::canonicalize(path) {
                candidates.entry(path_dedupe_key(&canon)).or_insert_with(|| path.to_path_buf());
            }
        }
        _ if report_missing => warnings.push(DetectionWarning {
            path: Some(path.to_path_buf()),
            message: "指定的遊戲根目錄不存在或不是資料夾".into(),
        }),
        _ => {}
    }
}

fn path_dedupe_key(path: &Path) -> String {
    if cfg!(windows) {
        fold(&path.to_string_lossy())
    } else {
        path.to_string_lossy().into_owned()
    }
}

fn canonical_key(path: &Path) -> Option<String> {
    fs::canonicalize(path).ok().map(|p| path_dedupe_key(&p))
}

fn anchor_is_within_base(anchor: &Path, base_canon: &Path) -> bool {
    fs::canonicalize(anchor).is_ok_and(|anchor_canon| {
        fs::metadata(&anchor_canon).is_ok_and(|m| m.is_dir()) && anchor_canon.starts_with(base_canon)
    })
}

fn marker_status(anchor: &Path, markers: &[String]) -> (Vec<String>, Vec<String>) {
    let mut matched = Vec::new();
    let mut missing = Vec::new();
    for marker in markers {
        if marker_exists_without_symlink(anchor, marker) {
            matched.push(marker.clone());
        } else {
            missing.push(marker.clone());
        }
    }
    (matched, missing)
}

fn marker_exists_without_symlink(anchor: &Path, marker: &str) -> bool {
    let mut current = anchor.to_path_buf();
    let segments: Vec<&str> = marker.split('/').filter(|s| !s.is_empty()).collect();
    for (index, segment) in segments.iter().enumerate() {
        current.push(segment);
        let Ok(meta) = fs::symlink_metadata(&current) else {
            return false;
        };
        if meta.file_type().is_symlink() {
            return false;
        }
        if index + 1 < segments.len() && !meta.is_dir() {
            return false;
        }
    }
    true
}

fn build_suggestion(
    game: &CatalogGame,
    catalog_revision: u64,
    profile: &RuleProfile,
    platform: Platform,
    anchor: &Path,
    game_root: Option<&Path>,
    existing: &[ExistingBinding],
) -> Result<GameSuggestion> {
    let (matched_markers, missing_markers) = marker_status(anchor, &profile.markers);
    let suggested_name = game_root
        .and_then(|root| root.file_name())
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or(&game.name)
        .to_string();

    let mut targets = Vec::new();
    for template in &profile.targets {
        let local_path = join_rel(anchor, &template.relative_path);
        let mut target_warnings = Vec::new();
        let unavailable_reason = bindability_error(&local_path, template.kind);
        let available = unavailable_reason.is_none();
        if let Some(reason) = unavailable_reason {
            target_warnings.push(reason);
        }
        if !missing_markers.is_empty() {
            target_warnings.push(format!("缺少識別標記：{}", missing_markers.join("、")));
        }

        let mut matched_files = 0;
        let mut matched_bytes = 0;
        let mut scan_truncated = false;
        if available {
            let rules = Rules::new(&template.include_patterns, &template.exclude_patterns)?;
            match template.kind {
                Kind::Directory if local_path.is_dir() => {
                    let measured = measure_directory(&local_path, &rules);
                    matched_files = measured.files;
                    matched_bytes = measured.bytes;
                    scan_truncated = measured.truncated;
                    target_warnings.extend(measured.warnings);
                }
                Kind::File => {
                    if let Ok(meta) = fs::metadata(&local_path) {
                        if meta.is_file() {
                            matched_files = 1;
                            matched_bytes = meta.len();
                        }
                    }
                }
                Kind::Directory => {}
            }
            if matched_files == 0 {
                target_warnings.push("目前沒有符合規則的檔案，確認前請先檢查路徑與過濾條件".into());
            }
            if scan_truncated {
                target_warnings.push("檔案數量或深度超過預估上限，匹配統計僅供參考".into());
            }
        }

        let overlap_paths = overlaps_with_existing(&local_path, existing);
        if !overlap_paths.is_empty() {
            target_warnings.push("與目前已綁定的本機路徑重疊，請先調整或取消重疊目標".into());
        }

        targets.push(SuggestedTarget {
            key: template.key.clone(),
            kind: template.kind,
            local_path,
            include_patterns: template.include_patterns.clone(),
            exclude_patterns: template.exclude_patterns.clone(),
            available,
            selected: available && overlap_paths.is_empty(),
            matched_files,
            matched_bytes,
            scan_truncated,
            overlap_paths,
            warnings: target_warnings,
        });
    }

    Ok(GameSuggestion {
        catalog_id: game.id.clone(),
        catalog_revision,
        catalog_name: game.name.clone(),
        suggested_name,
        entry_kind: game.entry_kind,
        engine: game.engine.clone(),
        steam_app_id: game.steam_app_id,
        profile_id: profile.id.clone(),
        platform,
        runtime: profile.runtime,
        anchor: anchor.to_path_buf(),
        matched_markers,
        missing_markers,
        sources: game.sources.clone(),
        note: profile.note.clone(),
        targets,
    })
}

struct Measurement {
    files: u64,
    bytes: u64,
    visited: usize,
    truncated: bool,
    warnings: Vec<String>,
}

/// 只計算統計資訊，不保留檔名清單、不 hash 檔案，並限制數量與深度避免卡死。
fn measure_directory(root: &Path, rules: &Rules) -> Measurement {
    let mut result = Measurement {
        files: 0,
        bytes: 0,
        visited: 0,
        truncated: false,
        warnings: Vec::new(),
    };
    walk_measure(root, "", 0, rules, &mut result);
    result
}

fn walk_measure(dir: &Path, prefix: &str, depth: usize, rules: &Rules, out: &mut Measurement) {
    if out.truncated {
        return;
    }
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) => {
            out.truncated = true;
            out.warnings.push(format!("無法讀取子目錄 {}：{err}", dir.display()));
            return;
        }
    };
    for entry in entries {
        if out.visited >= MAX_MEASURE_VISITED || out.files as usize >= MAX_MEASURE_FILES {
            out.truncated = true;
            return;
        }
        out.visited += 1;
        let entry = match entry {
            Ok(entry) => entry,
            Err(err) => {
                out.truncated = true;
                out.warnings.push(format!("讀取目錄項目失敗：{err}"));
                return;
            }
        };
        let file_type = match entry.file_type() {
            Ok(kind) => kind,
            Err(err) => {
                out.truncated = true;
                out.warnings.push(format!("讀取檔案類型失敗：{err}"));
                return;
            }
        };
        if file_type.is_symlink() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if fold(&name) == crate::APP_DIR {
            continue;
        }
        let rel = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
        if file_type.is_dir() {
            if depth >= MAX_MEASURE_DEPTH {
                out.truncated = true;
                continue;
            }
            // 目錄本身可能不符合 include（例如 `*.plr`），子檔案仍可能符合；
            // `Rules::allows` 對子檔案會檢查所有父目錄的 exclude，因此這裡只略過 .savehub 與 symlink。
            walk_measure(&entry.path(), &rel, depth + 1, rules, out);
        } else if file_type.is_file() && rules.allows(&rel) {
            match entry.metadata() {
                Ok(meta) => {
                    out.files += 1;
                    out.bytes += meta.len();
                }
                Err(err) => {
                    out.truncated = true;
                    out.warnings.push(format!("無法讀取檔案大小 {}：{err}", rel));
                }
            }
        }
    }
}

pub(crate) fn overlaps_with_existing(path: &Path, existing: &[ExistingBinding]) -> Vec<PathBuf> {
    let mut overlaps: Vec<PathBuf> = existing
        .iter()
        .filter(|binding| paths_overlap(path, &binding.path))
        .map(|binding| binding.path.clone())
        .collect();
    overlaps.sort();
    overlaps.dedup();
    overlaps
}

/// 與 `Engine::check_path` 一致的重疊判斷（大小寫折疊後檢查祖孫或相等路徑）。
pub(crate) fn paths_overlap(a: &Path, b: &Path) -> bool {
    let pa = PathBuf::from(fold(&a.to_string_lossy()));
    let pb = PathBuf::from(fold(&b.to_string_lossy()));
    pa.starts_with(&pb) || pb.starts_with(&pa)
}

/// 對應 `Engine::check_path` 加上 server `localPathHint` 上限；回傳 None 表示可綁定。
pub(crate) fn bindability_error(path: &Path, kind: Kind) -> Option<String> {
    if !path.is_absolute() || path.parent().is_none() {
        return Some("路徑必須是磁碟上的絕對路徑".into());
    }
    let Some(text) = path.to_str() else {
        return Some("路徑不是有效的 Unicode".into());
    };
    if text.chars().count() > 1024 || text.contains('\0') {
        return Some("路徑超過 1024 字元或含有 NUL".into());
    }
    match kind {
        Kind::Directory if !path.is_dir() => Some("資料夾目標不存在或不是資料夾".into()),
        Kind::File if path.is_dir() || !path.parent().is_some_and(Path::is_dir) => {
            Some("檔案目標的所在資料夾不存在，或路徑本身是資料夾".into())
        }
        _ => None,
    }
}

pub(crate) fn join_rel(base: &Path, rel: &str) -> PathBuf {
    rel.split('/').filter(|s| !s.is_empty()).fold(base.to_path_buf(), |p, s| p.join(s))
}

fn steam_libraries(context: &DetectionContext, warnings: &mut Vec<DetectionWarning>) -> Vec<PathBuf> {
    let mut roots: BTreeMap<String, PathBuf> = BTreeMap::new();
    for root in &context.steam_roots {
        if let Ok(canon) = fs::canonicalize(root) {
            if fs::metadata(&canon).is_ok_and(|m| m.is_dir()) {
                roots.entry(path_dedupe_key(&canon)).or_insert_with(|| root.clone());
            }
        }
    }

    let initial: Vec<PathBuf> = roots.values().cloned().collect();
    for root in initial {
        for relative in ["steamapps/libraryfolders.vdf", "config/libraryfolders.vdf"] {
            let vdf_path = root.join(relative);
            let Ok(meta) = fs::metadata(&vdf_path) else {
                continue;
            };
            if meta.len() > MAX_VDF_BYTES {
                warnings.push(DetectionWarning {
                    path: Some(vdf_path.clone()),
                    message: "libraryfolders.vdf 超過 2 MiB，略過解析".into(),
                });
                continue;
            }
            match fs::read_to_string(&vdf_path) {
                Ok(text) => {
                    for library_path in parse_library_vdf(&text) {
                        if !library_path.is_absolute() {
                            continue;
                        }
                        if let Ok(canon) = fs::canonicalize(&library_path) {
                            if fs::metadata(&canon).is_ok_and(|m| m.is_dir()) {
                                roots.entry(path_dedupe_key(&canon)).or_insert(library_path);
                            }
                        }
                    }
                }
                Err(err) => warnings.push(DetectionWarning {
                    path: Some(vdf_path),
                    message: format!("無法讀取 libraryfolders.vdf：{err}"),
                }),
            }
        }
    }
    roots.into_values().collect()
}

/// 從 Valve KeyValues（VDF）文字中擷取 `"path"` 欄位值；忽略其他巢狀欄位與 `//` 註解。
fn parse_library_vdf(text: &str) -> Vec<PathBuf> {
    let chars: Vec<char> = text.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if chars[i] != '"' {
            i += 1;
            continue;
        }
        i += 1;
        let mut token = String::new();
        while i < chars.len() {
            let ch = chars[i];
            if ch == '"' {
                i += 1;
                break;
            }
            if ch == '\\' && i + 1 < chars.len() {
                let next = chars[i + 1];
                if next == '\\' || next == '"' {
                    token.push(next);
                    i += 2;
                    continue;
                }
            }
            token.push(ch);
            i += 1;
        }
        tokens.push(token);
    }

    let mut paths = Vec::new();
    for pair in tokens.windows(2) {
        if pair[0].eq_ignore_ascii_case("path") && !pair[1].is_empty() {
            paths.push(PathBuf::from(&pair[1]));
        }
    }
    paths
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    #[test]
    fn detects_engine_rules_with_correct_filters_and_names() {
        let temp = tempfile::tempdir().unwrap();
        let library = temp.path().join("Games");
        write(&library.join("GameMV/www/js/rpg_core.js"), "//mv");
        write(&library.join("GameMV/www/save/file1.rpgsave"), "1");
        write(&library.join("GameMV/www/save/readme.txt"), "x");

        write(&library.join("GameMZ/js/rmmz_core.js"), "//mz");
        write(&library.join("GameMZ/save/file1.rmmzsave"), "1");
        write(&library.join("GameMZ/save/config.rmmzsave"), "2");
        write(&library.join("GameMZ/save/file1.rmmzsave_"), "backup");

        write(&library.join("GameVA/Data/System.rvdata2"), "sys");
        write(&library.join("GameVA/Save01.rvdata2"), "save");
        write(&library.join("GameVA/sub/Save02.rvdata2"), "nested");

        let mut ctx = DetectionContext::for_platform(Platform::Windows);
        ctx.steam_roots.clear();
        ctx.library_roots = vec![library.clone()];
        let detector = Detector::new(Catalog::builtin().unwrap()).unwrap();
        let report = detector.detect(&ctx, &[]);

        let mv = report.suggestions.iter().find(|s| s.catalog_id == "rpg-maker-mv").unwrap();
        assert_eq!(mv.suggested_name, "GameMV");
        assert_eq!(mv.targets[0].matched_files, 1);
        assert!(mv.targets[0].selected);

        let mz = report.suggestions.iter().find(|s| s.catalog_id == "rpg-maker-mz").unwrap();
        assert_eq!(mz.targets[0].local_path, library.join("GameMZ/save"));
        assert_eq!(mz.targets[0].matched_files, 2);

        let vx = report.suggestions.iter().find(|s| s.catalog_id == "rpg-maker-vx-ace").unwrap();
        assert_eq!(vx.targets[0].matched_files, 1);
    }

    #[test]
    fn finds_proton_saves_in_secondary_steam_library_from_vdf() {
        let temp = tempfile::tempdir().unwrap();
        let steam_root = temp.path().join("Steam");
        let secondary = temp.path().join("Library with space");
        fs::create_dir_all(steam_root.join("steamapps")).unwrap();
        fs::create_dir_all(&secondary).unwrap();
        let vdf = format!("\"libraryfolders\"\n{{\n \"1\"\n {{\n  \"path\"\t\"{}\"\n }}\n}}\n", secondary.display());
        write(&steam_root.join("steamapps/libraryfolders.vdf"), &vdf);

        let save_dir = secondary.join("steamapps/compatdata/1091500/pfx/drive_c/users/steamuser/Saved Games/CD Projekt Red/Cyberpunk 2077/AutoSave-1");
        write(&save_dir.join("sav.dat"), "dat");
        write(&save_dir.join("metadata.9.json"), "{}");
        write(&save_dir.join("screenshot.png"), "png");

        let mut ctx = DetectionContext::for_platform(Platform::Linux);
        ctx.steam_roots = vec![steam_root];
        ctx.include_proton = true;
        let detector = Detector::new(Catalog::builtin().unwrap()).unwrap();
        let report = detector.detect(&ctx, &[]);
        let cyberpunk = report
            .suggestions
            .iter()
            .find(|s| s.catalog_id == "cyberpunk-2077" && s.runtime == Runtime::Proton)
            .unwrap();
        assert_eq!(cyberpunk.targets[0].matched_files, 3);
        assert_eq!(cyberpunk.targets[0].local_path, save_dir.parent().unwrap().to_path_buf());
    }

    #[test]
    fn marks_existing_overlaps_and_parses_vdf_escapes() {
        let temp = tempfile::tempdir().unwrap();
        let mut ctx = DetectionContext::for_platform(Platform::Windows);
        ctx.user_profile = Some(temp.path().join("UserProfile"));
        let gamesaves = ctx
            .user_profile
            .as_ref()
            .unwrap()
            .join("Saved Games/CD Projekt Red/Cyberpunk 2077");
        write(&gamesaves.join("sav.dat"), "1");
        ctx.steam_roots.clear();
        let existing = vec![ExistingBinding {
            game_id: None,
            target_id: None,
            path: gamesaves,
            kind: Kind::Directory,
        }];

        let detector = Detector::new(Catalog::builtin().unwrap()).unwrap();
        let anchor = existing[0].path.clone();
        let suggestion = detector
            .preview_anchor("cyberpunk-2077", "windows-native", Platform::Windows, &anchor, &existing)
            .unwrap();
        assert!(suggestion.targets[0].overlap_paths.len() == 1);
        assert!(!suggestion.targets[0].selected);

        let parsed = parse_library_vdf("\"path\" \"D:\\\\SteamLibrary\" // comment\n\"apps\" { \"1\" \"2\" }");
        assert_eq!(parsed, vec![PathBuf::from("D:\\SteamLibrary")]);
    }

    #[test]
    fn manual_game_root_preview_joins_anchor_path_like_detection() {
        let temp = tempfile::tempdir().unwrap();
        let game_dir = temp.path().join("MyGame");
        write(&game_dir.join("save/marker.txt"), "m");
        write(&game_dir.join("save/slot1.sav"), "123");

        let mut catalog = Catalog::builtin().unwrap().clone();
        catalog.games.retain(|game| game.id == "rpg-maker-mv");
        let profile = &mut catalog.games[0].profiles[0];
        profile.anchor_path = "save".into();
        profile.markers = vec!["marker.txt".into()];
        profile.targets[0].relative_path = String::new();
        profile.targets[0].include_patterns = vec!["*.sav".into()];
        let profile_id = profile.id.clone();

        let detector = Detector::new(&catalog).unwrap();
        let manual = detector
            .preview_anchor("rpg-maker-mv", &profile_id, Platform::Windows, &game_dir, &[])
            .unwrap();
        assert_eq!(manual.targets[0].local_path, game_dir.join("save"));
        assert_eq!(manual.targets[0].matched_files, 1);
        assert!(manual.missing_markers.is_empty());
        assert_eq!(manual.suggested_name, "MyGame");

        let mut ctx = DetectionContext::for_platform(Platform::Windows);
        ctx.steam_roots.clear();
        ctx.game_roots = vec![game_dir];
        assert_eq!(detector.detect(&ctx, &[]).suggestions, vec![manual]);
    }

    #[cfg(unix)]
    #[test]
    fn library_scan_does_not_follow_symlink_children() {
        let temp = tempfile::tempdir().unwrap();
        let outside = temp.path().join("Outside");
        write(&outside.join("www/js/rpg_core.js"), "//mv");
        write(&outside.join("www/save/a.rpgsave"), "a");
        let library = temp.path().join("Library");
        fs::create_dir_all(&library).unwrap();
        std::os::unix::fs::symlink(&outside, library.join("LinkedGame")).unwrap();

        let mut ctx = DetectionContext::for_platform(Platform::Linux);
        ctx.steam_roots.clear();
        ctx.library_roots = vec![library.clone()];
        let detector = Detector::new(Catalog::builtin().unwrap()).unwrap();
        let report = detector.detect(&ctx, &[]);
        assert!(report.suggestions.iter().all(|s| s.catalog_id != "rpg-maker-mv"));
    }
}
