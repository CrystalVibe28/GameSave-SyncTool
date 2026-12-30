//! 終端機輸出格式化、高亮顯示與互動式確認工具。

use std::collections::BTreeMap;
use std::fmt;
use std::io::{self, BufRead, Write};

use savehub_core::api::Summary;
use savehub_core::engine::ConflictView;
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

/// 備註可由其他裝置寫入，換行與控制字元（含終端機跳脫序列）一律換成空白，避免破壞版面。
pub fn single_line(text: &str) -> String {
    text.replace(char::is_control, " ")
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

/// `savehub` 與 `savehubd` 結束前的錯誤輸出。
pub fn emit_error(err: &CliError, json_mode: bool) {
    if json_mode {
        if !err.json_emitted {
            let payload = serde_json::json!({
                "error": err.message,
                "exitCode": err.code,
            });
            // 單行輸出，`watch --json` 的逐行讀取端在啟動失敗時也能解析
            println!("{payload}");
        }
    } else {
        eprintln!("錯誤：{}", err.message);
    }
}

/// 印出各目標的檔案差異清單：移除項目一律排最前且不截斷，其餘項目超過 200 筆時彙整剩餘數量。
pub fn print_diff(targets: &BTreeMap<String, Diff>) {
    print_diff_keys(targets, None, false);
}

/// 僅印出指定 `only_keys` 目標的檔案差異（避免克隆未實作 `Clone` 的 `Diff`）。
/// `reverse` 列出相反方向的變動，即改以比較前的內容取代比較後的內容。
pub fn print_diff_keys(targets: &BTreeMap<String, Diff>, only_keys: Option<&[String]>, reverse: bool) {
    for line in format_diff_lines(targets, only_keys, reverse) {
        println!("{line}");
    }
}

/// 產生差異顯示列：將「移除」排在最前且永不截斷，避免大量新增檔案遮住即將刪除的存檔。
pub fn format_diff_lines(
    targets: &BTreeMap<String, Diff>,
    only_keys: Option<&[String]>,
    reverse: bool,
) -> Vec<String> {
    let mut lines = Vec::new();
    let matches_filter = |key: &String| match only_keys {
        Some(allowed) => allowed.iter().any(|k| k == key),
        None => true,
    };

    // 第一輪：先完整輸出所有移除項目（不設上限）
    for (key, diff) in targets {
        if !matches_filter(key) {
            continue;
        }
        for entry in if reverse { &diff.added } else { &diff.removed } {
            let display_path = if entry.path == "." {
                key.clone()
            } else {
                format!("{key}/{}", entry.path)
            };
            lines.push(format!("  [移除] {display_path} ({})", format_bytes(entry.size)));
        }
    }

    // 第二輪：輸出變更與新增項目（超過 MAX_DIFF_LINES 時彙整）
    let mut shown_other = 0usize;
    let mut total_other = 0usize;
    for (key, diff) in targets {
        if !matches_filter(key) {
            continue;
        }
        let added = if reverse { &diff.removed } else { &diff.added };
        for (label, list) in [("變更", &diff.changed), ("新增", added)] {
            for entry in list {
                total_other += 1;
                if shown_other < MAX_DIFF_LINES {
                    let display_path = if entry.path == "." {
                        key.clone()
                    } else {
                        format!("{key}/{}", entry.path)
                    };
                    // 「變更」只記錄比較後的大小，反方向時那不是將寫入的內容
                    let size = if reverse && label == "變更" {
                        String::new()
                    } else {
                        format!(" ({})", format_bytes(entry.size))
                    };
                    lines.push(format!("  [{label}] {display_path}{size}"));
                    shown_other += 1;
                }
            }
        }
    }

    if lines.is_empty() {
        lines.push("  （檔案內容完全相同）".into());
    } else if total_other > shown_other {
        lines.push(format!("  … 另外還有 {} 個新增或變更的檔案", total_other - shown_other));
    }
    lines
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
    println!("  若保留「{}」的版本，伺服器最新版會有以下變動：", view.local.device_name);
    print_diff(&view.targets);
    println!("  若使用伺服器最新版，「{}」會有以下變動（替換前先備份）：", view.local.device_name);
    print_diff_keys(&view.targets, None, true);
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
    fn single_line_removes_newlines_and_escape_sequences() {
        assert_eq!(single_line("第一行\n\x1b[31m紅"), "第一行  [31m紅");
    }

    #[test]
    fn auto_yes_skips_tty_requirement() {
        assert!(confirm("測試確認", true).unwrap());
    }

    #[test]
    fn diff_lists_all_removed_first_without_truncation() {
        let entry = |path: String| -> savehub_core::manifest::FileEntry {
            serde_json::from_value(serde_json::json!({
                "path": path,
                "hash": "0".repeat(64),
                "size": 10,
                "modifiedAt": "2026-01-01T00:00:00Z"
            }))
            .unwrap()
        };
        let mut diff = Diff::default();
        for i in 0..250 {
            diff.added.push(entry(format!("add/{i:03}.sav")));
        }
        for i in 0..5 {
            diff.removed.push(entry(format!("del/{i}.sav")));
        }
        let targets: BTreeMap<String, Diff> = [("save".to_string(), diff)].into();
        let lines = format_diff_lines(&targets, None, false);
        // 前 5 列必須全為移除項目，其後 200 列新增 + 1 列彙整
        assert_eq!(lines.len(), 5 + MAX_DIFF_LINES + 1);
        for (i, line) in lines.iter().take(5).enumerate() {
            assert!(line.contains(&format!("[移除] save/del/{i}.sav")), "{line}");
        }
        assert!(lines.last().unwrap().contains("另外還有 50 個新增或變更的檔案"));
        // 反方向（改以本機為準）時，伺服器會移除全部只存在遠端的檔案，同樣不可截斷
        let lines = format_diff_lines(&targets, None, true);
        assert_eq!(lines.len(), 255);
        assert!(lines[..250].iter().all(|l| l.contains("[移除] save/add/")));
        assert!(lines[250..].iter().all(|l| l.contains("[新增] save/del/")));
    }
}
