use std::path::{Path, PathBuf};

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("已取消本次傳輸，原同步排程不變")]
    Cancelled,
    #[error("無法連線到伺服器：{0}")]
    Network(String),
    #[error("{message}（{code}）")]
    Api {
        status: u16,
        code: String,
        message: String,
        conflict_id: Option<String>,
    },
    #[error("無法確認 NAS 版本歷史，已暫停同步。請重新比對並選擇要保留的版本")]
    HistoryChanged,
    #[error("請重新登入")]
    LoggedOut,
    #[error("本機檔案剛被修改，請重新確認")]
    LocalChanged,
    #[error("無法存取 {path}：{source}")]
    Io { path: PathBuf, source: std::io::Error },
    #[error("本機資料庫錯誤：{0}")]
    Db(#[from] rusqlite::Error),
    #[error("資料格式錯誤：{0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Invalid(String),
}

impl Error {
    pub fn io(path: impl AsRef<Path>) -> impl FnOnce(std::io::Error) -> Error {
        let path = path.as_ref().to_path_buf();
        move |source| Error::Io { path, source }
    }

    pub fn code(&self) -> &str {
        match self {
            Error::Api { code, .. } => code,
            _ => "",
        }
    }
}
