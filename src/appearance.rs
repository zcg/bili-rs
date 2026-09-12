//! 窗口外观：背景材质 / 材质浓度 / 背景透明度 / 边框颜色 / 窗口圆角。
//!
//! 这里是窗口外观的**唯一真源**，持久化为单个 `appearance.json`。旧版
//! `backdrop.json`（只能表达四种材质、没有任何参数）在首次读取时迁移，
//! 迁移后旧文件不再参与。
//!
//! ## 为什么两个滑块不直接写进材质参数
//!
//! 映射移植自 DeskBox 的 `WidgetMaterialVisualCalculator`：滑块值先按明暗主题
//! 在实测区间内线性插值，亚克力再乘一层 `surfaceStrength`。直接把 0..1 写进
//! `TintOpacity` 会让 0% 落到"材质彻底消失"、100% 落到"一块不透明的色板"，
//! 两头都不可用；插值把整个滑块行程压在可看区间里。
//!
//! ## 两个滑块的可用范围
//!
//! - 浓度（`intensity`）：云母与两种亚克力可用，映射到 `TintOpacity` /
//!   `LuminosityOpacity`。云母 Alt 的区间整体比云母高——它本来就是"标签页
//!   质感"，需要更重的横向渐变。
//! - 透明度（`opacity`）：纯色与两种亚克力可用。纯色用它决定底色 alpha，
//!   亚克力用它做整体衰减。云母没有独立的 alpha 通道可放：Mica 的采样强度
//!   由系统与色层浓度共同决定。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use windows_reactor::{
    Color, WindowBackdrop, WindowBackdropTuning, WindowCorner, WindowVisuals,
};

// ===================== 材质 =====================

/// 背景材质。声明顺序即设置页里的展示顺序。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Material {
    /// 轻薄亚克力：Desktop Acrylic，`Kind = Thin`
    AcrylicThin,
    /// 标准亚克力：Desktop Acrylic，`Kind = Base`
    Acrylic,
    /// 云母
    Mica,
    /// 云母 Alt：横向渐变更重的"标签页质感"
    MicaAlt,
    /// 纯色：不采样桌面，跟随明暗主题的近黑 / 近白
    Solid,
    /// 无：不画任何背景，由页面自己的底色决定观感
    None,
}

impl Material {
    pub const ALL: [Self; 6] = [
        Self::AcrylicThin,
        Self::Acrylic,
        Self::Mica,
        Self::MicaAlt,
        Self::Solid,
        Self::None,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::AcrylicThin => "轻薄亚克力",
            Self::Acrylic => "标准亚克力",
            Self::Mica => "云母",
            Self::MicaAlt => "云母 Alt",
            Self::Solid => "纯色",
            Self::None => "无",
        }
    }

    /// 材质浓度滑块对这一项是否有意义。
    pub fn uses_intensity(self) -> bool {
        matches!(
            self,
            Self::AcrylicThin | Self::Acrylic | Self::Mica | Self::MicaAlt
        )
    }

    /// 背景透明度滑块对这一项是否有意义。
    pub fn uses_opacity(self) -> bool {
        matches!(self, Self::AcrylicThin | Self::Acrylic | Self::Solid)
    }
}

// ===================== 圆角 =====================

/// 窗口圆角。
///
/// 只有三档，因为 Win11 的窗口圆角由 DWM 裁剪，`DWMWA_WINDOW_CORNER_PREFERENCE`
/// 只接受 4px（`DWMWCP_ROUNDSMALL`）、8px（`DWMWCP_ROUND`，系统默认）与不圆角。
/// 系统不提供更大的窗口圆角：自定义更大圆角必须放弃系统边框、自绘整个非客户区，
/// 代价是最大化 / 贴靠 / 拖拽调整大小全部失效，且四角会露出材质的方角
/// （窗口矩形之外无法逐像素透出桌面）。所以"大"这一档不存在，中等即系统上限。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Corner {
    /// 4px
    Small,
    /// 8px（系统默认）
    Medium,
    /// 直角
    Off,
}

impl Corner {
    pub const ALL: [Self; 3] = [Self::Small, Self::Medium, Self::Off];

    pub fn label(self) -> &'static str {
        match self {
            Self::Small => "小",
            Self::Medium => "中",
            Self::Off => "直角",
        }
    }
}

// ===================== 设置本体 =====================

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Appearance {
    pub material: Material,
    /// 材质浓度 0..1
    pub intensity: f64,
    /// 背景透明度 0..1
    pub opacity: f64,
    pub corner: Corner,
}

impl Default for Appearance {
    fn default() -> Self {
        Self {
            material: Material::Mica,
            intensity: 0.66,
            opacity: 0.58,
            corner: Corner::Medium,
        }
    }
}

impl Appearance {
    /// 归一化浓度：越界与非有限值一律夹回可用区间，不 panic。
    pub fn intensity_norm(self) -> f64 {
        if self.intensity.is_finite() {
            self.intensity.clamp(0.0, 1.0)
        } else {
            0.65
        }
    }

    /// 归一化透明度。
    pub fn opacity_norm(self) -> f64 {
        if self.opacity.is_finite() {
            self.opacity.clamp(0.0, 1.0)
        } else {
            0.80
        }
    }

    /// 设置页一行摘要用的短描述，例如「云母 · 浓度 66%」。
    pub fn summary(self) -> String {
        let mut parts = vec![self.material.label().to_string()];
        if self.material.uses_intensity() {
            parts.push(format!("浓度 {:.0}%", self.intensity_norm() * 100.0));
        }
        if self.material.uses_opacity() {
            parts.push(format!("透明度 {:.0}%", self.opacity_norm() * 100.0));
        }
        parts.push(format!("圆角{}", self.corner.label()));
        parts.join(" · ")
    }
}

// ===================== 全局状态 =====================

static STATE: OnceLock<Mutex<Appearance>> = OnceLock::new();
/// 每次 `set` 自增。窗口渲染时对比它，决定要不要重算材质参数。
static REVISION: AtomicU64 = AtomicU64::new(0);

fn cell() -> &'static Mutex<Appearance> {
    STATE.get_or_init(|| Mutex::new(load_from_disk()))
}

/// 当前外观设置。
pub fn get() -> Appearance {
    *cell().lock().unwrap()
}

/// 当前外观版本号。
pub fn revision() -> u64 {
    REVISION.load(Ordering::Relaxed)
}

/// 写入外观设置：更新内存、落盘，并唤醒所有窗口重绘。
///
/// 唤醒是必须的：reactor 只在组件发布 `window_visuals` 时比对变化，
/// 不触发一次重绘，新材质不会应用。走 [`subscribe`] 的订阅者列表——
/// `window_bus` 只有主窗口在 drain，广播不到播放/直播/UP 窗口。
pub fn set(next: Appearance) {
    *cell().lock().unwrap() = next;
    REVISION.fetch_add(1, Ordering::Relaxed);
    save(&next);
    notify_subscribers();
}

thread_local! {
    /// 外观变更订阅者：每个已打开窗口注册一个，负责把自己叫醒一次
    /// （见 [`subscribe`]）。
    ///
    /// 用 `thread_local` 而不是全局锁：窗口都在 UI 线程创建、`set()` 也由
    /// 设置页回调在 UI 线程调用，跨线程没有任何收益。窗口关闭后条目会失效
    /// （`send` 返回 false），无害但会残留——一个进程里的窗口数量是个位数，
    /// 不值得为此引入弱引用簿记。
    static SUBSCRIBERS: std::cell::RefCell<Vec<Box<dyn Fn()>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// 注册"外观已变更"回调，每个窗口在 `create` 里调一次。
///
/// 回调只需把组件叫醒（发一条自己的消息），`view()` 会重新读
/// [`get`] 并发布新的 `window_visuals`。
pub fn subscribe(notify: impl Fn() + 'static) {
    let _ = SUBSCRIBERS.try_with(|subs| subs.borrow_mut().push(Box::new(notify)));
}

fn notify_subscribers() {
    let _ = SUBSCRIBERS.try_with(|subs| {
        for notify in subs.borrow().iter() {
            notify();
        }
    });
}

// ===================== 持久化 =====================

fn appearance_path() -> std::path::PathBuf {
    crate::storage::data_dir().join("appearance.json")
}

fn save(value: &Appearance) {
    let path = appearance_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, serde_json::to_string_pretty(value).unwrap_or_default());
}

/// 读取外观：优先 `appearance.json`；没有就迁移旧 `backdrop.json` / `backdrop.txt`；
/// 都没有就用默认值。
fn load_from_disk() -> Appearance {
    if let Ok(text) = std::fs::read_to_string(appearance_path())
        && let Ok(value) = serde_json::from_str::<Appearance>(&text)
    {
        return value;
    }

    let mut migrated = Appearance::default();
    if let Some(old) = read_legacy_backdrop()
        && let Some(material) = migrate_legacy_backdrop(&old)
    {
        migrated.material = material;
    }
    // 迁移结果立刻落盘：从下次启动起旧文件不再参与。
    save(&migrated);
    migrated
}

/// 旧版材质选择。只认"用户真的选过"——`cdn::backdrop_name()` 在文件缺失时
/// 会返回默认的 `"acrylic"`，直接用它会把全新用户也迁成亚克力。
fn read_legacy_backdrop() -> Option<String> {
    for name in ["backdrop.json", "backdrop.txt"] {
        let path = crate::storage::data_dir().join(name);
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        let value = text.trim().trim_matches('"').trim().to_lowercase();
        if !value.is_empty() {
            return Some(value);
        }
    }
    None
}

/// 旧四档名字 → 新材质。
///
/// 旧版的 `"mica"` 从来没生效过（`saved_window_backdrop` 的 `match` 缺这一支，
/// 一直落到亚克力），所以老用户真正看到的是亚克力；这里按**声明的意图**迁移——
/// 他当初选了云母，就该拿到云母。
fn migrate_legacy_backdrop(name: &str) -> Option<Material> {
    match name {
        "mica" => Some(Material::Mica),
        "mica_alt" => Some(Material::MicaAlt),
        "acrylic" => Some(Material::Acrylic),
        "none" => Some(Material::None),
        _ => None,
    }
}

// ===================== 系统明暗 =====================

/// 系统是否处于深色应用模式。
///
/// 读 `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize`
/// 的 `AppsUseLightTheme`（0 = 深色）。这是非 UWP 应用唯一可靠的判据：
/// WinUI 的 `Application.RequestedTheme` 只反映应用自己的设置。
pub fn system_is_dark() -> bool {
    static CACHE: OnceLock<bool> = OnceLock::new();
    *CACHE.get_or_init(|| read_apps_use_light_theme().is_none_or(|light| light == 0))
}

fn read_apps_use_light_theme() -> Option<u32> {
    use windows::Win32::winreg::{HKEY_CURRENT_USER, RRF_RT_DWORD, RegGetValueW};
    use windows::core::PCWSTR;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    let subkey = wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let value = wide("AppsUseLightTheme");
    let mut data: u32 = 0;
    let mut size = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_DWORD as u32,
            None,
            Some(std::ptr::from_mut(&mut data).cast()),
            Some(std::ptr::from_mut(&mut size)),
        )
    };
    // LSTATUS：0 即 ERROR_SUCCESS，其余（含键不存在）都当作"读不到"。
    (status.0 == 0).then_some(data)
}

// ===================== 材质参数计算 =====================

/// 交给 reactor 的一组最终材质参数，与 `WindowBackdrop` 一一对应。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Surface {
    /// 色层不透明度（`TintOpacity`）
    pub tint_opacity: f64,
    /// 亮度层不透明度（`LuminosityOpacity`）
    pub luminosity_opacity: f64,
    /// 色调层颜色（`TintColor`）。
    ///
    /// `None` = **不覆盖系统色调**：云母走这条，颜色应当由系统从壁纸推导，
    /// 应用再盖一层自己的颜色只会把材质压成灰的、偏色的。
    pub tint_color: Option<Color>,
    /// 材质不可用时的回落色；`Solid` 用它铺满整窗
    pub fallback_color: Color,
}

fn lerp(from: f64, to: f64, t: f64) -> f64 {
    from + (to - from) * t.clamp(0.0, 1.0)
}

fn clamp01(value: f64) -> f64 {
    value.clamp(0.0, 1.0)
}

/// 不透明 ARGB → reactor 颜色。
fn opaque(value: u32) -> Color {
    Color {
        a: 0xFF,
        r: ((value >> 16) & 0xFF) as u8,
        g: ((value >> 8) & 0xFF) as u8,
        b: (value & 0xFF) as u8,
    }
}

/// 全透明色（"无"材质用）。
fn transparent() -> Color {
    Color {
        a: 0,
        r: 0,
        g: 0,
        b: 0,
    }
}

/// 替换 alpha，保留 RGB。
fn with_alpha(value: u32, alpha: f64) -> Color {
    Color {
        a: (clamp01(alpha) * 255.0).round().clamp(0.0, 255.0) as u8,
        ..opaque(value)
    }
}

impl Appearance {
    /// 展开成最终材质参数。
    pub fn surface(self) -> Surface {
        let dark = system_is_dark();
        let intensity = self.intensity_norm();
        let opacity = self.opacity_norm();

        match self.material {
            Material::Mica | Material::MicaAlt => {
                let alt = self.material == Material::MicaAlt;
                let tint_opacity = if alt {
                    lerp(0.28, 0.82, intensity)
                } else {
                    lerp(0.04, 0.46, intensity)
                };
                let luminosity_opacity = if alt {
                    lerp(
                        if dark { 0.34 } else { 0.42 },
                        if dark { 0.72 } else { 0.76 },
                        intensity,
                    )
                } else {
                    lerp(
                        if dark { 0.78 } else { 0.82 },
                        if dark { 0.94 } else { 0.96 },
                        intensity,
                    )
                };
                Surface {
                    tint_opacity,
                    luminosity_opacity,
                    // 云母的色调同样给近黑底盘，不覆盖成纯黑，也不掺主题色。
                    tint_color: Some(content_tint(dark)),
                    fallback_color: mica_fallback(dark, alt),
                }
            }
            Material::Acrylic | Material::AcrylicThin => {
                let base = self.material == Material::Acrylic;
                // 色层厚度与背景透过量都回到之前那版：色层偏薄有空气感，背景透过量
                // 中等——两头都拉满会分别变成"黑板"和"过曝"，中间这档才有质感。
                let tint_opacity = if base {
                    lerp(0.18, 0.72, intensity)
                } else {
                    lerp(0.04, 0.42, intensity)
                };
                let luminosity_opacity = if base {
                    lerp(0.38, 0.82, intensity)
                } else {
                    lerp(0.16, 0.56, intensity)
                };
                // 透明度是整体衰减：0 时材质基本让位给桌面，1 时满强度。
                let surface_strength = lerp(0.08, 1.0, opacity);
                Surface {
                    tint_opacity: clamp01(tint_opacity * surface_strength),
                    luminosity_opacity: clamp01(luminosity_opacity * surface_strength),
                    tint_color: Some(content_tint(dark)),
                    fallback_color: mica_fallback(dark, false),
                }
            }
            Material::Solid => Surface {
                // 滑块直接就是纯色的不透明度：0 等于"无"，1 是实心。
                // 色值本身保持不透明，alpha 交给 `tint_opacity` 表达。
                tint_opacity: opacity,
                luminosity_opacity: 0.0,
                tint_color: Some(solid_surface(dark, 1.0)),
                fallback_color: solid_surface(dark, opacity),
            },
            Material::None => Surface {
                tint_opacity: 0.0,
                luminosity_opacity: 0.0,
                tint_color: None,
                fallback_color: transparent(),
            },
        }
    }

    /// 页面底板是否该让材质透出来：除"无"以外都要透。
    ///
    /// 材质画在窗口最底层，任何不透明的页面底色都会把它整块盖住——这正是
    /// 旧版"切换四种材质毫无区别"的直接原因。
    pub fn content_should_be_transparent(self) -> bool {
        self.material != Material::None
    }

    /// 把外观写进窗口视觉声明。
    ///
    /// 所有独立窗口（播放 / 直播 / UP / 选色盘）都走这一条，改一处全窗口一致。
    pub fn apply(self, visuals: WindowVisuals) -> WindowVisuals {
        let surface = self.surface();

        visuals
            .backdrop(match self.material {
                Material::AcrylicThin => WindowBackdrop::AcrylicThin,
                Material::Acrylic => WindowBackdrop::Acrylic,
                Material::Mica => WindowBackdrop::Mica,
                Material::MicaAlt => WindowBackdrop::MicaAlt,
                Material::Solid => WindowBackdrop::Solid,
                Material::None => WindowBackdrop::None,
            })
            .backdrop_tuning(WindowBackdropTuning {
                tint_opacity: Some(surface.tint_opacity),
                luminosity_opacity: Some(surface.luminosity_opacity),
                tint_color: surface.tint_color,
                fallback_color: Some(surface.fallback_color),
            })
            .corner(match self.corner {
                Corner::Small => WindowCorner::RoundSmall,
                Corner::Medium => WindowCorner::Round,
                Corner::Off => WindowCorner::DoNotRound,
            })
    }
}

/// 亚克力的色层颜色：**近黑偏冷**（深色主题）/ 纯白（浅色主题）。
///
/// 关键在"不是纯黑"：`#212327` 这种带一丝冷调、又比纯黑亮一档的近黑，才是毛玻璃
/// 该有的底盘质感。纯黑会把背景的模糊影像整个吃掉，看着就是一块黑板；近白则会让
/// 深色主题的整窗变成白玻璃，还压没浅色文字。
///
/// 主题色不属于这里：它属于控件（按钮、选中态、进度条）。
fn content_tint(dark: bool) -> Color {
    opaque(if dark { 0x21_2327 } else { 0xFF_FFFF })
}

/// 云母不可用时的回落色。
fn mica_fallback(dark: bool, alt: bool) -> Color {
    opaque(match (alt, dark) {
        (true, true) => 0x16_181D,
        (true, false) => 0xE8_EAEF,
        (false, true) => 0x20_2226,
        (false, false) => 0xFF_FFFF,
    })
}

/// 纯色：跟随明暗主题的近黑 / 近白，alpha 由透明度滑块决定，同样不掺主题色。
fn solid_surface(dark: bool, opacity: f64) -> Color {
    with_alpha(if dark { 0x1E_2126 } else { 0xFA_FAFC }, opacity)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_backdrop_migrates_by_declared_intent() {
        assert_eq!(
            migrate_legacy_backdrop("mica"),
            Some(Material::Mica),
            "旧版 \"mica\" 虽然渲染成了亚克力，但用户选的是云母，迁移按意图走"
        );
        assert_eq!(migrate_legacy_backdrop("mica_alt"), Some(Material::MicaAlt));
        assert_eq!(migrate_legacy_backdrop("acrylic"), Some(Material::Acrylic));
        assert_eq!(migrate_legacy_backdrop("none"), Some(Material::None));
        assert_eq!(migrate_legacy_backdrop("garbage"), None);
    }

    #[test]
    fn slider_travel_is_never_degenerate() {
        let profile = |material: Material, intensity: f64, opacity: f64| {
            Appearance {
                material,
                intensity,
                opacity,
                ..Appearance::default()
            }
            .surface()
        };

        // 浓度管色层：两端要真的从"接近透明"走到"有明显色调"。
        // 上限不再要求接近 1.0——深色主题的色调层是**黑**的，拉太满会把背景
        // 完全吃掉，毛玻璃就不存在了（Windows 任务栏那档是 0.3~0.5）。
        let light = profile(Material::Acrylic, 0.0, 0.58);
        let heavy = profile(Material::Acrylic, 1.0, 0.58);
        assert!(
            light.tint_opacity < 0.25 && heavy.tint_opacity > 0.35,
            "浓度行程被压扁了：{light:?} vs {heavy:?}"
        );

        // 透明度管亮度层，与浓度各自独立。
        let clear = profile(Material::Acrylic, 0.66, 0.0);
        let solid = profile(Material::Acrylic, 0.66, 1.0);
        assert!(
            solid.luminosity_opacity > clear.luminosity_opacity,
            "透明度滑块没有推动亮度层：{clear:?} vs {solid:?}"
        );
    }

    #[test]
    fn acrylic_thin_is_lighter_than_base() {
        let thin = Appearance {
            material: Material::AcrylicThin,
            ..Appearance::default()
        }
        .surface();
        let base = Appearance {
            material: Material::Acrylic,
            ..Appearance::default()
        }
        .surface();
        assert!(thin.tint_opacity < base.tint_opacity);
        assert!(thin.luminosity_opacity < base.luminosity_opacity);
    }

    #[test]
    fn solid_follows_slider_alpha() {
        let solid = |opacity: f64| {
            Appearance {
                material: Material::Solid,
                opacity,
                ..Appearance::default()
            }
            .surface()
        };
        assert_eq!(solid(0.0).fallback_color.a, 0);
        assert_eq!(solid(1.0).fallback_color.a, 255);
    }

    #[test]
    fn no_material_hides_everything() {
        let surface = Appearance {
            material: Material::None,
            ..Appearance::default()
        }
        .surface();
        assert_eq!(surface.tint_opacity, 0.0);
        assert_eq!(surface.fallback_color.a, 0);
        assert!(!Appearance {
            material: Material::None,
            ..Appearance::default()
        }
        .content_should_be_transparent());
    }

    #[test]
    fn summary_reflects_slider_availability() {
        let mica = Appearance {
            material: Material::Mica,
            ..Appearance::default()
        };
        assert!(mica.summary().contains("浓度"));
        assert!(
            !mica.summary().contains("透明度"),
            "云母没有 alpha 通道可放，摘要不该提透明度"
        );
    }
}
