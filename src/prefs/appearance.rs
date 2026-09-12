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

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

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
/// 这个入口拿不到"窗口是否还活着"的信息，注册进来的条目会被当成永久存活；
/// 能报告存活状态的调用方请用 [`subscribe_checked`]。
pub fn subscribe(notify: impl Fn() + 'static) {
    subscribe_checked(move || {
        notify();
        true
    });
}

/// 注册"外观已变更"回调，并让回调自己报告是否还活着（`false` = 已失效）。
///
/// 窗口组件直接返回 `tx.send(Msg)` 的结果即可：窗口一关 sender 就送不出去，
/// 条目会在下一次广播时被 `notify_subscribers` 清掉。
pub fn subscribe_checked(notify: impl Fn() -> bool + 'static) {
    let _ = SUBSCRIBERS.try_with(|subs| subs.borrow_mut().push(Box::new(notify)));
}

fn notify_subscribers() {
    let _ = SUBSCRIBERS.try_with(|subs| {
        // 先把整个列表搬出来：借用在这一步就结束了。旧实现是在 `borrow()`
        // 的遍历里直接调回调，回调内只要再 `subscribe` 一次就会撞上
        // `already borrowed` panic。
        let current = std::mem::take(&mut *subs.borrow_mut());

        // 逐个调用，只有报告"还活着"的才放回列表。
        let mut alive = Vec::with_capacity(current.len());
        for notify in current {
            // 回调 panic 不等于窗口已关闭：捕获它、照旧把订阅者放回去，
            // 否则一个坏订阅者会让它自己和后面所有订阅者一起从列表里消失
            // （列表此刻已被整体搬走）。
            let alive_now = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| notify()));
            let alive_now = alive_now.unwrap_or_else(|_| {
                crate::core::diag::diag("[appearance] 外观订阅回调 panic，已忽略并保留该订阅");
                true
            });
            if alive_now {
                alive.push(notify);
            }
        }

        // 遍历期间新注册的订阅者（回调里调 `subscribe`）已经落在这个空列表里，
        // 追加到存活条目之后——不能直接覆盖，那会把刚注册的窗口丢掉。
        let mut slot = subs.borrow_mut();
        let fresh = std::mem::take(&mut *slot);
        slot.extend(alive);
        slot.extend(fresh);
    });
}

// ===================== 持久化 =====================

/// 落盘合并窗口。
const SAVE_DEBOUNCE: Duration = Duration::from_millis(400);

/// 写盘请求通道：首次 [`request_save`] 时创建，同时起唯一一个写盘线程。
static SAVE_TX: OnceLock<Sender<()>> = OnceLock::new();

fn appearance_path() -> std::path::PathBuf {
    crate::core::storage::data_dir().join("appearance.json")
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
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        std::thread::spawn(move || save_loop(rx));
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
            crate::core::diag::diag(format!(
                "[appearance] 序列化失败，保留磁盘上的旧文件：{err}"
            ));
            return;
        }
    };

    let path = appearance_path();
    if let Some(parent) = path.parent()
        && let Err(err) = std::fs::create_dir_all(parent)
    {
        crate::core::diag::diag(format!(
            "[appearance] 创建目录 {} 失败：{err}",
            parent.display()
        ));
        return;
    }
    if let Err(err) = std::fs::write(&path, json) {
        crate::core::diag::diag(format!("[appearance] 写入 {} 失败：{err}", path.display()));
    }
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
        let path = crate::core::storage::data_dir().join(name);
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

/// 系统主题重读的最小间隔。
const THEME_REREAD: Duration = Duration::from_millis(2_000);
/// 最近一次读到的明暗结果（省掉每帧一次注册表读取）。
static DARK: AtomicBool = AtomicBool::new(true);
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
    if should_reread_theme() {
        DARK.store(
            read_apps_use_light_theme().is_none_or(|light| light == 0),
            Ordering::Relaxed,
        );
    }
    DARK.load(Ordering::Relaxed)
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
