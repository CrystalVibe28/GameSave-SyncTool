//! 版本化公共遊戲清單資料、內建資料與載入驗證。
//!
//! 清單只描述「提示規則」，不包含也不觸發任何自動綁定、同步或遊戲檔修改。

use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::manifest::fold;
use crate::scanner::{Kind, Rules};
use crate::{Error, Result};

pub const CATALOG_SCHEMA_VERSION: u32 = 1;
pub const MAX_CATALOG_BYTES: usize = 4 * 1024 * 1024;

/// 自架模式使用的原始內建種子 JSON；也供工具或測試匯出給伺服器匯入使用。
pub const BUILTIN_CATALOG_JSON: &str = include_str!("../data/game-catalog.json");
static BUILTIN: OnceLock<Catalog> = OnceLock::new();

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    Windows,
    Linux,
}

impl Platform {
    /// 桌面與 CLI 僅支援 Windows 與 Linux；其他平台不應使用 `DetectionContext::for_platform`。
    pub fn current() -> Self {
        if cfg!(target_os = "windows") {
            Self::Windows
        } else {
            Self::Linux
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Runtime {
    #[default]
    Native,
    Proton,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EntryKind {
    Game,
    Engine,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    OfficialSupport,
    OfficialWiki,
    OfficialForum,
    OfficialStore,
    RuntimeSource,
    CommunityReference,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SourceReference {
    pub url: String,
    pub title: String,
    pub kind: SourceKind,
    pub verified_at: String,
}

/// 目標位置相對於哪個已授權基底目錄解析。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocationBase {
    UserProfile,
    Documents,
    AppData,
    LocalAppData,
    Home,
    XdgDataHome,
    /// 由 `game_roots`、掃描一層的 `library_roots` 或 Steam `common/<install_dir_names>` 決定。
    GameRoot,
    /// Linux Proton `<steam_library>/steamapps/compatdata/<appid>/pfx/drive_c/users/steamuser`。
    ProtonUser,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TargetTemplate {
    pub key: String,
    pub kind: Kind,
    /// 相對於 profile anchor 的 POSIX 相對路徑；空字串代表 anchor 本身（僅目錄目標允許）。
    pub relative_path: String,
    pub include_patterns: Vec<String>,
    #[serde(default)]
    pub exclude_patterns: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RuleProfile {
    pub id: String,
    pub platforms: Vec<Platform>,
    #[serde(default)]
    pub runtime: Runtime,
    pub base: LocationBase,
    #[serde(default)]
    pub anchor_path: String,
    /// 相對於 anchor 的識別檔或目錄；非空時必須全部存在才視為自動比對成功。
    #[serde(default)]
    pub markers: Vec<String>,
    /// 若此 profile 位於遊戲安裝目錄，可用 Steam `steamapps/common/` 下的資料夾名直接定位。
    #[serde(default)]
    pub install_dir_names: Vec<String>,
    pub targets: Vec<TargetTemplate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CatalogGame {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    #[serde(rename = "kind")]
    pub entry_kind: EntryKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steam_app_id: Option<u32>,
    pub sources: Vec<SourceReference>,
    pub profiles: Vec<RuleProfile>,
}

impl CatalogGame {
    pub fn profile(&self, profile_id: &str) -> Option<&RuleProfile> {
        self.profiles.iter().find(|p| p.id == profile_id)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Catalog {
    pub schema_version: u32,
    pub revision: u64,
    pub games: Vec<CatalogGame>,
}

impl Catalog {
    /// 從 JSON 字串載入並完整驗證；超過大小上限或含未知欄位、錯誤版本時拒絕。
    pub fn from_json_str(text: &str) -> Result<Self> {
        if text.len() > MAX_CATALOG_BYTES {
            return Err(invalid("清單檔案超過 4 MiB 大小上限"));
        }
        let catalog: Self = serde_json::from_str(text)?;
        catalog.validate()?;
        Ok(catalog)
    }

    /// 從本機或外部下載後儲存的 JSON 檔案載入並驗證。
    pub fn from_path(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let meta = fs::metadata(path).map_err(Error::io(path))?;
        if meta.len() > MAX_CATALOG_BYTES as u64 {
            return Err(invalid("清單檔案超過 4 MiB 大小上限"));
        }
        let text = fs::read_to_string(path).map_err(Error::io(path))?;
        Self::from_json_str(&text)
    }

    /// 內建、隨 crate 編譯且已驗證的清單（不可變共享）。
    pub fn builtin() -> Result<&'static Catalog> {
        if let Some(catalog) = BUILTIN.get() {
            return Ok(catalog);
        }
        let catalog = Catalog::from_json_str(BUILTIN_CATALOG_JSON)?;
        let _ = BUILTIN.set(catalog);
        BUILTIN
            .get()
            .ok_or_else(|| invalid("內建遊戲清單初始化失敗"))
    }

    pub fn game(&self, id: &str) -> Option<&CatalogGame> {
        self.games.iter().find(|g| g.id == id)
    }

    /// 依遊戲名稱、別名、ID 或引擎搜尋；空字串回傳全部項目（維持清單順序）。
    pub fn search(&self, query: &str) -> Vec<&CatalogGame> {
        let query = fold(query.trim());
        if query.is_empty() {
            return self.games.iter().collect();
        }
        let mut hits: Vec<(u8, &CatalogGame)> = self
            .games
            .iter()
            .filter_map(|game| search_rank(game, &query).map(|rank| (rank, game)))
            .collect();
        hits.sort_by(|(ar, a), (br, b)| br.cmp(ar).then_with(|| a.name.cmp(&b.name)).then_with(|| a.id.cmp(&b.id)));
        hits.into_iter().map(|(_, game)| game).collect()
    }

    /// 檢查 schema 版本、欄位限制、路徑安全、glob 語法與跨目標重疊。
    pub fn validate(&self) -> Result<()> {
        if self.schema_version != CATALOG_SCHEMA_VERSION {
            return Err(invalid(format!(
                "不支援的遊戲清單 schemaVersion：{}（支援 {}）",
                self.schema_version, CATALOG_SCHEMA_VERSION
            )));
        }
        if self.revision == 0 {
            return Err(invalid("清單 revision 必須大於 0"));
        }
        if self.games.is_empty() || self.games.len() > 10_000 {
            return Err(invalid("清單 games 數量必須介於 1 到 10000"));
        }
        let mut game_ids = HashSet::new();
        for game in &self.games {
            validate_game(game)?;
            if !game_ids.insert(&game.id) {
                return Err(invalid(format!("重複的遊戲清單 ID：{}", game.id)));
            }
        }
        Ok(())
    }
}

fn search_rank(game: &CatalogGame, query: &str) -> Option<u8> {
    let name = fold(&game.name);
    let id = fold(&game.id);
    let aliases: Vec<String> = game.aliases.iter().map(|a| fold(a)).collect();
    if name == query || id == query || aliases.iter().any(|a| a == query) {
        return Some(4);
    }
    if name.starts_with(query) || id.starts_with(query) || aliases.iter().any(|a| a.starts_with(query)) {
        return Some(3);
    }
    if name.contains(query) || id.contains(query) || aliases.iter().any(|a| a.contains(query)) {
        return Some(2);
    }
    if game.engine.as_deref().is_some_and(|e| fold(e).contains(query)) {
        return Some(1);
    }
    None
}

fn validate_game(game: &CatalogGame) -> Result<()> {
    validate_slug(&game.id, "遊戲 id")?;
    validate_text(&game.name, 1, 128, "遊戲名稱")?;
    if game.aliases.len() > 32 {
        return Err(invalid(format!("{} 的 aliases 不可超過 32 筆", game.id)));
    }
    let mut names = HashSet::new();
    names.insert(fold(&game.name));
    for alias in &game.aliases {
        validate_text(alias, 1, 128, "遊戲別名")?;
        if !names.insert(fold(alias)) {
            return Err(invalid(format!("{} 有重複別名：{}", game.id, alias)));
        }
    }
    if let Some(engine) = &game.engine {
        validate_text(engine, 1, 64, "遊戲引擎")?;
    }
    if game.steam_app_id == Some(0) {
        return Err(invalid(format!("{} 的 steamAppId 必須大於 0", game.id)));
    }
    if game.sources.is_empty() || game.sources.len() > 16 {
        return Err(invalid(format!("{} 必須有 1 到 16 筆公開來源", game.id)));
    }
    for source in &game.sources {
        if !source.url.starts_with("https://") || source.url.len() > 2048 {
            return Err(invalid(format!("{} 的來源網址必須是 https:// 且不可超過 2048 字元", game.id)));
        }
        validate_text(&source.url, 9, 2048, "來源網址")?;
        if source.url.chars().any(char::is_whitespace) {
            return Err(invalid(format!("{} 的來源網址不可含空白", game.id)));
        }
        validate_text(&source.title, 1, 200, "來源標題")?;
        if !valid_date(&source.verified_at) {
            return Err(invalid(format!("{} 的 verifiedAt 必須為 YYYY-MM-DD：{}", game.id, source.verified_at)));
        }
    }

    if game.profiles.is_empty() || game.profiles.len() > 16 {
        return Err(invalid(format!("{} 必須有 1 到 16 個偵測 profile", game.id)));
    }
    let mut profile_ids = HashSet::new();
    for profile in &game.profiles {
        validate_profile(game, profile)?;
        if !profile_ids.insert(&profile.id) {
            return Err(invalid(format!("{} 有重複 profile id：{}", game.id, profile.id)));
        }
    }
    Ok(())
}

fn validate_profile(game: &CatalogGame, profile: &RuleProfile) -> Result<()> {
    validate_slug(&profile.id, "profile id")?;
    if profile.platforms.is_empty() || profile.platforms.len() > 2 {
        return Err(invalid(format!("{} / {} platforms 不可為空", game.id, profile.id)));
    }
    let unique_platforms: HashSet<_> = profile.platforms.iter().collect();
    if unique_platforms.len() != profile.platforms.len() {
        return Err(invalid(format!("{} / {} platforms 重複", game.id, profile.id)));
    }
    let has = |p: Platform| profile.platforms.contains(&p);
    match profile.runtime {
        Runtime::Proton => {
            if profile.base != LocationBase::ProtonUser || profile.platforms != [Platform::Linux] {
                return Err(invalid(format!("{} / {} Proton profile 必須只用於 Linux proton_user", game.id, profile.id)));
            }
            if game.steam_app_id.is_none() {
                return Err(invalid(format!("{} / {} 使用 Proton 路徑但缺少 steamAppId", game.id, profile.id)));
            }
        }
        Runtime::Native if profile.base == LocationBase::ProtonUser => {
            return Err(invalid(format!("{} / {} native profile 不可使用 proton_user 基底", game.id, profile.id)));
        }
        Runtime::Native => {}
    }
    match profile.base {
        LocationBase::UserProfile | LocationBase::Documents | LocationBase::AppData | LocationBase::LocalAppData
            if has(Platform::Linux) =>
        {
            return Err(invalid(format!("{} / {} Windows 基底目錄不可配對 Linux", game.id, profile.id)));
        }
        LocationBase::Home | LocationBase::XdgDataHome if has(Platform::Windows) => {
            return Err(invalid(format!("{} / {} Linux 基底目錄不可配對 Windows", game.id, profile.id)));
        }
        _ => {}
    }
    validate_rel_path(&profile.anchor_path, true, "anchorPath")?;
    if profile.markers.len() > 16 {
        return Err(invalid(format!("{} / {} markers 不可超過 16 筆", game.id, profile.id)));
    }
    for marker in &profile.markers {
        validate_rel_path(marker, false, "marker")?;
    }
    if profile.install_dir_names.len() > 8 {
        return Err(invalid(format!("{} / {} installDirNames 不可超過 8 筆", game.id, profile.id)));
    }
    for name in &profile.install_dir_names {
        validate_rel_path(name, false, "installDirName")?;
        if name.contains('/') || profile.base != LocationBase::GameRoot {
            return Err(invalid(format!("{} / {} installDirNames 只能是單一資料夾名且 base 必須為 game_root", game.id, profile.id)));
        }
    }
    if let Some(note) = &profile.note {
        validate_text(note, 1, 512, "profile 說明")?;
    }

    if profile.targets.is_empty() || profile.targets.len() > 32 {
        return Err(invalid(format!("{} / {} targets 數量必須介於 1 到 32", game.id, profile.id)));
    }
    let mut keys = HashSet::new();
    for target in &profile.targets {
        validate_target_key(&target.key)?;
        if !keys.insert(&target.key) {
            return Err(invalid(format!("{} / {} 有重複 target key：{}", game.id, profile.id, target.key)));
        }
        validate_rel_path(&target.relative_path, target.kind == Kind::Directory, "relativePath")?;
        validate_patterns(&target.include_patterns, &target.exclude_patterns)?;
    }
    for (i, left) in profile.targets.iter().enumerate() {
        for right in &profile.targets[i + 1..] {
            if relative_targets_overlap(&left.relative_path, &right.relative_path) {
                return Err(invalid(format!(
                    "{} / {} 目標 {} 與 {} 的相對路徑重疊",
                    game.id, profile.id, left.key, right.key
                )));
            }
        }
    }
    Ok(())
}

fn validate_slug(value: &str, label: &str) -> Result<()> {
    let bytes = value.as_bytes();
    let ok = !bytes.is_empty()
        && bytes.len() <= 64
        && matches!(bytes[0], b'a'..=b'z' | b'0'..=b'9')
        && bytes.iter().all(|b| matches!(*b, b'a'..=b'z' | b'0'..=b'9' | b'-'));
    if !ok {
        return Err(invalid(format!("{label} 格式錯誤：{value}")));
    }
    Ok(())
}

pub(crate) fn validate_target_key(key: &str) -> Result<()> {
    let bytes = key.as_bytes();
    let ok = !bytes.is_empty()
        && bytes.len() <= 64
        && matches!(bytes[0], b'a'..=b'z' | b'0'..=b'9')
        && bytes.iter().all(|b| matches!(*b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'));
    if !ok {
        return Err(invalid(format!("同步目標 key 格式錯誤：{key}")));
    }
    Ok(())
}

pub(crate) fn validate_text(value: &str, min: usize, max: usize, label: &str) -> Result<()> {
    let len = value.chars().count();
    if value.trim().chars().count() < min
        || len > max
        || value.chars().any(char::is_control)
    {
        return Err(invalid(format!("{label} 長度或字元不符合要求（{min}..={max}，且不可含控制字元）")));
    }
    Ok(())
}

pub(crate) fn validate_patterns(include: &[String], exclude: &[String]) -> Result<()> {
    if include.is_empty() {
        return Err(invalid("includePatterns 不可為空；若要全部涵蓋請明確填 [\"**/*\"]"));
    }
    for (label, list) in [("includePatterns", include), ("excludePatterns", exclude)] {
        if list.len() > 100 {
            return Err(invalid(format!("{label} 最多 100 筆")));
        }
        for pattern in list {
            validate_text(pattern, 1, 256, label)?;
            if !is_portable_glob(pattern)
                || pattern.starts_with("./")
                || pattern.split('/').any(|part| part == "..")
            {
                return Err(invalid(format!(
                    "{label} 必須符合跨平台 glob 子集（每段最多一個 *、開頭 **/ 與結尾 /**）且不可含 ..：{pattern}"
                )));
            }
        }
    }
    Rules::new(include, exclude)?;
    Ok(())
}

/// 與 server `games.go` 的 `portableGlob`（OpenAPI `GlobPattern` 語意）一致；
/// 這樣新建立的目標在 `update_target` 不會需要依賴 server 的舊規則豁免。
fn is_portable_glob(pattern: &str) -> bool {
    let body = pattern.strip_prefix("**/").unwrap_or(pattern);
    let body = body.strip_suffix("/**").unwrap_or(body);
    if body.chars().any(|c| matches!(c, '?' | '[' | ']' | '{' | '}' | '\\')) {
        return false;
    }
    body.split('/').all(|seg| !seg.is_empty() && seg.matches('*').count() <= 1)
}

fn validate_rel_path(path: &str, allow_empty: bool, label: &str) -> Result<()> {
    if path.is_empty() {
        return if allow_empty {
            Ok(())
        } else {
            Err(invalid(format!("{label} 不可為空")))
        };
    }
    if path.starts_with('/') || path.ends_with('/') || path.len() > 1024 || path.contains('\\') {
        return Err(invalid(format!("{label} 必須是正規化相對路徑：{path}")));
    }
    for segment in path.split('/') {
        if segment.is_empty()
            || segment == "."
            || segment == ".."
            || segment.len() > 255
            || segment.ends_with([' ', '.'])
            || segment.chars().any(char::is_control)
            || segment.chars().any(|c| "\\<>:\"|?*".contains(c))
            || fold(segment) == crate::APP_DIR
        {
            return Err(invalid(format!("{label} 含有不安全的路徑片段：{segment}")));
        }
    }
    Ok(())
}

fn relative_targets_overlap(a: &str, b: &str) -> bool {
    let left: Vec<String> = a.split('/').filter(|s| !s.is_empty()).map(fold).collect();
    let right: Vec<String> = b.split('/').filter(|s| !s.is_empty()).map(fold).collect();
    let common = left.len().min(right.len());
    left[..common] == right[..common]
}

fn valid_date(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return false;
    }
    if !bytes.iter().enumerate().all(|(i, b)| i == 4 || i == 7 || b.is_ascii_digit()) {
        return false;
    }
    let month = (bytes[5] - b'0') * 10 + (bytes[6] - b'0');
    let day = (bytes[8] - b'0') * 10 + (bytes[9] - b'0');
    (1..=12).contains(&month) && (1..=31).contains(&day)
}

fn invalid(message: impl Into<String>) -> Error {
    Error::Invalid(message.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_catalog_is_valid_and_searchable() {
        let catalog = Catalog::builtin().unwrap();
        assert_eq!(catalog.schema_version, CATALOG_SCHEMA_VERSION);
        assert_eq!(catalog.games.len(), 7);
        assert_eq!(catalog.search("witcher").first().unwrap().id, "the-witcher-3");
        assert_eq!(catalog.search("RPGMZ")[0].id, "rpg-maker-mz");
        assert!(catalog.search("no-such-game-xyz").is_empty());
        assert_eq!(catalog.search("").len(), 7);
    }

    #[test]
    fn rejects_wrong_version_unknown_fields_and_unsafe_rules() {
        let base = serde_json::to_value(Catalog::builtin().unwrap()).unwrap();

        let mut wrong_version = base.clone();
        wrong_version["schemaVersion"] = serde_json::json!(2);
        assert!(serde_json::from_value::<Catalog>(wrong_version)
            .unwrap()
            .validate()
            .is_err());

        let mut unknown = base.clone();
        unknown["unexpected"] = serde_json::json!(true);
        assert!(serde_json::from_value::<Catalog>(unknown).is_err());

        let mut traversal = base.clone();
        traversal["games"][0]["profiles"][0]["anchorPath"] = serde_json::json!("../outside");
        let catalog: Catalog = serde_json::from_value(traversal).unwrap();
        assert!(catalog.validate().is_err());

        let mut absolute = base;
        absolute["games"][0]["profiles"][0]["targets"][0]["includePatterns"] =
            serde_json::json!(["/etc/*"]);
        let catalog: Catalog = serde_json::from_value(absolute).unwrap();
        assert!(catalog.validate().is_err());
    }

    #[test]
    fn validates_target_keys_and_overlap() {
        assert!(validate_target_key("save_1").is_ok());
        assert!(validate_target_key("Save").is_err());
        assert!(validate_target_key("-save").is_err());
        assert!(relative_targets_overlap("", "sub/save"));
        assert!(relative_targets_overlap("Save", "save/sub"));
        assert!(!relative_targets_overlap("Players", "Worlds"));
    }

    #[test]
    fn patterns_match_server_portable_glob_subset() {
        let ok = |p: &str| validate_patterns(&[p.to_string()], &[]).is_ok();
        assert!(ok("**/*"));
        assert!(ok("*.sav"));
        assert!(ok("Save*.rvdata2"));
        assert!(ok("**/foo/**"));
        assert!(!ok("a*b*c"));
        assert!(!ok("foo/**/bar"));
        assert!(!ok("*.{sav,dat}"));
        assert!(!ok("a?b"));
        assert!(!ok("**"));
        assert!(!ok("../save/*"));
    }
}
