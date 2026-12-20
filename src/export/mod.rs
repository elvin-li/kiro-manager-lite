pub mod xlsx;

use crate::runtime::spawn_blocking;
use crate::types::{ExportBundle, XlsxSheet};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// 保存对话框的类型筛选：与文件名扩展名一致的那一项排在最前
pub fn export_filters(filename: &str) -> Vec<(&'static str, &'static [&'static str])> {
    let known: [(&'static str, &'static [&'static str]); 5] = [
        ("JSON", &["json"]),
        ("日志", &["log"]),
        ("文本", &["txt"]),
        ("CSV", &["csv"]),
        ("Excel 工作簿", &["xlsx"]),
    ];
    let ext = Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    let mut matched = Vec::new();
    let mut rest = Vec::new();
    for (name, exts) in known {
        if exts.contains(&ext.as_str()) {
            matched.push((name, exts));
        } else {
            rest.push((name, exts));
        }
    }
    matched.extend(rest);
    matched.push(("全部文件", &["*"]));
    matched
}

/// 落盘后在系统文件管理器里定位该文件
pub fn reveal_exported(file_path: &Path) {
    #[cfg(target_os = "macos")]
    {
        let mut cmd = std::process::Command::new("open");
        cmd.arg("-R").arg(file_path);
        crate::util_child_env::apply_clean_env(&mut cmd);
        let _ = cmd.spawn();
    }
    #[cfg(target_os = "windows")]
    {
        let arg = format!("/select,{}", file_path.to_string_lossy());
        let _ = std::process::Command::new("explorer.exe").arg(arg).spawn();
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let target = file_path.parent().unwrap_or(file_path);
        let _ = open::that(target);
    }
}

pub fn pick_save_path_sync(
    title: &str,
    default_name: &str,
    filters: Vec<(&'static str, &'static [&'static str])>,
) -> Option<PathBuf> {
    let mut dlg = rfd::FileDialog::new()
        .set_title(title)
        .set_file_name(default_name);
    for (name, exts) in filters {
        dlg = dlg.add_filter(name, exts);
    }
    dlg.save_file()
}

pub async fn pick_save_path(
    title: &str,
    default_name: &str,
    filters: Vec<(&'static str, &'static [&'static str])>,
) -> Result<Option<PathBuf>, String> {
    let title = title.to_string();
    let default_name = default_name.to_string();
    spawn_blocking(move || pick_save_path_sync(&title, &default_name, filters))
        .await
        .map_err(|e| e.to_string())
}

/// 导出文本文件（JSON / 日志 / CSV / TXT）
pub async fn export_to_file(content: &str, filename: &str) -> Result<Value, String> {
    let title = if filename.ends_with(".log") {
        "导出日志"
    } else {
        "导出账号数据"
    };
    let Some(path) = pick_save_path(title, filename, export_filters(filename)).await? else {
        return Ok(json!({ "saved": false }));
    };
    crate::utils::write_file_atomic(&path, content.as_bytes(), Some(0o600))
        .await
        .map_err(|e| e.to_string())?;
    reveal_exported(&path);
    Ok(json!({ "saved": true, "path": path.to_string_lossy() }))
}

/// 打包导出 zip 到指定路径（原子写入，权限 0600）
pub async fn export_zip_to_path(bundle: &ExportBundle, path: &Path) -> Result<(), String> {
    if bundle.files.is_empty() {
        return Err("没有可打包的内容".to_string());
    }
    let files = bundle.files.clone();
    let bytes = spawn_blocking(move || xlsx::build_zip(&files))
        .await
        .map_err(|e| e.to_string())??;
    crate::utils::write_file_atomic(path, &bytes, Some(0o600))
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// 打包导出：把多个文件塞进一个 zip 再落盘
pub async fn export_to_zip(bundle: &ExportBundle, filename: &str) -> Result<Value, String> {
    if bundle.files.is_empty() {
        return Err("没有可打包的内容".to_string());
    }
    let filters = vec![("压缩包", &["zip"][..]), ("全部文件", &["*"][..])];
    let Some(path) = pick_save_path("导出压缩包", filename, filters).await? else {
        return Ok(json!({ "saved": false }));
    };
    let count = bundle.files.len();
    export_zip_to_path(bundle, &path).await?;
    reveal_exported(&path);
    Ok(json!({ "saved": true, "path": path.to_string_lossy(), "count": count }))
}

/// 导出 Excel 工作簿（.xlsx）到指定路径（原子写入，权限 0600）
pub async fn export_xlsx_to_path(sheet: &XlsxSheet, path: &Path) -> Result<(), String> {
    let sheet_owned = sheet.clone();
    let bytes = spawn_blocking(move || xlsx::build_xlsx(&sheet_owned))
        .await
        .map_err(|e| e.to_string())??;
    crate::utils::write_file_atomic(path, &bytes, Some(0o600))
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// 导出 Excel 工作簿（.xlsx）
pub async fn export_to_xlsx(sheet: &XlsxSheet, filename: &str) -> Result<Value, String> {
    let Some(path) = pick_save_path("导出表格", filename, export_filters(filename)).await?
    else {
        return Ok(json!({ "saved": false }));
    };
    export_xlsx_to_path(sheet, &path).await?;
    reveal_exported(&path);
    Ok(json!({ "saved": true, "path": path.to_string_lossy() }))
}
