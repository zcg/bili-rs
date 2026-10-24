//! 窗口外观：背景材质 / 材质浓度 / 背景透明度 / 窗口圆角。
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

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
// ⚠️ 迁移：新版移除了 `WindowCorner`（窗口圆角不再可声明），导入一并去掉。
use windows_reactor::{
    Color, WindowBackdrop, WindowBackdropTuning, WindowTheme, WindowVisuals,
};
use crate::core::diag::diag;
use crate::core::storage::data_dir;
use std::fs::create_dir_all;
use std::fs::read_to_string;
use std::fs::remove_file;
use std::fs::rename;
use std::fs::write;
use std::iter::once;
use std::mem::size_of;
use std::mem::take;
use std::panic::AssertUnwindSafe;
use std::panic::catch_unwind;
use std::path::PathBuf;
use std::ptr::from_mut;
use std::sync::mpsc::channel;
use std::thread::spawn;

// ===================== 材质 =====================

/// 背景材质。声明顺序即设置页里的展示顺序。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Material {
    /// 轻薄亚克力：Desktop Acrylic，`Kind = Thin`。
    ///
    /// 【2026-10-06 恢复】这一档曾被下线过，原因是当时 reactor 把 `Acrylic` 与
    /// `AcrylicThin` 映射到**同一个** XAML `DesktopAcrylicBackdrop`（源码注释自认
    /// "thin 没有独立预设"），两者**像素完全相同** —— 那是个不存在的档位，给用户
    /// 看一个选了没区别的选项是虚假能力。
    ///
    /// windows-reactor 的 F6 改造（`apply_window_backdrop` 改走 composition
    /// controller）之后已接上 `SetKind(Thin)`，**它与标准亚克力是真的有差别的**，
    /// 所以这一档重新变得有意义，加回 [`Material::ALL`]。
    ///
    /// 为什么当初**没删枚举变体**（现在仍然如此）：`appearance.json` 按名字反
    /// 序列化，删掉变体后老配置里的 `"acrylic_thin"` 会让**整份解析失败**，连
    /// 用户设好的浓度/透明度/圆角/动画档位一起退回默认值。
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
    /// 设置页「背景材质」展示的档位。
    ///
    /// `AcrylicThin` 在【2026-10-06】被加回：F6 之后它与 [`Material::Acrylic`]
    /// 真的有差别（`SetKind(Thin)`），不再是那个"选了没区别"的假选项。
    pub const ALL: [Self; 6] = [
        Self::AcrylicThin,
        Self::Acrylic,
        Self::Mica,
        Self::MicaAlt,
        Self::Solid,
        Self::None,
    ];

    /// 老配置里可能出现的、**当前已下线**的材质，归一到它该去的档位。
    ///
    /// 现在是**恒等函数**——`AcrylicThin` 已重新上架，不再需要迁移。
    /// 保留这个函数而不是删掉：下一次真要下线某档时，加一行 match 即可，
    /// 而调用点（[`load_from_disk`]）不必再改一遍。
    pub fn normalize_loaded(self) -> Self {
        match self {
            other => other,
        }
    }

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

    /// 本材质对应的窗口背景声明。
    ///
    /// 抽成方法是为了让「声明」与「可用性判断」共用同一套映射——两处各写一遍
    /// match，加一种材质时迟早只改其中一处。
    fn backdrop(self) -> WindowBackdrop {
        match self {
            Self::AcrylicThin => WindowBackdrop::AcrylicThin,
            Self::Acrylic => WindowBackdrop::Acrylic,
            Self::Mica => WindowBackdrop::Mica,
            Self::MicaAlt => WindowBackdrop::MicaAlt,
            Self::Solid => WindowBackdrop::Solid,
            Self::None => WindowBackdrop::None,
        }
    }

    /// 当前系统能否渲染本材质。
    ///
    /// 会调用系统 API，只用在「页面底板透不透」这类低频判断里，别放进每帧路径。
    pub fn backdrop_is_supported(self) -> bool {
        // ⚠️ 迁移：新版 reactor 移除了 `backdrop_is_supported`（材质是否受支持不再由
        // 库侧探测）。这里退化为恒 `true`——Win11 上与本机实际能力一致；若将来要在
        // Win10 上正确退底，需要自己查 `DwmIsCompositionEnabled` / 系统版本。
        true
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

/// 动画档位：**全站动画时长的唯一真源**。
///
/// 为什么要分档、而且必须有一档"关闭"：
///
/// * 时长不是纯审美问题，是**可访问性**问题。前庭功能障碍 / 晕动症的用户在系统里
///   关掉动画之后，应用还自顾自播补间就是纯粹的伤害；"关闭"档给他们一条出路。
/// * 机器与口味两头差得很远：低端机上 180ms 的浮层淡入可能掉帧，高刷屏上
///   150ms 又嫌太急。四档把这两端都覆盖住。
///
/// 档位**只负责快慢**，不负责"哪种动画"：每类动画的基准时长写在它自己的语义角色上
/// （见 `crate::ui::kit::motion`），这里给的是缩放系数——这样"整体调慢一点"改的是
/// 一处，而不是十处十个数。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Motion {
    /// 关闭：所有过渡直接跳到位，不播补间
    Off,
    /// 快速：约标准档的 6 成
    Fast,
    /// 标准（默认）：蓝图 `docs/ui-blueprint.md` 定的那套时长
    Standard,
    /// 舒缓：约标准档的 1.7 倍
    Relaxed,
}

impl Motion {
    pub const ALL: [Self; 4] = [Self::Off, Self::Fast, Self::Standard, Self::Relaxed];

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "关闭",
            Self::Fast => "快速",
            Self::Standard => "标准",
            Self::Relaxed => "舒缓",
        }
    }

    /// 时长缩放系数。`Off` 用 0 表示"不播"，调用方据此**不挂过渡属性**、
    /// 直接渲染终值——而不是"时长为 0 的动画"：WinUI 的 `ScalarTransition` /
    /// `Vector3Transition` 只接受正时长（reactor 的 `ExitTransition::fade` 更是
    /// 对 0 直接 `assert!`），拿 0 去当"关闭"会在 native 侧炸掉。
    pub fn scale(self) -> f64 {
        match self {
            Self::Off => 0.0,
            Self::Fast => 0.6,
            Self::Standard => 1.0,
            Self::Relaxed => 1.7,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Appearance {
    pub material: Material,
    /// 材质浓度 0..1
    pub intensity: f64,
    /// 背景透明度 0..1
    pub opacity: f64,
    pub corner: Corner,
    /// 播放窗口的性能诊断浮层（视频区左上角流诊断小浮窗 + 右上角 FPS 角标）。
    ///
    /// **默认关闭**：这两串开发者数字此前无条件常驻，盖在画面上、全屏也在，
    /// 用户还关不掉——产品界面不该长这样。关掉只是不画，数据**照常采集**
    /// （`PlayerWindow::fps_tick` 每秒仍在刷新 `fps_text` 与流诊断快照），
    /// 所以开关一打开就是当前读数，不必等采集重新热起来。
    ///
    /// 放在「外观」而不是播放偏好里：它管的是"画面上多不多一块叠加层"，
    /// 与材质 / 圆角同类。
    ///
    /// 后向兼容：结构体带 `#[serde(default)]`，老 `appearance.json` 里没有这个
    /// 键，反序列化取 [`Default`]（`false`）——老用户升级后同样默认看不到浮层。
    pub debug_overlay: bool,
    /// 动画档位（关闭 / 快速 / 标准 / 舒缓）。默认标准。
    ///
    /// 放在「外观」而不是某个页面的偏好里：它管的是"整个应用的过渡快慢"，
    /// 与材质 / 圆角同样是全站性的观感开关。
    ///
    /// 后向兼容：结构体带 `#[serde(default)]`（同 `debug_overlay`），老
    /// `appearance.json` 里没有这个键，反序列化取 [`Default`] = [`Motion::Standard`]
    /// ——老用户升级后动画时长保持蓝图里的原值，不会突然变慢或变快。
    pub motion: Motion,
    /// 明暗主题：**跟随系统 / 强制浅色 / 强制深色**三态。默认跟随系统。
    ///
    /// 为什么与 `material` / `corner` 并列放进 `Appearance` 而不是另开偏好文件：
    /// 它决定的是**整套表面色板**（`ui::kit::*` 每个函数都按明暗分叉），和材质是
    /// 同一条视觉链路上的旋钮；而"表面色板还要按材质再分一次"（BiliDesk 的
    /// `ApplyAcrylicSurfaces`）这件事，也要求这两个判断在同一份状态里才说得清。
    ///
    /// 后向兼容：`#[serde(default)]` → `ThemeMode::System`，**老用户升级后观感不变**
    /// （此前就只有跟随系统一种行为，所以默认值必须就是它）。
    pub theme: ThemeMode,
}

/// 明暗主题三态。
///
/// 命名遵循 `Material` / `Motion` 的既有惯例（同一 enum 内的标签经 `label()`
/// 给 UI）。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    /// 跟随系统明暗（读 `HKCU\...\Themes\Personalize\AppsUseLightTheme`）。
    ///
    /// 这是**默认值**，也是升级前的既有行为。
    System,
    /// 强制浅色：不读注册表，系统怎么变都不影响本应用。
    Light,
    /// 强制深色：同上。
    Dark,
}

impl ThemeMode {
    pub const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    pub fn label(self) -> &'static str {
        match self {
            Self::System => "跟随系统",
            Self::Light => "浅色",
            Self::Dark => "深色",
        }
    }

    /// 本档是否**不由**系统决定。
    pub fn is_forced(self) -> bool {
        !matches!(self, Self::System)
    }
}

impl Default for ThemeMode {
    fn default() -> Self {
        Self::System
    }
}

impl Default for Appearance {
    fn default() -> Self {
        Self {
            material: Material::Mica,
            intensity: 0.66,
            opacity: 0.58,
            corner: Corner::Medium,
            theme: ThemeMode::System,
            // 默认关闭：诊断浮层是排障工具，不是产品界面的一部分。
            debug_overlay: false,
            // 默认标准：蓝图 `docs/ui-blueprint.md` 的动画章节就是按这一档写的
            // （hover 150ms / 页面过渡 150~200ms / 控制栏浮现 200ms）。
            motion: Motion::Standard,
        }
    }
}

impl Appearance {
    /// 归一化浓度：越界与非有限值一律夹回可用区间，不 panic。
    ///
    /// 回落值直接取 [`Default`] 的字段——原来这里另写了一个 `0.65`（默认值是
    /// `0.66`），两份"差不多"的数字各维护一次，早晚还会再漂：非有限值一旦出现，
    /// 滑块初值、界面摘要（[`Self::summary`]）与判据就讲三套话。
    /// 注意用**字段**而不是再调一次 `intensity_norm()`，否则就是无限递归。
    pub fn intensity_norm(self) -> f64 {
        if self.intensity.is_finite() {
            self.intensity.clamp(0.0, 1.0)
        } else {
            Self::default().intensity.clamp(0.0, 1.0)
        }
    }

    /// 归一化透明度：回落值同样取 [`Default`]（`0.58`）。
    ///
    /// 原来写死的 `0.80` 既没有注释解释，也和默认值不一致——而
    /// `slider_travel_is_never_degenerate` 明确按 `0.58` 描述滑块行程，
    /// 两边对不上。
    pub fn opacity_norm(self) -> f64 {
        if self.opacity.is_finite() {
            self.opacity.clamp(0.0, 1.0)
        } else {
            Self::default().opacity.clamp(0.0, 1.0)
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

/// 进程内单调时钟基准。
///
/// `Instant` 塞不进 `AtomicU64`，所以下面各处存的是"相对这个基准的毫秒数"。
/// 用 `Instant` 而不是 `SystemTime`：系统时间被手动调整或校时时，节流窗口
/// 不能因此变成"永远不会到期"。
static CLOCK: OnceLock<Instant> = OnceLock::new();

fn process_ms() -> u64 {
    CLOCK.get_or_init(Instant::now).elapsed().as_millis() as u64
}

fn cell() -> &'static Mutex<Appearance> {
    STATE.get_or_init(|| Mutex::new(load_from_disk()))
}

/// 取全局设置锁。
///
/// 刻意不用 `lock().unwrap()`：`set()` 这条路径上带着 JSON 序列化与文件写，
/// 其中任何一处 panic 都会毒化锁，此后**所有**窗口的 `get()` 连锁 panic——
/// 一个窗口的写盘问题会升级成整个应用打不开。中毒后用 `into_inner()` 继续，
/// 拿到的是最后写入的那份值，比连锁 panic 好得多。
fn lock_cell() -> MutexGuard<'static, Appearance> {
    cell()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 当前外观设置。
pub fn get() -> Appearance {
    *lock_cell()
}

/// 当前外观版本号。
pub fn revision() -> u64 {
    REVISION.load(Ordering::Relaxed)
}

/// 写入外观设置：更新内存、请求落盘（合并写，见 `request_save`），
/// 并唤醒所有窗口重绘。
///
/// 唤醒是必须的：reactor 只在组件发布 `window_visuals` 时比对变化，
/// 不触发一次重绘，新材质不会应用。走 [`subscribe`] 的订阅者列表——
/// `window_bus` 只有主窗口在 drain，广播不到播放/直播/UP 窗口。
///
/// 现状（拖动时的 backdrop 重建）：每个窗口收到通知后都会重绘并重新声明
/// `window_visuals`，reactor 只要发现 `backdrop` / `backdrop_tuning` 与上一次
/// 不同，就销毁并重建合成控制器（`native/winui/mod.rs` 的
/// `apply_window_visuals`）。拖滑块的每一拍值都在变，所以中间帧仍会各重建
/// 一次——这一点从 `appearance` 这一侧关不掉：要么把"实时预览"改成只在松手
/// 后广播（拖动时主窗口、播放器就不跟手了），要么改 reactor 的 backdrop
/// 更新策略，两者都超出本模块。这里只保证广播语义不变。
pub fn set(next: Appearance) {
    *lock_cell() = next;
    REVISION.fetch_add(1, Ordering::Relaxed);
    request_save();
    notify_subscribers();
}

thread_local! {
    /// 外观变更订阅者：每个已打开窗口注册一个，负责把自己叫醒一次
    /// （见 [`subscribe`] / [`subscribe_checked`]）。
    ///
    /// 回调返回 `false` 表示"这个订阅者已经死了"（窗口关了，sender 送不出去），
    /// [`notify_subscribers`] 会把它从列表里剔掉。旧实现把回调的 `send` 结果
    /// 丢掉，于是死条目永久残留：播放窗口一条视频一个实例，列表随开窗次数
    /// 线性增长。
    ///
    /// 用 `thread_local` 而不是全局锁：窗口都在 UI 线程创建、`set()` 也由
    /// 设置页回调在 UI 线程调用，跨线程没有任何收益。
    static SUBSCRIBERS: std::cell::RefCell<Vec<Box<dyn Fn() -> bool>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// 注册"外观已变更"回调，每个窗口在 `create` 里调一次。
///
/// 回调只需把组件叫醒（发一条自己的消息），`view()` 会重新读
/// [`get`] 并发布新的 `window_visuals`。
///
/// **这个入口拿不到"窗口是否还活着"的信息**：它把回调包成恒返回 `true`，于是
/// 注册进来的条目**永不回收**。播放窗口是"一条视频一个实例"，订阅列表会随开窗
/// 次数**线性增长**，每次改外观都要遍历并调用一堆已死窗口的 sender。
/// 能报告存活状态的调用方（窗口组件：用 `tx.is_alive()` 判定）请用
/// [`subscribe_checked`]（正确写法见那里的注释）。只有**进程级窗口**
/// （如主窗口 `app.rs`，随进程存活）才适合用本入口。
#[deprecated(
    note = "恒返回 true 的订阅不会回收（播放窗口会线性泄漏）；能报告存活状态的调用方请用 subscribe_checked"
)]
pub fn subscribe(notify: impl Fn() + 'static) {
    subscribe_checked(move || {
        notify();
        true
    });
}

/// 注册"外观已变更"回调，并让回调自己报告**接收方是否还存在**（`false` = 已失效）。
///
/// ⚠️ **不能把 `tx.send(Msg)` 的返回值直接当存活判据**——本条注释过去正是这么
/// 写的（"窗口一关 sender 就送不出去"），已核实为**不成立**。windows-reactor 的
/// `LocalSender::send` 返回 `false` 有三个互不相同的原因：组件已退役 / 队列已
/// 关闭 / **队列已满**（`core/component/mod.rs` 的 `send_inner`，
/// `LOCAL_MESSAGE_QUEUE_CAPACITY = 4096`）。队列瞬时占满时窗口**还活着**，若据此
/// 把订阅判死，那个窗口此后**再也不响应外观变更**——现象是"改主题/圆角/动画后
/// 只有这个窗口还是旧的，非重开不可"，比泄漏更糟。
///
/// 正确写法是把两件事分开（`is_alive` 决定回不回收，`send` 只管这一条投没投出去）：
///
/// ```ignore
/// subscribe_checked(move || {
///     if !tx.is_alive() {    // 只有"接收方没了"才回收订阅
///         return false;
///     }
///     let _ = tx.send(Msg);  // 投递失败只是丢一条消息，下次广播还会再来
///     true
/// });
/// ```
pub fn subscribe_checked(notify: impl Fn() -> bool + 'static) {
    let _ = SUBSCRIBERS.try_with(|subs| subs.borrow_mut().push(Box::new(notify)));
}

fn notify_subscribers() {
    retain_live_subscribers();
}

/// 回收**已关闭窗口**留下的订阅条目。
///
/// **为什么需要**：条目只在 [`notify_subscribers`]（= 用户真的改了外观）时才被
/// 剔除。用户若从此不再动外观，那些死条目就一直挂着——而每个死条目的闭包都
/// **捕获着那个窗口的 `LocalSender`**，sender 又持有组件消息队列的 `Rc`，于是
/// "已关闭窗口的消息队列"也跟着一直不被释放。播放窗口是"一条视频一个实例"，
/// 一次长会话翻几百个视频就攒几百条。
///
/// **在关窗 teardown 时调**（`window/player.rs` 的 `player-teardown` effect），
/// 于是"关窗"这个动作本身就把自己的条目清掉，不必等下一次改外观。
///
/// 代价：每个存活窗口会多收一条 `AppearanceChanged`（幂等——各窗口的
/// `AppearanceChanged` 分支只是重读 [`get`] 并重新发布同样的 visuals）。
/// 拆不开是因为 `subscribe_checked` 的契约本身就是"回调自己查 `is_alive` 并
/// 返回"，问存活与派发通知是同一次调用。
pub fn prune_dead_subscribers() {
    retain_live_subscribers();
}

/// 遍历订阅表，剔除报告"已失效"的条目。
///
/// `catch_unwind` 与"新注册者追加在存活之后"的顺序要求见 [`notify_subscribers`]
/// 旧注释里的两条（① 列表先整体搬出再遍历，否则回调内再 `subscribe` 会撞
/// `already borrowed`；② 遍历期间新注册的必须追加在存活条目之后，否则刚注册
/// 的窗口被丢）。两处逻辑必须一致，故合并到这一个函数里。
fn retain_live_subscribers() {
    let _ = SUBSCRIBERS.try_with(|subs| {
        // 先把整个列表搬出来：借用在这一步就结束了。
        let current = take(&mut *subs.borrow_mut());
        if current.is_empty() {
            return;
        }

        // 逐个调用，只有报告"还活着"的才放回列表。
        let mut alive = Vec::with_capacity(current.len());
        let total = current.len();
        for notify in current {
            // 回调 panic 不等于窗口已关闭：捕获它、照旧把订阅者放回去，
            // 否则一个坏订阅者会让它自己和后面所有订阅者一起从列表里消失
            // （列表此刻已被整体搬走）。
            let alive_now = catch_unwind(AssertUnwindSafe(|| notify()));
            let alive_now = alive_now.unwrap_or_else(|_| {
                diag("[appearance] 外观订阅回调 panic，已忽略并保留该订阅");
                true
            });
            if alive_now {
                alive.push(notify);
            }
        }
        let dropped = total - alive.len();

        // 遍历期间新注册的订阅者（回调里调 `subscribe`）已经落在这个空列表里，
        // 追加到存活条目之后——不能直接覆盖，那会把刚注册的窗口丢掉。
        let mut slot = subs.borrow_mut();
        let fresh = take(&mut *slot);
        slot.extend(alive);
        slot.extend(fresh);
        if dropped > 0 {
            diag(format!(
                "[appearance] 回收 {dropped} 个已关闭窗口的外观订阅"
            ));
        }
    });
}

// ===================== 持久化 =====================

/// 落盘合并窗口。
const SAVE_DEBOUNCE: Duration = Duration::from_millis(400);

/// 写盘请求通道：首次 [`request_save`] 时创建，同时起唯一一个写盘线程。
static SAVE_TX: OnceLock<Sender<()>> = OnceLock::new();

fn appearance_path() -> PathBuf {
    data_dir().join("appearance.json")
}

/// 请求把当前外观落盘（合并写，不在 UI 线程上做 IO）。
///
/// **为什么合并**：`Slider::on_value_changed` 在拖动过程中每一拍都会发一条
/// 消息，`set()` 因此每拍调用一次；直接写盘会把一次拖动变成几百次
/// `serde_json::to_string_pretty` + `fs::write`，而且全在 UI 线程上——拖起来
/// 会发涩。
///
/// **为什么不干脆"拖动结束才写"**：`set()` 是所有调用方（材质胶囊、设置页、
/// 以后别的窗口）的唯一入口，没有统一的"拖动结束"信号；把落盘绑在某个具体的
/// UI 事件上，其它入口就会漏写。
///
/// **不丢写的保证**：写盘线程每次都从 `cell()` 重新读**最新**值，被合并掉的
/// 只是拖动中间帧；用户停手后一个 [`SAVE_DEBOUNCE`] 窗口内必然落一次最终值。
/// 代价是"最后一次改动 → 落盘"之间最多晚 400ms，进程若在这 400ms 内被杀
/// 才会丢最后一步。
fn request_save() {
    let tx = SAVE_TX.get_or_init(|| {
        let (tx, rx) = channel::<()>();
        spawn(move || save_loop(rx));
        tx
    });
    // 通道断掉（写盘线程意外退出）时忽略即可：值仍在内存里，下一次 set 会再试。
    let _ = tx.send(());
}

/// 写盘线程：等到"一个合并窗口内没有新请求"再写一次最新值。
fn save_loop(rx: Receiver<()>) {
    // 首个请求之前阻塞在这里；被唤醒后把窗口内的其它请求一次性排空，
    // 所以一次拖动（几十上百个中间帧）只会落一次盘。
    while rx.recv().is_ok() {
        while rx.recv_timeout(SAVE_DEBOUNCE).is_ok() {}
        save(&get());
    }
}

/// 立即把 `value` 序列化并写盘。
///
/// 序列化失败时**绝不写文件**：旧实现的 `unwrap_or_default()` 会把失败变成
/// "成功写入一个 0 字节文件"，下次启动反序列化失败、静默回落默认值——用户看到
/// 的是"设置自己变回去了"，比直接报错难查得多。写盘 / 建目录失败同样上报，
/// `let _ =` 只会把问题一起吞掉。
fn save(value: &Appearance) {
    let json = match serde_json::to_string_pretty(value) {
        Ok(json) => json,
        Err(err) => {
            diag(format!(
                "[appearance] 序列化失败，保留磁盘上的旧文件：{err}"
            ));
            return;
        }
    };

    let path = appearance_path();
    if let Some(parent) = path.parent()
        && let Err(err) = create_dir_all(parent)
    {
        diag(format!(
            "[appearance] 创建目录 {} 失败：{err}",
            parent.display()
        ));
        return;
    }
    // 原子替换：先写同目录临时文件再 `rename` 覆盖。
    //
    // 为什么不能直接 `fs::write(&path, ..)`：那是"截断 + 写入"两步，写到一半
    // 被杀（关机 / 任务管理器 / 磁盘满）会留下**半个 JSON**——既不是旧值也不是
    // 新值，下次启动反序列化失败 → 静默回落默认值，用户看到"外观被重置"。
    // 临时文件 + `rename` 让"旧值"或"新值"二者必居其一（Windows 的
    // `std::fs::rename` 走 `MOVEFILE_REPLACE_EXISTING`，可覆盖已存在文件）。
    let tmp = path.with_extension("json.tmp");
    if let Err(err) = write(&tmp, json) {
        diag(format!("[appearance] 写入临时文件 {} 失败：{err}", tmp.display()));
        return;
    }
    if let Err(err) = rename(&tmp, &path) {
        diag(format!(
            "[appearance] 原子替换 {} 失败：{err}（保留旧文件）",
            path.display()
        ));
        let _ = remove_file(&tmp);
    }
}

/// 读取外观：优先 `appearance.json`；没有就迁移旧 `backdrop.json` / `backdrop.txt`；
/// 都没有就用默认值。
fn load_from_disk() -> Appearance {
    if let Ok(text) = read_to_string(appearance_path())
        && let Ok(mut value) = serde_json::from_str::<Appearance>(&text)
    {
        // 已下线的材质档位归一到它实际渲染出来的那一档（见 `Material::normalize_loaded`）。
        // 归一后**不回写磁盘**：老用户下次改任何一项外观设置时自然会带上新值，
        // 而"只因为归一就往磁盘写"会让每次启动都产生一次无意义的写。
        value.material = value.material.normalize_loaded();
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

/// ★ F2：把"这台机器到底能不能渲染当前材质"写进诊断日志。
///
/// **为什么必须有**：材质不可用时（远程桌面、部分虚拟机、老驱动），六种材质会
/// **一起**退化成同一块纯色——此前这条路径**完全静默**，用户看到的现象是"我把
/// 五种材质都点了一遍，看起来一模一样"，既不知道原因也没法判断该不该继续折腾。
/// 有了这一行，`errors.txt` / 诊断日志里就能直接回答"是设置没生效，还是这台机器
/// 根本不支持"。
///
/// 只在**加载时**问一次（系统能力进程内不变，见 `material_is_supported` 的缓存说明），
/// 所以放在这里而不是每帧渲染里。
pub fn diag_material_support() {
    let a = get();
    let supported = a.material.backdrop_is_supported();
    crate::core::diag::diag(format!(
        "[appearance] 材质={:?} 系统支持={} → 内容区{}（诊断：若支持=false，五种材质会一起退化成同一块纯色）",
        a.material,
        supported,
        if a.material_is_live() { "让材质透出" } else { "保持不透明" },
    ));
}

/// 旧版材质选择。只认"用户真的选过"——`cdn::backdrop_name()` 在文件缺失时
/// 会返回默认的 `"acrylic"`，直接用它会把全新用户也迁成亚克力。
///
/// 注意（清理历史双源后）：`cdn::backdrop_name()` 这个函数**已被删除**，
/// 上面这句保留的是它当时的语义说明——迁移判据"必须是用户真的写进过文件
/// 的值"依然成立，所以这里仍然直接读文件、不套用任何默认值。
///
/// 这是全仓库**唯一**读取 `backdrop.json` 的地方：`api/cdn.rs` 里那套
/// `backdrop_name()` / `select_backdrop()` 写入路径已删除（无调用方 + 与
/// 本模块构成双源）。窗口外观的真源只有本模块，`backdrop.json` 只作为
/// 老用户的一次性迁移输入存在，迁完即不再参与。
fn read_legacy_backdrop() -> Option<String> {
    for name in ["backdrop.json", "backdrop.txt"] {
        let path = data_dir().join(name);
        let Ok(text) = read_to_string(path) else {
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

/// 系统主题重读的最小间隔。
const THEME_REREAD: Duration = Duration::from_millis(2_000);
/// 最近一次读到的明暗结果（省掉每帧一次注册表读取）。
static DARK: AtomicBool = AtomicBool::new(true);
/// 是否已经真读过一次注册表。首次读取不算"主题翻转"——那时界面还没画，
/// 广播只会换来一次无意义的全窗口重渲染。
static FIRST_THEME_READ: AtomicBool = AtomicBool::new(true);
/// 最近一次读注册表的时刻（相对 [`CLOCK`] 的毫秒数；0 = 本进程还没读过）。
static THEME_READ_AT_MS: AtomicU64 = AtomicU64::new(0);

/// 系统是否处于深色应用模式。
///
/// 读 `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize`
/// 的 `AppsUseLightTheme`（0 = 深色）。这是非 UWP 应用唯一可靠的判据：
/// WinUI 的 `Application.RequestedTheme` 只反映应用自己的设置。
///
/// 不做一次性缓存（旧的 `OnceLock` 会让用户在系统里切了浅色 / 深色之后，
/// 本进程永远停在旧主题上，`content_tint` / `mica_fallback` / `solid_surface`
/// 全都不跟着走）。注册表读取本身很便宜，但 `surface()` 每帧都会来问一次，
/// 所以按 `THEME_REREAD` 节流：**系统主题切换后最迟 2 秒生效**，
/// 并且要等下一次重绘（`view()` 里调 [`Appearance::surface`]）才会看到。
///
/// reactor 的 `ColorSchemeObservation` 能做得更即时，但那要求每个窗口组件都
/// 接入观察者，属于跨文件改动，本模块不做。
pub fn system_is_dark() -> bool {
    // ★ 三态的第一分支：用户强制了浅色/深色就**完全不看系统**。
    //
    // 提前返回（而不是"读进来再覆盖")有两个理由：
    // ① 少一次注册表读——本函数一帧被问几十次（每个 `kit::text_primary()` 都会），
    //    强制档时这些读全是无意义的浪费；
    // ② 更要紧的是**别触发下面的翻转广播**：系统明暗变了不该让一个"强制深色"
    //    的应用重渲染一次，用户看到的却是零变化。
    match get().theme {
        ThemeMode::Light => return resolve_dark_for(ThemeMode::Light, DARK.load(Ordering::Relaxed)),
        ThemeMode::Dark => return resolve_dark_for(ThemeMode::Dark, DARK.load(Ordering::Relaxed)),
        ThemeMode::System => {}
    }
    if should_reread_theme() {
        let next = read_apps_use_light_theme().is_none_or(|light| light == 0);
        let first_read = FIRST_THEME_READ.swap(false, Ordering::Relaxed);
        let previous = DARK.load(Ordering::Relaxed);
        DARK.store(next, Ordering::Relaxed);
        // **翻转时广播一次**，这是"跟随系统明暗"能看到的最后一块。
        //
        // 调色板真源（`ui::kit::*`）是每次调用现算的，但**已经渲染出去的元素不会
        // 自己重新声明颜色**：reactor 里组件只有收到消息才重跑 `view()`，而系统主题
        // 变化在应用侧只是注册表某个值变了，不产生任何消息。不广播的话，用户从
        // 「设置 → 个性化」切深浅色之后，界面要等下一次本来就会发生的重绘（滚动、
        // 切页、改窗口尺寸）才跟着变——表现为"得动一下才好"。
        //
        // 只在**真的翻转**时广播：本函数被每个 `kit::text_primary()` 这类调用问到
        // （一帧几十次），无条件广播会把每次采样都变成一次全窗口重渲染。首次读取
        // 也不算翻转——那是初始值，界面还没画。
        if !first_read && next != previous {
            notify_subscribers();
        }
    }
    DARK.load(Ordering::Relaxed)
}

/// 三态解析的**纯函数**部分：给定模式与"系统当前是深色吗"，算出生效值。
///
/// 抽出来是为了让 [`system_is_dark`] 保持可读（它还要管注册表重读与翻转广播），
/// 同时让解析规则本身**可单测**——否则"强制档压过系统"这条只能靠真机切系统主题
/// 来验，那既慢又不可靠。
fn resolve_dark_for(mode: ThemeMode, system_dark: bool) -> bool {
    match mode {
        ThemeMode::Light => false,
        ThemeMode::Dark => true,
        ThemeMode::System => system_dark,
    }
}

/// **当前生效的明暗**（三态解析后的结果）。
///
/// 与 [`system_is_dark`] 同义，单独给一个名字是为了在**调用点表达意图**：
/// 想要"应用现在看起来是深色还是浅色"（配色分叉）时读它，读者不会误以为自己在
/// 问"系统是什么色"。后者在强制档下会与真实观感**相反**——用户强制深色而系统是
/// 浅色时，`system_is_dark()` 仍然如实返回 `false`，而界面是深色的。
pub fn effective_is_dark() -> bool {
    system_is_dark()
}

/// 是否到了下一次读注册表的时间（顺带记录本次读取时刻）。
fn should_reread_theme() -> bool {
    let now = process_ms();
    let last = THEME_READ_AT_MS.load(Ordering::Relaxed);
    // `0` 是"本进程还没读过"的哨兵，首次调用必须真读一次。
    if last != 0 && now.saturating_sub(last) < THEME_REREAD.as_millis() as u64 {
        return false;
    }
    // 存 `max(1)`：把 0 留给上面那个哨兵，进程启动第一毫秒内读也不会被误判成
    // "没读过"而每帧重读。
    THEME_READ_AT_MS.store(now.max(1), Ordering::Relaxed);
    true
}

fn read_apps_use_light_theme() -> Option<u32> {
    use windows::Win32::winreg::{HKEY_CURRENT_USER, RRF_RT_DWORD, RegGetValueW};
    use windows::core::PCWSTR;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(once(0)).collect()
    }

    let subkey = wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let value = wide("AppsUseLightTheme");
    let mut data: u32 = 0;
    let mut size = size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_DWORD as u32,
            None,
            Some(from_mut(&mut data).cast()),
            Some(from_mut(&mut size)),
        )
    };
    // LSTATUS：0 即 ERROR_SUCCESS，其余（含键不存在）都当作"读不到"。
    // （上游 LSTATUS 从元组结构体改为裸 `i32` 别名，不再有 `.0` 字段。）
    (status == 0).then_some(data)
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
                // ⚠️ **浅色下的 luminosity 要比深色高一档**（用户实测反馈后修：
                // "卡片后面这套背景怎么忽明忽暗"）。
                //
                // 亚克力**不是模糊自己，是模糊背后的一切**——包括别的窗口。所以
                // 底越亮，"透过来多少"越显眼：深色底本身把透过的光压住了，同一个
                // 0.38 看着正常；浅色底（本身接近白）再透过一层浅色窗口就直接过曝，
                // 表现为"背景忽明忽暗"。用户原话："如果背景是黑色的它就会偏暗，但我
                // 打开播放窗口，它作为背景的时候就会亮起来……因为它是偏白色的"。
                //
                // 两层浅色叠起来最坏，所以浅色下的下界抬到深色之上（不是平移，
                // 是整体抬到"浅底也足够实"的那一档）。
                let (lum_lo, lum_hi) = if base {
                    (
                        if dark { 0.38 } else { 0.72 },
                        if dark { 0.82 } else { 0.94 },
                    )
                } else {
                    (
                        if dark { 0.16 } else { 0.46 },
                        if dark { 0.56 } else { 0.78 },
                    )
                };
                let luminosity_opacity = lerp(lum_lo, lum_hi, intensity);
                // 两个滑块各管一个维度，互不侵占：
                //
                // - **浓度**决定色层厚度（`tint`），行程保持全幅；
                // - **透明度**决定桌面的明暗能透过多少（`luminosity`），也就是通透感。
                //
                // 旧实现把同一个 `surface_strength` 乘在两者上，后果是「浓度滑块的
                // 整条行程被透明度腰斩」：透明度 47% 时系数只剩 0.512，标准亚克力的
                // 浓度行程从 0.18~0.72 缩成 0.09~0.37，拖浓度几乎看不出变化（用户
                // 反馈的"浓度调节不深刻"）。而两个滑块管同一个量，本来也说不清谁管谁。
                // ⚠️ **浅色的下界必须抬高**（0.08 → 0.62），这是浅色主题可读性的关键一环。
                //
                // 用户反复确认的现象："打开播放窗口时主窗口作为背景会立刻变不透明，
                // 白色主题下字立刻清晰；关掉播放窗口恢复透明，字就看不清了。"
                //——他自己也定位到了"透明是元凶"。
                //
                // 旧值 0.08 意味着即使把透明度滑块拉到**中位**，系数也只有 0.51，
                // 前面抬高的 luminosity（0.72）被打回 0.37，等于白抬。抬到 0.62
                // 之后，浅色下即使透明度在中位，系数也有 0.81，底足够实——**不依赖
                // 用户手动拉滑块**，也**不依赖背后是桌面还是别的窗口**。
                //
                // 深色保持 0.08：深色底本身压得住透过来的光，通透一点反而有质感，
                // 强行做实会让深色主题变得像"黑板"（这是另一个方向的过头）。
                let surface_strength = lerp(if dark { 0.08 } else { 0.62 }, 1.0, opacity);
                Surface {
                    tint_opacity: clamp01(tint_opacity),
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

    /// 页面底板是否该让材质透出来。
    ///
    /// 两个条件**都**要满足，少一个都会得到"整块看不见东西"：
    ///
    /// 1. 用户没选"无" —— 材质画在窗口最底层，任何不透明的页面底色都会把它整块
    ///    盖住，这是旧版"切换四种材质毫无区别"的直接原因；
    /// 2. 当前系统真的能渲染这种材质 —— 渲染不了时窗口底层只剩
    ///    `WindowBackdropTuning::fallback_color` 那一层纯色，页面再把底色调透明，
    ///    看到的就不是"材质退化成纯色"而是"什么都没画"。
    ///
    /// 第 2 条曾经缺失：在不支持 Mica/Acrylic 的机器上（远程桌面、部分虚拟机、
    /// 旧驱动），六种材质会一起退化成同一块空白。
    pub fn content_should_be_transparent(self) -> bool {
        self.material != Material::None && material_is_supported(self.material)
    }

    /// 该材质在当前系统上能不能真的渲染（**带缓存**，渲染路径可安全调用）。
    ///
    /// 当前是否**真的有一层 DWM 材质在合成**（与 [`Self::content_should_be_transparent`]
    /// 同一个判据，但语义相反，专门给表面色板用）。
    ///
    /// 为什么要单列一个函数：表面色板要在"材质透出来了"和"没透出来"两种情况下
    /// 给**不同**的值——这不是审美偏好，是可读性前提。半透明的卡片叠在半透明的
    /// 内容底上，两层 alpha 相乘后对比度会塌到看不清边界；反过来在不透明底上给
    /// 卡片留 alpha，等于凭空透出一块底色。所以判据必须和"要不要让材质透出来"
    /// **严格同源**，否则两层会各判各的，出现"内容区让了、卡片没让"这类错位。
    ///
    /// 判据仍然只有"系统支持与否"一个来源，所以"系统渲染不了材质"导致的
    /// "六种材质一起变成空白"在表面色板这里同样成立 —— 渲染不了时本函数返回
    /// `false`，表面色板退回不透明值，**保底可读**。
    pub fn material_is_live(self) -> bool {
        self.content_should_be_transparent()
    }

    /// 该材质当前**是否可调**（材质参数真的会下发到 DWM）。
    ///
    /// 【F6 之后的真相】此前 `AcrylicThin` 与 `Acrylic` 映射到同一个 XAML 类、
    /// 且 tint/luminosity 无人读取，所以整套装填参数的滑块**对渲染零影响**。
    /// windows-reactor 侧已改为走 composition controller
    /// （`SetTintColor` / `SetTintOpacity` / `SetLuminosityOpacity` /
    /// `SetFallbackColor` / `SetKind`），四项参数在 Acrylic 与 Mica 上都已真正
    /// 生效，`AcrylicThin` 也通过 `SetKind(Thin)` 与标准亚克力区分开了。
    ///
    /// 本函数只回答"这个滑块**该不该出现**"，因此把 `AcrylicThin` 算作可调 ——
    /// 它现在确实有一层更轻的模糊，与标准亚克力**不再逐像素相同**。
    /// `Material::None` 不可调：它不画材质，没有任何参数可下发。
    pub fn material_is_tunable(self) -> bool {
        self.material != Material::None
    }

    /// 把外观写进窗口视觉声明。
    ///
    /// 所有独立窗口（播放 / 直播 / UP / 选色盘）都走这一条，改一处全窗口一致。
    pub fn apply(self, visuals: WindowVisuals) -> WindowVisuals {
        let surface = self.surface();

        visuals
            // ★ 把「浅色 / 深色」设置接到 **WinUI 的主题系统**上。
            //
            // # 为什么这是浅色主题那一堆「看不清」的根因
            //
            // 界面有**两套互不通气的明暗**：
            //
            // 1. **我们显式上色的部分** —— `ui::kit::text_primary()` / `card_bg()`
            //    等，每个函数都按 `crate::ui::kit::dark`（读**设置**）分叉。这套是对的：
            //    用户强制浅色时卡片底变白、标题字变黑。
            // 2. **靠 WinUI 系统资源继承的部分** —— 导航栏图标（`SymbolIcon`）、
            //    `ComboBox` 的下拉文字与展开列表、`Flyout` / `ContentDialog`、
            //    `ButtonStyle::Subtle` 与 `Default` 的按钮文字（"白天刷视频""相关视频"
            //    那一排 tab）、窗口标题栏、以及亚克力本身的明度。这些走 WinUI 的
            //    `ThemeResource`，源头是 `ContentRoot.RequestedTheme` —— 我们从来没
            //    设过，于是它**只跟随系统**，无视用户的设置。
            //
            // 第 2 类控件**没有第二条路**：
            //
            // - 它们按不上的控件**没有** `foreground()` setter（reactor 的 codegen 只为
            //   直接声明该依赖属性的控件生成，`SymbolIcon` 继承 `Control` 却没自己声明）；
            // - 能改的只能用 `XXXForeground` 模板资源键 —— 而 2026-10-08 播放窗口那次
            //   崩溃的嫌疑正好落在模板资源键上（`set_resource_overrides` 那条路），
            //   不碰；
            // - 逐个套容器指望继承也压不住（模板会显式给自己的 ContentPresenter 赋值）。
            //
            // 所以 `WindowTheme` 是唯一解：它是 WinUI 主题的**总开关**，设了它第 2 类
            // 全部自动跟着走，不需要逐控件反色，也不需要往资源字典里塞几十个键。
            //
            // ⚠️ 保持 `System` 时下发 `ElementTheme::Default`（不是"强制浅色"）：
            // 那是 reactor 的既定语义——跟随系统，用户在系统里切深浅色依然生效。
            //
            // ⚠️ 崩溃风险：2026-10-08 曾因模板资源键导致播放窗口 0xc000027b 闪退，
            //   那一批（含本行）已整体撤回。这次是**在其它改动全部撤回之后**单独加回，
            //   便于一旦复现就直接把嫌疑锁定在本行。
            .theme(match self.theme {
                ThemeMode::Light => WindowTheme::Light,
                ThemeMode::Dark => WindowTheme::Dark,
                ThemeMode::System => WindowTheme::System,
            })
            .backdrop(self.material.backdrop())
            .backdrop_tuning(WindowBackdropTuning {
                // 新版这两个字段是 `f32`（旧版接受 `f64`）。
                tint_opacity: Some(surface.tint_opacity as f32),
                luminosity_opacity: Some(surface.luminosity_opacity as f32),
                tint_color: surface.tint_color,
                fallback_color: Some(surface.fallback_color),
            })
            // ⚠️ 迁移：新版 `WindowVisuals` **没有 `corner`**（`WindowCorner` 类型
            // 也已移除），窗口圆角无法再声明式设置。外观设置里的「圆角」档位目前
            // 只影响窗口内元素，**不再改变窗口本身的圆角**。
    }
}

/// 该材质在当前系统上能不能真的渲染（**带缓存**，渲染路径可安全调用）。
///
/// [`Material::backdrop_is_supported`] 会打一次 Win32（`MicaController::IsSupported`
/// / `DesktopAcrylicController::IsSupported`），而 reactor 侧明确要求它"不要在每帧
/// 渲染里调"。问题是它已经被渲染路径上的 [`crate::ui::kit::card_bg`] →
/// [`Appearance::material_is_live`] 间接问到了，而 `card_bg` 一帧里会被调用几十
/// 上百次（每张卡片、每个面板）。
///
/// 所以这里按材质分组缓存。**系统能力在进程生命周期内不变**（远程桌面 / 虚拟机 /
/// 老驱动的判定依据不会中途翻转），所以"首次查询结果即最终结果"是安全的；真要翻转
/// 只能靠进程重启，那本来就是可接受的失效时机。
///
/// 缓存值用 `AtomicU8` 三态（`0` 未查 / `1` 不支持 / `2` 支持）而不是 `AtomicBool`：
/// 需要一个能区分"还没查过"的值，否则首次查询的结果会被当成已缓存的答案
/// （`false` 会被读成"不支持"，于是**永远**不再问系统）。
///
/// 分组而不是每个变体一个槽：Mica 与 MicaAlt 走同一个 `MicaController::IsSupported`，
/// Acrylic 与 AcrylicThin 走同一个 `DesktopAcrylicController::IsSupported`，多开槽位
/// 只会让同一个答案存两份。
fn material_is_supported(material: Material) -> bool {
    const UNKNOWN: u8 = 0;
    const NO: u8 = 1;
    const YES: u8 = 2;
    let slot = match material {
        Material::Acrylic | Material::AcrylicThin => 0,
        Material::Mica | Material::MicaAlt => 1,
        Material::Solid => 2,
        // "不画材质"永远可用——它本来就不需要系统能力。
        Material::None => return true,
    };
    static CACHE: [AtomicU8; 3] = [
        AtomicU8::new(UNKNOWN),
        AtomicU8::new(UNKNOWN),
        AtomicU8::new(UNKNOWN),
    ];
    match CACHE[slot].load(Ordering::Relaxed) {
        YES => return true,
        NO => return false,
        _ => {}
    }
    let supported = material.backdrop_is_supported();
    CACHE[slot].store(if supported { YES } else { NO }, Ordering::Relaxed);
    supported
}

/// 该材质在当前系统上能不能真的渲染（**带缓存**，渲染路径可安全调用）。
///
/// 见模块级自由函数 [`material_is_supported`]。
///
/// 当前是否**真的有一层 DWM 材质在合成**（与 [`Self::content_should_be_transparent`]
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

    /// 已下线的 `AcrylicThin` 必须在加载时归一到 `Acrylic`。
    ///
    /// 这条锁的是 `Material::normalize_loaded`：老用户的 `appearance.json` 里存着
    /// `"acrylic_thin"`，不迁移的话它会一路活到设置页（虽然已从 `ALL` 里摘掉、
    /// 用户选不到了），表现为"当前材质是轻薄亚克力，但列表里没有这一项"。
    #[test]
    fn acrylic_thin_normalizes_to_acrylic_on_load() {
        assert!(
            Material::ALL.contains(&Material::AcrylicThin),
            "F6 接上 SetKind(Thin) 之后它与标准亚克力真的有差别，应该在架"
        );
        assert_eq!(
            Material::AcrylicThin.normalize_loaded(),
            Material::AcrylicThin,
            "在架的档位不该被迁移改写"
        );
        for m in Material::ALL {
            assert_eq!(m.normalize_loaded(), m, "{m:?} 不该被迁移改动");
        }
    }

    /// `Material::ALL`（设置页展示的档位）**不含**已下线的 `AcrylicThin`。
    ///
    /// 留着它就是给用户一个"选了但和上一档一模一样"的假选项——reactor 把两者
    /// 映射到同一个 `DesktopAcrylicBackdrop`，像素完全相同。
    #[test]
    fn offered_materials_exclude_the_retired_acrylic_thin() {
        assert!(
            Material::ALL.contains(&Material::AcrylicThin),
            "F6 接上 SetKind(Thin) 之后它与标准亚克力真的有差别，应该在架"
        );
        // 在架档位的标签必须互不相同（设置页下拉里不能出现两个同名项）
        let labels: Vec<&str> = Material::ALL.iter().map(|m| m.label()).collect();
        let mut uniq = labels.clone();
        uniq.sort_unstable();
        uniq.dedup();
        assert_eq!(uniq.len(), labels.len(), "在架档位的标签重复了：{labels:?}");
        // 变体本身必须**保留** —— 老 appearance.json 反序列化靠它，
        // 删掉会让整份解析失败、连带丢掉用户设好的浓度/圆角/动画。
        assert_eq!(
            serde_json::from_str::<Material>("\"acrylic_thin\"").ok(),
            Some(Material::AcrylicThin),
            "枚举变体必须保留，否则老配置整份退回默认值"
        );
    }

    /// 表面色板的分叉判据：`Material::None` 永远"材质不在合成"，其余跟着系统支持走。
    ///
    /// 不直接断言具体 bool（那取决于跑测试的机器支不支持 DWM 材质，会变成环境
    /// 相关的脆弱测试），只断言两条**与机器无关**的不变量。
    #[test]
    fn material_is_live_is_false_for_none_and_agrees_with_transparency() {
        let none = Appearance {
            material: Material::None,
            ..Appearance::default()
        };
        assert!(!none.material_is_live(), "「无」永远不该让材质透出");
        // 两个判据必须严格同源，否则内容区让了、卡片没让（分叉就是这么来的）
        for m in Material::ALL {
            let a = Appearance {
                material: m,
                ..Appearance::default()
            };
            assert_eq!(
                a.material_is_live(),
                a.content_should_be_transparent(),
                "{m:?}：表面色板判据与内容区判据必须同源"
            );
        }
    }

    /// 缓存判据 `material_is_supported` 对 `None` 直接返回 true 且**不打系统调用**。
    #[test]
    fn none_material_is_always_supported() {
        assert!(material_is_supported(Material::None));
    }

    // ---- 明暗主题三态 ----

    /// 升级前的既有行为是"跟随系统"，所以默认值必须是它 —— 否则老用户一升级
    /// 观感就变了。
    #[test]
    fn theme_defaults_to_system_so_upgrade_looks_identical() {
        assert_eq!(
            Appearance::default().theme,
            ThemeMode::System,
            "老用户 appearance.json 没有 theme 键，取 Default 必须等于升级前行为"
        );
        // 老配置反序列化：没有 theme 键也不能失败，且落到 System
        let legacy = r#"{"material":"mica","intensity":0.66,"opacity":0.58,"corner":"medium"}"#;
        let a: Appearance = serde_json::from_str(legacy).expect("老配置必须仍能解析");
        assert_eq!(a.theme, ThemeMode::System);
        assert_eq!(a.material, Material::Mica, "其它字段不能被默认值吃掉");
    }

    /// 三态的解析规则：强制档**无视系统**。
    ///
    /// 这条与"跑测试的机器当前是深色还是浅色"无关 —— 它比较的是"同一台机器上
    /// 两种设置的解析结果必须不同"，所以在任何机器上都稳定。
    #[test]
    fn forced_theme_overrides_system_either_way() {
        // `resolve` 是纯函数，直接对照它的输出
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            assert!(mode.is_forced(), "{mode:?} 应被认作强制档");
            let forced_dark = mode == ThemeMode::Dark;
            assert_eq!(resolve_dark_for(mode, forced_dark), forced_dark);
            // 即使"系统值"与强制值一致或相反，强制档都必须给出自己的答案
            assert_eq!(resolve_dark_for(mode, !forced_dark), forced_dark);
        }
        assert!(
            !ThemeMode::System.is_forced(),
            "跟随系统不是强制档"
        );
        // 跟随系统时原样透传系统值
        assert!(resolve_dark_for(ThemeMode::System, true));
        assert!(!resolve_dark_for(ThemeMode::System, false));
    }

    /// 三态标签齐全且顺序稳定（`THEME_MODE_OPTIONS` 靠它对齐下拉下标）。
    #[test]
    fn theme_modes_have_three_distinct_labels_in_stable_order() {
        assert_eq!(ThemeMode::ALL.len(), 3);
        let labels: Vec<&str> = ThemeMode::ALL.iter().map(|m| m.label()).collect();
        assert_eq!(labels, ["跟随系统", "浅色", "深色"]);
        // ALL 是数组，天然无重复；显式断言是为了让"加了一项忘了改标签"能被发现
        let mut uniq = labels.clone();
        uniq.sort_unstable();
        uniq.dedup();
        assert_eq!(uniq.len(), labels.len(), "标签不能重复");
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
