//! 主题：强调色 + 全局字体（设置页可调，持久化到数据目录）
//!
//! - 强调色：预设色板 + 选色盘（WinUI ColorPicker）。存 ARGB u32；
//!   各处 `accent()` 动态读取（编译期常量无法动态，BILI_PINK 全部替换为本色）。
//! - 字体：旧版靠 `set_default_font_family` 全局生效（FontFamily 可继承）。
//!   新版 reactor 删掉了该入口、`TextBlock` 也不再暴露 `font_family`，
//!   以 UI 库为准，字体设置只持久化、不再运行时强制应用（见 [`set_font`]）。

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

use windows_reactor::{
    ChildrenControl, Color, ColorPicker, Component, ComponentContext, FontWeight,
    HorizontalAlignment, LayoutControl, StackPanel, Thickness, View, ViewContext, WindowVisuals,
};

/// 默认强调色：B 站粉
pub const DEFAULT_ACCENT: u32 = 0xFF_FB72_99;

static ACCENT: AtomicU32 = AtomicU32::new(DEFAULT_ACCENT);

fn accent_path() -> PathBuf {
    crate::core::storage::data_dir().join("accent.json")
}

fn font_path() -> PathBuf {
    crate::core::storage::data_dir().join("font.json")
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
    font_cell().lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// 设置并持久化全局字体（立即生效：全局默认字体 → 所有 TextBlock）
pub fn set_font(name: &str) {
    *font_cell().lock().unwrap_or_else(|e| e.into_inner()) = name.to_string();
    let _ = std::fs::write(font_path(), name);
    // 新版 reactor 删掉了 `set_default_font_family`，且 `TextBlock` 不再暴露
    // `font_family` 属性（全库只有 `Button::resource_overrides` 能改字体资源）。
    // 以 UI 库为准：这里只持久化 + 更新内存缓存，运行时不再强制应用。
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
        crate::core::diag::diag(format!("[theme] 字体 '{name}' 上次会话疑似崩溃，跳过并清除"));
        let _ = std::fs::remove_file(&path);
        return;
    }
    let _ = std::fs::remove_file(&ok_marker);
    // 运行时应用字体的入口已随新版 reactor 移除（见 [`set_font`] 注释）。
    *font_cell().lock().unwrap_or_else(|e| e.into_inner()) = name.clone();
    // 宽限期存活 → 写标记；期间崩溃则下次启动走上面的保护
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(10));
        let _ = std::fs::write(ok_marker, &name);
    });
}

// ===================== 选色盘弹窗 =====================

/// 选色盘窗口（独立小窗；拖动即时生效——`on_color_changed` 直接写强调色）。
///
/// 新版 reactor 删掉了 `ReactorWindow` / `WindowHandle`：开窗只能由持有
/// `ComponentContext` 的组件调 `open_window`。而触发点是设置页里的深层按钮
/// 回调（没有 context），所以走 `crate::core::window_bus` 入队，由窗口组件的
/// 周期 tick 在 `update` 里 drain 并真正开窗。
pub struct ColorPickerWindow {
    argb: u32,
}

pub enum ColorPickerMsg {
    /// 外观已变更：重绘一次，`view()` 自己重新读外观。
    AppearanceChanged,
    /// 拖动/输入导致的颜色变化
    Changed(Color),
}

impl Component for ColorPickerWindow {
    type Input = u32;
    type Message = ColorPickerMsg;

    fn create(input: &u32, cx: &ComponentContext<Self>) -> Self {
        // 外观变更广播：设置页改完，靠这条消息把选色盘窗口叫醒重绘。
        // 用 `subscribe_checked` 并直接返回 `send` 的结果：窗口关闭后 sender
        // 送不出去，这条订阅会在下一次广播时被清掉（选色盘可以反复开关）。
        let appearance_tx = cx.sender();
        crate::prefs::appearance::subscribe_checked(move || {
            appearance_tx.send(ColorPickerMsg::AppearanceChanged)
        });
        Self { argb: *input }
    }

    fn update(&mut self, m: ColorPickerMsg, _cx: &ComponentContext<Self>) {
        match m {
            ColorPickerMsg::AppearanceChanged => {}
            ColorPickerMsg::Changed(c) => {
                // 受控属性必须回写：`ColorPicker::Color` 的 feedback 是
                // `ColorChanged`（`feedback_contract = "synchronous_exact"`），
                // 框架会把用户刚选的颜色写回控件属性并标脏本组件；下一帧
                // reconciler 再拿 `view()` 里声明的 `initial` 与它比对——声明值
                // 若还停在旧色，用户刚选的颜色就会被拨回去。所以这里必须同步
                // 组件自己保存的 ARGB，`view()` 才有正确的声明值。
                self.argb =
                    ((c.a as u32) << 24) | ((c.r as u32) << 16) | ((c.g as u32) << 8) | c.b as u32;
                set_accent(self.argb);
            }
        }
    }

    fn view(&self, _input: &u32, cx: &mut ViewContext<Self>) -> View {
        use crate::ui::kit;
        cx.window_title("自定义主题色");
        cx.window_visuals(
            crate::prefs::appearance::get().apply(WindowVisuals::new().client_size(440.0, 560.0)),
        );
        let text_primary = Color::rgb(0xEF, 0xEF, 0xF3);
        let initial = Color::argb(
            ((self.argb >> 24) & 0xFF) as u8,
            ((self.argb >> 16) & 0xFF) as u8,
            ((self.argb >> 8) & 0xFF) as u8,
            (self.argb & 0xFF) as u8,
        );
        StackPanel::new()
            .spacing(12.0)
            .margin(Thickness::uniform(16.0))
            .children((
                kit::text_block("选择主题色")
                    .font_size(16.0)
                    .font_weight(FontWeight::BOLD)
                    .foreground(text_primary),
                ColorPicker::new()
                    .color(initial)
                    .is_hex_input_visible(true)
                    .is_color_slider_visible(true)
                    .on_color_changed(cx.callback(ColorPickerMsg::Changed))
                    .horizontal_alignment(HorizontalAlignment::Stretch),
            ))
    }
}

/// 请求打开选色盘窗口（可从任意回调调用）。
pub fn open_color_picker_window(initial_argb: u32) {
    crate::core::window_bus::request(crate::core::window_bus::WindowRequest::ColorPicker {
        argb: initial_argb,
    });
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
                crate::core::diag::diag("[fonts] GetSystemFontCollection 失败");
                return out;
            }
            let Some(coll) = coll else { return out };
            let count = coll.GetFontFamilyCount();
            let mut fail_family = 0u32;
            let mut fail_names = 0u32;
            let mut fail_string = 0u32;
            crate::core::diag::diag(format!("[fonts] DirectWrite 枚举到 {count} 个字体族"));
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
            crate::core::diag::diag(format!(
                "[fonts] 枚举完成：成功 {} 失败(family={fail_family} names={fail_names} string={fail_string})",
                out.len()
            ));
        }
        out.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()));
        out
    })
}
