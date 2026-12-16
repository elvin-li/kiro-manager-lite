// 零拷贝字体加载：通过 memmap2 只读映射系统 CJK 字体文件，避免数十 MB 字库进入可写堆内存。
use crate::logging::log;
use memmap2::Mmap;
use std::fs::File;
use std::path::Path;
use std::sync::Arc;

const CJK_FONT_CANDIDATES: &[(&str, u32)] = &[
    // macOS：Hiragino Sans GB (~22 MB) / PingFang / STHeiti
    ("/System/Library/Fonts/Hiragino Sans GB.ttc", 0),
    ("/System/Library/PrivateFrameworks/FontServices.framework/Versions/A/Resources/Reserved/PingFangUI.ttc", 0),
    ("/System/Library/Fonts/PingFang.ttc", 0),
    ("/System/Library/Fonts/STHeiti Light.ttc", 0),
    ("/System/Library/Fonts/Supplemental/Songti.ttc", 0),
    // Windows：微软雅黑 / 黑体
    (r"C:\Windows\Fonts\msyh.ttc", 0),
    (r"C:\Windows\Fonts\msyh.ttf", 0),
    (r"C:\Windows\Fonts\simhei.ttf", 0),
    // Linux：Noto CJK / 文泉驿
    ("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc", 0),
    ("/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc", 0),
    ("/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc", 0),
    ("/usr/share/fonts/wenquanyi/wqy-microhei/wqy-microhei.ttc", 0),
    ("/usr/share/fonts/truetype/wqy/wqy-microhei.ttc", 0),
];

fn try_mmap_font(path: &Path, index: u32) -> Option<(egui::FontData, String)> {
    if !path.exists() {
        return None;
    }
    let file = File::open(path).ok()?;
    let mmap = unsafe { Mmap::map(&file) }.ok()?;
    if mmap.len() < 128 {
        return None;
    }
    let blob: egui::epaint::text::Blob = Arc::new(mmap);
    let data = egui::FontData::from_blob(blob, index);
    Some((data, path.display().to_string()))
}

/// 为 egui 上下文注入只读 mmap 系统 CJK 字体作为回退字库
pub fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();

    for &(candidate, index) in CJK_FONT_CANDIDATES {
        if let Some((font_data, used_path)) = try_mmap_font(Path::new(candidate), index) {
            fonts
                .font_data
                .insert("system_cjk".to_string(), Arc::new(font_data));
            if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
                family.push("system_cjk".to_string());
            }
            if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
                family.push("system_cjk".to_string());
            }
            log("info", &format!("[UI] Loaded zero-copy mmap CJK font: {used_path}"));
            break;
        }
    }

    ctx.set_fonts(fonts);
}
