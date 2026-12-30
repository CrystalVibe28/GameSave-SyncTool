//! 已從遠端消失的遊戲仍可將本機備份另存新資料夾，不修改備份索引或同步狀態。

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use savehub_core::backup_restore::backup_file;
use savehub_core::hashing::{copy_hash, set_modified};
use savehub_core::manifest::{check_paths, fold};
use savehub_core::{APP_DIR, Error, Result, backup_location, engine::Engine, scanner::Kind};

pub fn export_play(engine: &Engine, id: &str, backup_id: &str, folder: &Path) -> Result<PathBuf> {
    let _pause = engine.pause().ok_or_else(|| Error::Invalid("仍有同步或備份正在進行，請稍後再試".into()))?;
    if engine.playing(id)?.is_none() {
        return Err(Error::Invalid("遊玩已結束，請重新確認".into()));
    }
    let mut backup = engine.store.backups(id)?.into_iter().find(|b| b.id == backup_id)
        .ok_or_else(|| Error::Invalid("找不到所選的本機備份".into()))?;
    let parent = fs::canonicalize(folder).map_err(Error::io(folder))?;
    let name = format!("SaveHub-{}", uuid::Uuid::new_v4());
    let destination = parent.join(&name);
    let work = parent.join(format!("{name}.partial"));
    let dir = PathBuf::from(fold(&parent.to_string_lossy()));
    if dir.iter().any(|part| part == APP_DIR) || backup_location::overlaps(&engine.store, &destination)? {
        return Err(Error::Invalid("請選擇備份位置以外的資料夾".into()));
    }
    for (_, row) in engine.store.all_paths()? {
        let path = fs::canonicalize(&row.path).unwrap_or(row.path);
        if dir.starts_with(fold(&path.to_string_lossy())) {
            return Err(Error::Invalid("請選擇同步存檔位置以外的資料夾".into()));
        }
    }
    for target in &backup.targets {
        if target.key.is_empty() || !target.key.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-')) {
            return Err(Error::Invalid("備份的目標代號不正確".into()));
        }
        match target.kind {
            Kind::Directory => check_paths(&target.entries)?,
            Kind::File if target.entries.len() <= 1 && target.entries.iter().all(|e| e.path == ".") => {}
            Kind::File => return Err(Error::Invalid("備份的單檔清單不正確".into())),
        }
    }
    backup_location::verify(&backup)?;
    // 只建立新目錄、新檔案。中斷時留下 .partial，全部讀回驗證成功才改名。
    fs::create_dir(&work).map_err(Error::io(&work))?;
    for target in &mut backup.targets {
        let output = work.join(format!("target-{}", target.key));
        fs::create_dir(&output).map_err(Error::io(&output))?;
        for entry in &target.entries {
            let from = backup_file(&target.dir, &entry.path);
            let to = backup_file(&output, &entry.path);
            let parent = to.parent().unwrap();
            fs::create_dir_all(parent).map_err(Error::io(parent))?;
            if fs::canonicalize(parent).map_err(Error::io(parent))? != parent {
                return Err(Error::LocalChanged);
            }
            let mut reader = File::open(&from).map_err(Error::io(&from))?.take(entry.size.saturating_add(1));
            let mut writer = File::create_new(&to).map_err(Error::io(&to))?;
            if copy_hash(&mut reader, &mut writer).map_err(Error::io(&to))? != entry.hash {
                return Err(Error::LocalChanged);
            }
            set_modified(&writer, entry.modified_at).and_then(|()| writer.sync_all()).map_err(Error::io(&to))?;
        }
        target.dir = output;
    }
    backup_location::verify(&backup)?;
    fs::rename(&work, &destination).map_err(Error::io(&destination))?;
    Ok(destination)
}

#[cfg(test)]
mod tests {
    use super::*;
    use savehub_core::{api::{Api, TokenStore}, engine::Engine, store::Store};
    use std::fs;

    #[test]
    fn export_copies_only_verified_play_backups_outside_sync_and_never_overwrites() {
        struct Offline;
        impl TokenStore for Offline {
            fn load(&self) -> Option<String> { None }
            fn save(&self, _: Option<&str>) -> std::result::Result<(), String> { Ok(()) }
        }

        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let save = dir.join("save");
        fs::create_dir_all(save.join("nested")).unwrap();
        fs::write(save.join("nested/slot"), b"old").unwrap();
        let store = Store::open(&dir.join("state.db")).unwrap();
        let target = r#"{"id":"t","key":"save","kind":"directory","includePatterns":[],"excludePatterns":[]}"#;
        store.set_path("g", "t", save.to_str().unwrap(), target).unwrap();
        store.set_setting("play:g", r#"{"sessionId":"session","startedAt":"2026-01-01T00:00:00Z"}"#).unwrap();
        let engine = Engine::new(store, Api::new(String::new(), Box::new(Offline)), Box::new(|| {})).with_wait(|_| {});
        engine.backup_play_local("g").unwrap();
        let backup = engine.store.backups("g").unwrap().remove(0);
        fs::write(save.join("nested/slot"), b"new").unwrap();
        let export = |path: &std::path::Path| export_play(&engine, "g", &backup.id, path);
        assert!(export(&save).is_err());
        assert!(export(&backup.targets[0].dir).is_err());
        let first = export(&dir).unwrap();
        assert_eq!(fs::read(first.join("target-save/nested/slot")).unwrap(), b"old");
        fs::write(first.join("target-save/nested/slot"), b"other").unwrap();
        assert_ne!(first, export(&dir).unwrap());
        assert_eq!(fs::read(first.join("target-save/nested/slot")).unwrap(), b"other");
        fs::write(backup.targets[0].dir.join("nested/slot"), b"bad").unwrap();
        assert!(export(&dir).is_err());
        assert_eq!(fs::read(save.join("nested/slot")).unwrap(), b"new");
        assert!(engine.playing("g").unwrap().is_some());
        assert!(engine.store.game("g").unwrap().base_id.is_none());
        drop(engine);
        fs::remove_dir_all(dir).unwrap();
    }
}
