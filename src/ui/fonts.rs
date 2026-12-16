// 零拷贝系统字体栈：通过 memmap2 只读映射本地 UI / CJK / 等宽字体，兼具原生 macOS/Win/Linux 锐利观感与极低内存占用。
use crate::logging::log;
use memmap2::Mmap;
use std::fs::File;
use std::path::Path;
use std::sync::Arc;

const PROPORTIONAL_LATIN_CANDIDATES: &[(&str, u32)] = &[
    ("/System/Library/Fonts/SFNS.ttf", 0),
    ("/System/Library/Fonts/HelveticaNeue.ttc", 0),
    (r"C:\Windows\Fonts\segoeui.ttf", 0),
    ("/usr/share/fonts/truetype/inter/Inter-Regular.ttf", 0),
    ("/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf", 0),
];

const CJK_FONT_CANDIDATES: &[(&str, u32)] = &[
    // macOS：Interface W3 (index 1) 与 SF Pro 基线更贴合，避开 PingFangUI 的苹果私有 hvgl 表
    ("/System/Library/Fonts/Hiragino Sans GB.ttc", 1),
    ("/System/Library/Fonts/Hiragino Sans GB.ttc", 0),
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

const MONO_FONT_CANDIDATES: &[(&str, u32)] = &[
    ("/System/Library/Fonts/Menlo.ttc", 0),
    ("/System/Library/Fonts/SFNSMono.ttf", 0),
    (r"C:\Windows\Fonts\consola.ttf", 0),
    ("/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf", 0),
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
    Some((data, format!("{}[{index}]", path.display())))
}

fn load_first(candidates: &[(&str, u32)]) -> Option<(egui::FontData, String)> {
    for &(candidate, index) in candidates {
        if let Some(found) = try_mmap_font(Path::new(candidate), index) {
            return Some(found);
        }
    }
    None
}

/// 为 egui 上下文注入只读 mmap 原生西文 UI / CJK / 等宽字体
pub fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();

    let latin = load_first(PROPORTIONAL_LATIN_CANDIDATES);
    let cjk = load_first(CJK_FONT_CANDIDATES);
    let mono = load_first(MONO_FONT_CANDIDATES);

    if let Some((font_data, used_path)) = latin {
        fonts
            .font_data
            .insert("system_ui_latin".to_string(), Arc::new(font_data));
        if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
            family.insert(0, "system_ui_latin".to_string());
        }
        log("info", &format!("[UI] Loaded zero-copy mmap UI font: {used_path}"));
    }

    if let Some((font_data, used_path)) = cjk {
        fonts
            .font_data
            .insert("system_cjk".to_string(), Arc::new(font_data));
        if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
            let idx = usize::from(family.first().is_some_and(|n| n == "system_ui_latin"));
            family.insert(idx, "system_cjk".to_string());
        }
        if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
            family.push("system_cjk".to_string());
        }
        log("info", &format!("[UI] Loaded zero-copy mmap CJK font: {used_path}"));
    }

    if let Some((font_data, used_path)) = mono {
        fonts
            .font_data
            .insert("system_mono".to_string(), Arc::new(font_data));
        if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
            family.insert(0, "system_mono".to_string());
        }
        log("info", &format!("[UI] Loaded zero-copy mmap Mono font: {used_path}"));
    }

    ctx.set_fonts(fonts);
}
