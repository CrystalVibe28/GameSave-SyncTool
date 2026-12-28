//! 匯出供回報問題的診斷內容。只輸出白名單欄位，不含 token、存檔內容、遊戲名稱、
//! 伺服器位址、完整本機路徑、原始錯誤或任何識別碼。整理過程只讀本機狀態，不連線、不同步、
//! 不建立資料目錄、不遷移資料庫，也不讀取憑證。

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};

use savehub_core::scanner::Kind;
use savehub_core::store_readonly::{inspect_readonly, BoundLocation, ReadOnlyGame, ReadOnlyInspect};
use serde::Serialize;

use crate::cli::{CliError, GlobalOptions};
use crate::paths::{lexical_clean, resolve_user_path, DataPaths};

const SCHEMA: u32 = 1;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticsReport {
    schema: u32,
    version: &'static str,
    platform: &'static str,
    arch: &'static str,
    /// 不讀取憑證，因此無法確認是否已登入。
    login_state: LoginState,
    token_store: TokenStoreState,
    db_state: DbState,
    game_count: usize,
    bound_targets: usize,
    backups: usize,
    games: Vec<GameDiagnostics>,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
enum LoginState {
    Unknown,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
enum TokenStoreState {
    Unset,
    Unknown,
    SecretService,
    File,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
enum DbState {
    Missing,
    Unreadable,
    Ready,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct GameDiagnostics {
    number: usize,
    state: &'static str,
    auto_sync: Option<bool>,
    backup_keep: Option<u32>,
    config_version: Option<i64>,
    has_base: bool,
    restored_locally: bool,
    awaiting_start: bool,
    pending_upload: bool,
    pending_publish: bool,
    interrupted_replace: bool,
    interrupted_paused: bool,
    has_conflict: bool,
    bound_targets: usize,
    backups: usize,
}

pub struct PreparedDiagnostics {
    pub report: DiagnosticsReport,
    locations: Vec<BoundLocation>,
    sensitive: Vec<PathBuf>,
    write_blocked: Option<CliError>,
}

/// 解析資料目錄但不建立、不加鎖、不開取引擎。
pub fn prepare(global: &GlobalOptions) -> Result<PreparedDiagnostics, CliError> {
    let paths = DataPaths::resolve(global.data_dir.as_deref()).map_err(CliError::general)?;
    let sensitive = sensitive_paths(&paths);
    match inspect_data_dir(&paths.root)? {
        DirState::Missing => Ok(PreparedDiagnostics {
            report: empty_report(DbState::Missing, TokenStoreState::Unset),
            locations: Vec::new(),
            sensitive,
            write_blocked: None,
        }),
        DirState::Unreadable => Ok(PreparedDiagnostics {
            report: empty_report(DbState::Unreadable, TokenStoreState::Unknown),
            locations: Vec::new(),
            sensitive,
            write_blocked: Some(CliError::general(
                "無法確認本機資料目錄狀態，已拒絕寫入診斷檔",
            )),
        }),
        DirState::Ready => match inspect_readonly(&paths.db_path) {
            Ok(ReadOnlyInspect::Missing) => Ok(PreparedDiagnostics {
                report: empty_report(DbState::Missing, TokenStoreState::Unset),
                locations: Vec::new(),
                sensitive,
                write_blocked: None,
            }),
            Ok(ReadOnlyInspect::Unreadable) | Err(_) => Ok(PreparedDiagnostics {
                report: empty_report(DbState::Unreadable, TokenStoreState::Unknown),
                locations: Vec::new(),
                sensitive,
                write_blocked: Some(CliError::general(
                    "無法掌握本機綁定位置，已拒絕寫入診斷檔",
                )),
            }),
            Ok(ReadOnlyInspect::Ready(snapshot)) => {
                let games = snapshot
                    .games
                    .iter()
                    .enumerate()
                    .map(|(index, game)| game_diagnostics(index + 1, game))
                    .collect::<Vec<_>>();
                let bound_targets = games.iter().map(|g| g.bound_targets).sum();
                let backups = games.iter().map(|g| g.backups).sum();
                Ok(PreparedDiagnostics {
                    report: DiagnosticsReport {
                        schema: SCHEMA,
                        version: env!("CARGO_PKG_VERSION"),
                        platform: std::env::consts::OS,
                        arch: std::env::consts::ARCH,
                        login_state: LoginState::Unknown,
                        token_store: token_store_state(snapshot.token_store.as_deref()),
                        db_state: DbState::Ready,
                        game_count: games.len(),
                        bound_targets,
                        backups,
                        games,
                    },
                    locations: snapshot.locations,
                    sensitive,
                    write_blocked: None,
                })
            }
        },
    }
}

enum DirState {
    Missing,
    Unreadable,
    Ready,
}

fn inspect_data_dir(root: &Path) -> Result<DirState, CliError> {
    match fs::symlink_metadata(root) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(DirState::Missing),
        Err(_) => Ok(DirState::Unreadable),
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => Ok(DirState::Unreadable),
        Ok(_) => Ok(DirState::Ready),
    }
}

fn empty_report(db_state: DbState, token_store: TokenStoreState) -> DiagnosticsReport {
    DiagnosticsReport {
        schema: SCHEMA,
        version: env!("CARGO_PKG_VERSION"),
        platform: std::env::consts::OS,
        arch: std::env::consts::ARCH,
        login_state: LoginState::Unknown,
        token_store,
        db_state,
        game_count: 0,
        bound_targets: 0,
        backups: 0,
        games: Vec::new(),
    }
}

fn token_store_state(raw: Option<&str>) -> TokenStoreState {
    match raw {
        None => TokenStoreState::Unset,
        Some("file") => TokenStoreState::File,
        Some("secret-service") => TokenStoreState::SecretService,
        Some(_) => TokenStoreState::Unknown,
    }
}

fn game_diagnostics(number: usize, game: &ReadOnlyGame) -> GameDiagnostics {
    GameDiagnostics {
        number,
        state: local_state(game),
        auto_sync: game.auto_sync,
        backup_keep: game.backup_keep,
        config_version: game.config_version,
        has_base: game.has_base,
        restored_locally: game.restored_locally,
        awaiting_start: game.awaiting_start && game.bound_targets > 0,
        pending_upload: game.pending_upload,
        pending_publish: game.pending_publish,
        interrupted_replace: game.interrupted_replace,
        interrupted_paused: game.interrupted_paused,
        has_conflict: game.has_conflict,
        bound_targets: game.bound_targets,
        backups: game.backups,
    }
}

fn local_state(game: &ReadOnlyGame) -> &'static str {
    if !game.readable {
        "unreadable"
    } else if game.interrupted_paused {
        "interrupted"
    } else if game.interrupted_replace {
        "interruptedRecover"
    } else if game.has_conflict {
        "conflict"
    } else if game.awaiting_start && game.bound_targets > 0 {
        "awaitingStart"
    } else if game.restored_locally {
        "held"
    } else if game.pending_upload {
        "pendingUpload"
    } else if game.pending_publish {
        "pendingPublish"
    } else if game.bound_targets == 0 {
        "noTargets"
    } else {
        "idle"
    }
}

pub fn render(report: &DiagnosticsReport) -> Result<String, CliError> {
    serde_json::to_string_pretty(report).map_err(|e| CliError::general(format!("JSON 序列化失敗：{e}")))
}

impl PreparedDiagnostics {
    pub fn write(&self, output: &str, content: &str) -> Result<PathBuf, CliError> {
        if let Some(err) = &self.write_blocked {
            return Err(err.clone());
        }
        write_new_file(output, content, &self.locations, &self.sensitive)
    }
}

fn sensitive_paths(paths: &DataPaths) -> Vec<PathBuf> {
    vec![
        paths.root.clone(),
        paths.db_path.clone(),
        sidecar(&paths.db_path, "-wal"),
        sidecar(&paths.db_path, "-shm"),
        paths.lock_path.clone(),
        paths.token_file_path.clone(),
    ]
}

fn sidecar(db_path: &Path, suffix: &str) -> PathBuf {
    let mut raw = db_path.as_os_str().to_os_string();
    raw.push(suffix);
    PathBuf::from(raw)
}

/// 將已預覽的內容寫入新檔。不覆寫、不跟隨符號連結、失敗不留下半成品，權限為 0600。
pub fn write_new_file(
    output: &str,
    content: &str,
    locations: &[BoundLocation],
    sensitive: &[PathBuf],
) -> Result<PathBuf, CliError> {
    let dest = resolve_user_path(output).map_err(CliError::usage)?;
    refuse_unsafe_destination(&dest, locations, sensitive)?;
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| CliError::usage("請指定診斷檔的檔名"))?;
    refuse_symlink_ancestors(&dest)?;
    refuse_missing_parent(parent)?;

    let tmp = unique_temp_path(parent);
    if let Err(err) = write_private_temp(&tmp, content.as_bytes()) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = persist_noclobber(&tmp, &dest) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    let _ = fs::remove_file(&tmp);
    Ok(dest)
}

fn refuse_unsafe_destination(
    dest: &Path,
    locations: &[BoundLocation],
    sensitive: &[PathBuf],
) -> Result<(), CliError> {
    match fs::symlink_metadata(dest) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(CliError::usage("診斷檔目的地是符號連結，已拒絕寫入"));
            }
            return Err(CliError::usage("診斷檔已存在，不會覆寫；請改用其他檔名"));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(_) => return Err(CliError::general("無法檢查診斷檔目的地")),
    }
    if dest.file_name().is_none() {
        return Err(CliError::usage("請指定診斷檔的檔名"));
    }
    refuse_symlink_ancestors(dest)?;
    let resolved = resolved_destination(dest)?;
    if sensitive.iter().any(|path| overlaps_sensitive(&resolved, path)) {
        return Err(CliError::usage(
            "診斷檔不可寫入資料目錄、資料庫或其附屬檔，請改用其他位置",
        ));
    }
    if locations.iter().any(|location| inside_bound_location(&resolved, location)) {
        return Err(CliError::usage(
            "診斷檔不可放在同步中的存檔位置，否則可能被當成存檔；請改用其他資料夾",
        ));
    }
    Ok(())
}

fn resolved_destination(dest: &Path) -> Result<PathBuf, CliError> {
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| CliError::usage("請指定診斷檔的檔名"))?;
    let name = dest
        .file_name()
        .ok_or_else(|| CliError::usage("請指定診斷檔的檔名"))?;
    let parent = parent
        .canonicalize()
        .map_err(|_| CliError::usage("診斷檔所在資料夾不存在，不會自動建立"))?;
    Ok(parent.join(name))
}

fn overlaps_sensitive(dest: &Path, sensitive: &Path) -> bool {
    let sensitive = sensitive
        .canonicalize()
        .unwrap_or_else(|_| lexical_clean(sensitive));
    dest == sensitive || dest.starts_with(&sensitive)
}

fn inside_bound_location(dest: &Path, location: &BoundLocation) -> bool {
    let root = location
        .path
        .canonicalize()
        .unwrap_or_else(|_| lexical_clean(&location.path));
    match location.kind {
        Some(Kind::File) => dest == root,
        Some(Kind::Directory) | None => dest == root || dest.starts_with(&root),
    }
}

fn refuse_symlink_ancestors(path: &Path) -> Result<(), CliError> {
    let mut current = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => current.push(prefix.as_os_str()),
            Component::RootDir => current.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                current.pop();
            }
            Component::Normal(name) => {
                current.push(name);
                match fs::symlink_metadata(&current) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        return Err(CliError::usage("診斷檔路徑含有符號連結，已拒絕寫入"));
                    }
                    Ok(_) => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(_) => return Err(CliError::general("無法檢查診斷檔路徑")),
                }
            }
        }
    }
    Ok(())
}

fn refuse_missing_parent(parent: &Path) -> Result<(), CliError> {
    match fs::symlink_metadata(parent) {
        Ok(meta) if meta.is_dir() => Ok(()),
        Ok(_) => Err(CliError::usage("診斷檔所在路徑不是資料夾")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            Err(CliError::usage("診斷檔所在資料夾不存在，不會自動建立"))
        }
        Err(_) => Err(CliError::general("無法檢查診斷檔所在資料夾")),
    }
}

fn unique_temp_path(parent: &Path) -> PathBuf {
    parent.join(format!(
        ".savehub-diagnostics-{}-{}.tmp",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ))
}

fn write_private_temp(path: &Path, bytes: &[u8]) -> Result<(), CliError> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = opts
        .open(path)
        .map_err(|_| CliError::general("無法建立診斷暫存檔"))?;
    set_private_mode(&file)?;
    file.write_all(bytes)
        .and_then(|_| file.sync_all())
        .map_err(|_| CliError::general("無法寫入診斷暫存檔"))?;
    Ok(())
}

fn set_private_mode(file: &File) -> Result<(), CliError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|_| CliError::general("無法設定診斷檔權限為 0600"))?;
    }
    let _ = file;
    Ok(())
}

fn persist_noclobber(tmp: &Path, dest: &Path) -> Result<(), CliError> {
    #[cfg(target_os = "linux")]
    {
        match rename_noreplace(tmp, dest) {
            Ok(()) => return Ok(()),
            Err(err) if is_exists(&err) => {
                return Err(CliError::usage("診斷檔已存在，不會覆寫；請改用其他檔名"));
            }
            Err(err) if is_unsupported_noreplace(&err) => {}
            Err(_) => return Err(CliError::general("無法完成診斷檔寫入")),
        }
    }
    fs::hard_link(tmp, dest).map_err(|e| {
        if e.kind() == io::ErrorKind::AlreadyExists {
            CliError::usage("診斷檔已存在，不會覆寫；請改用其他檔名")
        } else {
            CliError::general("此檔案系統不支援不覆寫的診斷檔寫入")
        }
    })?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn rename_noreplace(tmp: &Path, dest: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let from = CString::new(tmp.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid temp path"))?;
    let to = CString::new(dest.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid dest path"))?;
    let rc = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn is_exists(err: &io::Error) -> bool {
    if err.kind() == io::ErrorKind::AlreadyExists {
        return true;
    }
    #[cfg(unix)]
    {
        err.raw_os_error() == Some(libc::EEXIST)
    }
    #[cfg(not(unix))]
    {
        false
    }
}

fn is_unsupported_noreplace(err: &io::Error) -> bool {
    #[cfg(unix)]
    {
        matches!(
            err.raw_os_error(),
            Some(code)
                if code == libc::ENOSYS
                    || code == libc::EINVAL
                    || code == libc::EOPNOTSUPP
                    || code == libc::ENOTSUP
        )
    }
    #[cfg(not(unix))]
    {
        let _ = err;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use savehub_core::store_readonly::ReadOnlyGame;

    fn sample_game() -> ReadOnlyGame {
        ReadOnlyGame {
            id: "private-game".into(),
            readable: true,
            auto_sync: Some(true),
            backup_keep: Some(5),
            config_version: Some(3),
            has_base: true,
            restored_locally: false,
            awaiting_start: false,
            pending_upload: false,
            pending_publish: false,
            interrupted_replace: false,
            interrupted_paused: false,
            has_conflict: true,
            bound_targets: 2,
            backups: 4,
        }
    }

    #[test]
    fn typed_report_keeps_whitelist_and_drops_identifiers() {
        let report = DiagnosticsReport {
            schema: SCHEMA,
            version: "0.0.1",
            platform: "linux",
            arch: "x86_64",
            login_state: LoginState::Unknown,
            token_store: TokenStoreState::Unset,
            db_state: DbState::Ready,
            game_count: 1,
            bound_targets: 2,
            backups: 4,
            games: vec![game_diagnostics(1, &sample_game())],
        };
        let value = serde_json::to_value(&report).unwrap();
        let text = value.to_string();
        assert!(!text.contains("private"));
        assert_eq!(value["loginState"], "unknown");
        assert_eq!(value["tokenStore"], "unset");
        assert_eq!(value["games"][0]["state"], "conflict");
        let keys: std::collections::BTreeSet<_> = value["games"][0]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        assert!(keys.contains("interruptedPaused"));
        assert!(!keys.contains("id"));
    }

    #[cfg(unix)]
    #[test]
    fn write_refuses_overwrite_nested_symlink_and_file_parent() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let dest = temp.path().join("diag.json");
        write_new_file(dest.to_str().unwrap(), "{\"ok\":true}", &[], &[]).unwrap();
        let mode = fs::metadata(&dest).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert!(write_new_file(dest.to_str().unwrap(), "nope", &[], &[]).is_err());

        let real = temp.path().join("real");
        fs::create_dir_all(real.join("sub")).unwrap();
        let link = temp.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let nested = link.join("sub").join("diag.json");
        assert!(write_new_file(nested.to_str().unwrap(), "{}", &[], &[]).is_err());
        assert!(!real.join("sub").join("diag.json").exists());

        let save_file = temp.path().join("slot.sav");
        fs::write(&save_file, "save").unwrap();
        let sibling = temp.path().join("beside.json");
        write_new_file(
            sibling.to_str().unwrap(),
            "{}",
            &[BoundLocation {
                path: save_file.clone(),
                kind: Some(Kind::File),
            }],
            &[],
        )
        .unwrap();
        assert!(write_new_file(
            save_file.to_str().unwrap(),
            "{}",
            &[BoundLocation {
                path: save_file.clone(),
                kind: Some(Kind::File),
            }],
            &[],
        )
        .is_err());
    }
}
