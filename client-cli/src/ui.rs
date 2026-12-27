//! 終端機輸出格式化、高亮顯示與互動式確認工具。

use std::collections::BTreeMap;
use std::fmt;
use std::io::{self, BufRead, Write};

use savehub_core::api::{Game, Summary};
use savehub_core::engine::{ConflictView, Status};
use savehub_core::manifest::Diff;
use serde::Serialize;

use crate::cli::CliError;

const MAX_DIFF_LINES: usize = 200;

pub fn is_stdout_tty() -> bool {
    #[cfg(unix)]
    {
        unsafe { libc::isatty(libc::STDOUT_FILENO) == 1 }
    }
    #[cfg(not(unix))]
    {
        false
    }
}

pub fn is_stdin_tty() -> bool {
    #[cfg(unix)]
    {
        unsafe { libc::isatty(libc::STDIN_FILENO) == 1 }
    }
    #[cfg(not(unix))]
    {
        false
    }
}

pub fn use_color() -> bool {
    is_stdout_tty() && std::env::var_os("NO_COLOR").is_none()
}

pub fn highlight(text: &str) -> String {
    if use_color() {
        format!("\x1b[1;33m{text}\x1b[0m")
    } else {
        text.to_string()
    }
}

pub fn ok_badge(text: &str) -> String {
    if use_color() {
        format!("\x1b[1;32m{text}\x1b[0m")
    } else {
        text.to_string()
    }
}

pub fn warn_badge(text: &str) -> String {
    if use_color() {
        format!("\x1b[1;31m{text}\x1b[0m")
    } else {
        text.to_string()
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut idx = 0usize;
    while value >= 1024.0 && idx + 1 < UNITS.len() {
        value /= 1024.0;
        idx += 1;
    }
    format!("{value:.2} {}", UNITS[idx])
}

pub fn format_time(ts: Option<&impl fmt::Display>) -> String {
    ts.map(ToString::to_string).unwrap_or_else(|| "無".into())
}

pub fn upload_time(summary: &Summary) -> String {
    match &summary.completed_at {
        Some(ts) => ts.to_string(),
        None => summary.created_at.to_string(),
    }
}

pub fn print_json<T: Serialize>(value: &T) -> Result<(), CliError> {
    let text = serde_json::to_string_pretty(value)
        .map_err(|e| CliError::general(format!("JSON 序列化失敗：{e}")))?;
    println!("{text}");
    Ok(())
}

/// 兼容 `fix/missing-blob-repair`（`Status::MissingBlobs`）：
/// 不依賴分支合入順序即可辨識 `missingBlobs` 狀態；合入後亦可在呼叫端改為直接比對 enum 變體。
pub fn missing_blobs_message(status: &Status) -> Option<String> {
    let value = serde_json::to_value(status).ok()?;
    if value.get("state").and_then(|s| s.as_str()) == Some("missingBlobs") {
        Some(
            value
                .get("message")
                .and_then(|m| m.as_str())
                .unwrap_or("伺服器最新版缺少部分存檔檔案，請於保有完整存檔的裝置執行同步以補傳")
                .to_string(),
        )
    } else {
        None
    }
}

/// 兼容 `fix/missing-blob-repair`（`Game.has_missing_blobs`）：
/// 不依賴分支合入順序即可讀取缺檔旗標；合入後可直接改讀 `game.has_missing_blobs`。
pub fn game_has_missing_blobs(game: &Game) -> bool {
    serde_json::to_value(game)
        .ok()
        .and_then(|v| v.get("hasMissingBlobs").and_then(|b| b.as_bool()))
        .unwrap_or(false)
}

/// 印出各目標的檔案差異清單（與桌面版一致，超過 200 筆時彙整剩餘數量）。
pub fn print_diff(targets: &BTreeMap<String, Diff>) {
    print_diff_keys(targets, None);
}

/// 僅印出指定 `only_keys` 目標的檔案差異（避免克隆未實作 `Clone` 的 `Diff`）。
pub fn print_diff_keys(targets: &BTreeMap<String, Diff>, only_keys: Option<&[String]>) {
    let mut shown = 0usize;
    let mut total = 0usize;
    for (key, diff) in targets {
        if let Some(allowed) = only_keys
            && !allowed.iter().any(|k| k == key)
        {
            continue;
        }
        for (label, list) in [
            ("新增", &diff.added),
            ("變更", &diff.changed),
            ("移除", &diff.removed),
        ] {
            for entry in list {
                total += 1;
                if shown < MAX_DIFF_LINES {
                    let display_path = if entry.path == "." {
                        key.clone()
                    } else {
                        format!("{key}/{}", entry.path)
                    };
                    println!("  [{label}] {display_path} ({})", format_bytes(entry.size));
                    shown += 1;
                }
            }
        }
    }
    if total == 0 {
        println!("  （檔案內容完全相同）");
    } else if total > shown {
        println!("  … 另外還有 {} 個檔案", total - shown);
    }
}

/// 依計劃規範顯示衝突雙方資訊：最後存檔時間、上傳時間、裝置名稱，並高亮伺服器最新版。
pub fn print_conflict(view: &ConflictView, current_device_id: &str) {
    let is_this_device = !current_device_id.is_empty() && view.local.device_id == current_device_id;
    let local_tag = if is_this_device {
        "[本機衝突版本 · 目前裝置]"
    } else {
        "[衝突版本 · 其他裝置]"
    };
    let latest_tag = highlight("★ [伺服器最新版]");

    println!("衝突 ID：{}", view.id);
    println!();
    println!("  1) {local_tag}");
    println!("     裝置名稱：{}", view.local.device_name);
    println!("     最後存檔時間：{}", format_time(view.local.latest_file_modified_at.as_ref()));
    println!("     上傳時間：{}", upload_time(&view.local));
    println!(
        "     檔案：{} 個，共 {}",
        view.local.file_count,
        format_bytes(view.local.total_bytes)
    );
    println!("     Snapshot ID：{}", view.local.id);
    println!();
    println!("  2) {latest_tag}");
    println!("     裝置名稱：{}", view.latest.device_name);
    println!("     最後存檔時間：{}", format_time(view.latest.latest_file_modified_at.as_ref()));
    println!("     上傳時間：{}", upload_time(&view.latest));
    println!(
        "     檔案：{} 個，共 {}",
        view.latest.file_count,
        format_bytes(view.latest.total_bytes)
    );
    println!("     Snapshot ID：{}", view.latest.id);
    println!();
    println!("  「{}」的版本相較於伺服器最新版的差異：", view.local.device_name);
    print_diff(&view.targets);
}

/// 互動式讀取一般文字欄位（輸出提示到 stderr，保持 stdout 乾淨）。
pub fn prompt_text(prompt: &str, default: Option<&str>) -> Result<String, CliError> {
    if !is_stdin_tty() {
        return Err(CliError::usage(format!(
            "目前為非互動式模式，請以命令列選項提供「{prompt}」"
        )));
    }
    let mut stderr = io::stderr();
    match default {
        Some(def) if !def.is_empty() => write!(stderr, "{prompt} [{def}]: "),
        _ => write!(stderr, "{prompt}: "),
    }
    .map_err(|e| CliError::general(format!("無法輸出提示：{e}")))?;
    stderr
        .flush()
        .map_err(|e| CliError::general(format!("無法輸出提示：{e}")))?;
    let mut line = String::new();
    io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| CliError::general(format!("讀取輸入失敗：{e}")))?;
    let trimmed = line.trim();
    if trimmed.is_empty() {
        if let Some(def) = default {
            return Ok(def.to_string());
        }
    }
    Ok(trimmed.to_string())
}

/// 互動式 yes/no 確認；非互動環境未提供 `--yes` 時回傳 `ACTION_REQUIRED`。
pub fn confirm(prompt: &str, auto_yes: bool) -> Result<bool, CliError> {
    if auto_yes {
        return Ok(true);
    }
    if !is_stdin_tty() {
        return Err(CliError::action_required(format!(
            "需要確認「{prompt}」，但目前為非互動式模式。請檢視上方資訊後加上 --yes 重試。"
        )));
    }
    let mut stderr = io::stderr();
    write!(stderr, "{prompt} [y/N]: ")
        .map_err(|e| CliError::general(format!("無法輸出確認提示：{e}")))?;
    stderr
        .flush()
        .map_err(|e| CliError::general(format!("無法輸出確認提示：{e}")))?;
    let mut line = String::new();
    io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| CliError::general(format!("讀取確認輸入失敗：{e}")))?;
    let ans = line.trim().to_ascii_lowercase();
    Ok(matches!(ans.as_str(), "y" | "yes"))
}

/// 互動式多選項選擇（例如衝突或首次連結方向），回傳所選鍵值或 `None` 表示取消。
pub fn prompt_choice(title: &str, options: &[(&str, &str)]) -> Result<Option<String>, CliError> {
    if !is_stdin_tty() {
        return Ok(None);
    }
    let mut stderr = io::stderr();
    writeln!(stderr, "{title}").map_err(|e| CliError::general(e.to_string()))?;
    for (idx, (_, label)) in options.iter().enumerate() {
        writeln!(stderr, "  [{}] {label}", idx + 1).map_err(|e| CliError::general(e.to_string()))?;
    }
    writeln!(stderr, "  [q] 取消").map_err(|e| CliError::general(e.to_string()))?;
    write!(stderr, "請選擇 [1-{}/q]: ", options.len()).map_err(|e| CliError::general(e.to_string()))?;
    stderr.flush().map_err(|e| CliError::general(e.to_string()))?;

    let mut line = String::new();
    io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| CliError::general(format!("讀取選項失敗：{e}")))?;
    let trimmed = line.trim().to_ascii_lowercase();
    if trimmed.is_empty() || trimmed == "q" || trimmed == "quit" {
        return Ok(None);
    }
    if let Ok(num) = trimmed.parse::<usize>()
        && num >= 1
        && num <= options.len()
    {
        return Ok(Some(options[num - 1].0.to_string()));
    }
    for (key, _) in options {
        if trimmed == *key {
            return Ok(Some((*key).to_string()));
        }
    }
    Err(CliError::usage(format!("無效的選項「{trimmed}」")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_human_readable_bytes() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1024), "1.00 KiB");
        assert_eq!(format_bytes(1536), "1.50 KiB");
        assert_eq!(format_bytes(1024 * 1024), "1.00 MiB");
    }

    #[test]
    fn auto_yes_skips_tty_requirement() {
        assert!(confirm("測試確認", true).unwrap());
    }

    #[test]
    fn missing_blobs_helpers_handle_non_missing_values_cleanly() {
        assert_eq!(missing_blobs_message(&Status::Synced), None);
        assert_eq!(
            missing_blobs_message(&Status::Error {
                message: "boom".into()
            }),
            None
        );
        let game: Game = serde_json::from_value(serde_json::json!({
            "id": "g1",
            "name": "game",
            "configVersion": 1,
            "latest": null,
            "openConflictCount": 0,
            "deletedAt": null
        }))
        .unwrap();
        assert!(!game_has_missing_blobs(&game));
    }
}
