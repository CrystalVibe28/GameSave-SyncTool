//! Refresh token 的保存位置。

use savehub_core::api::TokenStore;

#[cfg(windows)]
mod platform {
    fn entry() -> Result<keyring::Entry, String> {
        keyring::Entry::new("SaveHub", "refresh-token").map_err(|e| format!("無法使用 Windows 認證管理員：{e}"))
    }

    pub fn load() -> Option<String> {
        entry().ok()?.get_password().ok()
    }

    pub fn save(token: Option<&str>) -> Result<(), String> {
        let entry = entry()?;
        let result = match token {
            Some(token) => entry.set_password(token),
            None => match entry.delete_credential() {
                Err(keyring::Error::NoEntry) => Ok(()),
                other => other,
            },
        };
        result.map_err(|e| format!("無法保存登入狀態：{e}"))
    }
}

/// shortcut: 其他平台只存在記憶體，僅供開發測試；正式支援 Linux GUI 時再接 Secret Service。
#[cfg(not(windows))]
mod platform {
    use std::sync::Mutex;

    static TOKEN: Mutex<Option<String>> = Mutex::new(None);

    pub fn load() -> Option<String> {
        TOKEN.lock().ok()?.clone()
    }

    pub fn save(token: Option<&str>) -> Result<(), String> {
        *TOKEN.lock().map_err(|e| e.to_string())? = token.map(Into::into);
        Ok(())
    }
}

pub struct Secrets;

impl TokenStore for Secrets {
    fn load(&self) -> Option<String> {
        platform::load()
    }

    fn save(&self, token: Option<&str>) -> Result<(), String> {
        platform::save(token)
    }
}
