// 零拷贝系统字体栈：通过 memmap2 只读映射本地 UI / CJK / Bold / 等宽字体，同一字体文件只 mmap 一次。
use crate::logging::log;
use memmap2::Mmap;
use std::collections::HashMap;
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

const BOLD_LATIN_CANDIDATES: &[(&str, u32)] = &[
    ("/System/Library/Fonts/HelveticaNeue.ttc", 1),
    (r"C:\Windows\Fonts\segoeuib.ttf", 0),
    ("/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf", 0),
    ("/usr/share/fonts/truetype/inter/Inter-Bold.ttf", 0),
    ("/usr/share/fonts/truetype/noto/NotoSans-Bold.ttf", 0),
];

const BOLD_CJK_CANDIDATES: &[(&str, u32)] = &[
    ("/System/Library/Fonts/Hiragino Sans GB.ttc", 3),
    ("/System/Library/Fonts/STHeiti Medium.ttc", 1),
    ("/System/Library/Fonts/STHeiti Medium.ttc", 0),
    (r"C:\Windows\Fonts\msyhbd.ttc", 0),
    ("/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc", 0),
    ("/usr/share/fonts/noto-cjk/NotoSansCJK-Bold.ttc", 0),
    ("/usr/share/fonts/truetype/noto/NotoSansCJK-Bold.ttc", 0),
];

const MONO_FONT_CANDIDATES: &[(&str, u32)] = &[
    ("/System/Library/Fonts/Menlo.ttc", 0),
    ("/System/Library/Fonts/SFNSMono.ttf", 0),
    (r"C:\Windows\Fonts\consola.ttf", 0),
    ("/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf", 0),
];

const EXTRA_CJK_FALLBACK_CANDIDATES: &[(&str, u32)] = &[
    // macOS：繁中/日文/韩文后备字库（零拷贝 mmap，排在 zh-CN 后不影响简中观感）
    ("/System/Library/Fonts/STHeiti Light.ttc", 0),
    ("/System/Library/Fonts/AppleSDGothicNeo.ttc", 0),
    // Windows：韩文/日文后备
    (r"C:\Windows\Fonts\malgun.ttf", 0),
    (r"C:\Windows\Fonts\msgothic.ttc", 0),
    // Linux：Noto CJK KR/JP/TC
    ("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc", 1),
    ("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc", 2),
];

fn try_mmap_font(
    cache: &mut HashMap<&'static str, egui::epaint::text::Blob>,
    path_str: &'static str,
    index: u32,
) -> Option<(egui::FontData, String)> {
    if let Some(blob) = cache.get(path_str) {
        let data = egui::FontData::from_blob(Arc::clone(blob), index);
        return Some((data, format!("{path_str}[{index}]")));
    }
    let path = Path::new(path_str);
    if !path.exists() {
        return None;
    }
    let file = File::open(path).ok()?;
    let mmap = unsafe { Mmap::map(&file) }.ok()?;
    if mmap.len() < 128 {
        return None;
    }
    let blob: egui::epaint::text::Blob = Arc::new(mmap);
    cache.insert(path_str, Arc::clone(&blob));
    let data = egui::FontData::from_blob(blob, index);
    Some((data, format!("{path_str}[{index}]")))
}

fn load_first(
    cache: &mut HashMap<&'static str, egui::epaint::text::Blob>,
    candidates: &[(&'static str, u32)],
) -> Option<(egui::FontData, String)> {
    for &(candidate, index) in candidates {
        if let Some(found) = try_mmap_font(cache, candidate, index) {
            return Some(found);
        }
    }
    None
}

/// 为 egui 上下文注入只读 mmap 原生西文 UI / CJK / Bold / 等宽字体
pub fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::empty();
    let mut blob_cache: HashMap<&'static str, egui::epaint::text::Blob> = HashMap::new();

    let latin = load_first(&mut blob_cache, PROPORTIONAL_LATIN_CANDIDATES);
    let cjk = load_first(&mut blob_cache, CJK_FONT_CANDIDATES);
    let bold_latin = load_first(&mut blob_cache, BOLD_LATIN_CANDIDATES);
    let bold_cjk = load_first(&mut blob_cache, BOLD_CJK_CANDIDATES);
    let mono = load_first(&mut blob_cache, MONO_FONT_CANDIDATES);

    if let Some((font_data, used_path)) = latin {
        fonts
            .font_data
            .insert("system_ui_latin".to_string(), Arc::new(font_data));
        if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
            family.insert(0, "system_ui_latin".to_string());
        }
        log(
            "info",
            &format!("[UI] Loaded zero-copy mmap UI font: {used_path}"),
        );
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
        log(
            "info",
            &format!("[UI] Loaded zero-copy mmap CJK font: {used_path}"),
        );
    }

    // 粗体字体族：用于卡片标题、KPI 数字、按钮/导航选中态、弹窗标题等 font-weight >= 500 场景
    let mut bold_family = Vec::new();
    if let Some((font_data, used_path)) = bold_latin {
        fonts
            .font_data
            .insert("system_ui_bold".to_string(), Arc::new(font_data));
        bold_family.push("system_ui_bold".to_string());
        log(
            "info",
            &format!("[UI] Loaded zero-copy mmap Bold UI font: {used_path}"),
        );
    }
    if let Some((font_data, used_path)) = bold_cjk {
        fonts
            .font_data
            .insert("system_cjk_bold".to_string(), Arc::new(font_data));
        bold_family.push("system_cjk_bold".to_string());
        log(
            "info",
            &format!("[UI] Loaded zero-copy mmap Bold CJK font: {used_path}"),
        );
    }
    if let Some(prop) = fonts.families.get(&egui::FontFamily::Proportional) {
        for name in prop {
            if !bold_family.contains(name) {
                bold_family.push(name.clone());
            }
        }
    }
    fonts
        .families
        .insert(egui::FontFamily::Name("bold".into()), bold_family);

    if let Some((font_data, used_path)) = mono {
        fonts
            .font_data
            .insert("system_mono".to_string(), Arc::new(font_data));
        if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
            family.insert(0, "system_mono".to_string());
        }
        // Append monospace as last-resort glyph fallback for Proportional / Bold
        if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
            family.push("system_mono".to_string());
        }
        if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Name("bold".into())) {
            family.push("system_mono".to_string());
        }
        log(
            "info",
            &format!("[UI] Loaded zero-copy mmap Mono font: {used_path}"),
        );
    }

    // 多语言后备字库（繁中 / 日语 / 韩语），零拷贝 mmap，不改变简中主字体
    for (idx, &(candidate, face_idx)) in EXTRA_CJK_FALLBACK_CANDIDATES.iter().enumerate() {
        if let Some((font_data, used_path)) = try_mmap_font(&mut blob_cache, candidate, face_idx) {
            let key = format!("system_cjk_extra_{idx}");
            fonts.font_data.insert(key.clone(), Arc::new(font_data));
            if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
                family.push(key.clone());
            }
            if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Name("bold".into())) {
                family.push(key.clone());
            }
            if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
                family.push(key);
            }
            log(
                "info",
                &format!("[UI] Loaded zero-copy mmap i18n fallback font: {used_path}"),
            );
        }
    }

    ctx.set_fonts(fonts);
}
