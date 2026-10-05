//! 主题：强调色（设置页可调，持久化到数据目录）
//!
//! - 强调色：预设色板 + 选色盘（WinUI ColorPicker）。存 ARGB u32；
//!   各处 `accent()` 动态读取（编译期常量无法动态，BILI_PINK 全部替换为本色）。
//!   **本模块只负责强调色的读 / 写 / 持久化**：选色盘窗口组件是 UI 件，已搬到
//!   [`crate::ui::color_picker_window`]（同 `ui/appearance_window.rs` 的归置——
//!   `prefs` 是数据层，不该认识 UI）。
//! - 字体子系统（`load_font` / `set_font` / `font` / `font_cell` / `font_path`
//!   / `static FONT`）：**已删除**，取而代之的是 [`super::font`]（字体族偏好 +
//!   全局字号缩放，持久化在独立的 `font.json`）。旧版靠 `set_default_font_family`
//!   全局生效，新版 reactor 删掉了该入口 —— 而当时 `TextBlock` 也不暴露
//!   `font_family`，所以既不能逐元素换字体、设置页也没有任何字体入口（配套的
//!   字体下拉依赖 [`system_fonts`]，于是一起零调用）。**现在 reactor 的
//!   `TextBlock` 重新暴露了 `font_family`**（见其 `generated.rs`），逐元素换字体
//!   可行，`system_fonts`] 也重新有了调用方。
//! - 本模块保留 [`system_fonts`]：它是字体下拉的数据源（见 [`super::font`]），
//!   且依赖 Cargo 的 `dwrite` feature，跟着字体偏好一起存亡最合适。

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use windows_reactor::Color;
use crate::core::diag::diag;
use crate::core::storage::data_dir;
use std::fs::read_to_string;
use std::fs::write;
use std::sync::OnceLock;
use windows::Win32::dwrite::IDWriteFontCollection;
use windows_core::BOOL;
use windows_core::HSTRING;

/// 默认强调色：B 站粉
pub const DEFAULT_ACCENT: u32 = 0xFF_FB72_99;

static ACCENT: AtomicU32 = AtomicU32::new(DEFAULT_ACCENT);

fn accent_path() -> PathBuf {
    data_dir().join("accent.json")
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
        let _ = write(accent_path(), json);
    }
}

/// 启动时读取持久化强调色（main 调用；文件缺失保持默认粉）
pub fn load_accent() {
    if let Some(v) = read_to_string(accent_path())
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

// ===================== 选色盘弹窗 =====================
//
// 组件与开窗入口**已搬到 `crate::ui::color_picker_window`**：它们是 UI 件，
// `prefs` 只留强调色的读写与持久化（数据层不认识 UI）。

/// 系统已安装字体族（DirectWrite 枚举，按本地化名取中文/英文名，排序去重）。
/// 枚举较慢（数百族），OnceLock 缓存——设置页打开时取一次。
///
/// **唯一调用方是 [`super::font`]**（字体下拉的数据源）。它留在这里而不是搬进
/// `font.rs`，是因为它只依赖 `windows::Win32::dwrite` 这一项 Cargo feature；
/// 将来若字体偏好被整个删掉，删这一处连带那条 feature 即可。
pub fn system_fonts() -> &'static Vec<String> {
    static FONTS: OnceLock<Vec<String>> = OnceLock::new();
    FONTS.get_or_init(|| {
        use windows::Win32::dwrite::{
            DWriteCreateFactory, IDWriteFactory, DWRITE_FACTORY_TYPE_SHARED,
        };
        use windows_core::Interface as _;
        let mut out: Vec<String> = Vec::new();
        unsafe {
            // 新签名：`DWriteCreateFactory(factorytype, iid) -> Result<IUnknown>`（不再有
            // 泛型版本），拿到 IUnknown 后 `cast` 成 IDWriteFactory（写法同上游
            // samples/windows/dcomp/src/main.rs）。
            let Ok(unk) = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED, &IDWriteFactory::IID)
            else {
                return out;
            };
            let Ok(factory) = unk.cast::<IDWriteFactory>() else {
                return out;
            };
            let mut coll: Option<IDWriteFontCollection> = None;
            if factory.GetSystemFontCollection(&mut coll, false).is_err() {
                diag("[fonts] GetSystemFontCollection 失败");
                return out;
            }
            let Some(coll) = coll else { return out };
            let count = coll.GetFontFamilyCount();
            let mut fail_family = 0u32;
            let mut fail_names = 0u32;
            let mut fail_string = 0u32;
            diag(format!("[fonts] DirectWrite 枚举到 {count} 个字体族"));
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
                let mut exists = BOOL::default();
                // 新签名收 `*const u16`（PCWSTR），不再接受 `&HSTRING`；临时
                // HSTRING 必须活到调用结束，故用命名变量而非临时值。
                let zh_cn = HSTRING::from("zh-cn");
                let _ = ls.FindLocaleName(zh_cn.as_ptr(), &mut index, &mut exists);
                if !exists.as_bool() {
                    let en_us = HSTRING::from("en-us");
                    let _ = ls.FindLocaleName(en_us.as_ptr(), &mut index, &mut exists);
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
            diag(format!(
                "[fonts] 枚举完成：成功 {} 失败(family={fail_family} names={fail_names} string={fail_string})",
                out.len()
            ));
        }
        out.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()));
        out
    })
}
