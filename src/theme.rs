//! 主题：强调色 + 全局字体（设置页可调，持久化到数据目录）
//!
//! - 强调色：预设色板 + 选色盘（WinUI ColorPicker）。存 ARGB u32；
//!   各处 `accent()` 动态读取（编译期常量无法动态，BILI_PINK 全部替换为本色）。
//! - 字体：FontFamily 属性可继承——app.rs 把字体设到 NavigationView 一处，
//!   全窗口文本跟随（未覆盖显式设置过 FontFamily 的控件，本项目没有）。

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

use windows_reactor::Color;

/// 默认强调色：B 站粉
pub const DEFAULT_ACCENT: u32 = 0xFF_FB72_99;

static ACCENT: AtomicU32 = AtomicU32::new(DEFAULT_ACCENT);

fn accent_path() -> PathBuf {
    crate::storage::data_dir().join("accent.json")
}

fn font_path() -> PathBuf {
    crate::storage::data_dir().join("font.json")
}

/// 当前强调色（启动时 load_accent 注入；设置页改动时 set_accent）
pub fn accent() -> Color {
    let v = ACCENT.load(Ordering::Relaxed);
    Color {
        a: ((v >> 24) & 0xFF) as u8,
        r: ((v >> 16) & 0xFF) as u8,
        g: ((v >> 8) & 0xFF) as u8,
        b: (v & 0xFF) as u8,
    }
}

/// 当前强调色 ARGB（设置页回显选中态用）
pub fn accent_argb() -> u32 {
    ACCENT.load(Ordering::Relaxed)
}

/// 设置并持久化强调色
pub fn set_accent(argb: u32) {
    ACCENT.store(argb, Ordering::Relaxed);
    if let Ok(json) = serde_json::to_string(&argb) {
        let _ = std::fs::write(accent_path(), json);
    }
}

/// 启动时读取持久化强调色（main 调用；文件缺失保持默认粉）
pub fn load_accent() {
    if let Some(v) = std::fs::read_to_string(accent_path())
        .ok()
        .and_then(|s| serde_json::from_str::<u32>(&s).ok())
    {
        ACCENT.store(v, Ordering::Relaxed);
    }
}

/// 预设色板（设置页色块；名称, ARGB）
pub const PRESETS: [(&str, u32); 6] = [
    ("B站粉", 0xFF_FB72_99),
    ("远峰蓝", 0xFF_3D7E_F6),
    ("紫罗兰", 0xFF_9B59_E0),
    ("青翠绿", 0xFF_2ECC_71),
    ("暖橙", 0xFF_E67E_22),
    ("石墨黑", 0xFF_4A4A_55),
];

// ===== 全局字体 =====

static FONT: std::sync::OnceLock<Mutex<String>> = std::sync::OnceLock::new();

fn font_cell() -> &'static Mutex<String> {
    FONT.get_or_init(|| Mutex::new(String::from("微软雅黑")))
}

/// 当前全局字体
pub fn font() -> String {
    font_cell().lock().unwrap().clone()
}

/// 设置并持久化全局字体（立即生效：全局默认字体 → 所有 TextBlock）
pub fn set_font(name: &str) {
    *font_cell().lock().unwrap() = name.to_string();
    let _ = std::fs::write(font_path(), name);
    windows_reactor::set_default_font_family(name);
}

/// 启动时读取持久化字体
pub fn load_font() {
    let path = font_path();
    let Ok(name) = std::fs::read_to_string(&path) else {
        return;
    };
    let name = name.trim().to_string();
    if name.is_empty() {
        return;
    }
    // 崩溃循环保护：上次会话未活过宽限期（10s 内崩溃/被杀）→ 该字体大概率
    // 与 XAML 不兼容（如 HarmonyOS Sans SC 会导致整树渲染失败黑屏）→
    // 跳过应用并清除，保证下次启动必然可用。
    let ok_marker = font_path().with_extension("ok");
    if !ok_marker.exists() {
        crate::diag(format!("[theme] 字体 '{name}' 上次会话疑似崩溃，跳过并清除"));
        let _ = std::fs::remove_file(&path);
        return;
    }
    let _ = std::fs::remove_file(&ok_marker);
    windows_reactor::set_default_font_family(&name);
    *font_cell().lock().unwrap() = name.clone();
    // 宽限期存活 → 写标记；期间崩溃则下次启动走上面的保护
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(10));
        let _ = std::fs::write(ok_marker, &name);
    });
}

// ===================== 选色盘弹窗 =====================

thread_local! {
    static COLOR_PICKER_WINDOW: std::cell::RefCell<Option<windows_reactor::WindowHandle>> =
        const { std::cell::RefCell::new(None) };
}

/// 打开选色盘弹窗（独立小窗；拖动即时生效——on_color_changed 直接写强调色）
pub fn open_color_picker_window(initial_argb: u32) {
    COLOR_PICKER_WINDOW.with(|slot| {
        if let Some(h) = slot.borrow().as_ref() {
            h.close();
        }
    });
    let saved = crate::cdn::backdrop_name();
    let mut window = windows_reactor::ReactorWindow::new()
        .title("自定义主题色")
        .inner_size(440.0, 560.0);
    window = match saved.as_str() {
        "mica_alt" => window.backdrop(windows_reactor::Backdrop::MicaAlt),
        "none" => window,
        _ => window.backdrop(windows_reactor::Backdrop::Acrylic),
    };
    match window.render(move |cx| color_picker_view(cx, initial_argb)) {
        Ok(h) => COLOR_PICKER_WINDOW.with(|slot| *slot.borrow_mut() = Some(h)),
        Err(e) => eprintln!("[color-picker] 打开失败: {e}"),
    }
}

fn color_picker_view(_cx: &mut windows_reactor::RenderCx, initial_argb: u32) -> windows_reactor::Element {
    use windows_reactor::*;
    let text_primary = Color {
        a: 255,
        r: 0xEF,
        g: 0xEF,
        b: 0xF3,
    };
    vstack((
        text_block("选择主题色")
            .font_size(16.0)
            .bold()
            .foreground(text_primary),
        ColorPicker::new(ColorArgb {
            a: ((initial_argb >> 24) & 0xFF) as u8,
            r: ((initial_argb >> 16) & 0xFF) as u8,
            g: ((initial_argb >> 8) & 0xFF) as u8,
            b: (initial_argb & 0xFF) as u8,
        })
        .hex_input_visible(true)
        .color_slider_visible(true)
        .on_color_changed(move |(a, r, g, b): (u8, u8, u8, u8)| {
            set_accent(((a as u32) << 24) | ((r as u32) << 16) | ((g as u32) << 8) | b as u32);
        })
        .horizontal_alignment(HorizontalAlignment::Stretch),
    ))
    .spacing(12.0)
    .padding(Thickness {
        left: 16.0,
        top: 16.0,
        right: 16.0,
        bottom: 16.0,
    })
    .into()
}

/// 系统已安装字体族（DirectWrite 枚举，按本地化名取中文/英文名，排序去重）。
/// 枚举较慢（数百族），OnceLock 缓存——设置页打开时取一次。
pub fn system_fonts() -> &'static Vec<String> {
    static FONTS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    FONTS.get_or_init(|| {
        use windows::Win32::dwrite::{
            DWriteCreateFactory, IDWriteFactory, DWRITE_FACTORY_TYPE_SHARED,
        };
        let mut out: Vec<String> = Vec::new();
        unsafe {
            let Ok(factory) = DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED)
            else {
                return out;
            };
            let mut coll: Option<windows::Win32::dwrite::IDWriteFontCollection> = None;
            if factory.GetSystemFontCollection(&mut coll, false).is_err() {
                crate::diag("[fonts] GetSystemFontCollection 失败");
                return out;
            }
            let Some(coll) = coll else { return out };
            let count = coll.GetFontFamilyCount();
            let mut fail_family = 0u32;
            let mut fail_names = 0u32;
            let mut fail_string = 0u32;
            crate::diag(format!("[fonts] DirectWrite 枚举到 {count} 个字体族"));
            for i in 0..count {
                let Ok(family) = coll.GetFontFamily(i) else {
                    fail_family += 1;
                    continue;
                };
                let Ok(ls) = family.GetFamilyNames() else {
                    fail_names += 1;
                    continue;
                };
                // 优先中文名（zh-cn 命中即用）；未命中再试 en-us，最后第 0 个
                let mut index = 0u32;
                let mut exists = windows_core::BOOL::default();
                let _ = ls.FindLocaleName(
                    &windows_core::HSTRING::from("zh-cn"),
                    &mut index,
                    &mut exists,
                );
                if !exists.as_bool() {
                    let _ = ls.FindLocaleName(
                        &windows_core::HSTRING::from("en-us"),
                        &mut index,
                        &mut exists,
                    );
                }
                if !exists.as_bool() {
                    index = 0;
                }
                let mut buf = [0u16; 160];
                // ⚠️ DWrite GetString 的 size 必须包含 null 终止符——传纯字符数
                // 会 E_INVALIDARG（此前"字体下拉空"的根因：136 族全部因此失败）
                let slen = ls.GetStringLength(index).unwrap_or(0);
                let size = (slen + 1).min(159) as u32;
                if ls.GetString(index, buf.as_mut_ptr(), size) == windows_core::HRESULT(0) {
                    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                    let name = String::from_utf16_lossy(&buf[..end]);
                    if !name.is_empty() && !out.contains(&name) {
                        out.push(name);
                    }
                } else {
                    fail_string += 1;
                }
            }
            crate::diag(format!(
                "[fonts] 枚举完成：成功 {} 失败(family={fail_family} names={fail_names} string={fail_string})",
                out.len()
            ));
        }
        out.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()));
        out
    })
}
