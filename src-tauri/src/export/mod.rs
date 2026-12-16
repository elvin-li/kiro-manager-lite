pub mod xlsx;

use crate::types::{ExportBundle, XlsxSheet};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use tauri::{AppHandle, Manager, Runtime};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;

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
pub fn reveal_exported<R: Runtime>(app: &AppHandle<R>, file_path: &Path) {
    let _ = app.opener().reveal_item_in_dir(file_path);
}

async fn pick_save_path<R: Runtime>(
    app: &AppHandle<R>,
    title: &str,
    default_name: &str,
    filters: Vec<(&'static str, &'static [&'static str])>,
) -> Result<Option<PathBuf>, String> {
    let mut builder = app
        .dialog()
        .file()
        .set_title(title)
        .set_file_name(default_name);
    for (name, exts) in filters {
        builder = builder.add_filter(name, exts);
    }
    if let Some(win) = app.get_webview_window("main") {
        builder = builder.set_parent(&win);
    }

    let (tx, rx) = tokio::sync::oneshot::channel();
    builder.save_file(move |picked| {
        let _ = tx.send(picked);
    });

    let picked = rx.await.map_err(|e| e.to_string())?;
    match picked {
        Some(fp) => fp.into_path().map(Some).map_err(|e| e.to_string()),
        None => Ok(None),
    }
}

/// 导出文本文件（JSON / 日志 / CSV / TXT）
pub async fn export_to_file<R: Runtime>(
    app: &AppHandle<R>,
    content: &str,
    filename: &str,
) -> Result<Value, String> {
    let title = if filename.ends_with(".log") {
        "导出日志"
    } else {
        "导出账号数据"
    };
    let Some(path) = pick_save_path(app, title, filename, export_filters(filename)).await? else {
        return Ok(json!({ "saved": false }));
    };
    tokio::fs::write(&path, content.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    reveal_exported(app, &path);
    Ok(json!({ "saved": true, "path": path.to_string_lossy() }))
}

/// 打包导出：把多个文件塞进一个 zip 再落盘
pub async fn export_to_zip<R: Runtime>(
    app: &AppHandle<R>,
    bundle: &ExportBundle,
    filename: &str,
) -> Result<Value, String> {
    if bundle.files.is_empty() {
        return Err("没有可打包的内容".to_string());
    }
    let filters = vec![("压缩包", &["zip"][..]), ("全部文件", &["*"][..])];
    let Some(path) = pick_save_path(app, "导出压缩包", filename, filters).await? else {
        return Ok(json!({ "saved": false }));
    };
    let files = bundle.files.clone();
    let count = files.len();
    let bytes = tokio::task::spawn_blocking(move || xlsx::build_zip(&files))
        .await
        .map_err(|e| e.to_string())??;
    tokio::fs::write(&path, &bytes)
        .await
        .map_err(|e| e.to_string())?;
    reveal_exported(app, &path);
    Ok(json!({ "saved": true, "path": path.to_string_lossy(), "count": count }))
}

/// 导出 Excel 工作簿（.xlsx）
pub async fn export_to_xlsx<R: Runtime>(
    app: &AppHandle<R>,
    sheet: &XlsxSheet,
    filename: &str,
) -> Result<Value, String> {
    let Some(path) = pick_save_path(app, "导出表格", filename, export_filters(filename)).await?
    else {
        return Ok(json!({ "saved": false }));
    };
    let sheet_owned = sheet.clone();
    let bytes = tokio::task::spawn_blocking(move || xlsx::build_xlsx(&sheet_owned))
        .await
        .map_err(|e| e.to_string())??;
    tokio::fs::write(&path, &bytes)
        .await
        .map_err(|e| e.to_string())?;
    reveal_exported(app, &path);
    Ok(json!({ "saved": true, "path": path.to_string_lossy() }))
}
