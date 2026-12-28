//! 匯出供回報問題的診斷內容。只輸出白名單欄位，不含 token、存檔內容、遊戲名稱、
//! 伺服器位址、完整本機路徑、原始錯誤或任何識別碼。整理過程只讀本機狀態，不連線、不同步。

use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use savehub_core::scanner::Kind;
use serde_json::{Value, json};

use crate::app::AppContext;
use crate::cli::CliError;
use crate::paths::{lexical_clean, resolve_user_path};

const SCHEMA: u32 = 1;

/// 只讀本機資料庫與登入旗標，組成去識別診斷報告。
pub fn report(ctx: &AppContext) -> Result<Value, CliError> {
    let store = &ctx.engine.store;
    let paths = store.all_paths()?;
    let game_ids: BTreeSet<String> = paths.iter().map(|(id, _)| id.clone()).collect();
    // 核心沒有列出全部遊戲列的 API；已綁定路徑的遊戲即本機同步範圍。
    let mut games = Vec::new();
    let mut bound_targets = 0usize;
    let mut backups_total = 0usize;
    for (index, game_id) in game_ids.iter().enumerate() {
        let bound = paths.iter().filter(|(id, _)| id == game_id).count();
        bound_targets += bound;
        let backups = store.backups(game_id).map(|rows| rows.len()).unwrap_or(0);
        backups_total += backups;
        games.push(game_diagnostics(index + 1, store.game(game_id).ok().as_ref(), bound, backups));
    }

    Ok(json!({
        "schema": SCHEMA,
        "version": env!("CARGO_PKG_VERSION"),
        "platform": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "loggedIn": ctx.engine.api.logged_in(),
        "tokenStore": ctx.token_backend.as_str(),
        "gameCount": games.len(),
        "boundTargets": bound_targets,
        "backups": backups_total,
        "games": games,
    }))
}

fn game_diagnostics(
    number: usize,
    row: Option<&savehub_core::store::GameRow>,
    bound_targets: usize,
    backups: usize,
) -> Value {
    let Some(row) = row else {
        return json!({
            "number": number,
            "state": "unreadable",
            "autoSync": Value::Null,
            "backupKeep": Value::Null,
            "configVersion": Value::Null,
            "hasBase": false,
            "restoredLocally": false,
            "awaitingStart": false,
            "pendingUpload": false,
            "pendingPublish": false,
            "interruptedReplace": false,
            "interruptedPaused": false,
            "hasConflict": false,
            "boundTargets": bound_targets,
            "backups": backups,
        });
    };
    json!({
        "number": number,
        "state": local_state(row, bound_targets),
        "autoSync": row.auto_sync,
        "backupKeep": row.backup_keep,
        "configVersion": row.config_version,
        "hasBase": row.base_id.is_some(),
        "restoredLocally": row.held.is_some(),
        "awaitingStart": row.awaiting_start && bound_targets > 0,
        "pendingUpload": row.pending.is_some(),
        "pendingPublish": row.publishing.is_some(),
        "interruptedReplace": row.journal.as_ref().is_some_and(|j| !j.targets.is_empty()),
        "interruptedPaused": row.journal.as_ref().is_some_and(|j| j.paused.is_some()),
        "hasConflict": row.conflict_id.is_some(),
        "boundTargets": bound_targets,
        "backups": backups,
    })
}

fn local_state(row: &savehub_core::store::GameRow, bound_targets: usize) -> &'static str {
    if row.journal.as_ref().is_some_and(|j| j.paused.is_some()) {
        "interrupted"
    } else if row.journal.as_ref().is_some_and(|j| !j.targets.is_empty()) {
        "interruptedRecover"
    } else if row.conflict_id.is_some() {
        "conflict"
    } else if row.awaiting_start && bound_targets > 0 {
        "awaitingStart"
    } else if row.held.is_some() {
        "held"
    } else if row.pending.is_some() {
        "pendingUpload"
    } else if row.publishing.is_some() {
        "pendingPublish"
    } else if bound_targets == 0 {
        "noTargets"
    } else {
        "idle"
    }
}

pub fn render(report: &Value) -> Result<String, CliError> {
    serde_json::to_string_pretty(report).map_err(|e| CliError::general(format!("JSON 序列化失敗：{e}")))
}

/// 將已預覽的內容寫入新檔。不覆寫、不跟隨符號連結、失敗不留下半成品，權限為 0600。
pub fn write_new_file(output: &str, content: &str, save_roots: &[PathBuf]) -> Result<PathBuf, CliError> {
    let dest = resolve_user_path(output).map_err(CliError::usage)?;
    refuse_unsafe_destination(&dest, save_roots)?;
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    refuse_symlink_or_missing_parent(parent)?;

    let tmp = unique_temp_path(parent);
    let write_result = write_private_temp(&tmp, content.as_bytes());
    if let Err(err) = write_result {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = persist_noclobber(&tmp, &dest) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    harden_output(&dest)?;
    Ok(dest)
}

pub fn save_roots(ctx: &AppContext) -> Result<Vec<PathBuf>, CliError> {
    let mut roots = Vec::new();
    for (_, row) in ctx.engine.store.all_paths()? {
        roots.push(row.path);
    }
    // 舊資料的 target JSON 若無法解析，仍以綁定路徑本身拒絕寫入。
    if let Ok(watch) = ctx.engine.watch_paths() {
        for (_, path, kind) in watch {
            if kind == Kind::File {
                if let Some(parent) = path.parent() {
                    roots.push(parent.to_path_buf());
                }
            }
            roots.push(path);
        }
    }
    Ok(roots)
}

fn refuse_unsafe_destination(dest: &Path, save_roots: &[PathBuf]) -> Result<(), CliError> {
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
    if inside_save_location(dest, save_roots) {
        return Err(CliError::usage(
            "診斷檔不可放在同步中的存檔位置，否則可能被當成存檔；請改用其他資料夾",
        ));
    }
    Ok(())
}

fn inside_save_location(output: &Path, roots: &[PathBuf]) -> bool {
    let real = |p: &Path| p.canonicalize().unwrap_or_else(|_| lexical_clean(p));
    let parent = real(output.parent().unwrap_or(output));
    let dest = real(output);
    roots.iter().any(|root| {
        let root = real(root);
        dest == root || parent.starts_with(&root) || dest.starts_with(&root)
    })
}

fn refuse_symlink_or_missing_parent(parent: &Path) -> Result<(), CliError> {
    match fs::symlink_metadata(parent) {
        Ok(meta) if meta.file_type().is_symlink() => {
            Err(CliError::usage("診斷檔所在目錄是符號連結，已拒絕寫入"))
        }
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
    file.write_all(bytes)
        .and_then(|_| file.sync_all())
        .map_err(|_| {
            let _ = fs::remove_file(path);
            CliError::general("無法寫入診斷暫存檔")
        })?;
    Ok(())
}

fn persist_noclobber(tmp: &Path, dest: &Path) -> Result<(), CliError> {
    #[cfg(target_os = "linux")]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let from = CString::new(tmp.as_os_str().as_bytes())
            .map_err(|_| CliError::general("暫存檔路徑含有無效字元"))?;
        let to = CString::new(dest.as_os_str().as_bytes())
            .map_err(|_| CliError::usage("診斷檔路徑含有無效字元"))?;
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
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::AlreadyExists || err.raw_os_error() == Some(libc::EEXIST) {
            return Err(CliError::usage("診斷檔已存在，不會覆寫；請改用其他檔名"));
        }
        return Err(CliError::general("無法完成診斷檔寫入"));
    }
    #[cfg(not(target_os = "linux"))]
    {
        fs::hard_link(tmp, dest).map_err(|e| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                CliError::usage("診斷檔已存在，不會覆寫；請改用其他檔名")
            } else {
                CliError::general("無法完成診斷檔寫入")
            }
        })?;
        fs::remove_file(tmp).map_err(|_| CliError::general("無法清除診斷暫存檔"))?;
        Ok(())
    }
}

fn harden_output(path: &Path) -> Result<(), CliError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            let _ = fs::remove_file(path);
            Err(CliError::usage("診斷檔目的地是符號連結，已拒絕寫入"))
        }
        Ok(_) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(path, fs::Permissions::from_mode(0o600))
                    .map_err(|_| CliError::general("無法設定診斷檔權限為 0600"))?;
            }
            Ok(())
        }
        Err(_) => Err(CliError::general("診斷檔寫入後無法確認")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use savehub_core::store::GameRow;

    fn sample_row() -> GameRow {
        GameRow {
            auto_sync: true,
            backup_keep: 5,
            base_id: Some("private-base".into()),
            held: None,
            conflict_id: Some("private-conflict".into()),
            pending: None,
            journal: None,
            config_version: Some(3),
            publishing: None,
            awaiting_start: false,
        }
    }

    #[test]
    fn game_fields_are_whitelisted_and_drop_identifiers() {
        let value = game_diagnostics(1, Some(&sample_row()), 2, 4);
        let obj = value.as_object().unwrap();
        let keys: BTreeSet<_> = obj.keys().cloned().collect();
        assert_eq!(
            keys,
            BTreeSet::from([
                "number".into(),
                "state".into(),
                "autoSync".into(),
                "backupKeep".into(),
                "configVersion".into(),
                "hasBase".into(),
                "restoredLocally".into(),
                "awaitingStart".into(),
                "pendingUpload".into(),
                "pendingPublish".into(),
                "interruptedReplace".into(),
                "interruptedPaused".into(),
                "hasConflict".into(),
                "boundTargets".into(),
                "backups".into(),
            ])
        );
        let text = value.to_string();
        assert!(!text.contains("private"));
        assert_eq!(value["state"], "conflict");
        assert_eq!(value["hasBase"], true);
        assert_eq!(value["hasConflict"], true);
    }

    #[test]
    fn unreadable_rows_keep_the_same_keys() {
        let readable = game_diagnostics(1, Some(&sample_row()), 1, 0);
        let unreadable = game_diagnostics(2, None, 1, 0);
        assert_eq!(
            readable.as_object().unwrap().keys().collect::<Vec<_>>(),
            unreadable.as_object().unwrap().keys().collect::<Vec<_>>()
        );
        assert_eq!(unreadable["state"], "unreadable");
    }

    #[cfg(unix)]
    #[test]
    fn write_refuses_overwrite_symlink_and_save_roots() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let dest = temp.path().join("diag.json");
        write_new_file(dest.to_str().unwrap(), "{\"ok\":true}", &[]).unwrap();
        let mode = fs::metadata(&dest).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert!(write_new_file(dest.to_str().unwrap(), "nope", &[]).is_err());
        assert_eq!(fs::read_to_string(&dest).unwrap(), "{\"ok\":true}");

        let link = temp.path().join("link.json");
        std::os::unix::fs::symlink(&dest, &link).unwrap();
        assert!(write_new_file(link.to_str().unwrap(), "nope", &[]).is_err());

        let save = temp.path().join("saves");
        fs::create_dir(&save).unwrap();
        let inside = save.join("diag.json");
        assert!(write_new_file(inside.to_str().unwrap(), "{}", &[save.clone()]).is_err());
        assert!(!inside.exists());

        let nested_parent = temp.path().join("out");
        fs::create_dir(&nested_parent).unwrap();
        let linked_parent = temp.path().join("linked-out");
        std::os::unix::fs::symlink(&nested_parent, &linked_parent).unwrap();
        let via_link = linked_parent.join("diag.json");
        assert!(write_new_file(via_link.to_str().unwrap(), "{}", &[]).is_err());
        assert!(!nested_parent.join("diag.json").exists());
    }
}
