//! 应用外壳 + 页面路由
//!
//! 主窗口只承载首页/我的/设置。视频详情与播放器在独立播放窗口
//! （`src/window/player.rs::PlayerWindow`，独立窗口线程）——播放渲染不再拖累主窗口。

use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows_reactor::*;

use crate::model::{
    CategorySearchItem, FavFolderModel, FavVideoModel, FeedItem, HistoryItemModel, LiveAreaTab,
    LiveRoomItem, ScrollOffsets, SearchKind, ToViewItemModel,
};
use crate::window::player;
use crate::api;
use crate::api::auth::LoginUser;
use crate::ui;
use crate::ui::page::me::MeView;
use crate::api::auth::is_logged_in;
use crate::api::auth::logout;
use crate::api::auth::my_mid_cached;
use crate::api::auth::spawn_buvid_reseed;
use crate::api::cdn::CDN_LIST;
use crate::api::cdn::select_multi;
use crate::core::diag::diag;
use crate::core::image_cache;
use crate::core::image_cache::ensure_cached_with;
use crate::core::image_cache::in_flight_count;
use crate::core::storage::data_dir;
use crate::core::window_bus;
use crate::core::window_bus::WindowRequest;
use crate::core::window_bus::drain;
use crate::core::window_bus::request;
use crate::prefs::appearance::get;
use crate::prefs::appearance::revision;
use crate::prefs::appearance::set;
use crate::prefs::appearance::subscribe_checked;
use crate::prefs::audio;
use crate::prefs::danmaku::DanmakuMergeSettings;
use crate::prefs::danmaku::load_merge;
use crate::prefs::danmaku::save_merge;
use crate::prefs::feed_mode::mode_u8;
use crate::prefs::feed_mode::save_u8;
use crate::prefs::playback;
use crate::prefs::sponsorblock;
use crate::prefs::sponsorblock::Settings;
use crate::prefs::sponsorblock::snapshot;
use crate::prefs::theme::accent_argb;
use crate::prefs::theme::set_accent;
use crate::ui::appearance_window::AppearanceWindow;
use crate::ui::color_picker_window::ColorPickerWindow;
use crate::ui::kit;
use crate::ui::kit::text_block;
use crate::window::article::ArticleWindow;
use crate::window::article::open_article_window;
use crate::window::live::LiveWindow;
use crate::window::live::open_live_window;
use crate::window::pgc::PgcWindow;
use crate::window::pgc::open_pgc_window;
use crate::window::player::request_player_window;
use crate::window::risk_verify::RiskVerifyWindow;
use crate::window::up::DynamicCommentsInput;
use crate::window::up::DynamicCommentsWindow;
use crate::window::up::UpInput;
use crate::window::up::UpWindow;
use crate::window::up::open_up_window;
use std::collections::HashMap;
use std::collections::HashSet;
use std::env::temp_dir;
use std::fs::read_to_string;
use std::fs::write;
use std::mem::take;
use std::panic::AssertUnwindSafe;
use std::panic::catch_unwind;
use std::path::PathBuf;
use std::result::Result;
use std::sync::OnceLock;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

/// 首页首屏合并拉取页数：瀑布流需要内容远超一屏才可滚动/分页。
/// 每页约 12 条，5 页 = 60 条（4 列下约 15 行，远超窗口高度）。
const HOME_FIRST_PAGES: u32 = 5;

/// 首页列表保留上限（滑动窗口）：滚动分页超过该数丢弃最旧，防止 FeedItem
/// 无限堆积 + 瀑布流卡片全量常驻内存（用户反馈 240 条看不完、内存大）。
/// 90 ≈ 3-4 屏（4 列约 24 行），"最新的一屏多"量级；想继续看新内容 → 回顶
/// 下拉刷新（PiliPlus 式刷新会把新推荐整体置顶）。与刷新路径的旧内容 50 上限
/// 同量级。
const FEED_PAGE_CAP: usize = 90;

/// 触底分页的预取边距（DIP）：滚动位置距内容底部不足该距离时就提前拉下一页，
/// 用户滑到底时数据已就位（滚动不再"停一下"）。≈ 一屏高度。
const FEED_PREFETCH_MARGIN: f64 = 600.0;

/// 直播分区列表的触底预取边距（DIP），语义同 `FEED_PREFETCH_MARGIN`。
const LIVE_PREFETCH_MARGIN: f64 = 600.0;

/// 直播列表保留上限（**只增不减会让内存随翻页线性增长**：每页 20 条卡片 +
/// 封面缓存回调 + `live_handlers` 里的 3 个闭包都常驻）。
///
/// 到顶后**停止追加**（不从头丢弃）：从头部丢会让内容高度抖动、反复触发触底
/// 判据（与 `SEARCH_MAX_ITEMS` 的处置同语义——"到顶就不再要"而不是"滑窗"）。
/// 400 条 ≈ 20 页分区流，远超用户实际浏览深度；要看新内容回顶部下拉刷新。
const LIVE_ROOM_CAP: usize = 400;

/// 搜索结果列表保留上限：到顶就停止追加（**不从头部丢弃** —— 丢弃会让列表顶部
/// 内容凭空消失、内容高度抖动，进而把触底判据反复打真、`search_page` 失控冲到
/// 末页）。语义与首页 `FEED_PAGE_CAP` 的"到顶不再请求"一致。
const SEARCH_MAX_ITEMS: usize = 300;

/// 搜索结果列表的触底预取边距（DIP），语义同 `FEED_PREFETCH_MARGIN`。
const SEARCH_PREFETCH_MARGIN: f64 = 400.0;

/// 「我的」页历史记录列表保留上限。
///
/// 历史是**游标分页**、可以一直往下拉，而每项含 bvid / 标题 / 封面 / UP 名等
/// 多个 String——不设限的话列表随翻页无界增长（应用有"常驻 200~300MB"的内存
/// 硬指标）。语义与 `SEARCH_MAX_ITEMS` 一致：到顶**不再追加**，而不是从头部
/// 丢弃（丢弃会让列表顶部内容凭空消失、内容高度抖动，反过来把触底判据反复
/// 打真）。
const ME_HISTORY_CAP: usize = 3000;

/// 根组件周期 tick 间隔（ms）：消费开窗总线 + 兜底唤醒重渲染。
///
/// 新版 reactor 没有"全局事件循环回调"，`open_window` 又只能在组件生命周期
/// 调用里发起，因此根组件用一条 `set_timeout` 自唤醒链做轮询。窗口打开延迟
/// 上限 = 本值；封面缓存完成信号的最坏可见延迟同值。链上每拍只做两次
/// 原子读 + 一次（通常为空的）队列 drain。
/// 封面在途时的轮询间隔（ms）。
///
/// **空闲态不再自唤醒**：旧的 120ms 自唤醒链（8.3 次/s）在 99.99% 的拍里什么都
/// 不做——`window_bus` 队列空、`COVER_READY` 为 false——但每条消息都会让根组件
/// 重跑整个 `view()`（reactor 里没有"状态没变就不渲染"的路径）。现在改成
/// **事件驱动**：
/// - 开窗请求：`window_bus::request()` 入队成功后直接 `send(RootMsg::Tick)`
///   （调用点都在 UI 线程，见 `window_bus::set_waker`）；
/// - 封面完成信号：完成位由后台线程置（`on_done` 只能做 Send 安全的事），UI 侧
///   没有跨线程唤醒原语 → 改为**按需轮询**：只要还有在途下载
///   （`image_cache::in_flight_count() > 0`）就每本值拍一次，下载完就停链。
///
/// 效果：空闲态自唤醒重渲染 8.3 次/s → **0 次/s**；有封面在加载时 4 次/s，且只
/// 持续到本批下载结束。
const COVER_POLL_MS: u64 = 250;

/// resize 去抖窗口（ms）：旧 `DispatcherTimer::new_one_shot(250ms)` 的等价物。
/// 拖拽/最大化还原时 SizeChanged 每帧触发 → 每帧重算 content_w → cols/col_w/
/// cover_height 全变 → 卡片在列间全量重排 + 封面高度重设 + 布局，掉帧到十几帧。
/// 因此停顿 250ms 后才一次性提交新尺寸。
const RESIZE_DEBOUNCE_MS: u64 = 250;

/// 封面缓存完成标志（跨线程）：`img_cache::ensure_cached_with` 的 `on_done`
/// 在后台线程执行、且晚于发起它的 `spawn_background` 任务返回，唯一能回到 UI
/// 线程的通道（任务返回消息）已经用掉了 → 置本标志，由根组件 tick 消费并触发
/// 一次重渲染（等价旧 `cover_trigger.fire(|| Ok(()))`：home_ui 重读
/// `img_cache::local_uri` 命中的 file:// URI）。
/// `true` = 有封面刚落盘，UI 值得重渲染一次。
static COVER_READY: AtomicBool = AtomicBool::new(false);

/// CDN 测速进度信号：后台测速线程**每测完一条**置位 → 根组件 tick 消费并
/// 重渲染一次，于是设置页的测速结果**逐个出现**（而不是最后一次性刷出）。
///
/// 为什么需要它：测速跑在自有线程上，而"跨线程唤醒 UI"在本工程只有两条路
/// —— `COVER_READY` 这种轮询信号，或界面库的消息（`LocalSender` 不是 `Send`，
/// 塞不进 `thread::spawn`）。复用前者最省，也不新增字段。
static CDN_TEST_DIRTY: AtomicBool = AtomicBool::new(false);

/// 标记"封面已落盘"（后台线程调用；只做一次原子写，无锁无分配）。
fn mark_cover_ready() {
    COVER_READY.store(true, Ordering::Relaxed);
}

// ===================== 性能测量（resize 卡顿定位）=====================
// view() 每次发布累计构建耗时，每秒输出一行 [perf]：构建平均耗时 +
// 每秒发布次数。resize 拖拽时 SizeChanged 每帧触发重发布 → 次数暴涨、
// 平均耗时反映 View 树构建成本；若构建快但窗口仍卡，则卡在 reconciler/
// WinUI 布局（数据会给出方向）。
static RENDER_ELAPSED_NS: AtomicU64 = AtomicU64::new(0);
static RENDER_COUNT: AtomicU64 = AtomicU64::new(0);
static RENDER_LOG_AT_MS: AtomicU64 = AtomicU64::new(0);
/// UI 发布次数统计（MAIN_UI_FRAMES 差分 ≈ 每秒重发布次数）
static UI_FRAMES_LAST: AtomicU64 = AtomicU64::new(0);
/// 帧间隔测量：在 view 开头记录两次发布的间隔，取每秒最大值
/// （旧版由 `on_rendering` 逐帧回调提供真实合成帧号，见 view 开头的 TODO(恢复)）
static FRAME_GAP_MAX_MS: AtomicU64 = AtomicU64::new(0);
static FRAME_GAP_SUM_MS: AtomicU64 = AtomicU64::new(0);
static FRAME_GAP_COUNT: AtomicU64 = AtomicU64::new(0);
static FRAME_GAP_PREV_MS: AtomicU64 = AtomicU64::new(0);

/// RAII：app() 开头创建，返回时（含提前 return）累计 render 构建耗时。
struct RenderPerfGuard(Instant);
impl RenderPerfGuard {
    fn new() -> Self {
        Self(Instant::now())
    }
}
impl Drop for RenderPerfGuard {
    fn drop(&mut self) {
        RENDER_ELAPSED_NS.fetch_add(self.0.elapsed().as_nanos() as u64, Ordering::Relaxed);
        RENDER_COUNT.fetch_add(1, Ordering::Relaxed);
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let last = RENDER_LOG_AT_MS.load(Ordering::Relaxed);
        if now_ms.saturating_sub(last) >= 1000 {
            RENDER_LOG_AT_MS.store(now_ms, Ordering::Relaxed);
            let total_ns = RENDER_ELAPSED_NS.swap(0, Ordering::Relaxed);
            let n = RENDER_COUNT.swap(0, Ordering::Relaxed);
            if n > 0 {
                // UI 发布率 + 发布间隔（由 view 开头的计数/打点测量）
                let ui_frames = MAIN_UI_FRAMES.load(Ordering::Relaxed);
                let ui_fps =
                    ui_frames.saturating_sub(UI_FRAMES_LAST.swap(ui_frames, Ordering::Relaxed));
                let gap_max = FRAME_GAP_MAX_MS.swap(0, Ordering::Relaxed);
                let gap_sum = FRAME_GAP_SUM_MS.swap(0, Ordering::Relaxed);
                let gap_n = FRAME_GAP_COUNT.swap(0, Ordering::Relaxed);
                diag(format!(
                    "[perf] render {:.2}ms/帧 × {n}帧/s | UI {ui_fps} fps | 帧间隔 max {gap_max}ms avg {:.0}ms",
                    total_ns as f64 / n as f64 / 1e6,
                    if gap_n > 0 {
                        gap_sum as f64 / gap_n as f64
                    } else {
                        0.0
                    },
                ));
            }
        }
    }
}

/// 主窗口客户区尺寸的持久化文件（`%LOCALAPPDATA%\bili-rs\window.json`）。
///
/// 为什么单开一个文件而不是塞进 `prefs/*`：窗口几何是**窗口层（宿主）状态**，
/// 不属于「外观 / 播放 / 弹幕 / 空降」任何一类用户偏好。`storage::init()` 的
/// 旧目录迁移按扩展名扫描，新增文件自动跟着老用户一起迁，不必改清单。
fn window_state_path() -> PathBuf {
    data_dir().join("window.json")
}

/// 上次会话的主窗口客户区尺寸（DIP）。
#[derive(serde::Serialize, serde::Deserialize)]
struct WindowState {
    width: f64,
    height: f64,
}

/// 读上次窗口尺寸。文件缺失 / 解析失败 / 数值非法（非有限、非正）都返回
/// `None`（调用方退回默认尺寸）——宁可给默认值，也不把 NaN/负值喂给
/// `WindowVisuals::client_size`（那里会 panic）。
fn load_window_state() -> Option<(f64, f64)> {
    let text = read_to_string(window_state_path()).ok()?;
    let state: WindowState = serde_json::from_str(&text).ok()?;
    if state.width.is_finite() && state.height.is_finite() && state.width > 0.0 && state.height > 0.0
    {
        Some((state.width, state.height))
    } else {
        None
    }
}

/// 写上次窗口尺寸（resize 去抖后调用一次，见 `Root::commit_content_w`）。
fn save_window_state(width: f64, height: f64) {
    match serde_json::to_string(&WindowState { width, height }) {
        Ok(text) => {
            if let Err(e) = write(window_state_path(), text) {
                diag(format!("[window] 窗口尺寸落盘失败: {e}"));
            }
        }
        Err(e) => diag(format!("[window] 窗口尺寸序列化失败: {e}")),
    }
}

/// 主窗口视觉声明：背景材质（持久化恢复）+ 初始客户区尺寸 + 窗口图标。
///
/// 旧启动参数 `App::new().title("Bili-rs").icon(extract_window_icon())
/// .inner_size_ratio(0.7, 0.7).backdrop(Backdrop::X)` 在新版被拆成"每次发布的
/// 窗口声明"（`cx.window_visuals(..)`），由本函数提供。
///
/// - 背景材质：`crate::prefs::appearance::get().apply(..)`（`prefs/appearance.rs`
///   是窗口外观的唯一真源；设置页改完写盘，下一次发布即生效）。历史上这里写的是
///   `crate::prefs::theme::saved_window_backdrop()`——那个函数已随材质重构删除，
///   材质不再放在 prefs/theme.rs。
/// - 初始尺寸：**上次关闭时的客户区尺寸**（`window.json`，`Root::commit_content_w`
///   防抖落盘）。`WindowVisuals::client_size` 只在声明值**变化**时才下发
///   `ResizeClient`（reactor `native/winui/mod.rs` 的 `changes.client_size`），
///   所以每帧声明同一个值不会把用户手动缩放的结果拨回去。
///   TODO(恢复): 旧 `inner_size_ratio(0.7, 0.7)`（工作区 70%）没有对应参数，
///   首启仍用固定默认值。**位置方面已经补齐**：reactor 现有
///   `WindowVisuals::centered()` / `client_position(x, y)` 与
///   `primary_work_area_dip()` / `window_placement_dip(&handle)` 四个入口
///   （旧注释写的"WindowVisuals 没有 position API"已经过时，本轮据此改写）。
///   要"记住上次位置"就在关窗时存 `window_placement_dip(&h)`、启动时
///   `.client_position(x, y)`；当前这一版只做了**居中 + 夹进工作区**。
/// - 图标：`WindowVisuals::icon` 只收编译期 `&'static str`，而旧
///   `extract_window_icon()` 是运行时把内嵌 .ico 解到 %TEMP% 的动态路径。
///   TODO(恢复): 需要主窗口图标时，把解包路径缓存进 `OnceLock<&'static str>`
///   （`Box::leak`）后传给 `.icon(..)`；任务栏当前用 exe 资源图标
///   （build.rs 已把 resources/bilibili.ico 嵌进 exe）。
/// 主显示器工作区（物理屏幕像素）：`(x, y, width, height)`，已排除任务栏
/// （`GetMonitorInfoW.rcWork`）。
///
/// 界面库大版本升级后 `primary_work_area_dip()` 与 `WindowVisuals::centered()`
/// 一起被移除，位置只剩 `initial_position(ScreenPoint)`——它收的是**物理像素**，
/// 所以这里直接取物理值，DIP 换算交给调用方按当前 DPI 做。
fn primary_work_area_physical() -> Option<(i32, i32, i32, i32)> {
    use windows::Win32::windef::POINT;
    use windows::Win32::winuser::{
        GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint,
    };
    unsafe {
        let monitor = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY as u32);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(monitor, &mut info).as_bool() {
            let r = info.rcWork;
            Some((r.left, r.top, r.right - r.left, r.bottom - r.top))
        } else {
            None
        }
    }
}


/// 主显示器工作区（物理像素）**会话内缓存一次**。
///
/// `visuals_from_saved` 在 `Root::view` 里**每帧**被调用，而 `GetMonitorInfoW` 是
/// 一次实打实的 Win32 调用（内核侧还要进 win32u）。工作区尺寸在会话内不会变
///（改分辨率 / 任务栏位置后重启应用即可），每帧重查纯属浪费——而且它和下面的
/// `system_dpi_scale()` 一样被放在每帧路径上，一次 view 就是两次系统调用。
fn cached_primary_work_area_physical() -> Option<(i32, i32, i32, i32)> {
    static CACHE: OnceLock<Option<(i32, i32, i32, i32)>> = OnceLock::new();
    *CACHE.get_or_init(primary_work_area_physical)
}

/// 系统 DPI 缩放比（96 DPI = 1.0）**会话内缓存一次**；取不到时按 1.0（不缩放）。
///
/// 与工作区同理：`GetDpiForSystem` 每帧调用毫无意义。注意它取的是**系统** DPI
///（非 per-monitor），本应用按系统 DPI 统一缩放，会话内不会变。
fn cached_system_dpi_scale() -> f64 {
    static CACHE: OnceLock<f64> = OnceLock::new();
    *CACHE.get_or_init(|| {
        let dpi = unsafe { windows::Win32::winuser::GetDpiForSystem() };
        if dpi == 0 { 1.0 } else { f64::from(dpi) / 96.0 }
    })
}

/// 主显示器工作区尺寸（DIP），**会话内缓存一次**。
///
/// `visuals_from_saved` 在 `Root::view` 里**每帧**被调用，而工作区查询是 Win32
/// 调用（`GetMonitorInfoW`）——每帧一次虽不致命，但完全没必要：主显示器的工作区
/// 在会话内不会变（改分辨率/任务栏位置后重启应用即可）。取不到时回落 1280×800。
fn cached_primary_work_area_dip() -> (f64, f64) {
    static CACHE: OnceLock<(f64, f64)> = OnceLock::new();
    *CACHE.get_or_init(|| {
        cached_primary_work_area_physical()
            .map(|(_, _, w, h)| {
                let scale = cached_system_dpi_scale();
                (f64::from(w) / scale, f64::from(h) / scale)
            })
            .unwrap_or((1280.0, 800.0))
    })
}

fn visuals_from_saved(client_size: (f64, f64)) -> WindowVisuals {
    // —— 启动时把窗口夹进屏幕并居中 ——
    //
    // 这两个都是用户 2026-09-14 明确提过的问题：
    //   · "启动的时候弄成个最大化/最大的窗口，然后以一个相对偏的角度呈现，
    //     导致窗口的右边和下边都在屏幕的外边、看不见" → 尺寸超屏 + 位置偏；
    //   · "窗口的正中间要和屏幕的正中间重合" → 居中。
    //
    // `centered()` 是 reactor 的声明式位置语义：内部按**窗口所在显示器**的工作区
    //（`GetMonitorInfoW.rcWork`，已排除任务栏）与窗口**外框**真实尺寸算坐标，
    // 而且只在本值发生变化时才下发 —— 所以每帧声明同一个值不会跟用户拖动较劲
    //（真机 fixture `Window_CenteredAndStickyPlacement` 实测：手动挪窗后重新
    //  发布同一份声明，窗口纹丝不动）。
    //
    // 尺寸上限要留出边框与标题栏：`client_size` 是**客户区**，而工作区按**外框**
    // 度量，客户区顶格会让外框上下溢出。留 16 / 80 DIP 余量。
    let (work_w, work_h) = cached_primary_work_area_dip();
    let max_w = (work_w - 16.0).max(640.0);
    let max_h = (work_h - 80.0).max(480.0);
    let w = client_size.0.min(max_w);
    let h = client_size.1.min(max_h);
    let mut visuals = WindowVisuals::new().client_size(w, h);

    // ⚠️ 迁移（界面库大版本升级）：`WindowVisuals::centered()` 与
    // `primary_work_area_dip()` 都被移除，位置只剩 `initial_position(ScreenPoint)`
    // ——物理像素，且只对**尚未显示**的窗口生效（首次提交的声明）。所以居中改为
    // 自己查工作区后算坐标：语义与 `centered()` 等价（只声明一次初始位置，之后
    // 每帧重发同一个值不会跟用户拖动较劲）。
    if let Some((wx, wy, ww, wh)) = cached_primary_work_area_physical() {
        let scale = cached_system_dpi_scale();
        // 外框估算 = 客户区 + 同一份 16/80 DIP 余量；只影响居中的几像素偏差。
        let frame_w = (w + 16.0) * scale;
        let frame_h = (h + 80.0) * scale;
        let x = wx + (((f64::from(ww) - frame_w) / 2.0).round() as i32);
        let y = wy + (((f64::from(wh) - frame_h) / 2.0).round() as i32);
        visuals = visuals.initial_position(ScreenPoint::new(x.max(wx), y.max(wy)));
    }

    get().apply(visuals)
}

/// 虚拟化窗口用的视口高：优先用 ScrollViewer 实测的可见视口高，首帧（还没
/// 收到第一条滚动观察）回退窗口客户区高。
///
/// **为什么不能一直用 `inner_h`**（旧写法）：客户区高含标题栏/导航栏/内边距，
/// 恒大于 ScrollViewer 视口 → 虚拟化的缓冲窗口被系统性放大（滚动时多挂 1~2 行
/// 卡）；且导航栏展开/收起改变了真实视口高时，页面手里的值不会跟着变。
/// `240.0` 是下限兜底：极端尺寸下别把视口算成 0（虚拟窗口只剩一条线）。
fn virtual_viewport_h(observed: f64, inner_h: f64) -> f64 {
    if observed > 1.0 {
        observed
    } else {
        inner_h.max(240.0)
    }
}

/// 搜索请求序号（丢弃过期响应的竞态防护，见 `spawn_search`）。
/// 模块级 static：原实现声明在 view 内部（effect 闭包同作用域），迁移后
/// 请求体搬进了 `Root::spawn_search`。
static SEARCH_REQ_SEQ: AtomicU64 = AtomicU64::new(0);

/// 页面路由（无 Detail——详情在独立播放窗口）
///
/// `pub(crate)`：`RootMsg::SetRoute(Route)` 要能被 crate 内引用
/// （`pub enum RootMsg` 的字段可见性不能高于其载荷类型，否则 rustc 报
/// "type `Route` is more private than the item"）。
#[derive(Clone, PartialEq, Debug)]
pub(crate) enum Route {
    Home,
    Search(String),
    Live,
    Me,
    Settings,
    /// 关于页（从设置底部进入；模仿 WinUI Gallery About 页）
    About,
    /// PGC 页（番剧 / 影视）。带 `season_type`（1=番剧 2=电影）——**同一个页面
    /// 两套数据**，所以是"一个路由带参数"（与 `Search(String)` 同款），不是
    /// 两个路由。
    Season(i32),
}

/// 路由 → 导航项 tag。**页面身份的唯一真源**：导航栏选中态、内容区 keyed
/// fragment 的 key、换页淡入的"是否真的换了页"判定，三处必须用同一支 tag
/// ——各写一份 `match` 的话，加了新路由就总有一处漏，表现是"点了导航项
/// 内容变了但选中态没变"这类错位。
fn route_tag(route: &Route) -> &'static str {
    match route {
        Route::Home => "home",
        Route::Search(_) => "search",
        Route::Live => "live",
        Route::Me => "me",
        Route::Settings => "settings",
        Route::About => "about",
        // ⚠️ 番剧与影视**共用**这个 tag（内容区 keyed fragment 也用它）。这是有意的：
        // 两者页面骨架完全一样（同一个 `pgc_ui`，只是 season_type 不同），换 tag
        // 会让切番剧↔影视时整页重建。数据由 `SeasonFire` 按 season_type 重拉。
        Route::Season(_) => "season",
    }
}

/// 换页淡入：复位到第二拍之间的延迟（ms）。
///
/// 取值只要"能被下一次 DispatcherQueue 回合处理掉"即可——这一拍不承担动画
/// 时长，补间时长由 `kit::motion(MotionRole::Page)`（标准档 150ms）决定。
/// 给 16ms（≈ 一帧）是为了让新页元素先完成一次挂载/布局，再改透明度才是
/// 一次"属性变化"。
const PAGE_FADE_DELAY_MS: u64 = 16;

/// 顶栏 tab 条高度（DIP）。
const HOME_TAB_BAR_H: f64 = 48.0;
/// 顶栏「推荐」tab（个性化推荐流，`feed_region = None` + 走推荐端点）。
const HOME_TAB_RECOMMEND: u8 = 0;
/// 顶栏「热门」tab（全站热门 `/x/web-interface/popular`）。
const HOME_TAB_HOT: u8 = 1;
/// 顶栏「分区」tab（左侧分区栏 + `/x/web-interface/ranking/v2`）。
const HOME_TAB_ZONE: u8 = 2;

/// 热门流每页条数。B站 `popular` 单页上限 20，实测 20 正好一屏多一点。
const HOT_PAGE_SIZE: u32 = 20;

/// 首次进「分区」tab 时默认选哪个分区。
///
/// **`0`（全站）**，不是分区表第一项。理由：侧栏第一项就是「全站」，用户点进
/// 「分区」tab 时看到的高亮项与侧栏第一项一致才是自然的（"进来就在看这个"）；
/// 跳到第 5 项「动画」会让人以为程序随机选了个地方。
///
/// `0` 在 `ranking/v2` 上实测有效（100 条），见 [`api::zone::zone_name`]。
fn default_zone_rid() -> u32 {
    0
}

/// 首页顶栏 tab 条（截图：直播 / 推荐 / 热门 / 分区 / 番剧 / 影视）。
///
/// # 选中态分两路，因为两类 tab 换的是不同的东西
///
/// - **换路由**（直播 / 番剧 / 影视）：选中 = `route` 命中。独立页面，卡片
///   形态与首页瀑布流完全不同（见 [`ui::page::pgc_rank`]）。
/// - **换流**（推荐 / 热门 / 分区）：选中 = 在首页（`Route::Home`）且
///   `home_tab` 命中。三者共用首页那套瀑布流 + 虚拟化 + 滚动分页，只换数据源。
///
/// # 点「推荐/热门/分区」要**两步**
///
/// 当前不在首页时先 `SetRoute(Home)` 再 `SetHomeTab(tab)`——只设 tab 不切页，
/// 用户点了标签却看不到任何变化。两步都发出后 `update` 跑两次 `view()`，中间
/// 那帧内容与最终一致，用户看不到闪烁。
///
/// # 为什么这排 tab 只在首页/直播/PGC 出现
///
/// 搜索页与"我的"页各有自己的标题与操作区（搜索框 / 头像），再插一排首页专属
/// tab 会挤掉那些。所以是白名单而不是"总是画"。
fn home_tab_bar(
    route: &Route,
    home_tab: u8,
    set_route: &Callback<Route>,
    set_tab: &Callback<u8>,
) -> View {
    if !matches!(route, Route::Home | Route::Live | Route::Season(_)) {
        return StackPanel::new().into();
    }
    let is_home = matches!(route, Route::Home);

    /// 「切流」类 tab 的点击：先回首页，再设 tab（见上文"要两步"）。
    ///
    /// 返回 `impl Fn() + Clone + 'static` 而不是 `impl Fn()`：reactor 的事件
    /// 回调要求 `Clone`（元素重建时会克隆回调），裸 `impl Fn()` 不满足。
    fn stream_tab(
        tab: u8,
        set_route: Callback<Route>,
        set_tab: Callback<u8>,
    ) -> impl Fn() + Clone + 'static {
        move || {
            let _ = set_route.call(Route::Home);
            let _ = set_tab.call(tab);
        }
    }

    let items: [(&str, View); 6] = [
        (
            "tab-live",
            tab_item("直播", route == &Route::Live, {
                let r = set_route.clone();
                move || {
                    let _ = r.call(Route::Live);
                }
            }),
        ),
        (
            "tab-rcmd",
            tab_item(
                "推荐",
                is_home && home_tab == HOME_TAB_RECOMMEND,
                stream_tab(HOME_TAB_RECOMMEND, set_route.clone(), set_tab.clone()),
            ),
        ),
        (
            "tab-hot",
            tab_item(
                "热门",
                is_home && home_tab == HOME_TAB_HOT,
                stream_tab(HOME_TAB_HOT, set_route.clone(), set_tab.clone()),
            ),
        ),
        (
            "tab-zone",
            tab_item(
                "分区",
                is_home && home_tab == HOME_TAB_ZONE,
                stream_tab(HOME_TAB_ZONE, set_route.clone(), set_tab.clone()),
            ),
        ),
        (
            "tab-bangumi",
            tab_item("番剧", route == &Route::Season(1), {
                let r = set_route.clone();
                move || {
                    let _ = r.call(Route::Season(1));
                }
            }),
        ),
        (
            "tab-cinema",
            tab_item("影视", route == &Route::Season(2), {
                let r = set_route.clone();
                move || {
                    let _ = r.call(Route::Season(2));
                }
            }),
        ),
    ];
    let keyed: Vec<KeyedView> = items.into_iter().map(|(k, v)| KeyedView::new(k, v)).collect();

    // 不画底部分隔线（用户实测反馈："红框里的那条白线应该不要了，没有必要"）：
    // tab 的选中态已经用「粉字 + 下方短横线」表达，再加一条贯穿全宽的分隔线只是
    // 多一条视觉噪音，而且它和选中指示条在同一个高度区间里，看起来像两个东西
    // 在抢"下边框"这个位置。
    Border::new()
        .height(HOME_TAB_BAR_H)
        .padding(Thickness::new(16.0, 4.0, 16.0, 4.0))
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .content(
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(4.0)
                .keyed_children(keyed),
        ).into()
}

/// 单个顶栏 tab 按钮：文字 + 选中时下方一条 accent 短横线（对齐截图）。
///
/// 不用 [`kit::chip`]：chip 是实心圆角胶囊（"筛选"语义），顶栏 tab 是"导航"
/// 语义——截图里选中态是**文字变粉 + 下方一条短横线**。两套形态混用会让用户
/// 分不清"筛选"和"换页"。
fn tab_item(label: &str, selected: bool, on_click: impl Fn() + Clone + 'static) -> View {
    let text = kit::text_block(label)
        .font_size(15.0)
        .foreground(if selected {
            kit::accent()
        } else {
            kit::text_primary()
        })
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center);
    // 指示条只在选中时挂载（`StackPanel::new().into()` 高度为 0、不占位，所以选中/未选中
    // 两种情况下 tab 高度完全一致，不会让整条 tab 条高度跳动）。
    let underline: View = if selected {
        Border::new()
            .height(2.0)
            .width(20.0)
            .background(kit::accent())
            .horizontal_alignment(HorizontalAlignment::Center)
            // `content` 收 `impl Into<View>`，这里不用再包一层 `.into()`
            // （多写会让类型推断失去目标 → E0283）。
            .content(StackPanel::new()).into()
    } else {
        StackPanel::new().into()
    };
    StackPanel::new()
        .orientation(Orientation::Vertical)
        .spacing(2.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .children((
            Border::new()
                .padding(Thickness::new(14.0, 0.0, 14.0, 0.0))
                .on_tapped(on_click)
                .content(text),
            underline,
        )).into()
}

/// 根组件消息。
///
/// 新版 reactor 没有 `SetState` / `MutationState`：事件回调只能排队消息，
/// `update` 改状态后由 reactor 自动重新 `view`。
///
/// - `Refresh` 等价旧 `use_mutation` 的 `trigger.fire(..)`——旧实现里 fire 的
///   语义就是「后台执行这段逻辑，完成后请求重渲染」；共享槽（`Arc<Mutex<_>>`）
///   由后台任务直接写，完成后投递 `Refresh` 让 UI 读到新值。
/// - 其余 `Set*` 变体一一对应旧 `use_state` 的 `.1.call(v)`。
#[derive(Clone)]
pub enum RootMsg {
    /// 通用重渲染信号（后台任务完成 / 共享槽更新）
    Refresh,
    /// 外观（材质 / 浓度 / 透明度 / 边框 / 圆角）已变更。
    ///
    /// 只做一件事：把版本号写回 state 触发重绘，`view()` 自己会重新读
    /// `crate::prefs::appearance::get()` 并发布新的 `window_visuals`。
    AppearanceChanged,
    SetRoute(Route),
    /// 换页淡入的第二拍：把 `Root::page_fade` 从 0 抬到 1，触发内容区
    /// `opacity_transition` 的隐式补间（见 `Root::begin_page_fade`）。
    PageFadeIn,
    /// 导航栏 Pane 展开状态（`NavigationView::on_is_pane_open_changed` 回写）
    SetPaneOpen(bool),
    SetFeedPullVisible(bool),
    SetFeedScroll(f64),
    /// 首页**鼠标/触摸下拉手势**的当前拖动距离（DIP，只会 ≥0；0 = 没在下拉）。
    ///
    /// 这是 `home.rs` 里那套指针手势（按下 → 拖动 → 松手判定）的状态：拖动期间
    /// 每帧写回，列表内容靠 `translation` 跟着下移、指示器位置由它推出来；
    /// 松手越过 `home::FEED_PULL_TRIGGER_PX` 时钉在这个阈值上（指示器停靠、转圈），
    /// 没越过就归零弹回。刷新完成（`FeedDone`）也归零收回。
    SetFeedPullDistance(f64),
    /// 首页 ScrollViewer 的滚动观察结果（`observe_scroll_offsets`）：滚动偏移 +
    /// 内容总高 + 视口高。同时驱动虚拟窗口 offset 与触底分页判定。
    FeedScroll(ScrollOffsets),
    SetSearchKeyword(String),
    /// 回到搜索首页（热搜榜 + 最近搜索）：清关键词 / 页码 / 错误，路由落回
    /// `Route::Search("")`。
    ///
    /// `ui::page::search.rs` 用"关键词是否为空"区分**搜索首页**与**结果页**，所以
    /// "回首页"这件事在数据侧等价于"关键词清空"——导航栏「搜索」入口走这条消息
    /// （旧实现把上次关键词塞进 `Route::Search(..)`，只要搜过一次就再也回不到
    /// 热搜/最近搜索）。结果页里那个"返回搜索首页"按钮也接这条消息（`Callback<()>`，
    /// 按钮在 search.rs 侧加）。
    SearchHome,
    SetSearchInput(String),
    SetSearchPage(u32),
    /// 搜索结果列表的滚动观察结果（偏移 + 内容高 + 视口高）：触底自动翻下一页。
    SearchScroll(ScrollOffsets),
    SetSearchKind(SearchKind),
    SetSearchHistoryCollapsed(bool),
    SetSearchHistoryBump(u32),
    SetLoginOpen(bool),
    SetLoggedIn(bool),
    SetLiveHover(Option<u64>),
    SetLiveCur(i32),
    /// 直播列表 ScrollViewer 的滚动观察结果（偏移 + 内容高 + 视口高）：
    /// 驱动虚拟窗口与分区 tab 的触底分页。
    LiveScroll(ScrollOffsets),
    SetHomeHover(Option<String>),
    SetSearchHover(Option<usize>),
    SetMeView(MeView),
    SetFavDetailReq(u32),
    SetMeHover(Option<String>),
    /// "我的"页 hover 索引（`me_ui` 的卡片高亮按索引）
    SetMeHoverIdx(Option<usize>),
    SetMeHistoryMore(u32),
    SetCdnTestRequest(u32),
    SetCdnVersion(u32),
    SetPreferQn(u64),
    SetAudioQn(u64),
    SetFeedModeState(u8),
    /// nav 接口结果回填（`LoadAccount` 的完成消息，原 `use_resource` 的返回值）
    SetMeAcct(Option<LoginUser>),

    // ===== 后台任务（旧 `trigger.fire(..)`）：启动 → 完成两条消息 =====
    /// 首页拉取（原 `feed_trigger.fire(..)`）
    FeedFire,
    /// 切换首页分区浏览：**切到某个分区（`Some(rid)`）或切回推荐流（`None`）**。
    ///
    /// 载荷是 `Option` 而不是裸 `u32`，因为「推荐流」也是一种"选择"（它对应
    /// `None` 而非某个 rid）。分成两条消息 `SetRegion(u32)` + `SetRegionBack`
    /// 看着也行，但那样"当前选中什么"这个判断就要写两遍——而 `rid == 0`（全部分区）
    /// 的存在恰好让"用 0 表示推荐"这种简化不成立，所以必须靠 `Option` 消歧。
    ///
    /// **必须清游标**：`feed_cursor` 里的 `fetch_row` 是两条流**共用**的页码计数，
    /// 而 `fresh_idx` 只对推荐流有意义。切分区时不清游标的话，切回来会接着上次的
    /// 页码往后翻，而服务端早已换了数据源 —— 表现是"切了几次分区之后推荐流
    /// 刷不出新内容"。
    SetRegion(Option<u32>),
    /// 首页拉取完成：清忙槽 + 收起下拉刷新指示器（原 `feed_mutation` 的
    /// Success/Error + 那个 `d.complete()` 的 effect）
    FeedDone,
    /// PGC 页（番剧/影视）榜单拉取，载荷 `season_type`（1 番剧 / 2 电影）。
    SeasonFire(i32),
    /// PGC 页拉取完成（清忙槽）。
    SeasonDone(i32),
    /// PGC 页滚动观察（触底翻页用）。载荷是滚动偏移 / 内容高 / 视口高。
    SeasonScroll(ScrollOffsets),
    /// 分区 tab 下选中了 PGC 项（番剧/国创/记录/电影/剧集/综艺）——**就地渲染**
    /// 竖版卡网格，不切路由（切了左侧栏就没了）。载荷 `season_type`。
    ZonePgcFire(i32),
    /// 分区 tab 的 PGC 内容拉取完成。
    ZonePgcDone,
    /// 分区 tab 里 PGC 项的滚动观察（触底翻页用）。
    ZonePgcScroll(ScrollOffsets),
    /// 首页顶栏切 tab（`HOME_TAB_*` 三选一）。
    ///
    /// **只有一条消息、没有单独的 `HotFire`**：切 tab 一律复位后发 `FeedFire`，
    /// 由 [`spawn_feed`] 读 `home_tab` 决定走推荐 / 热门 / 分区哪条分支。分成
    /// 两条消息的话，"哪些 tab 要重拉"这个判断就要在两个地方各写一遍。
    SetHomeTab(u8),
    /// 直播列表拉取（原 `live_trigger.fire(..)`）
    LiveFire,
    /// 直播拉取完成
    LiveDone,
    /// 直播父分区 tab 懒加载（原 `use_effect` 里直接同步拉，改走后台）
    LiveTabsLoad,
    /// 热搜词拉取（启动一次）
    HotLoad,
    /// 搜索请求（原 `search_trigger.fire(..)`）。
    ///
    /// payload 是 effect 触发时的快照：旧实现里这些值由 `use_effect` 的 deps
    /// 快照进闭包，`update` 侧读 `self.*` 会读到"后续消息已改过"的新值，
    /// 因此按旧语义把快照随消息带过来（`String`/`u32`/enum 都是 `Send`）。
    SearchRun {
        kw: String,
        page: u32,
        kind: SearchKind,
        replace: bool,
    },
    /// 搜索完成（成功/失败/过期丢弃都发它）：清忙槽 + 重渲染
    SearchDone,
    /// "我的"页数据拉取（历史 / 收藏夹 / 稍后再看，原 `me_trigger.fire(..)`）
    MeLoad,
    /// 历史记录"加载更多"（游标追加，原 `me_trigger.fire(..)`）
    MeHistoryMoreLoad,
    /// 我的页**翻到上一页**（从页缓存取，不重新请求）
    MePagePrev,
    /// 我的页**翻到下一页**（拉新一页并替换当前列表）
    MePageNext,
    /// 收藏夹展开拉取（原 `me_trigger.fire(..)`）
    FavDetailLoad,
    /// "我的"页后台任务全部完成
    MeDone,
    /// CDN 测速（串行，原 `cdn_trigger.fire(..)`）
    CdnTest,
    /// CDN 测速完成
    CdnDone,
    /// 登录后拉一次 nav（原 `cx.use_resource(..)`）
    LoadAccount,
    /// 窗口尺寸变化（`cx.on_window_size` 事件）：resize 去抖计时的起点
    WindowResized,
    /// 去抖到点：提交 `pending_content_w` → `content_w_committed`
    CommitContentW,
    /// 周期 tick：消费开窗总线（`window_bus`）→ `cx.open_window(..)`。
    ///
    /// 新版 reactor 里 `open_window` 只在组件生命周期调用中可用，而开窗触发点
    /// 都是深层回调（卡片点击）→ 那些函数把请求投进 `window_bus`，根组件在
    /// tick 里取出并真正开窗。tick 同时兼作"后台线程写了共享槽，请重渲染"的
    /// 唤醒点：封面缓存完成回调（`img_cache::ensure_cached_with` 的 `on_done`）
    /// 在后台线程、且晚于 `spawn_background` 任务返回，只能靠 `COVER_READY`
    /// 标志 + 本 tick 轮询（等价旧 `cover_trigger.fire(|| Ok(()))`）。
    /// 收消息即触发一次 `view`（组件被标脏），因此无需额外状态变更。
    Tick,
}

/// 应用根组件：旧 `app(cx)` 根渲染函数的组件化。
///
/// 所有旧 `use_state(v)` 变成普通字段（view 里 `self.x.clone()` 取快照，
/// 写入改走 `RootMsg::Set*`）；所有旧 `use_ref(Arc::new(Mutex::new(v)))`
/// 原样变成 `Arc<Mutex<T>>` 字段（后台任务可直接写，写完整投 `Refresh`）。
pub struct Root {
    // ----- 旧 use_state（值字段）-----
    route: Route,
    /// 已应用的外观版本号（`crate::prefs::appearance::revision()`）。
    ///
    /// 只在 `RootMsg::AppearanceChanged` 时被写新值——reactor 靠"state 变了"
    /// 决定要不要重绘，所以必须有个真值在动。
    appearance_rev: u64,
    /// 导航栏（NavigationView）的 Pane 是否展开。
    ///
    /// `NavigationView.IsPaneOpen` 在 windows-reactor 里是**受控属性**
    /// （`controlled = "IsPaneOpenChanged"`）：宿主必须在每次渲染时声明它的值，
    /// 并用 `on_is_pane_open_changed` 把控件反馈的新值写回 state。官方范例见
    /// `crates/samples/reactor/gallery/src/shell.rs` 的
    /// `.is_pane_open(self.pane_open).on_is_pane_open_changed(..)`。
    /// 之前漏了这两行 → 点击汉堡按钮切换后 Pane 宽度已变、菜单项却停在紧凑
    /// 视觉（左侧一大片空白、只剩图标）。
    pane_open: bool,
    content_w_committed: Option<f64>,
    /// 内嵌 UP 空间视图的**内容宽共享槽**（`f64` 位模式；宿主每帧写）。
    ///
    /// 内嵌视图（"我的"页 → 历史/收藏/稍后，以及整个空间窗口）算卡片列数需要
    /// 窗口宽度，但它**不能自己订阅** `on_window_size` ——reactor 对同一窗口只
    /// 允许一个观察者，Root 已经订阅了，组件再订阅会
    /// `DuplicateWindowSizeObservation` **直接终止进程**（实测崩溃点）。
    ///
    /// 之前这条通路根本不存在：组件的 `window_size` 停在构造默认值 `(1120,720)`，
    /// 于是**列数与窗口宽度完全无关** —— 拉宽窗口卡片纹丝不动。用户两次反馈
    /// "卡片还是很大 / 改了跟没改一样"，我第一次改了公式没检查输入是否是死值。
    ///
    /// 存位模式而非整数：`f64` 往返无损，而"×1000 取整"会引入台阶导致列宽抖动。
    up_host_width: Arc<AtomicU64>,
    feed_pull_visible: bool,
    feed_scroll: f64,
    /// 首页下拉手势的当前拖动距离（DIP，0 = 没在下拉）。
    ///
    /// 由 `ui/page/home.rs` 的指针按下/移动回调写入，松手时判定是否越过阈值
    /// （见 `home::FEED_PULL_TRIGGER_PX`）。之所以必须放在这里而不是页面内部的
    /// `Rc<Cell>`：拖动期间每一帧都要让内容跟着下移，而"改一个 Rc"不会让组件
    /// 重跑 `view()`——reactor 里只有消息才会。
    feed_pull_distance: f64,
    /// 首页下拉手势的起点（窗口坐标 y，DIP；`None` = 没在下拉）。
    ///
    /// 必须由本结构持有，不能让 `home_ui` 内部新建：拖动期间每写回一次距离就会
    /// 重渲染一次，而重渲染会重建所有指针事件闭包——起点若跟着重建，第二个移动
    /// 事件读到的就是空的，手势在第一帧之后自己断掉（松手判不出距离，刷新不触发）。
    /// 与 `home_hover` 同理：跨渲染存活的手势状态归 app 侧。
    pull_start: Rc<Cell<Option<f64>>>,
    /// 首页 ScrollViewer 的**真实可见视口高**（`ScrollOffsets::viewport_height`，
    /// 每拍随 `RootMsg::FeedScroll` 送来）。
    ///
    /// 虚拟化必须用它，不能拿窗口客户区高 `inner_h` 顶替：客户区高含标题栏 /
    /// 导航栏 / 内边距，恒大于 ScrollViewer 的视口高 → 缓冲窗口被系统性放大
    /// （滚动时多挂 1~2 行卡），而且导航栏展开/收起改变了真实视口高时，页面
    /// 手里的值不会变。0 = 首帧还没收到观察结果，调用处回退 `inner_h`
    /// （见 `virtual_viewport_h`）。
    feed_viewport_h: f64,
    // ⚠️ `home_viewer` 已删（2026-10-24）：界面库移除 `observe_scroll_offsets`
    // 且无等价替代（本版 ScrollViewer 不支持 element_ref、无滚动事件），
    // 该 ref 已无绑定对象、无读取方（详见 `Root::view` 里那段记录）。
    search_keyword: String,
    search_input: String,
    search_page: u32,
    // ⚠️ `search_viewer` 同上已删。
    /// 搜索结果区最近一次滚动观察报来的**内容高 / 视口高**（DIP）。
    ///
    /// 触底判据本身在 `RootMsg::SearchScroll` 里即时算，不存这两格；这里存下来是
    /// 为了另一条通道：`search-autofill` effect 要判断"当前内容是否**还没填满一屏**"。
    /// 没填满就没有滚动范围（`extent <= viewport`）→ 不会产生任何滚动事件 → 触底
    /// 通道永远不会自己再触发，结果列表会停在首屏那一页上（用户看到的就是
    /// "搜索出来只有一屏，往下没东西也没得滚"）。视口/内容高变化本身就是 effect
    /// 的 dep，所以存下来即可，不需要额外通知。
    search_extent_h: f64,
    search_viewport_h: f64,
    search_kind: SearchKind,
    search_history_collapsed: bool,
    search_history_bump: u32,
    login_open: bool,
    logged_in: bool,
    live_hover: Option<u64>,
    live_cur: i32,
    live_scroll: f64,
    /// 直播列表 ScrollViewer 的真实可见视口高（语义同 [`Root::feed_viewport_h`]）。
    live_viewport_h: f64,
    // ⚠️ `live_viewer` 已删（2026-10-24），理由同 `home_viewer`。
    home_hover: Option<String>,
    search_hover: Option<usize>,
    me_view: MeView,
    fav_detail_req: u32,
    me_hover: Option<String>,
    /// "我的"页 hover 索引：`ui::page::me::me_ui` 的卡片高亮按位置索引判定
    /// （`hover == Some(i)`），与上面的 bvid 版 `me_hover` 并存——旧内嵌空间
    /// 视图用 bvid（稳定标识），me_ui 入口用索引。
    me_hover_idx: Option<usize>,
    me_history_more: u32,
    /// 我的页三个视频列表的**当前页码**（从 1 起）—— 分页浏览，翻页替换。
    ///
    /// 为什么要有页码：用户要的是"一次看一页 + 可以往回翻"，不是无限累加。
    /// 而且实测 reactor 的 `ItemsRepeater` 只 realize 首屏那批项（滚动不 realize
    /// 新项），所以"一页塞几百条让用户滚"本来就走不通 —— 一页必须一屏放得下。
    me_history_page: u32,
    me_fav_page: u32,
    me_toview_page: u32,
    /// 上一页缓存：翻回上一页时直接复用，不重新请求（游标分页无法倒着走，
    /// 见 `MeHistoryPrev` 的说明）。
    me_history_pages: std::collections::HashMap<u32, Vec<HistoryItemModel>>,
    cdn_test_request: u32,
    cdn_version: u32,
    prefer_qn: u64,
    audio_qn: u64,
    feed_mode_state: u8,

    // ----- 旧 use_ref（共享槽）-----
    feed: Arc<Mutex<Vec<FeedItem>>>,
    feed_error: Arc<Mutex<Option<String>>>,
    /// 给自己的消息通道。`update()` 里要主动发消息（`SetRegion` 复位后要重新
    /// 触发一次首屏加载）而那里拿不到 `cx.sender()`——`ComponentContext` 不提供
    /// `message()`/`sender()`，只有 `view()` 里的 `ViewContext` 才有。所以在
    /// `create()` 里取一次存下来。
    ///
    /// ⚠️ `LocalSender` **非 Send**（内部 `Rc`），所以这个字段只能待在 UI 线程的
    /// 组件里，**不要**把它 clone 进任何后台任务或 `Arc`。要跨线程发消息用
    /// `core::window_bus` 那套。
    self_tx: LocalSender<RootMsg>,
    /// 当前首页分区浏览的分区 id：`None` = 不看分区（推荐/热门流）；`Some(rid)`
    /// 是 B站**新版**分区号（1001~1024，见 [`api::zone::ZONES`]），走
    /// `/x/web-interface/ranking/v2`。
    ///
    /// 2026-10-07 从"旧投稿 tid"换成"新版 rid"：旧 rid 在 `ranking/v2` 上大多
    /// -404，且 `newlist?rid=` 已不能按分区取内容（见 [`api::zone`] 模块文档）。
    ///
    /// 放 `Arc<Mutex<>>` 是因为后台加载任务要读它、渲染路径要读它决定画哪颗
    /// chip 高亮 —— 与 `feed_cursor` 同一套共享槽模式。
    feed_region: Arc<Mutex<Option<u32>>>,
    /// 首页顶栏当前 tab（`HOME_TAB_RECOMMEND` / `_HOT` / `_ZONE`）。
    ///
    /// **独立于 `feed_region`**：那个是"选中哪个分区"，这个是"选中哪个 tab"。
    /// 两者要能独立表达"我在分区页但没选分区"（tab=分区 + region=None）。
    home_tab: u8,

    // ----- PGC 页（番剧 / 影视）-----
    //
    // 四个槽**都按 season_type 分开存**。这是必须的：用户可能"番剧 → 影视 →
    // 番剧"来回切，共用一份的话切到影视会把番剧的卡片留在屏幕上（反之亦然）。
    /// PGC 榜单卡片。
    season_cards: Arc<Mutex<std::collections::HashMap<i32, Vec<api::season_rank::PgcIndexCard>>>>,
    /// PGC 页码（按 season_type 分开）。**索引接口能翻页**，所以这是真实游标
    /// （与"榜单一次给全量"不同）。
    season_page: Arc<Mutex<std::collections::HashMap<i32, u32>>>,
    /// 还有下一页（`has_next`，按 season_type 分开）。false 时触底不再拉。
    season_has_more: Arc<Mutex<std::collections::HashMap<i32, bool>>>,
    /// 翻页加载中（按 season_type 分开）。与 `season_busy`（首屏）分开：
    /// 首屏转圈在内容区中央，翻页转圈在列表底部，两者不能共用一个位。
    season_more_busy: Arc<Mutex<std::collections::HashMap<i32, bool>>>,
    /// 追番时间表（与 `season_cards` 同样按 season_type 分开）。
    ///
    /// **它是独立的槽而不是塞进 `season_cards`**：时间表每天变、榜单几乎不变，
    /// 混在一份里的话每刷新一次就要重拉时间表（多一次网络 + 一堆封面解码）。
    season_days: Arc<Mutex<std::collections::HashMap<i32, Vec<api::season_timeline::TimelineDay>>>>,
    /// PGC 页错误文案。
    season_error: Arc<Mutex<std::collections::HashMap<i32, String>>>,
    /// PGC 页忙态。**首帧要为 false**：组件首帧跑在启动 effect 之前，那时请求
    /// 还没发出，判成"正在加载"才不会闪一下空态。
    season_busy: Arc<Mutex<std::collections::HashMap<i32, bool>>>,
    /// PGC 页"首屏请求是否已发起"——与 `feed_init` 同款，用来区分"组件首帧"
    /// 与"真加载完了但没内容"。
    season_init: Arc<Mutex<std::collections::HashMap<i32, bool>>>,
    // ⚠️ `season_viewer` 已删（2026-10-24），理由同 `home_viewer`：
    // `observe_scroll_offsets` 已被界面库移除且无替代。

    // ----- 分区 tab 里的 PGC 项（就地渲染，不切路由）-----
    //
    // 与上面的 `season_*` 分开是因为**生命周期不同**：
    // - `season_*` 属于独立页面 `Route::Season(..)`（顶栏的番剧/影视 tab），
    //   页面在时才有意义，槽按 `season_type` 分开存；
    // - `zone_pgc_*` 属于"分区 tab 里点了某个 PGC 项"这一种状态，同一时刻只有
    //   一个（`feed_region` 只有一个值），所以**不按 season_type 分槽**，被切走
    //   就整体替换。
    /// 分区 tab 里 PGC 项的卡片。
    zone_pgc_cards: Arc<Mutex<Vec<api::season_rank::PgcIndexCard>>>,
    /// 分区 tab 里 PGC 项的页码 + 还有下一页。
    zone_pgc_page: Arc<Mutex<(u32, bool)>>,
    /// 分区 tab 里 PGC 项的忙态。
    zone_pgc_busy: Arc<Mutex<bool>>,
    /// 分区 tab 里 PGC 项的"已拉过"标记。
    zone_pgc_init: Arc<Mutex<bool>>,
    // ⚠️ `zone_pgc_viewer` 已删（2026-10-24），理由同 `home_viewer`。
    feed_break: Arc<Mutex<Option<usize>>>,
    feed_cursor: Arc<Mutex<(u32, u32)>>,
    feed_refresh: Arc<Mutex<bool>>,
    feed_break_time: Arc<Mutex<Option<String>>>,
    feed_init: Arc<Mutex<bool>>,
    search_items: Arc<Mutex<Vec<CategorySearchItem>>>,
    search_total: Arc<Mutex<u64>>,
    search_error: Arc<Mutex<Option<String>>>,
    search_replace: Arc<Mutex<bool>>,
    search_hot: Arc<Mutex<Vec<(String, u64)>>>,
    live_rooms: Arc<Mutex<Vec<LiveRoomItem>>>,
    live_error: Arc<Mutex<Option<String>>>,
    live_init: Arc<Mutex<bool>>,
    live_tabs: Arc<Mutex<Vec<LiveAreaTab>>>,
    live_tabs_loaded: Arc<Mutex<bool>>,
    live_cur_ref: Arc<Mutex<i32>>,
    live_page: Arc<Mutex<u32>>,
    live_has_more: Arc<Mutex<bool>>,
    live_loading: Arc<Mutex<bool>>,
    live_handlers: Arc<Mutex<HashMap<u64, ui::page::live::LiveHandlers>>>,
    home_handlers: Arc<Mutex<HashMap<String, ui::card::CardHandlers>>>,
    me_folders: Arc<Mutex<Vec<FavFolderModel>>>,
    me_fav_videos: Arc<Mutex<Vec<FavVideoModel>>>,
    me_fav_cur: Arc<Mutex<(u64, String)>>,
    me_history: Arc<Mutex<Vec<HistoryItemModel>>>,
    /// 历史下一页游标（三元组，见 `api::fav::HistoryCursor` 的文档：只传 `max`
    /// 会让服务端每页都返回第一页 —— 这正是「加载更多」点了没反应的根因）。
    me_history_cursor: Arc<Mutex<Option<api::fav::HistoryCursor>>>,
    me_toview: Arc<Mutex<Vec<ToViewItemModel>>>,
    me_error: Arc<Mutex<Option<String>>>,
    me_cur_view: Arc<Mutex<MeView>>,
    me_refresh: Arc<Mutex<u32>>,
    me_handlers: Arc<Mutex<HashMap<String, ui::card::CardHandlers>>>,

    /// 窗口客户区尺寸（DIP）。旧 `cx.use_inner_size()` 已删除，改由
    /// `cx.on_window_size(..)` 事件写入本槽，view 每帧读快照。
    inner_size: Arc<Mutex<(f64, f64)>>,
    /// **上次会话**的客户区尺寸（`window.json`，启动读一次）：只用于
    /// `WindowVisuals::client_size` 声明。刻意**不随本次会话的 resize 更新**——
    /// 声明值一变，reactor 就会再下发一次 `ResizeClient`；而每帧声明同一个值
    /// 是安全的（库侧 `changes.client_size` 只在值变化时应用，见
    /// `visuals_from_saved` 注释）。
    window_client_size: (f64, f64),
    /// 已经写进 `window.json` 的尺寸（去重：resize 去抖提交会反复走到，
    /// 值没变就不再写盘）。
    last_saved_window_size: Option<(f64, f64)>,
    /// 窗口尺寸观察回调（`cx.on_window_size` 的声明值）：**必须在 `create`
    /// 里构造一次**，view 每帧 clone 同一份提交声明。
    ///
    /// 为什么不能每帧现场新建闭包：engine 判定"尺寸观察有没有变化"用的是
    /// `Callback::eq`（`Rc::ptr_eq` 或 identity 相等；`Callback::new` 出来的
    /// identity 是 None，见 element.rs 的 PartialEq / pump/turn.rs 的
    /// `window_size_matches`）。每帧新建 → 每帧都是新的 Rc → 永不相等 →
    /// 每次重渲染都要重新下发一次 `SetRoutedCallback`（替换事件回调表里的这一项）。
    /// 存字段后 clone 出来的是同一个 Rc，`Rc::ptr_eq` 命中，这一步被省掉。
    ///
    /// ⚠️ 省掉的**只是回调表替换这一次写入**，不是"跳过重渲染"：reactor 里
    /// **没有** `can_skip_update` / "未变化子树跳过 diff" 这类机制（全源码检索
    /// 零命中），任何一条消息都会让组件重跑 `view()` 并全量 reconcile。要真正
    /// 降低渲染成本只有两条路：① 少发消息（事件驱动 / 定时器降频）；
    /// ② 少放元素（虚拟化 / 长列表拆子组件）。
    ///
    /// **回调本身不发消息**：它只把新尺寸写进 `inner_size` 共享槽 + 置
    /// `resize_pending` 位。尺寸事件是**每帧**级（拖拽窗口时持续到达），而
    /// 事件回调拿不到 `ComponentContext`、无法自己重启去抖定时器——旧实现
    /// 只能在这里 `send(RootMsg::WindowResized)`，于是**每帧一条消息 → 每帧
    /// 一次整树 `view()` 重建 + 全量 reconcile**，250ms 去抖只稳住了
    /// `content_w`（尺寸参数不变），没稳住消息本身。
    ///
    /// 改成由去抖定时器自己续拍（见 `arm_resize_debounce`）：事件只置位，
    /// 第一次置位时起链；链到期时若 `resize_pending` 已被清空（说明这 250ms 内
    /// 没有新尺寸事件）就直接**不投递消息**（`set_timeout_checked` 返回
    /// `None` = 组件不标脏、不重渲染），否则投递 `CommitContentW` 并续拍。
    /// 于是拖拽期间每帧只有一次 `Cell::set`，整树重建 0 次；松手后 250ms 提交
    /// 一次。UI 输出不变（尺寸本来就只在停顿后才生效）。
    window_size_cb: Callback<WindowSize>,
    /// 尺寸事件已发生但尚未提交（事件侧置位、去抖到期清位）。用 `Cell<bool>`
    /// 而非 `AtomicBool`：读写都在 UI 线程（事件回调与 timer 回调同线程）。
    resize_pending: Rc<Cell<bool>>,
    /// 去抖链是否在跑（事件侧用来判断"要不要起链"，`decide` 里清链）。
    /// 与 `resize_pending` 分开：前者是"有新事件"，后者是"链还活着"。
    resize_chained: Rc<Cell<bool>>,

    // ----- 后台任务"忙"槽（旧 `MutationState::Loading` 的等价物）-----
    // 旧 `cx.use_mutation::<()>()` 的 `MutationState` 已删除：忙标记改由共享槽
    // 承载（后台线程在任务结束时清），`trigger` 由 `RootMsg::XxxDone` 取代。
    /// 首页拉取进行中
    feed_busy: Arc<Mutex<bool>>,
    /// 搜索请求进行中
    search_busy: Arc<Mutex<bool>>,
    /// 直播列表拉取进行中
    live_busy: Arc<Mutex<bool>>,
    /// "我的"页数据拉取进行中
    me_busy: Arc<Mutex<bool>>,
    /// CDN 测速进行中
    cdn_busy: Arc<Mutex<bool>>,

    /// "我的"页用户信息（原 `cx.use_resource(..)` 的返回值；`LoadAccount` 后台
    /// 拉 nav 后经 `SetMeAcct` 回填）。`None` = 未登录或尚未拉回。
    me_acct: Option<LoginUser>,

    // ----- 定时器（`ComponentTimer` 必须存字段：Drop 即 cancel）-----
    /// resize 去抖定时器：每次尺寸变化重启，停顿 250ms 后提交 content_w。
    /// 旧 `DispatcherTimer::new_one_shot` 的等价物（`ComponentContext::set_timeout`）。
    resize_timer: Option<ComponentTimer>,
    /// 去抖期间待提交的 content_w（最后一次尺寸对应的值）
    pending_content_w: Option<f64>,
    /// 根组件 tick 自唤醒链的定时器（消费开窗总线 + 兜底重渲染）。
    tick_timer: Option<ComponentTimer>,
    /// 换页淡入的第二拍定时器（`Root::begin_page_fade` 注册，到点投递
    /// `RootMsg::PageFadeIn`）。必须存字段：`ComponentTimer` 是 `#[must_use]`
    /// 且 **Drop 即取消投递**，就地丢弃会让这一拍永远不到、内容区停在全透明。
    page_fade_timer: Option<ComponentTimer>,
    /// 内容区透明度（0..=1）：换页那一拍置 0，下一拍抬回 1 —— 新页内容外层
    /// `Border` 的 `opacity` 由它驱动，配合同元素上的 `opacity_transition`
    /// 得到 WinUI `UIElement.OpacityTransition` 的隐式补间。
    ///
    /// 为什么不做成"每次渲染都从 0 开始"：同 key 的页面在同一 tag 内重渲染
    /// （首页滚动分页、hover、每秒 FPS 等）**不该**重放淡入，只有 `page_tag`
    /// 真的换了一支才复位（见 `Root::begin_page_fade`）。
    page_fade: f64,
}

/// 独立 FPS 覆盖层组件：内部持有 fps 状态 + 1s 计时器。
///
/// ⚠️ 已移除（2026-08）：任何 set_state 都触发全局 request_render →
/// `render_once_inner` 每次重新调用根渲染回调 app()（engine.rs），子组件
/// 隔离只保证「UI 更新收敛在子树」，拦不住「app() 函数体每秒重跑 + 全树
/// reconcile」。fps 的每秒 set_fps 成为搜索页持续重渲染的唯一来源，干扰
/// 微信输入法 TSF 组合。移除以做排除实验；如需 fps 显示，须走不触发
/// request_render 的通道（直接更新控件 Text，不经 reactor state）。
impl Component for Root {
    type Input = ();
    type Message = RootMsg;

    fn create(_input: &(), cx: &ComponentContext<Self>) -> Self {
        // 外观变更广播：设置页改完，靠这条消息把主窗口叫醒重绘。
        //
        // 存活判据用 `is_alive()`，**不能**用 `send()` 的返回值：后者返回
        // `false` 还有第三种原因——"队列瞬时占满"（容量 4096）。那时主窗口
        // 明明活着，据此把订阅判死会让它**此后再也不响应外观变更**。
        // 详见 `prefs::appearance::subscribe_checked` 的注释。
        let appearance_tx = cx.sender();
        subscribe_checked(move || {
            // ⚠️ 迁移：新版 `LocalSender` 没有 `is_alive()`（旧实现靠它区分
            // "窗口已关"与"队列瞬时占满"两种 `send` 失败）。无该 API 后退化为
            // 按发送结果判定：失败即认为订阅方已消失，让订阅器自行摘除。
            appearance_tx.send(RootMsg::AppearanceChanged)
        });
        // 窗口尺寸观察回调：构造一次（捕获尺寸共享槽 + 消息发送器），
        // 见 `Root::window_size_cb` 字段说明——每帧新建闭包会让 engine 判定
        // "尺寸观察未变化"永久落空，整树 reconcile 白跑。
        let window_client_size = load_window_state().unwrap_or((1280.0, 800.0));
        let inner_size = Arc::new(Mutex::new(window_client_size));
        let sender = cx.sender();
        let (resize_pending, resize_chained) =
            (Rc::new(Cell::new(false)), Rc::new(Cell::new(false)));
        let window_size_cb = {
            let size = inner_size.clone();
            let pending = resize_pending.clone();
            let chained = resize_chained.clone();
            // **不发消息**（理由见 `window_size_cb` 字段注释）：事件回调拿不到
            // `ComponentContext`，无法重启去抖定时器；发消息就得每帧付一次整树
            // 重建。这里只置位并"起链一次"（`chained` 保证链不在时起链，
            // 已在链上则什么都不做——链自己会续拍）。
            Callback::<WindowSize>::new(move |ev: WindowSize| {
                *size.lock().unwrap() = (ev.width, ev.height);
                pending.set(true);
                if !chained.replace(true) {
                    // 链不在 → 发一条把它拉起来。这条消息本身会标脏一次，
                    // 但只在**每次拖拽开始时**发一条（不是每帧）。
                let _ = sender.send(RootMsg::WindowResized);
                }
            })
        };
        let mut this = Self {
            route: Route::Home,
            appearance_rev: revision(),
            pane_open: true,
            content_w_committed: None,
            up_host_width: Arc::new(AtomicU64::new(0.0f64.to_bits())),
            feed_pull_visible: false,
            feed_pull_distance: 0.0,
            pull_start: Rc::new(Cell::new(None)),
            feed_scroll: 0.0,
            feed_viewport_h: 0.0,
            search_keyword: String::new(),
            search_input: String::new(),
            search_page: 1,
            search_extent_h: 0.0,
            search_viewport_h: 0.0,
            search_kind: SearchKind::Video,
            search_history_collapsed: false,
            search_history_bump: 0,
            login_open: false,
            logged_in: is_logged_in(),
            live_hover: None,
            live_cur: 0,
            live_scroll: 0.0,
            live_viewport_h: 0.0,
            zone_pgc_cards: Arc::new(Mutex::new(Vec::new())),
            zone_pgc_page: Arc::new(Mutex::new((1, true))),
            zone_pgc_busy: Arc::new(Mutex::new(false)),
            zone_pgc_init: Arc::new(Mutex::new(false)),
            home_hover: None,
            search_hover: None,
            me_view: MeView::Overview,
            fav_detail_req: 0,
            me_hover: None,
            me_hover_idx: None,
            me_history_more: 0,
            me_history_page: 1,
            me_fav_page: 1,
            me_toview_page: 1,
            me_history_pages: std::collections::HashMap::new(),
            cdn_test_request: 0,
            cdn_version: 0,
            prefer_qn: playback::load(),
            audio_qn: audio::load(),
            feed_mode_state: mode_u8(),
            feed: Arc::new(Mutex::new(Vec::new())),
            feed_error: Arc::new(Mutex::new(None)),
            self_tx: cx.sender(),
            feed_region: Arc::new(Mutex::new(None)),
            home_tab: HOME_TAB_RECOMMEND,
            season_cards: Arc::new(Mutex::new(std::collections::HashMap::new())),
            season_page: Arc::new(Mutex::new(std::collections::HashMap::new())),
            season_has_more: Arc::new(Mutex::new(std::collections::HashMap::new())),
            season_more_busy: Arc::new(Mutex::new(std::collections::HashMap::new())),
            season_days: Arc::new(Mutex::new(std::collections::HashMap::new())),
            season_error: Arc::new(Mutex::new(std::collections::HashMap::new())),
            season_busy: Arc::new(Mutex::new(std::collections::HashMap::new())),
            season_init: Arc::new(Mutex::new(std::collections::HashMap::new())),
            feed_break: Arc::new(Mutex::new(None)),
            feed_cursor: Arc::new(Mutex::new((1u32, 1u32))),
            feed_refresh: Arc::new(Mutex::new(false)),
            feed_break_time: Arc::new(Mutex::new(None)),
            feed_init: Arc::new(Mutex::new(false)),
            search_items: Arc::new(Mutex::new(Vec::new())),
            search_total: Arc::new(Mutex::new(0)),
            search_error: Arc::new(Mutex::new(None)),
            search_replace: Arc::new(Mutex::new(false)),
            search_hot: Arc::new(Mutex::new(Vec::new())),
            live_rooms: Arc::new(Mutex::new(Vec::new())),
            live_error: Arc::new(Mutex::new(None)),
            live_init: Arc::new(Mutex::new(false)),
            live_tabs: Arc::new(Mutex::new(Vec::new())),
            live_tabs_loaded: Arc::new(Mutex::new(false)),
            live_cur_ref: Arc::new(Mutex::new(0)),
            live_page: Arc::new(Mutex::new(1)),
            live_has_more: Arc::new(Mutex::new(true)),
            live_loading: Arc::new(Mutex::new(false)),
            live_handlers: Arc::new(Mutex::new(HashMap::new())),
            home_handlers: Arc::new(Mutex::new(HashMap::new())),
            me_folders: Arc::new(Mutex::new(Vec::new())),
            me_fav_videos: Arc::new(Mutex::new(Vec::new())),
            me_fav_cur: Arc::new(Mutex::new((0u64, String::new()))),
            me_history: Arc::new(Mutex::new(Vec::new())),
            me_history_cursor: Arc::new(Mutex::new(None)),
            me_toview: Arc::new(Mutex::new(Vec::new())),
            me_error: Arc::new(Mutex::new(None)),
            me_cur_view: Arc::new(Mutex::new(MeView::Overview)),
            me_refresh: Arc::new(Mutex::new(0)),
            me_handlers: Arc::new(Mutex::new(HashMap::new())),
            inner_size,
            window_client_size,
            last_saved_window_size: None,
            window_size_cb,
            resize_pending,
            resize_chained,
            feed_busy: Arc::new(Mutex::new(false)),
            search_busy: Arc::new(Mutex::new(false)),
            live_busy: Arc::new(Mutex::new(false)),
            me_busy: Arc::new(Mutex::new(false)),
            cdn_busy: Arc::new(Mutex::new(false)),
            me_acct: None,
            resize_timer: None,
            pending_content_w: None,
            tick_timer: None,
            page_fade_timer: None,
            // 首屏不播淡入：启动时页面上还什么都没有，淡入只会让窗口"黑一下"。
            page_fade: 1.0,
        };
        // 事件驱动唤醒：接上 tick 链的两条触发源（见 `COVER_POLL_MS` 说明）。
        // `LocalSender` 非 Send（内部 `Rc`），只能在 UI 线程的 thread_local 里注册。
        {
            let sender = cx.sender();
            window_bus::set_waker({
                let sender = sender.clone();
                move || {
                    let _ = sender.send(RootMsg::Tick);
                }
            });
            image_cache::set_waker(move || {
                let _ = sender.send(RootMsg::Tick);
            });
        }
        // 首拍：启动时首页/直播的封面正在下载，需要一次轮询把本地 file:// URI
        // 切上（之后按需续拍，下载完即停）。
        this.arm_tick(cx);
        this
    }

    fn update(&mut self, msg: RootMsg, cx: &ComponentContext<Self>) {
        match msg {
            // 共享槽由后台任务直接写入，这里只需让 reactor 重新 view 一次
            RootMsg::Refresh => {}
            // 切分区：改数据源 + 清列表/游标/错误 + 重新首屏加载。
            //
            // 清 `feed_cursor` 是关键：它是推荐流专用的 `(fresh_idx, fetch_row)`，
            // 而分区流用 `pn` 页码，两者语义不同。不清的话切回推荐流会接着上次的
            // 游标往后翻，而服务端早已换成另一个数据源 —— 表现是"切几次分区之后
            // 推荐流刷不出新内容"。
            RootMsg::SetRegion(rid) => {
                let cell = self.feed_region.clone();
                if *cell.lock().unwrap() == rid {
                    return; // 重复点同一个：不重置列表、不重拉
                }
                *cell.lock().unwrap() = rid;
                // 从左侧分区栏点了某个分区 → 顶栏高亮要跟着跳到「分区」。
                // 不设的话会出现"分区内容在显示，但顶栏还亮着『热门』"。
                self.home_tab = HOME_TAB_ZONE;
                self.reset_feed_state();
                // ⚠️ **不再有"PGC 项切独立页面"这条分支**。
                //
                // 2026-10-07 之前，PGC 那 6 项（番剧/国创/记录/电影/剧集/综艺）
                // 会切到 `Route::Season(..)`，于是左侧栏整个消失——"有的点完
                // 侧栏还在、有的点完没了"（用户实测反馈）。现在 21 项**全部就地
                // 渲染**：普通分区走 `spawn_feed` 的瀑布流，PGC 项走
                // `spawn_zone_pgc` 的竖版卡网格，两者共用右侧那同一个内容区，
                // 左侧栏永远在。
                //
                // 数据源分叉在 `spawn_feed` 里按 `zone_pgc_type(feed_region)` 判
                // （那是"当前在看哪个榜"的唯一真源，渲染与拉取都读它）。
                if let Some(st) = ui::page::home::zone_pgc_type(rid) {
                    let _ = self.self_tx.send(RootMsg::ZonePgcFire(st));
                } else {
                    let _ = self.self_tx.send(RootMsg::FeedFire);
                }
            }
            RootMsg::ZonePgcFire(st) => self.spawn_zone_pgc(cx, st),
            RootMsg::ZonePgcDone => {
                *self.zone_pgc_busy.lock().unwrap() = false;
            }
            RootMsg::ZonePgcScroll(offsets) => {
                // 触底翻页。守卫在 `spawn_zone_pgc_more` 里（`has_more` + 防连发）。
                //
                // ⚠️ 判据用 `zone_pgc_type(feed_region)`：只有当前真的在看某个
                // PGC 项时才续拉。页面已经切走（或者选中的是普通分区）时，残留的
                // 滚动事件不该触发请求。
                if let Some(st) = ui::page::home::zone_pgc_type(*self.feed_region.lock().unwrap())
                    && offsets.extent_height > 0.0
                    && offsets.viewport_height > 0.0
                    && offsets.vertical + offsets.viewport_height + FEED_PREFETCH_MARGIN
                        >= offsets.extent_height
                {
                    self.spawn_zone_pgc_more(cx, st);
                }
            }
            RootMsg::SetHomeTab(tab) => {
                if self.home_tab == tab {
                    return;
                }
                // 切 tab 前先把 `feed_region` 对齐，否则两个 tab 会同时命中同一份
                // 数据源：`分区` 要 `Some(rid)`，`推荐`/`热门` 要 `None`
                //（`feed_region = Some(..)` 时 `spawn_feed` 走的是分区榜分支，
                // 点「热门」会拉回分区榜 —— 表现为"点了热门没换内容"）。
                //
                // ⚠️ 取旧值和写新值是**两次独立加锁**：写成
                // `*cell.lock() = Some(cell.lock()...)` 会在同一线程里二次加锁
                // 同一个 Mutex → 直接死锁（std 的 Mutex 不可重入）。
                let prev_region = *self.feed_region.lock().unwrap();
                *self.feed_region.lock().unwrap() = if tab == HOME_TAB_ZONE {
                    Some(prev_region.unwrap_or_else(default_zone_rid))
                } else {
                    None
                };
                self.home_tab = tab;
                // 三个 tab 三个数据源，必须整体复位后重拉：留着旧的 `feed` 会让
                // 用户在加载态里先看到**上一个 tab 的内容**（最糟的错位）。
                self.reset_feed_state();
                let _ = self.self_tx.send(RootMsg::FeedFire);
            }
            // 只更新版本号：值变了 reactor 才会重绘，`view()` 自己重新读外观。
            RootMsg::AppearanceChanged => {
                self.appearance_rev = revision();
            }
            RootMsg::SetRoute(v) => {
                self.begin_page_fade(cx, &v);
                // 进 PGC 页 → 按 season_type 拉一次榜单。
                //
                // ⚠️ 必须在 `self.route = v` **之前**读 `v`：那条赋值会把 `v`
                // move 掉，后面再 `if let ... = v` 就是 use-after-move。
                let season = match &v {
                    Route::Season(st) => Some(*st),
                    _ => None,
                };
                self.route = v;
                if let Some(st) = season
                    && !self
                        .season_init
                        .lock()
                        .unwrap()
                        .get(&st)
                        .copied()
                        .unwrap_or(false)
                {
                    // 只在**没拉过时**拉：同一页反复切不该每次发请求，而切走再
                    // 回来该有内容（`season_init` 记着"已拉过"）。
                    let _ = self.self_tx.send(RootMsg::SeasonFire(st));
                }
            }
            RootMsg::SeasonFire(st) => self.spawn_season(cx, st),
            RootMsg::SeasonScroll(offsets) => {
                // 只在 PGC 页处理：滚动事件每帧都来，页面切走之后不该再触发翻页。
                let Route::Season(st) = self.route else {
                    return;
                };
                // 还有下一页吗？没有就什么都不做（这是"触底不再无限重拉"的守卫）。
                if !self
                    .season_has_more
                    .lock()
                    .unwrap()
                    .get(&st)
                    .copied()
                    .unwrap_or(false)
                {
                    return;
                }
                // 触底判据与首页 `FeedScroll` 同款：距底部不足一屏时预取下一页。
                let reached_bottom = offsets.extent_height > 0.0
                    && offsets.viewport_height > 0.0
                    && offsets.vertical + offsets.viewport_height + FEED_PREFETCH_MARGIN
                        >= offsets.extent_height;
                if reached_bottom {
                    self.spawn_season_more(cx, st);
                }
            }
            RootMsg::SeasonDone(st) => {
                // 忙态由 `spawn_season` 的任务体清（幂等地再清一遍）：那里清的是
                // **按 season_type 那一格**，不能在这里整表清——切到另一页时
                // 它的请求还在飞。
                self.season_busy.lock().unwrap().insert(st, false);
            }
            // 换页淡入的第二拍（见 `Root::begin_page_fade`）：把内容区透明度抬回 1，
            // 由元素上已挂着的 `opacity_transition`（时长 = 当前动画档位，
            // `kit::motion(MotionRole::Page)`）补间出淡入。
            RootMsg::PageFadeIn => {
                self.page_fade = 1.0;
                // one-shot 定时器在 fire 时已经 `Stop()` 并取走消息（reactor
                // `ComponentTimer::start` 的 Tick 回调），此刻 drop 不会撤掉这条
                // 正在处理的消息；留着反而会一直捧着一个已失效的 timer。
                self.page_fade_timer = None;
            }
            RootMsg::SetPaneOpen(v) => {
                // 记录到诊断日志：导航栏展开/折叠异常（"展开后大片空白"）这类
                // 问题，事后能从 %TEMP%\bili-rs-diag.log 看到是否收到控件反馈。
                diag(format!("[nav] pane_open -> {v}"));
                self.pane_open = v;
            }
            RootMsg::SetFeedPullVisible(v) => self.feed_pull_visible = v,
            RootMsg::SetFeedScroll(v) => {
                // 同 hover：值没变就不必重建（滚动位置在很多路径上会被重复写入，
                // 例如离开/回到首页时的复位）。
                if self.feed_scroll != v {
                    self.feed_scroll = v;
                }
            }
            RootMsg::SetFeedPullDistance(d) => {
                // 下拉手势拖动期间每帧写回，列表要跟着手指下移，所以**不能**节流
                // 到几十毫秒——那会让位移一顿一顿、丢掉跟手性。但可以做**值去重**：
                // 指针事件里有相当一部分是同像素的重复上报（尤其高 DPI 鼠标 +
                // 亚像素抖动），钳到 0.5 DIP 以内视为没动，省掉一次整树重建而不
                // 影响观感（0.5 DIP 在 100% 缩放下是半个像素以下）。
                let d = d.max(0.0);
                if (self.feed_pull_distance - d).abs() >= 0.5 || (d == 0.0 && self.feed_pull_distance != 0.0)
                {
                    self.feed_pull_distance = d;
                }
            }
            RootMsg::FeedScroll(offsets) => {
                // 虚拟窗口跟随真实滚动位置（只挂载可见窗口内的卡片）。
                self.feed_scroll = offsets.vertical;
                // 真实视口高（ScrollViewer 每拍都送）：页面虚拟化的正解，见
                // `Root::feed_viewport_h` 字段说明。0/异常值不写，保留上一次的
                // 有效值（首帧尚未测量时由 `virtual_viewport_h` 回退 inner_h）。
                if offsets.viewport_height > 0.0 {
                    self.feed_viewport_h = offsets.viewport_height;
                }
                if self.route != Route::Home {
                    return;
                }
                // 触底分页：滚动到距内容底部不足一屏时预取下一页。守卫用
                // `feed_busy`（后台拉取进行中直接忽略——ViewChanged 在滚动中
                // 每帧触发，不设守卫会连发请求）；列表已达保留上限时不再拉
                // （与 `spawn_feed` 里的 FEED_PAGE_CAP 判定一致）。
                let reached_bottom = offsets.extent_height > 0.0
                    && offsets.viewport_height > 0.0
                    && offsets.vertical + offsets.viewport_height + FEED_PREFETCH_MARGIN
                        >= offsets.extent_height;
                if reached_bottom
                    && !*self.feed_busy.lock().unwrap()
                    && self.feed.lock().unwrap().len() < FEED_PAGE_CAP
                {
                    *self.feed_busy.lock().unwrap() = true;
                    self.spawn_feed(cx);
                }
            }
            RootMsg::SetSearchKeyword(v) => self.search_keyword = v,
            // 回到搜索首页（导航「搜索」入口 / 结果页的返回按钮）：把驱动搜索的
            // 状态整体复位成"空关键词"，`search-run` effect 见到空关键词会直接
            // return（不发请求），搜索首页只渲染热搜榜 + 最近搜索。
            // 关键词必须真的清掉：它同时是 `search-run` 的 dep——留着旧词会让
            // 搜索首页的分类 tab 一点就跳回**旧关键词**的结果页，且重新搜同一个词
            // 时 dep 没变化、effect 不重跑（结果页停在上一轮的列表上）。
            RootMsg::SearchHome => {
                self.search_keyword.clear();
                self.search_page = 1;
                // 清掉上一轮的失败文案：否则下次进结果页会先看到旧错误块
                self.search_error.lock().unwrap().take();
                let next = Route::Search(String::new());
                // 从别的导航项切进「搜索」也走一次换页淡入（tag 相同时本调用直接
                // 返回，所以"结果页 → 搜索首页"这类同页重渲染不重放动画）。
                self.begin_page_fade(cx, &next);
                self.route = next;
            }
            RootMsg::SetSearchInput(v) => self.search_input = v,
            RootMsg::SetSearchPage(v) => self.search_page = v,
            RootMsg::SearchScroll(offsets) => {
                // 内容高 / 视口高先落库（在路由判断**之前**，语义同 `LiveScroll`
                // 的 `live_viewport_h`）：`search-autofill` effect 以它们为 dep，
                // 判断"内容还没填满一屏"。滚走路由后滚动观察仍会送来最后一拍的值。
                self.search_extent_h = offsets.extent_height;
                self.search_viewport_h = offsets.viewport_height;
                if !matches!(self.route, Route::Search(_)) {
                    return;
                }
                // 触底自动翻下一页（与底部"加载更多"按钮同一通道：append 模式，
                // `search_replace = false` → 效果是追加而非整页替换）。
                //
                // 判据用数据侧信号（页数 + 已加载条数）而不是仅 `page < total_pages`：
                // B 站搜索的 total 常虚高、深翻页会返回空页，只看页数会陷入
                // "加载更多 → 0 条 → 还显示加载更多"的死循环。
                let total_pages = (*self.search_total.lock().unwrap()).max(1).div_ceil(20) as u32;
                let loaded = self.search_items.lock().unwrap().len();
                let has_more = self.search_page < total_pages && loaded < SEARCH_MAX_ITEMS;
                let reached_bottom = offsets.extent_height > 0.0
                    && offsets.viewport_height > 0.0
                    && offsets.vertical + offsets.viewport_height + SEARCH_PREFETCH_MARGIN
                        >= offsets.extent_height;
                if reached_bottom && has_more && !*self.search_busy.lock().unwrap() {
                    // **本周期就占坑**：忙位原先要等下一个消息 `SearchRun` 才置位，
                    // 而惯性滚动会在同一帧内连着发多次 ViewChanged → page 会 +2、
                    // 而 `search-run` effect 的 deps 只 coalesce 出一次请求 →
                    // 整整一页被静默跳过。这里先置忙再翻页，多余的回调自然被挡掉。
                    *self.search_busy.lock().unwrap() = true;
                    *self.search_replace.lock().unwrap() = false;
                    self.search_page += 1;
                }
            }
            RootMsg::SetSearchKind(v) => self.search_kind = v,
            RootMsg::SetSearchHistoryCollapsed(v) => self.search_history_collapsed = v,
            RootMsg::SetSearchHistoryBump(v) => self.search_history_bump = v,
            RootMsg::SetLoginOpen(v) => self.login_open = v,
            RootMsg::SetLoggedIn(v) => {
                self.logged_in = v;
                // 退出登录：nav 结果作废（旧 use_resource 在 logged_in=false 时
                // 会以 Ok(None) 重新求值 → acct 变 None）
                if !v {
                    self.me_acct = None;
                }
            }
            RootMsg::SetLiveHover(v) => self.live_hover = v,
            RootMsg::SetLiveCur(v) => self.live_cur = v,
            RootMsg::LiveScroll(offsets) => {
                self.live_scroll = offsets.vertical;
                // 真实视口高（语义同首页那条，见 `Root::feed_viewport_h`）：写在
                // 路由判断之前，切走再切回来时拿到的是最新值。
                if offsets.viewport_height > 0.0 {
                    self.live_viewport_h = offsets.viewport_height;
                }
                if self.route != Route::Live {
                    return;
                }
                // 推荐 tab（cur == 0）一次拉多页、没有分页游标；只有分区 tab
                // 才有"下一页"（每页 20 条）。
                if *self.live_cur_ref.lock().unwrap() <= 0 {
                    return;
                }
                let reached_bottom = offsets.extent_height > 0.0
                    && offsets.viewport_height > 0.0
                    && offsets.vertical + offsets.viewport_height + LIVE_PREFETCH_MARGIN
                        >= offsets.extent_height;
                if reached_bottom
                    && !*self.live_loading.lock().unwrap()
                    && *self.live_has_more.lock().unwrap()
                    // 已到保留上限：不再翻页（见 `LIVE_ROOM_CAP`）
                    && self.live_rooms.lock().unwrap().len() < LIVE_ROOM_CAP
                {
                    // 页码 +1 后走与 LiveFire 相同的拉取通道（追加去重）
                    *self.live_page.lock().unwrap() += 1;
                    *self.live_loading.lock().unwrap() = true;
                    *self.live_busy.lock().unwrap() = true;
                    self.spawn_live(cx);
                }
            }
            RootMsg::SetHomeHover(v) => {
                // ⚠️ **去重**（2026-10-24 性能专项）：reactor 的模型是"收到消息就
                // 重跑整个 view() 并全量 reconcile"，而 hover 是全站最高频的交互
                // 事件之一——指针在一张卡上抖动、进出相邻卡片的边界、以及
                // `on_pointer_exited` 在"本来就没有 hover"时也会发一条 `None`，
                // 这些**值没变**的消息此前每条都白触发一次整树重建。
                //
                // 只在值真的变化时才写：连续 enter 同一张卡（`Some(bvid)` →
                // `Some(同一 bvid)`）与"没有 hover 时又收到 exit"（`None` → `None`）
                // 都直接吞掉。语义完全不变——UI 只读这个值，值没变就没有可画的变化。
                if self.home_hover != v {
                    self.home_hover = v;
                }
            }
            RootMsg::SetSearchHover(v) => {
                // 同 `SetHomeHover`：索引没变就不必重建。
                if self.search_hover != v {
                    self.search_hover = v;
                }
            }
            RootMsg::SetMeView(v) => self.me_view = v,
            RootMsg::SetFavDetailReq(v) => self.fav_detail_req = v,
            RootMsg::SetMeHover(v) => {
                // 同 `SetHomeHover`（"我的"页按 bvid 做 hover 键）。
                if self.me_hover != v {
                    self.me_hover = v;
                }
            }
            RootMsg::SetMeHoverIdx(v) => {
                // 同 `SetHomeHover`（"我的"页历史/收藏的索引 hover 键）。
                if self.me_hover_idx != v {
                    self.me_hover_idx = v;
                }
            }
            RootMsg::SetMeHistoryMore(v) => self.me_history_more = v,
            RootMsg::SetCdnTestRequest(v) => self.cdn_test_request = v,
            RootMsg::SetCdnVersion(v) => self.cdn_version = v,
            RootMsg::SetPreferQn(v) => self.prefer_qn = v,
            RootMsg::SetAudioQn(v) => self.audio_qn = v,
            RootMsg::SetFeedModeState(v) => self.feed_mode_state = v,
            RootMsg::SetMeAcct(v) => self.me_acct = v,

            // ===== 后台任务：启动（旧 `trigger.fire(..)` 的"执行"半边）=====
            // 忙槽在启动处置位、在对应的 Done 消息里清位：旧 `MutationState`
            // 由 fire 置 Loading、由任务结束置 Success/Error，语义一致。
            RootMsg::FeedFire => {
                // 加载中防连发：与 LiveFire 同款守卫，权威判定放在 `update`。
                // 不能只靠渲染期读快照（`let loading = *feed_busy.lock()..`）：
                // 快照与消息入队之间没有原子性，同一批事件里连发两条 FeedFire
                // 会并发跑两个 `spawn_feed`（一 refresh 一非 refresh），二者同时
                // 写 feed / cursor / refresh_flag / feed_break，列表与游标直接乱掉。
                if *self.feed_busy.lock().unwrap() {
                    return;
                }
                *self.feed_busy.lock().unwrap() = true;
                self.spawn_feed(cx);
            }
            RootMsg::LiveFire => {
                // 加载中防连发（旧 fire_live 外层闭包的守卫）
                if *self.live_loading.lock().unwrap() {
                    return;
                }
                *self.live_loading.lock().unwrap() = true;
                *self.live_busy.lock().unwrap() = true;
                self.spawn_live(cx);
            }
            RootMsg::SearchRun {
                kw,
                page,
                kind,
                replace,
            } => {
                *self.search_busy.lock().unwrap() = true;
                self.spawn_search(cx, kw, page, kind, replace);
            }
            RootMsg::MeLoad => {
                // 未在"我的"路由时不拉（旧 effect 的 on_me 守卫）
                if self.route != Route::Me {
                    return;
                }
                *self.me_busy.lock().unwrap() = true;
                // 进入"我的"页默认落在历史视图（旧 effect 里的
                // `*cur_view.lock() = MeView::History`；me_cur_view 是 fire
                // 通道读的共享槽）
                *self.me_cur_view.lock().unwrap() = MeView::History;
                self.spawn_me_load(cx);
            }
            RootMsg::MeHistoryMoreLoad => {
                *self.me_busy.lock().unwrap() = true;
                self.spawn_me_history_more(cx);
            }
            RootMsg::MePagePrev => {
                // 上一页：游标分页**无法倒着走**（服务端只给 next 游标），所以
                // 往回翻必须靠页缓存。第 1 页时什么也不做（按钮本身已禁用）。
                if self.me_history_page <= 1 {
                    return;
                }
                self.me_history_page -= 1;
                let page = self.me_history_page;
                match self.me_history_pages.get(&page).cloned() {
                    Some(cached) => {
                        *self.me_history.lock().unwrap() = cached;
                        diag(&format!("[me-history] 回翻到第 {page} 页（缓存命中）"));
                    }
                    None => {
                        // 缓存缺失（内存页表被换出/该页当初是从别的入口来的）：
                        // 拿到什么就先显示什么，并提示需要重新拉。
                        diag(&format!(
                            "[me-history] 回翻到第 {page} 页，但缓存缺失 → 重新拉取"
                        ));
                        *self.me_busy.lock().unwrap() = true;
                        self.spawn_me_history_more(cx);
                    }
                }
            }
            RootMsg::MePageNext => {
                // 下一页：拉新一页并**替换**当前列表（分页浏览，不累加）。
                if !self.me_history_cursor.lock().unwrap().is_some() {
                    return;
                }
                // 先把当前页存进缓存，回翻时用。
                let cur = self.me_history_page;
                let snapshot = self.me_history.lock().unwrap().clone();
                self.me_history_pages.insert(cur, snapshot);
                self.me_history_page = cur + 1;
                *self.me_busy.lock().unwrap() = true;
                self.spawn_me_page_next(cx);
            }
            RootMsg::FavDetailLoad => {
                *self.me_busy.lock().unwrap() = true;
                self.spawn_fav_detail(cx);
            }
            RootMsg::CdnTest => {
                *self.cdn_busy.lock().unwrap() = true;
                // 起拍：测速期间 Tick 链靠 `cdn_busy` 续拍，设置页因此能
                // **逐条**看到结果（见 `CDN_TEST_DIRTY` 的说明）。
                self.arm_tick(cx);
                self.spawn_cdn_test(cx);
            }
            RootMsg::LiveTabsLoad => self.spawn_live_tabs(cx),
            RootMsg::HotLoad => self.spawn_hotwords(cx),
            RootMsg::LoadAccount => {
                // 旧 `cx.use_resource(|(logged_in,)| .., (logged_in,))`：只在
                // 已登录时拉 nav。未登录直接回填 None（保持"登录后才拉"语义）。
                if !self.logged_in {
                    self.me_acct = None;
                    return;
                }
                cx.spawn_background(move |_cancel| {
                    let acct = api::auth::nav().ok().flatten();
                    RootMsg::SetMeAcct(acct)
                });
            }

            // ===== 后台任务：完成（旧 `trigger.fire(..)` 的 on_done 半边）=====
            RootMsg::FeedDone => {
                *self.feed_busy.lock().unwrap() = false;
                // 下拉指示器收回：距离归零（内容与指示器一起过渡回原位，见
                // `home.rs` 的 `PULL_SNAP_MS`）并收起"正在刷新…"状态。三处刷新入口
                // （下拉手势 / 右下角刷新球 / 分隔卡）都收在这一条里。
                self.feed_pull_visible = false;
                self.feed_pull_distance = 0.0;
            }
            RootMsg::LiveDone => {
                *self.live_busy.lock().unwrap() = false;
                // 一并清 `live_loading`：任务**被拒绝**时任务体根本没跑
                // （`spawn_background_with_rejection` 只投拒绝消息，见 `spawn_live`），
                // 任务体里那次清位就不会执行 → live_loading 永久为 true →
                // LiveFire 的防连发与触底守卫（LiveScroll 分支）把直播页彻底
                // 锁死，且没有任何恢复路径。任务体那次保留，清两遍是幂等的。
                *self.live_loading.lock().unwrap() = false;
            }
            RootMsg::SearchDone => {
                *self.search_busy.lock().unwrap() = false;
            }
            RootMsg::MeDone => {
                *self.me_busy.lock().unwrap() = false;
            }
            RootMsg::CdnDone => {
                *self.cdn_busy.lock().unwrap() = false;
            }

            // ===== 窗口尺寸：事件 → 去抖 → 提交 =====
            RootMsg::WindowResized | RootMsg::CommitContentW => {
                // 自唤醒去抖链。事件侧（`window_size_cb`）只写 `inner_size` 共享槽
                // + 置 `resize_pending`，**不发消息**；这条消息只在链启动时发一条。
                //
                // 拖拽期间每帧到达的尺寸事件现在只做一次 `Cell::set` —— 旧实现
                // 每帧发一条消息，每条都让根组件标脏 → 整棵 `view()` 重建 + 全量
                // reconcile（首页 240 卡全排一次）。250ms 去抖原本只稳住了
                // `content_w`，没稳住消息本身。
                self.resize_timer = None;
                self.resize_chained.set(true);
                match msg {
                    // 链启动：**只武装，不提交**。提交必须等到去抖真的到期
                    // （`CommitContentW`）——在起链这一拍就提交等于取消去抖。
                    RootMsg::WindowResized => self.arm_resize_debounce(cx),
                    // 去抖到期：**期间确有新尺寸**才提交，并武装下一拍（拖拽还在继续）；
                    // 期间没有新事件 → 停链（等价旧 `set_timeout_checked` 的 `None`
                    // 分支，见 `arm_resize_debounce` 的迁移说明）。
                    RootMsg::CommitContentW => {
                        if self.resize_pending.replace(false) {
                            self.commit_content_w();
                            self.arm_resize_debounce(cx);
                        } else {
                            // `chained` 必须在这里清掉，否则下一次尺寸事件看到
                            // "链还在"就不再起链，尺寸事件将永远传不到提交
                            // （列宽冻在旧值，且再也起不来）。
                            self.resize_chained.set(false);
                        }
                    }
                    _ => unreachable!("本分支只合并 WindowResized / CommitContentW"),
                }
            }

            // ===== 周期 tick：开窗总线 + 后台唤醒 =====
            RootMsg::Tick => {
                // 1) 开窗总线：深层回调（卡片点击 / 设置页选色盘 / 播放页 UP 头像）
                //    只入队，真正开窗必须由持有 ComponentContext 的组件发起。
                //
                //    去重是**两层**：入队侧 `window_bus::request` 已按 600ms 时间窗
                //    去重（专治双击——两次 Tapped 常跨 tick 周期，只在 drain 侧去重
                //    吸收不掉，会开出两个一样的播放窗口）；这里再做一层"同一拍内
                //    完全相同的请求只处理第一个"，兜底同一拍内从不同触发点到达的
                //    相同请求（入队侧时间窗是尽力而为，不保证一拍内只出现一条）。
                //    `WindowRequest` 已 derive PartialEq，一拍内请求数是个位数，
                //    线性 contains 足够。
                let mut seen: Vec<WindowRequest> = Vec::new();
                for req in drain() {
                    if seen.contains(&req) {
                        continue;
                    }
                    seen.push(req.clone());
                    let opened = match req {
                        WindowRequest::Player { bvid } => {
                            // 播放窗口单实例：既有播放窗还活着就让它原地换片 +
                            // 拉前台（复用路径能力对等：全屏/小窗/边播边看都在），
                            // 只有没有活着的播放窗时才真正开新窗。见
                            // `window/player.rs` 的"播放窗口单实例"节。
                            if request_player_window(bvid.clone()) {
                                true
                            } else {
                                // ⚠️ 新版 `open_window::<W>(input)` 直接收组件的 `Input`，
                                // 不再收 `View`（写 `View::component(..)` 会让 `W` 推断失败）。
                                cx.open_window::<player::PlayerWindow>(bvid)
                            }
                        }
                        WindowRequest::Live { room_id } => {
                            cx.open_window::<LiveWindow>(room_id)
                        }
                        WindowRequest::Up { mid } => {
                            cx.open_window::<UpWindow>(UpInput {
                                mid,
                                embedded: false,
                                // 独立窗口自己订阅 `on_window_size`，用不到宿主槽。
                                host_width_slot: None,
                            })
                        }
                        // 番剧 / 影视详情窗口（搜索页「番剧」「影视」结果点开）
                        WindowRequest::Pgc { season_id } => {
                            cx.open_window::<PgcWindow>(season_id)
                        }
                        // 专栏阅读窗口（搜索页「专栏」结果点开）
                        WindowRequest::Article { cvid } => {
                            cx.open_window::<ArticleWindow>(cvid)
                        }
                        WindowRequest::DynamicComments {
                            ctype,
                            oid,
                            excerpt,
                        } => cx.open_window::<DynamicCommentsWindow>(DynamicCommentsInput {
                            ctype,
                            oid,
                            excerpt,
                        }),
                        WindowRequest::ColorPicker { argb } => {
                            cx.open_window::<ColorPickerWindow>(argb)
                        }
                        WindowRequest::Appearance => {
                            cx.open_window::<AppearanceWindow>(())
                        }
                        // 风控验证窗：唯一会打扰用户的恢复路径。限流类风控一律
                        // 静默退避重放，不会走到这里。
                        WindowRequest::RiskVerify { challenge } => {
                            cx.open_window::<RiskVerifyWindow>(challenge)
                        }
                        // 登录弹窗不是独立窗口：它由主窗口 Root 持有（`login_open`
                        // state + `ui::page::login::login_dialog`），这里只翻状态位。
                        WindowRequest::OpenLogin => {
                            self.login_open = true;
                            true
                        }
                    };
                    if !opened {
                        diag("[window_bus] open_window 被拒绝（当前无活动发布）");
                    }
                }
                // 2) 封面缓存完成（后台线程置位 COVER_READY）：本拍重渲染一次，
                //    home_ui / live_ui 重读 img_cache::local_uri 切本地 file:// URI。
                //    收到 Tick 本身就会让组件重跑 view，无需再改状态。
                let cover_ready = COVER_READY.swap(false, Ordering::Relaxed);
                // 2b) CDN 测速进度（后台线程每测完一条置位）：本拍重渲染一次，
                //     设置页的结果逐个出现（用户明确要的渐进反馈）。
                let cdn_dirty = CDN_TEST_DIRTY.swap(false, Ordering::Relaxed);
                let cdn_running = *self.cdn_busy.lock().unwrap();
                // 3) 按需续拍：还有封面在途 / 测速在跑 → 再排一拍；否则**停链**（空闲态零
                //    自唤醒）。下一次有事时由 `window_bus` / `image_cache` 的唤醒器
                //    直接 `send(RootMsg::Tick)`，不需要常驻轮询。
                if cover_ready || in_flight_count() > 0 || cdn_dirty || cdn_running {
                    self.arm_tick(cx);
                }
            }
        }

        // 封面下载完成的续拍入口（**真正的修复点**，见 COVER_POLL_MS 文档）：
        // `image_cache` 的唤醒器是 thread_local，只能在 UI 线程生效，而
        // `ensure_cached_with` 的唯一调用方（feed/live/search 的 spawn_background
        // 任务）跑在后台线程 → 唤醒器必然落空。原先没有任何路径能在"链已停"之后
        // 重新起链：轮询链自 create 的首次 tick 起就再没续上，封面落盘信号
        // （COVER_READY）永远不被消费，磁盘封面缓存形同虚设（实测日志里每次
        // 都有 "[image_cache] 当前线程没有注册唤醒器"）。
        //
        // 每条消息都会让根组件重跑 view()，所以在消息处理末尾按需续拍是等价
        // 且可靠的：后台任务返回消息到达时 `in_flight_count() > 0` 恒成立
        // （URL 已在 ensure_cached_with 入口同步登记），链由此起拍；空闲时本条
        // 不排定时器，不恢复旧的自唤醒。`arm_tick` 先 cancel 旧定时器、且其
        // 超时回调用 `cover_ready || in_flight>0` 自终止，重复调用不会叠链。
        if in_flight_count() > 0 {
            self.arm_tick(cx);
        }
    }
    /// 旧 `app(cx)` 的整个函数体搬到这里；hooks 已换成组件字段。
    fn view(&self, _input: &(), cx: &mut ViewContext<Self>) -> View {
        // 渲染耗时测量（resize 卡顿定位）：Drop 时累计，每秒输出 [perf] 行
        let _render_perf = RenderPerfGuard::new();
        // ===================== 窗口声明（每次发布最多一次）=====================
        // 旧 App::new().title("Bili-rs").inner_size_ratio(..).backdrop(..) 拆到
        // 这里：标题 + 视觉（背景材质/初始尺寸）改为"每次发布的窗口声明"。
        cx.window_title("Bili-rs");
        cx.window_visuals(visuals_from_saved(self.window_client_size));

        // ===================== 固定 hooks 序列 =====================
        // 旧 hooks：cx.use_state(Route::Home)
        let route = self.route.clone();
        let set_route = cx.callback(RootMsg::SetRoute);
    let set_tab = cx.callback(RootMsg::SetHomeTab);
        // 窗口客户区尺寸（DIP；resize 时自动重渲染——首页瀑布流列数随宽度调整）
        // 旧 hooks：cx.use_inner_size() 已删除 → 组件字段 + on_window_size 事件。
        // 事件里只写共享槽 + 通知 update 重启去抖定时器（见 update 的
        // WindowResized/CommitContentW）。
        // 每帧仍只声明一次（框架的 SingleDeclaration 要求），但传的是 create 里
        // 构造好的同一个 Callback——clone 只复制 Rc，`Callback::eq` 因此成立、
        // 局部快速发布通道可用（见 `Root::window_size_cb` 字段说明）。
        cx.on_window_size(self.window_size_cb.clone());
        let (inner_w, inner_h) = *self.inner_size.lock().unwrap();

        // 瀑布流列数 resize 去抖：直接读 inner_size 会在拖拽/最大化还原时每帧
        // 重算 content_w → cols/col_w/cover_height 全变 → 240 卡在列间全量重排 +
        // 封面高度重设 + 布局 → 掉帧到十几帧。改为 debounce：resize 持续中保持
        // 提交的 content_w（卡片尺寸/列宽参数不动 → 不给每张卡重设宽高，STAR 列
        // 被窗口拉伸而非重排），停顿 250ms 后一次性提交新尺寸重排。
        // 旧实现：`cx.use_effect(live_content_w, ..)` 每帧重启 DispatcherTimer；
        // 新版：尺寸事件 → update 里重启 `set_timeout`（`resize_timer`）→ 到点提交。
        let live_content_w = (inner_w - 244.0).max(220.0);
        // 提交的是 content_w（而非 cols）：col_w/cover_height 都依赖它，一起稳定。
        // 旧 hooks：cx.use_state(None::<f64>)
        let content_w_committed = self.content_w_committed.clone();
        let content_w = content_w_committed.unwrap_or(live_content_w);
        // 列数随窗口宽度连续自适应：列数 = ceil((内容宽+16)/256)，列宽 = 均分。
        // 卡片随列宽等比缩放（封面 16:10），窗口缩放时卡片实时跟随（用户否决过
        // 固定列宽——缩放中卡片应随窗口拉伸，而非固定 226 只增减列）。
        let cols = (((content_w + 16.0) / 256.0).ceil() as usize).max(2);
        let col_w = (content_w - 16.0 * (cols as f64 - 1.0)) / cols as f64;
        // UI 帧计数（FPS 面板：旧 `on_rendering` 的逐帧回调）。
        // TODO(恢复): 新版 reactor 把逐帧回调收进 SwapChainPanel 的
        // `SwapChainPanelEvent::Rendering`（需要元素实例），主窗口没有交换链面板
        // → 拿不到真正的合成帧号。这里用 view 调用次数近似：一次重渲染 = 一次
        // 提交给 WinUI 的更新，"每秒次数"仍反映 UI 被推动的频率；帧间隔的含义
        // 从"合成帧间隔"变为"相邻两次重渲染的间隔"。
        MAIN_UI_FRAMES.fetch_add(1, Ordering::Relaxed);
        {
            let now_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            let prev = FRAME_GAP_PREV_MS.load(Ordering::Relaxed);
            if prev != 0 {
                let gap = now_ms.saturating_sub(prev);
                if gap > FRAME_GAP_MAX_MS.load(Ordering::Relaxed) {
                    FRAME_GAP_MAX_MS.store(gap, Ordering::Relaxed);
                }
                FRAME_GAP_SUM_MS.fetch_add(gap, Ordering::Relaxed);
                FRAME_GAP_COUNT.fetch_add(1, Ordering::Relaxed);
            }
            FRAME_GAP_PREV_MS.store(now_ms, Ordering::Relaxed);
        }

        // 首页数据（PiliPlus 式：统一 fire 通道处理 首屏/分页/刷新）
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(Vec::<FeedItem>::new())))
        let feed = self.feed.clone();
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(None::<String>)))
        let feed_error = self.feed_error.clone();
        // "上次看到这里"分隔卡索引（刷新后新内容条数；None = 无分隔卡）
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(None::<usize>)))
        let feed_break = self.feed_break.clone();
        // 下一页分页游标（fresh_idx, fetch_row），每次成功 +12/+1
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new((1u32, 1u32))))
        // 迁移后由 `Root::spawn_feed`（&self 方法）直接读字段，view 里不再需要副本。
        // 下次 fire 是否走刷新（true：新置顶 + 旧续尾 + 分隔卡 + 游标重置）
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(false)))
        let feed_refresh = self.feed_refresh.clone();
        // "上次看到这里"刷新时间戳（分隔线中间显示；None = 尚未刷新）
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(None::<String>)))
        let feed_break_time = self.feed_break_time.clone();
        // 首屏是否已加载（防切走再切回重复拉首屏）
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(false)))
        let feed_init = self.feed_init.clone();
        // 旧 hooks：(feed_mutation, feed_trigger) = cx.use_mutation::<()>() ——
        // `MutationState` 已删除：忙标记改由共享槽承载（`update` 的 FeedFire/FeedDone
        // 置位 / 清位），trigger 由 `RootMsg::FeedFire` 消息取代。
        let feed_busy = self.feed_busy.clone();
        // 封面缓存完成信号：后台并发下载完本页封面后置 COVER_READY → 根组件 tick
        // 触发 UI 重渲染，home_ui 重新读 local_uri 命中的 file://（避免 WinUI
        // 网络栈加载慢）。
        // 旧 hooks：(_cover_mutation, cover_trigger) = cx.use_mutation::<()>() ——
        // 该 mutation 只用于"触发一次重渲染"、无忙态，删除后由 tick 的 COVER_READY
        // 分支取代。
        let feed_pull_visible = self.feed_pull_visible.clone();
        let set_feed_pull_visible = cx.callback(RootMsg::SetFeedPullVisible);
        // 鼠标下拉手势：拖动距离由 home.rs 的指针移动回调逐帧写回（它是本组件
        // 的 state，因为"改一个 Rc"不会让组件重跑 view()，列表就动不起来）。
        let feed_pull_distance = self.feed_pull_distance;
        let set_feed_pull_distance = cx.callback(RootMsg::SetFeedPullDistance);
        // 首页滚动 offset（虚拟化窗口驱动）：滚动观察 → `RootMsg::FeedScroll` →
        // `update` 更新本 state → 重渲染，home_ui 只挂载可见窗口内的卡片。
        // 旧 hooks：cx.use_state(0.0)
        let feed_scroll = self.feed_scroll.clone();
        // 虚拟化视口高：ScrollViewer 送来的真实值（首帧还没送到时回退窗口客户区高）
        let feed_viewport_h = self.feed_viewport_h;
        let set_feed_scroll = cx.callback(RootMsg::SetFeedScroll);
        // 路由切回首页 → 虚拟窗口 offset 归零：ScrollViewer 离开路由后内容区
        // 被卸载，回来时控件滚动位置已归零（显示最顶部），而 feed_scroll 仍是
        // 离开前的大值 → 虚拟窗口从中间开始，顶部全是估算 spacer（截图红框的
        // "大片空白"，刷新复位 offset 才恢复）。归零使窗口与控件状态一致。
        // 旧实现：deps = route 快照，闭包无参（use_effect 契约）；
        // 新签名：use_effect(key, dep, setup)，setup 返回 None（无清理）。
        cx.use_effect("route-scroll-reset", route.clone(), {
            let set_scroll = set_feed_scroll.clone();
            let route_now = route.clone();
            move || {
                if matches!(route_now, Route::Home) {
                    let _ = set_scroll.call(0.0);
                }
                None
            }
        });

        // 首页滚动观察 —— **已移除**。
        //
        // 界面库大版本升级后 `observe_scroll_offsets` 被移除，且没有等价替代：
        // 这版 `ScrollViewer` 既不支持 `element_ref`，也没有暴露任何滚动事件。
        // 滚动位置在本版**无法观察**，虚拟窗口据此退化为全量渲染
        // （见 `ui::virtual_grid::visible_bounds`）；触底分页随之失去触发源，
        // 待界面库恢复滚动观察后再按原设计接回。

        // 搜索数据（keyword 驱动；切走再切回保留上次结果）
        // 旧 hooks：cx.use_state(String::new())
        let search_keyword = self.search_keyword.clone();
        let set_search_keyword = cx.callback(RootMsg::SetSearchKeyword);
        // 搜索输入框的"初始文本"（恒为空串）。输入过程由 search.rs 的
        // thread_local pending cell 承载（提交按钮直接读它），本 state 与
        // `SetSearchInput` 因此没有生产者 —— 这是**刻意的非受控设计**：一旦回写
        // AutoSuggestBox.Text，reconcile 会 SetText 打断进行中的 IME 组合
        // （微信输入法打中文时点按钮/热词 → WinRT stowed exception 崩溃，
        // WER 异常 88000fa8，加载模块 msctf.dll / textinputframework.dll）。
        // 若将来要做"提交后清空输入框"，必须另走 thread_local 稳定 Callback
        // 通道，不能在这里加回写。
        // 旧 hooks：cx.use_state(String::new())
        let search_input = self.search_input.clone();
        let set_search_input = cx.callback(RootMsg::SetSearchInput);
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(Vec::<CategorySearchItem>::new())))
        let search_items = self.search_items.clone();
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(0u64)))
        let search_total = self.search_total.clone();
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(None::<String>)))
        let search_error = self.search_error.clone();
        // 旧 hooks：cx.use_state(1u32)
        let search_page = self.search_page.clone();
        let set_search_page = cx.callback(RootMsg::SetSearchPage);
        // 分页跳转标记：分页栏点击 = true（清空替换当前结果），滚动加载 = false（追加）
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(false)))
        let search_replace = self.search_replace.clone();
        // 旧 hooks：(search_mutation, search_trigger) = cx.use_mutation::<()>()
        // → `MutationState` 已删除，忙槽 + `RootMsg::SearchRun` 取代。
        let search_busy = self.search_busy.clone();
        // 搜索加载中共享状态（on_view_changed 动态读，防滚动触底连发分页）
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(false)))
        // 已并入 `search_busy`：见 `Route::Search` 分支的说明（两份同源忙态
        // 只留一份，且渲染期不再写共享槽）。
        // 搜索分类 tab（当前选中；切换时重置分页重拉）
        // 旧 hooks：cx.use_state(SearchKind::Video)
        let search_kind = self.search_kind.clone();
        let set_search_kind = cx.callback(RootMsg::SetSearchKind);
        // 热搜词（应用启动拉一次：搜索首页热搜榜 + 搜索页热搜条）
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(Vec::<(String, u64)>::new())))
        let search_hot = self.search_hot.clone();
        // 旧 hooks：(_hot_mutation, hot_trigger) = cx.use_mutation::<()>() ——
        // 只用于"热搜拉回后触发重渲染"、无忙态，删除后由 `RootMsg::Refresh`
        // （`spawn_hotwords` 的完成消息）取代。
        // 搜索历史区折叠（搜索首页 chips 折叠/展开）+ 变更计数器（删除/清除/折叠后
        // bump → 强制重渲染读最新 cell 内容）
        // 旧 hooks：cx.use_state(false)
        let search_history_collapsed = self.search_history_collapsed.clone();
        let set_search_history_collapsed = cx.callback(RootMsg::SetSearchHistoryCollapsed);
        // 旧 hooks：cx.use_state(0u32)
        let search_history_bump = self.search_history_bump.clone();
        let set_search_history_bump = cx.callback(RootMsg::SetSearchHistoryBump);

        // 登录：弹窗开关 + 登录态（从持久化 cookie 恢复）
        // 旧 hooks：cx.use_state(false)
        let login_open = self.login_open.clone();
        let set_login_open = cx.callback(RootMsg::SetLoginOpen);
        // 旧 hooks：cx.use_state(crate::api::auth::is_logged_in())
        let logged_in = self.logged_in.clone();
        let set_logged_in = cx.callback(RootMsg::SetLoggedIn);

        // ===== 直播页（分区 tab 列表 + 虚拟化网格，fire 通道同首页）=====
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(Vec::<LiveRoomItem>::new())))
        let live_rooms = self.live_rooms.clone();
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(None::<String>)))
        let live_error = self.live_error.clone();
        // 首屏是否已加载（防切走再切回重复拉列表）
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(false)))
        let live_init = self.live_init.clone();
        // 旧 hooks：(live_mutation, live_trigger) = cx.use_mutation::<()>()
        // → 忙槽（+ 防连发的 live_loading）与 `RootMsg::LiveFire` 取代。
        // 忙槽由 `update` 读写；`Route::Live` 渲染分支再读一次快照交给
        // `live_list_ui`（"加载中 / 没内容 / 失败"三态判据要用），因此这里不取
        // view 侧副本——那份快照必须与 `live_rooms` 同一拍读，见该分支。
        // 封面缓存完成信号（下载完置 COVER_READY → 根 tick 重渲染切本地 file:// URI）
        // 旧 hooks：(_live_cover_mutation, live_cover_trigger) = cx.use_mutation::<()>()
        // —— 只触发重渲染、无忙态，删除后由 tick 的 COVER_READY 分支取代。
        // hover 用 room_id（Option<u64>）而非全局索引：索引随虚拟窗口平移/滑窗
        // 变化会失效，room_id 稳定 → 卡片事件回调可安全按 room_id 缓存复用（同首页 bvid）。
        // 旧 hooks：cx.use_state(None::<u64>)
        let live_hover = self.live_hover.clone();
        let set_live_hover = cx.callback(RootMsg::SetLiveHover);
        // 直播父分区 tab（懒加载一次；成功才置 loaded——拉取失败可重试）
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(Vec::<LiveAreaTab>::new())))
        let live_tabs = self.live_tabs.clone();
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(false)))
        let live_tabs_loaded = self.live_tabs_loaded.clone();
        // 当前选中 tab（0 = 推荐，>0 = 父分区 id）；共享槽供 fire 闭包读取
        // 旧 hooks：cx.use_state(0i32)
        let live_cur = self.live_cur.clone();
        let set_live_cur = cx.callback(RootMsg::SetLiveCur);
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(0i32)))
        let live_cur_ref = self.live_cur_ref.clone();
        // 当前分区已加载页码 + 是否还有更多（每页 20 条，滚动触底 +1 追加）
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(1u32)))
        let live_page = self.live_page.clone();
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(true)))
        let live_has_more = self.live_has_more.clone();
        // 直播虚拟化滚动：state 值驱动重渲染（`RootMsg::LiveScroll` 写回）
        // 旧 hooks：cx.use_state(0.0)
        let live_scroll = self.live_scroll.clone();
        // 虚拟化视口高：同首页（真实 ScrollViewer 视口，首帧回退窗口客户区高）
        let live_viewport_h = self.live_viewport_h;
        // 直播列表 ScrollViewer 的引用：`Root::view` 的 use_effect 注册
        // observe_scroll_offsets（偏移 → 虚拟窗口 + 触底分页）
        // 直播列表滚动观察 —— 已移除（同首页：本版界面库无法观察滚动位置）。
        // 直播卡片事件回调缓存（key = room_id，同首页 home_handlers）
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(HashMap::new())))（跨行未被脚本替换）
        let live_handlers = self.live_handlers.clone();
        // 搜索结果列表 ScrollViewer 的引用：滚动观察 → 触底自动翻页
        // 搜索结果列表滚动观察 —— 已移除（同首页：本版界面库无法观察滚动位置）。
        // PGC 页（番剧/影视）ScrollViewer 的引用：滚动观察 → 触底翻页。
        //
        // 索引接口**能翻页**（全库番剧 4274 部 / 影视 12660 部），所以这里必须
        // 有触底续拉——否则用户只能看到第一页 20 条（这正是早期用榜单接口时的
        // 表现："比他少很多"）。
        // PGC 页（番剧/影视）滚动观察 —— 已移除（同首页：本版界面库无法观察
        // 滚动位置）。索引接口仍能翻页，但触底触发源在本版缺失。
        // 分区 tab 里 PGC 项的 ScrollViewer：滚动观察 → 触底翻页。
        //
        // 与上面那个 Season 页的观察是**两个独立的 `ElementRef` + 两条消息**：
        // 两者可能同时存在（分区 tab 里选了番剧，顶栏那个 Season 页的 ref 仍挂
        // 着但没有元素），共用一个 ref 会让其中一个绑到别人的 ScrollViewer 上。
        // 分区 tab 里 PGC 项的滚动观察 —— 已移除（同首页：本版界面库无法观察
        // 滚动位置）。
        // 搜索结果的"没填满一屏就继续拉"通道。
        //
        // 触底加载有个结构性前提：**先得有滚动范围**（extent > viewport），否则不会
        // 产生任何滚动事件，`RootMsg::SearchScroll` 里那条触底判据永远不会被重新评估
        // —— 列表就停在首屏那一页，用户看到的是"只有一屏结果，往下没东西也没得滚"。
        // 这里用反向判据补上：内容装不满一屏且还有下一页 → 直接续拉，拉到填满为止。
        //
        // 判据里的 extent / viewport 来自滚动观察报回的真实布局值：它们变化才重跑，
        // 滚动本身（offset 变化）不会重跑；`loaded` 让"数据刚回来"也成为一个评估时机。
        // 观察还没报过值（首帧，两个都是 0）时只允许补一页 —— 那一拍没有任何真实布局
        // 信息，连拉会退化成"一口气拉到上限"。
        {
            let sender = cx.sender();
            let items = search_items.clone();
            let total = search_total.clone();
            let busy = search_busy.clone();
            let replace = search_replace.clone();
            let keyword = search_keyword.clone();
            // loaded 只是 deps 里的"评估时机"信号，真正判据在闭包内实时读 Arc
            let loaded = items.lock().unwrap().len();
            let extent_h = self.search_extent_h;
            let viewport_h = self.search_viewport_h;
            cx.use_effect(
                "search-autofill",
                (
                    search_keyword.clone(),
                    search_kind,
                    search_page,
                    loaded,
                    extent_h,
                    viewport_h,
                ),
                move || {
                    if keyword.is_empty() || *busy.lock().unwrap() {
                        return None;
                    }
                    if extent_h <= 0.0 || viewport_h <= 0.0 {
                        // 布局还没报值：只补首屏那一页
                        if search_page != 1 {
                            return None;
                        }
                    } else if extent_h > viewport_h + SEARCH_PREFETCH_MARGIN {
                        // 已经滚得动 → 交给触底通道，不在这里抢
                        return None;
                    }
                    let loaded = items.lock().unwrap().len();
                    let total_pages =
                        (*total.lock().unwrap()).max(1).div_ceil(20) as u32;
                    if search_page >= total_pages || loaded >= SEARCH_MAX_ITEMS {
                        return None;
                    }
                    // 与 `RootMsg::SearchScroll` 同一套占坑手法：本周期就置忙，
                    // 追加模式（replace = false），页码 +1 驱动 `search-run` effect。
                    *busy.lock().unwrap() = true;
                    *replace.lock().unwrap() = false;
                    let _ = sender.send(RootMsg::SetSearchPage(search_page + 1));
                    None
                },
            );
        }

        // ===== 页面组件 hooks（固定序列）=====
        // 路由切换时 app() 的 match 只改变"渲染哪个页面"，不改变 hook 槽位。
        // 任何页面组件内部都不得再调用 cx.use_* —— hooks 必须全部在此声明，
        // 否则切路由时槽位类型错配 → reactor panic（"hook called in different order"）。
        // 首页/搜索页 hover 索引
        // 首页 hover 用 bvid（Option<String>）而非全局索引：索引随列表刷新/滑窗
        // 变化会失效，bvid 稳定 → 卡片事件回调可安全地按 bvid 缓存复用。
        // 旧 hooks：cx.use_state(None::<String>)
        let home_hover = self.home_hover.clone();
        let set_home_hover = cx.callback(RootMsg::SetHomeHover);
        // 旧 hooks：cx.use_state(None::<usize>)
        let search_hover = self.search_hover.clone();
        let set_search_hover = cx.callback(RootMsg::SetSearchHover);
        // 首页卡片事件回调缓存（key = bvid）：每个 bvid 的三个 Callback 只构建一次，
        // 跨渲染复用同一 Rc（Callback PartialEq 是 Rc::ptr_eq 或 identity 相等）→
        // 重渲染时省掉每张卡每次的闭包构造与 `SetRoutedCallback` 表替换
        // （数百张卡 × 每帧，是滚动/hover 的实打实开销）。
        // **注意省的是回调表写入，不是"跳过 diff"**：reactor 没有"未变化子树跳过
        // reconcile"的机制（不存在 `can_skip_update`），组件收到消息仍会重跑
        // `view()` 并全量 reconcile——降本要靠少发消息、少放元素。
        // 回调捕获的 set_hover（memo_handle 缓存，跨渲染稳定）与
        // open_player_window（无状态），不依赖列表位置。列表刷新/滑窗后死键
        // 在渲染分支惰性清理。
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(HashMap::new())))（跨行未被脚本替换）
        let home_handlers = self.home_handlers.clone();
        // 我的页用户信息（后台 nav 接口；登录态变化时重新拉一次）。
        // 旧 hooks：cx.use_resource(|(logged_in,)| .., (logged_in,)) —— `use_resource`
        // 已删除，改为：dep 是登录态，变化时发 `RootMsg::LoadAccount`，`update` 里
        // `spawn_background` 调 `api::auth::nav()`，结果经 `SetMeAcct` 回填
        // （`self.me_acct`；旧 _me_acct 返回值当时未被使用，这里把它接进"我的"页
        // 身份卡渲染）。未登录时 update 直接回填 None，保持"登录后才拉"的语义。
        {
            let sender = cx.sender();
            cx.use_effect("me-account", logged_in, move || {
                let _ = sender.send(RootMsg::LoadAccount);
                None
            });
        }

        // 我的页多视图（概览 / 历史 / 收藏 / 收藏详情 / 稍后再看）：
        // 子视图切换时按需拉取各自数据；重试计数递增触发重新拉取。
        // 旧 hooks：cx.use_state(MeView::Overview)
        let me_view = self.me_view.clone();
        let set_me_view = cx.callback(RootMsg::SetMeView);
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(Vec::<FavFolderModel>::new())))
        let me_folders = self.me_folders.clone();
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(Vec::<FavVideoModel>::new())))
        let me_fav_videos = self.me_fav_videos.clone();
        // 当前打开的收藏夹 (media_id, title)
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new((0u64, String::new()))))
        let me_fav_cur = self.me_fav_cur.clone();
        // 收藏夹展开加载触发（点击收藏夹卡片 → 递增 → effect 拉该夹视频）
        // 旧 hooks：cx.use_state(0u32)
        let fav_detail_req = self.fav_detail_req.clone();
        let set_fav_detail_req = cx.callback(RootMsg::SetFavDetailReq);
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(Vec::<HistoryItemModel>::new())))
        let me_history = self.me_history.clone();
        // 历史记录分页游标（三元组；None = 已到末尾）。加载更多时以它为
        // 下一页游标追加（B 站 history/cursor 是游标分页，非页码）——**三个字段
        // 必须一起回传**，只传 `max` 会让服务端每页都返回第一页，见
        // `api::fav::HistoryCursor` 的故障记录。
        let me_history_cursor = self.me_history_cursor.clone();
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(Vec::<ToViewItemModel>::new())))
        let me_toview = self.me_toview.clone();
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(None::<String>)))
        let me_error = self.me_error.clone();
        // fire 通道读当前视图（`update` 的 MeLoad / spawn_* 直接读字段）
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(MeView::Overview)))
        // 重试计数：递增触发 effect 重新拉取当前视图数据
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(0u32)))
        let me_refresh = self.me_refresh.clone();
        // 旧 hooks：(me_mutation, me_trigger) = cx.use_mutation::<()>()
        // → 忙槽 + `RootMsg::MeLoad` / `MeHistoryMoreLoad` / `FavDetailLoad` 取代。
        let me_busy = self.me_busy.clone();
        // 收藏夹展开：点击收藏夹卡片 → fav_detail_req 递增 → 拉该夹视频。
        // 旧实现是 `cx.use_effect(fav_detail_req, ..)` + `me_trigger.fire(..)`；
        // 现在 effect 只负责"把触发转成消息"，请求体在 `spawn_fav_detail` 里。
        {
            let sender = cx.sender();
            cx.use_effect("me-fav-detail", fav_detail_req, move || {
                if fav_detail_req == 0 {
                    return None;
                }
                let _ = sender.send(RootMsg::FavDetailLoad);
                None
            });
        }
        // 我的页 hover 用 bvid（稳定标识）而非全局索引：索引随分页追加/列表
        // 刷新而漂移，按索引缓存的卡片回调会跟着失效（首页同款教训）。
        // 旧 hooks：cx.use_state(None::<String>)
        // 注意：新版"我的"页走 `ui::page::me::me_ui`，它的 hover 是**索引**版
        // （`me_hover_idx`，见上）；下面这组 bvid 版槽 + me_handlers 缓存是旧
        // private_tabs（内嵌空间视图）路径的资产，当前无消费方。保留字段与就地
        // 克隆，等 me_ui 支持"注入按 bvid 缓存的 handlers"后直接接回
        // （me.rs 里 me_ui 上方有同名说明）。
        let _me_hover_bvid = self.me_hover.clone();
        let _set_me_hover_bvid = cx.callback(RootMsg::SetMeHover);
        // me_ui 的卡片高亮按位置索引（见 me_hover_idx 字段注释）
        let me_hover_idx = self.me_hover_idx.clone();
        let set_me_hover_idx = cx.callback(RootMsg::SetMeHoverIdx);
        // 我的页卡片事件回调缓存（key = bvid），与 home_handlers 同源：历史 /
        // 收藏视频 / 稍后再看的卡片此前每次渲染都要新建三个闭包（数百张卡 =
        // 数百次闭包分配 + 每次重渲染的 `SetRoutedCallback` 表替换），是滚动与
        // hover 的主要开销之一。缓存后跨渲染复用同一 Rc（Callback 的 PartialEq
        // 是 Rc::ptr_eq 或 identity 相等），构造与表替换双双省掉。
        // （同样注意：这不等于"跳过 diff"，reactor 无此机制。）
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(HashMap::new())))（跨行未被脚本替换）
        // 同上：旧 private_tabs 路径的 bvid → CardHandlers 缓存，当前无消费方
        // （me_ui 内部自建 handlers），保留以便接回。
        let _me_handlers = self.me_handlers.clone();
        // 历史记录"加载更多"触发计数（点击按钮递增；游标追加下一页）
        // 旧 hooks：cx.use_state(0u32)
        let me_history_more = self.me_history_more.clone();
        let set_me_history_more = cx.callback(RootMsg::SetMeHistoryMore);
        // 分页浏览的页码（渲染期快照）：`me_ui` 用它显示"第 N 页"与按钮可用态。
        let me_history_page = self.me_history_page;
        let me_fav_page = self.me_fav_page;
        let me_toview_page = self.me_toview_page;

        // CDN 测速请求开关 + 选择版本
        // 旧 hooks：cx.use_state(0u32)
        let cdn_test_request = self.cdn_test_request.clone();
        let set_cdn_test_request = cx.callback(RootMsg::SetCdnTestRequest);
        // 旧 hooks：cx.use_state(0u32)
        let cdn_version = self.cdn_version.clone();
        let set_cdn_version = cx.callback(RootMsg::SetCdnVersion);
        // 旧 hooks：(cdn_mutation, cdn_trigger) = cx.use_mutation::<()>()
        // → 忙槽 + `RootMsg::CdnTest` 取代。
        let cdn_busy = self.cdn_busy.clone();
        // 背景材质（从持久化恢复）
        // 旧 hooks：cx.use_state(backdrop_from_name(&crate::api::cdn::backdrop_name()))
        // 偏好画质（从持久化恢复；设置页选择后 save + 更新 state）
        // 旧 hooks：cx.use_state(crate::prefs::playback::load())
        let prefer_qn = self.prefer_qn.clone();
        let set_prefer_qn = cx.callback(RootMsg::SetPreferQn);
        // 音质偏好（同款模式）
        // 旧 hooks：cx.use_state(crate::prefs::audio::load())
        let audio_qn = self.audio_qn.clone();
        let set_audio_qn = cx.callback(RootMsg::SetAudioQn);
        // 首页推荐模式（web/APP）
        // 旧 hooks：cx.use_state(crate::prefs::feed_mode::mode_u8())
        let feed_mode_state = self.feed_mode_state.clone();
        let set_feed_mode_state = cx.callback(RootMsg::SetFeedModeState);
        // 旧 hooks：let rendering = cx.use_ref::<Option<Rendering>>(None);
        // （持有 on_rendering 的 revoker）——`Rendering` / `on_rendering` 已删除，
        // 逐帧计数改为在 view 开头累加 MAIN_UI_FRAMES（见上方 TODO(恢复) 注释）。

        // ===================== effects =====================
        // 首页加载统一 fire 通道（PiliPlus 式）：游标指向哪页拉哪页；刷新时新推荐
        // 整体置顶、旧内容续尾（旧列表过长只留前 50）、交界插"上次看到这里"分隔卡、
        // 分页游标重置回第 2 页。
        // 迁移：旧 `feed_trigger.fire(闭包)` 的「后台执行 + 完成后请求重渲染」语义
        // 拆成两半——这里只发消息，请求体在 `Root::spawn_feed`（跑在线程池上，
        // 闭包要求 Send，因此全部状态走 Arc<Mutex>）。
        // 保留 `Rc<dyn Fn()>` 形态：home_ui 的 load_more / on_refresh 参数是
        // `impl Fn() + Clone + 'static`，闭包捕获 `LocalSender`（Clone、跨渲染稳定），
        // 因此外层仍是 Fn。
        let fire_feed: Rc<dyn Fn()> = {
            let sender = cx.sender();
            Rc::new(move || {
                let _ = sender.send(RootMsg::FeedFire);
            })
        };

        // 直播统一 fire 通道：按当前 tab 拉取列表 → 后台并发缓存封面（完成后置
        // COVER_READY，根组件 tick 重渲染切本地 file:// URI）→ 填充列表。cur==0 走
        // 推荐（一次拉多页）；cur>0 走分区接口（每页 20 条，page==1 替换、>1 追加去重）。
        // 请求体见 `Root::spawn_live`；「加载中防连发」守卫在 update 的 LiveFire 分支。
        let fire_live: Rc<dyn Fn()> = {
            let sender = cx.sender();
            Rc::new(move || {
                let _ = sender.send(RootMsg::LiveFire);
            })
        };

        // 直播列表首屏（仅 Route::Live 且未加载过时执行一次；切走再切回保留列表）
        {
            let sender = cx.sender();
            let init = live_init.clone();
            let on_live = matches!(&route, Route::Live);
            let loaded = on_live && *init.lock().unwrap();
            cx.use_effect("live-first-load", (on_live, loaded), move || {
                if !on_live || *init.lock().unwrap() {
                    return None;
                }
                *init.lock().unwrap() = true;
                let _ = sender.send(RootMsg::LiveFire);
                None
            });
        }

        // 直播父分区 tab 懒加载（仅 Route::Live 时执行；成功才置 loaded，失败可重试）
        {
            let sender = cx.sender();
            let loaded = live_tabs_loaded.clone();
            let on_live = matches!(&route, Route::Live);
            let is_loaded = on_live && *loaded.lock().unwrap();
            cx.use_effect("live-tabs-load", (on_live, is_loaded), move || {
                if !on_live || *loaded.lock().unwrap() {
                    return None;
                }
                let _ = sender.send(RootMsg::LiveTabsLoad);
                None
            });
        }

        // 首页首屏加载（仅 Route::Home 且未加载过时执行一次；切走再切回保留列表）
        {
            let sender = cx.sender();
            let init = feed_init.clone();
            let on_home = matches!(&route, Route::Home);
            let loaded = on_home && *init.lock().unwrap();
            cx.use_effect("feed-first-load", (on_home, loaded), move || {
                if !on_home || *init.lock().unwrap() {
                    return None;
                }
                *init.lock().unwrap() = true;
                let _ = sender.send(RootMsg::FeedFire);
                None
            });
        }

        // 下拉指示器收回（UI 线程）：feed 拉取完成（成功或失败）→ 收起顶部
        // "正在刷新…"指示器并让距离归零（内容与指示器一起过渡回原位）。
        // 旧实现是 `cx.use_effect(feed_mutation.clone(), ..)` 读
        // `MutationState::Success/Error` 后 `deferral.complete()`；`MutationState`
        // 与 `RefreshContainer` 的 deferral 一起删掉了（鼠标下拉手势走
        // `ui/page/home.rs` 的指针事件，不经过系统手势），改由
        // `RootMsg::FeedDone`（后台任务完成消息）的 update 分支统一处理，
        // 见 `Root::update`。

        // 应用启动：拉热搜（一次；失败静默，仅影响搜索框下拉/热搜条）
        {
            let sender = cx.sender();
            cx.use_effect("hotwords-load", (), move || {
                let _ = sender.send(RootMsg::HotLoad);
                None
            });
        }

        // 搜索：keyword/page/分类变化时拉取（页 1 清空续传，其余追加）。
        // 网络请求必须在后台线程跑：搜索接口带 WBI 签名，偶尔慢（数秒）。
        // 原来在 UI 线程同步执行 → 提交"rust"后 UI 主线程阻塞 ~18s，用户看到
        // "卡住不动"，XAML 文本输入管道超时 → stowed exception 崩溃
        // （WER 异常 88000fa8）。热搜榜（search_hotwords）就是后台线程 + 回来
        // 请求重渲染的正确范例。并发引入"过期响应覆盖新结果"竞态：翻页/换词时旧
        // 请求可能后完成 → 用请求序号丢弃非最新响应（见 spawn_search 里的
        // SEARCH_REQ_SEQ）。
        cx.use_effect(
            "search-run",
            (search_keyword.clone(), search_page, search_kind),
            {
                let kw = search_keyword.clone();
                let kind = search_kind;
                // 进入 effect 时快照页码（deps 含 page，page 变 → effect 重建 → 新快照）
                let page = search_page;
                // 分页跳转标记：goto 置 true → 清空替换；load_more 置 false → 追加
                let replace_flag = search_replace.clone();
                let sender = cx.sender();
                move || {
                    if kw.is_empty() {
                        return None;
                    }
                    let replace = *replace_flag.lock().unwrap();
                    let _ = sender.send(RootMsg::SearchRun {
                        kw: kw.clone(),
                        page,
                        kind,
                        replace,
                    });
                    None
                }
            },
        );

        // 我的页：子视图切换 / 重试时拉取对应数据（未登录视图由 UI 拦截）
        // 进入"我的"页（已登录）→ 一次性拉取历史/收藏夹/稍后再看三套数据
        // （me_refresh 递增触发重试/刷新）
        cx.use_effect(
            "me-load",
            (matches!(&route, Route::Me), *me_refresh.lock().unwrap()),
            {
                let sender = cx.sender();
                let on_me = matches!(&route, Route::Me);
                move || {
                    if on_me {
                        let _ = sender.send(RootMsg::MeLoad);
                    }
                    None
                }
            },
        );

        // 历史记录"加载更多"：以游标追加下一页（仅历史视图有效；其他视图点击
        // 忽略——递增计数不会在非历史视图触发）。只在历史视图渲染该按钮。
        {
            let sender = cx.sender();
            cx.use_effect("me-history-more", me_history_more, move || {
                if me_history_more == 0 {
                    return None;
                }
                let _ = sender.send(RootMsg::MeHistoryMoreLoad);
                None
            });
        }

        // CDN 测速：串行执行（并行会分薄带宽导致每测速都很慢）
        {
            let sender = cx.sender();
            cx.use_effect("cdn-test", cdn_test_request, move || {
                if cdn_test_request == 0 {
                    return None;
                }
                let _ = sender.send(RootMsg::CdnTest);
                None
            });
        }

        // UI 帧计数（FPS 面板）已上移到 view 开头（原 `on_rendering` effect 删除，
        // 新版不暴露逐帧回调 → 用 view 调用次数近似，见该处 TODO(恢复) 注释）。
        // ===================== 渲染 =====================
        // 路由诊断（节流 500ms）：确认当前渲染页面 + 搜索状态，定位"首页重影搜索内容"
        {
            static ROUTE_LOG_AT_MS: AtomicU64 = AtomicU64::new(0);
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            if now.saturating_sub(ROUTE_LOG_AT_MS.load(Ordering::Relaxed)) >= 500 {
                ROUTE_LOG_AT_MS.store(now, Ordering::Relaxed);
                diag(format!(
                    "[route] {:?} kw={:?} input={:?}",
                    route, search_keyword, search_input
                ));
            }
        }
        // 页面身份 tag 走 `route_tag`（唯一定义处）：导航栏选中态、内容区 keyed
        // fragment 的 key、换页淡入的判定必须同源，不再各写一份 match。
        let selected_tag = route_tag(&route).to_string();

        let _set_route = set_route.clone();
        // ===== "我的"页 / UP 空间挂载方式（无条件顶层，槽位稳定）=====
        // 旧实现把 UP 空间视图（投稿/合集/动态 + 私密 Tab）内嵌在"我的"页：
        // `crate::window::up::up_space_view(cx, mid, private_tabs, enabled, logout_slot)`。
        // 新版 `up_space_view` 已是**独立窗口组件**（`UpWindow::view(&self, ..)`，
        // `Input = u64`），而且子组件再声明 window_title / window_visuals 会与根组件
        // 的窗口声明冲突（engine 对同一窗口只允许一份 window_title 声明）→ 不能再
        // 内嵌。取而代之：
        //   * 自己的 UP 空间 → 开窗总线（`crate::window::up::open_up_window`，与播放页点
        //     UP 头像同一条路径，见 `Root::update` 的 Tick 分支）；
        //   * "我的"页本体 → `ui::page::me::me_ui`（身份卡 + 历史 / 收藏 / 收藏详情 /
        //     稍后再看），数据与回调仍是 app.rs 原有的那套共享槽。
        let on_me_route = matches!(&route, Route::Me);
        // 进 Me 页 → 后台确保 my_mid 缓存已填充（不在渲染路径做网络调用）。
        // 旧实现是 effect 里同步调 `ensure_my_mid()`（内部 nav + block_on，实际会
        // 阻塞 UI 线程）→ 现在发 `LoadAccount`：nav 成功即填充 my_mid 缓存，顺带
        // 刷新"我的"页身份卡；冷缓存时只发一次（deps 变化才会再发）。
        {
            let sender = cx.sender();
            let cold = my_mid_cached().is_none();
            cx.use_effect("me-ensure-mid", (on_me_route, cold), move || {
                if on_me_route && cold {
                    let _ = sender.send(RootMsg::LoadAccount);
                }
                None
            });
        }
        let space_mid = if on_me_route {
            my_mid_cached().unwrap_or(0)
        } else {
            0
        };
        // 内嵌 UP 空间视图的卡片列数靠这个槽（每帧写，组件每帧读）。
        //
        // 放在**建槽之后、`me_cols` 之前**：列数要在本拍算出来，而槽里的值
        // 必须已经是本拍的宽度 —— 否则新嵌入的视图要等下一帧才对。
        self.up_host_width
            .store(content_w.to_bits(), Ordering::Relaxed);
        // "我的"页卡片网格（私密 Tab：历史/收藏/稍后）：**与首页同一套口径**。
        //
        // 旧值是 `clamp(3, 5)` + 列宽基数 220 —— 上限 5 列、基数比首页小，于是
        // 卡片偏大、一屏偏少，与首页观感不一致（用户反馈"没做成首页那种自适应"）。
        // 现在直接复用首页那个 `cols`，两处不再各算一套。
        let me_cols = cols;
        let me_cover_h = (content_w - 16.0 * (me_cols as f64 - 1.0)) / me_cols as f64 / 1.6;
        let content: View = match &route {
            Route::Home => {
                // 渲染路径持锁传引用（不 clone 全列表）：hover/每秒 FPS/窗口 resize
                // 都触发 app() 重渲染，每帧 clone 60-200 条 FeedItem（每个含 6-8 个
                // 堆分配 String）是无谓的分配 + 拷贝。hold 引用直到 home_ui 构建完。
                // （旧写法 `feed.borrow().lock()` 是 Ref 里裹 Arc<Mutex>；新写法
                // 字段本身就是 Arc<Mutex>，一层 lock 即可。）
                let feed_items = feed.lock().unwrap();
                // 列数随窗口宽度连续自适应（PiliPlus 式）：内容区宽 = 窗口客户区宽
                // - 导航栏 200 - scroll_viewer 内边距 32 - 滚动条 ~12；卡片最大宽 240
                // （列间距 16），列数 = ceil((内容宽+16)/256)。封面 16:10 随列宽变化
                // （content_w/cols/col_w 由 resize 去抖提供，缩放中稳定；卡片随窗口等比缩放）。
                let cover_height = col_w / 1.6;
                // ⚠️ 已删除每秒一条的「首页 N 卡片 × M 列 … 可见 0」诊断（2026-10-24
                // 性能专项）：它统计的 `VIRTUAL_VISIBLE` **从来没有写入方**，恒定输出
                // 「可见 0」，既白烧一次 `format!` + 一次落盘，又把排查引向"虚拟化
                // 窗口算错了"这个错误方向。卡片数是 `feed_items.len()`（数据侧），
                // 真要定位渲染量应该看渲染耗时与可见窗口，而不是这个坏掉的槽。
                // grid 单 cell：子元素默认 Stretch 填满 NavigationView 内容区，
                // 否则首页 scroll_viewer 高度=内容高度，不满一屏时无法滚动/分页。
                // 卡片事件回调：按 bvid 缓存复用稳定 Callback（Callback PartialEq 是
                // Rc::ptr_eq 或 identity 相等）→ 重渲染时省掉每张卡的闭包构造与
                // `SetRoutedCallback` 表替换（滚动/hover 的实打实开销）。
                // 注意：**不是"跳过 diff"**——reactor 没有未变化子树跳过 reconcile
                // 的机制（不存在 `can_skip_update`），组件收到消息仍全量 reconcile。
                // 回调捕获 set_hover（hook 的
                // setter 跨渲染稳定）+ bvid（稳定标识），不依赖全局索引。列表刷新/
                // 滑窗后残留死键（旧 bvid）惰性清理——比当前列表多则清。
                {
                    let cache = home_handlers.clone();
                    let mut map = cache.lock().unwrap();
                    if map.len() > feed_items.len() {
                        let alive: HashSet<&str> =
                            feed_items.iter().map(|i| i.bvid.as_str()).collect();
                        map.retain(|k, _| alive.contains(k.as_str()));
                    }
                }
                let home_card_handlers = {
                    let cache = home_handlers.clone();
                    let set_hover = set_home_hover.clone();
                    move |bvid: &str| -> ui::card::CardHandlers {
                        let mut map = cache.lock().unwrap();
                        if let Some(h) = map.get(bvid) {
                            return h.clone();
                        }
                        // 每个 bvid 的三个回调只构建一次：tapped 打开播放窗口；
                        // enter/exit 更新 hover（捕获稳定 setter + bvid）。
                        // 三个闭包各 clone 一份 bvid 再移入：直接移入同一个 `id`
                        // 会让后续闭包无 `id` 可用（Fn 闭包不能把捕获值按值吃掉）。
                        let id_tap = bvid.to_string();
                        let set_enter = set_hover.clone();
                        let id_enter = bvid.to_string();
                        let set_exit = set_hover.clone();
                        let h = ui::card::handlers(
                            move || player::open_player_window(id_tap.clone()),
                            move || {
                                let _ = set_enter.call(Some(id_enter.clone()));
                            },
                            move || {
                                let _ = set_exit.call(None);
                            },
                        );
                        map.insert(bvid.to_string(), h.clone());
                        h
                    }
                };
                // 忙态 + "首屏请求是否已发起"快照（每帧读一次当前值即可）：`home_ui`
                // 用它把"加载中 / 请求结束但没内容 / 失败"三态分开——旧实现只看
                // `items.is_empty() && error.is_none()`，把"空且不忙"也当成加载中，
                // 于是空列表会永远转圈。`feed_init`（首屏请求是否已发起）用于区分
                // 组件首帧：首帧在 `feed-first-load` effect 之前，busy 仍是 false。
                let feed_busy_now = *feed_busy.lock().unwrap();
                let feed_requested = *feed_init.lock().unwrap();
                // ★ 分区 tab 下选中 PGC 项时，内容区换成**竖版卡网格**。
                //
                // ⚠️ 必须作为参数传给 `home_ui`、由它在 `home_shell` 里当 body 用，
                // **不能**在下面替换 `feed_grid`：左侧栏也是 `home_ui` 画的，
                // 跳过它就连侧栏一起没了——那正是"点综艺跳独立页面、侧栏消失"
                // 这个 bug 的形态。
                //
                // 数据源判据是 `zone_pgc_type(feed_region)`——"当前在看哪个榜"的
                // 唯一真源，不另设布尔状态（多一个能不同步的地方就多一个 bug）。
                let zone_pgc_body: Option<View> =
                    ui::page::home::zone_pgc_type(*self.feed_region.lock().unwrap()).map(|st| {
                        let zg_cards = self.zone_pgc_cards.lock().unwrap();
                        let (_, zg_has_more) = *self.zone_pgc_page.lock().unwrap();
                        ui::page::pgc_rank::zone_pgc_grid(
                            &zg_cards,
                            (content_w - 60.0).max(200.0),
                            st,
                            // 错误槽与首页瀑布流**共用** `feed_error`：两者不会
                            // 同时活跃（`feed_region` 只有一个值），分开存反而要
                            // 处理"切回去时旧错误还挂着"。
                            feed_error.lock().unwrap().clone(),
                            *self.zone_pgc_busy.lock().unwrap(),
                            *self.zone_pgc_init.lock().unwrap(),
                            zg_has_more,
                        )
                    });
                // 属性/行列必须在 `.children(..)` 之前挂：新版 builder 的
                // `children()` / `content()` 会消费 builder 并返回 `View`。
                let feed_grid: View = Grid::new()
                    .columns([GridLength::STAR])
                    .rows([GridLength::STAR])
                    .children((ui::page::home::home_ui(
                        cols,
                        cover_height,
                        // chip 行的可用宽度（= 首页内容区宽，与上面算 cols 用的
                        // 同一个值）。首页分区胶囊有 25 颗，估算行宽 ≈2200px，窄窗口
                        // 装不下 → 需要"内容宽 − 视口宽"才能算出能横移多远。
                        // 此前拿不到这个数：`on_size_changed` 在 reactor 里只有
                        // Slider 有（Border/Grid 都没有），而 `ElementRef` 只提供
                        // 观测（`observe_scroll_offsets`）、没有滚动控制，滚动量
                        // 与钳位只能由页面自己算。
                        content_w,
                        &feed_items,
                        *feed_break.lock().unwrap(),
                        feed_break_time.lock().unwrap().clone(),
                        feed_error.lock().unwrap().clone(),
                        // 列表非空时的翻页失败会在列表上方渲染紧凑错误条，这两项
                        // 决定"列表为空时"是加载中还是真没内容。
                        feed_busy_now,
                        feed_requested,
                        {
                            let fire = fire_feed.clone();
                            move || fire()
                        },
                        {
                            // 刷新入口（三处共用这一条）：下拉手势松手越过阈值、
                            // 右下角粉色刷新球、「上次看到这里」分隔卡。
                            // 设刷新标志 + fire——PiliPlus 式：新推荐整体置顶、旧内容续尾、
                            // 交界插"上次看到这里"分隔卡，分页游标重置。同时把顶部
                            // 指示器切成"正在刷新…"（转圈），异步完成后由 FeedDone 收回。
                            let fire = fire_feed.clone();
                            let refresh_flag = feed_refresh.clone();
                            // 旧写法 `matches!(&feed_mutation, MutationState::Loading)`
                            // → 忙槽快照（忙槽在 FeedFire/FeedDone 之间为 true；
                            // 上面已按本帧读好，与 home_ui 拿到的忙态同源同拍）
                            let loading = feed_busy_now;
                            let set_visible = set_feed_pull_visible.clone();
                            let set_distance = set_feed_pull_distance.clone();
                            move || {
                                if loading {
                                    // 已经在刷新：本次下拉不成立。距离必须一并归零——
                                    // home.rs 松手时已把距离钉到阈值上（吸附），不归零
                                    // 指示器会永远停在停靠位。
                                    let _ = set_distance.call(0.0);
                                    return;
                                }
                                *refresh_flag.lock().unwrap() = true;
                                let _ = set_visible.call(true);
                                fire();
                            }
                        },
                        // ⚠️ 滚动观察锚点已删（2026-10-24）：`home_viewer` 原本
                        // 注册在这里做"偏移 → 虚拟窗口 + 触底分页"，但界面库移除
                        // `observe_scroll_offsets` 且无替代（本版 ScrollViewer 不
                        // 支持 element_ref、也不暴露滚动事件），effect 早已删除。
                        // 虚拟化：当前滚动 offset 驱动虚拟窗口，只挂载可见窗口
                        // 内的卡片；视口高用 ScrollViewer 报的真实值（首帧回退
                        // 窗口内高）。
                        feed_scroll,
                        virtual_viewport_h(feed_viewport_h, inner_h),
                        feed_pull_visible,
                        // 下拉手势：当前拖动距离 + 逐帧写回的回调。松手判定（越过
                        // 阈值即刷新、否则弹回）在 home.rs 的指针回调里做，刷新走上面
                        // 那条 `on_refresh`，不另开消息。
                        feed_pull_distance,
                        // `home_ui` 要 `impl Fn(f64)`，而 `cx.callback` 给的是
                        // `Callback<f64>`——`Fn` 不是它的父 trait，所以包一层转发。
                        {
                            let setter = set_feed_pull_distance.clone();
                            move |d: f64| {
                                let _ = setter.call(d);
                            }
                        },
                        // 手势起点（跨渲染存活，见 `Root::pull_start` 字段说明）
                        &self.pull_start,
                        home_hover,
                        home_card_handlers,
                        // 分区 tab 选中 PGC 项时用它当内容区（侧栏照旧，见上面
                        // 那段注释）。`None` = 走瀑布流。
                        zone_pgc_body,
                        // 分区浏览：当前选中 rid（渲染期读共享槽快照）+ 切换回调。
                        *self.feed_region.lock().unwrap(),
                        {
                            let pick = cx.callback(|rid: Option<u32>| RootMsg::SetRegion(rid));
                            move |rid: Option<u32>| {
                                let _ = pick.call(rid);
                            }
                        },
                    ),))
                    .into();
                feed_grid
            }
            Route::Search(keyword) => {
                // 渲染路径持锁传引用（hover/加载重渲染不 clone 结果列表）
                let search_items_guard = search_items.lock().unwrap();
                // 热搜榜 / 搜索历史同样持锁借用（见下方 search_ui 调用处注释）
                let hot_guard = search_hot.lock().unwrap();
                let history_guard = search_history_cell().lock().unwrap();
                // 忙态快照：只读一次。这里**不写任何共享槽**——此前在本处写
                // `search_loading = search_busy` 是渲染函数改共享状态，而且那是
                // 一份与 `search_busy` 恒等的镜像槽；现在只把 `search_busy`
                // 本身当作唯一忙态 Arc 交给 search_ui（它读的就是同一个格子）。
                let search_busy_now = *search_busy.lock().unwrap();
                // 搜索页诊断日志（节流 500ms，与上面 [route] 同款写法）：
                // hover / 滚动 / 输入都会重渲染，无节流时每秒几十条 diag 进无界
                // channel，写线程还逐行 flush——日志本身成了滚动卡顿的来源。
                // START / DONE 是同一次渲染的一对，共用本拍判定（要么都打、
                // 要么都不打）。
                let search_log = {
                    static SEARCH_LOG_AT_MS: AtomicU64 = AtomicU64::new(0);
                    let now = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|d| d.as_millis() as u64)
                        .unwrap_or(0);
                    if now.saturating_sub(SEARCH_LOG_AT_MS.load(Ordering::Relaxed)) >= 500 {
                        SEARCH_LOG_AT_MS.store(now, Ordering::Relaxed);
                        true
                    } else {
                        false
                    }
                };
                if search_log {
                    diag(format!(
                        "[render] Search START kw={keyword:?} items={} mut_loading={} err={}",
                        search_items_guard.len(),
                        search_busy_now,
                        search_error.lock().unwrap().is_some(),
                    ));
                }
                let search_page_el: View = ui::page::search::search_ui(
                    keyword.clone(),
                    // 输入框的声明值 = 用户此刻的真实输入（search.rs 的 pending cell）。
                    // `AutoSuggestBox.Text` 是受控属性，声明值和控件内容不一致就会被
                    // 立刻拨回；这里恒传空串时，用户敲进去的字每拍都被清掉，IME
                    // 组合期间还会把进程带崩。详见 `ui::page::search::pending_input`。
                    ui::page::search::pending_input(),
                    {
                        // 输入变化：仅更新本地 state（不触发网络，避免打断 IME 中文）
                        let set_input = set_search_input.clone();
                        move |s: String| {
                            let _ = set_input.call(s);
                        }
                    },
                    {
                        // 提交搜索：推历史、回写关键词、重置分页、跳搜索页。
                        // 注意：绝不 set_input 回写搜索栏 value！TextBox 渲染 SetText
                        // 会打断正在进行的 IME 组合（微信输入法打中文时点按钮/热词 →
                        // WinRT stowed exception 崩溃，WER 异常 88000fa8，加载模块
                        // msctf.dll / textinputframework.dll）。搜索栏完全非受控：
                        // tree value 恒定 → reconcile 判定无变化 → 不 SetText，
                        // 用户输入保留在控件内部，由用户自己编辑。
                        let set_keyword = set_search_keyword.clone();
                        let set_page = set_search_page.clone();
                        let set_route = set_route.clone();
                        move |raw: String| {
                            let kw = raw.trim().to_string();
                            if kw.is_empty() {
                                return;
                            }
                            diag(format!("[search] submit \"{kw}\""));
                            search_history_push(&kw);
                            // 先标记 Loading（忙槽在 SearchRun 里置位，早于请求发出）
                            // → 渲染时忙态=true（`search_busy`，即交给 search_ui
                            // 的同一份忙态）→ ScrollViewer 复用旧 offset 触发
                            // ViewChanged 时 on_view_changed 有连发保护，
                            // 不会在无保护窗口反复 load_more（首页有 fire Loading
                            // 保护，搜索此前缺失）。
                            let _ = set_keyword.call(kw.clone());
                            let _ = set_page.call(1);
                            let _ = set_route.call(Route::Search(kw));
                        }
                    },
                    search_kind,
                    &search_items_guard,
                    *search_total.lock().unwrap(),
                    search_page,
                    search_error.lock().unwrap().clone(),
                    search_busy_now,
                    // ⚠️ 滚动观察锚点已删（2026-10-24），理由同首页：界面库移除
                    // `observe_scroll_offsets` 且无替代，触底自动翻页暂无触发源。
                    // 加载中共享状态（"加载更多"按钮回调同步读它防连发）：
                    // 直接用 `search_busy` 本身，不再另立镜像槽。
                    search_busy.clone(),
                    // 热搜/历史持锁借用（不 clone 整表）：两个 20 条 String 表，
                    // 搜索页每次重渲染（hover/滚动/输入都会触发）克隆一遍纯属浪费。
                    &hot_guard,
                    &history_guard,
                    // 历史区折叠状态 + 操作回调（删除/清除后 bump → 重渲染读最新 cell）
                    search_history_collapsed,
                    {
                        // 折叠/展开历史 chips
                        let set_collapsed = set_search_history_collapsed.clone();
                        let bump = set_search_history_bump.clone();
                        move || {
                            let _ = set_collapsed.call(!search_history_collapsed);
                            let _ = bump.call(search_history_bump + 1);
                        }
                    },
                    {
                        // 全部清除历史
                        let bump = set_search_history_bump.clone();
                        move || {
                            diag("[search] clear history");
                            search_history_clear();
                            let _ = bump.call(search_history_bump + 1);
                        }
                    },
                    {
                        // 删除单条历史
                        let bump = set_search_history_bump.clone();
                        move |idx: usize| {
                            diag(format!("[search] remove history #{idx}"));
                            search_history_remove(idx);
                            let _ = bump.call(search_history_bump + 1);
                        }
                    },
                    {
                        // 切分类 tab：重置页码 → deps(kind, page=1) 变化自动重拉；
                        // 同步跳搜索页（首页顶部 tab 点击也进对应分类）
                        let set_kind = set_search_kind.clone();
                        let set_page = set_search_page.clone();
                        let set_route = set_route.clone();
                        let cur_kw = search_keyword.clone();
                        move |k: SearchKind| {
                            let _ = set_page.call(1);
                            let _ = set_kind.call(k);
                            let _ = set_route.call(Route::Search(cur_kw.clone()));
                        }
                    },
                    {
                        // 点击视频结果 → 打开独立播放窗口（经 window_bus，根 tick 开窗）
                        move |bvid: String| {
                            player::open_player_window(bvid);
                        }
                    },
                    {
                        // 点击直播结果 → 弹窗播放直播间
                        move |room_id: u64| {
                            open_live_window(room_id);
                        }
                    },
                    {
                        // 点击【用户】结果 → 打开 UP 主空间窗口（投稿 / 动态 / 直播）。
                        // 与「我的」页、视频作者入口共用 `open_up_window`：搜索页那一行
                        // 只有一个头像 + 粉丝数，点进去才是能用的界面。
                        move |mid: u64| {
                            open_up_window(mid);
                        }
                    },
                    {
                        // 点击【番剧】/【影视】结果 → 打开 PGC 详情窗口（剧集表 /
                        // 评分 / 简介 / 演职人员 / 追番；每话点开进播放窗口）。
                        // 与「用户」同上：结果行只是一个封面 + 标题，点进去才是界面。
                        move |season_id: u64| {
                            open_pgc_window(season_id);
                        }
                    },
                    {
                        // 点击【专栏】结果 → 打开阅读窗口（标题 / 作者 / 正文含图片 /
                        // 阅读点赞数）。正文 HTML 与 opus 富文本两种形态都支持。
                        move |cvid: i64| {
                            open_article_window(cvid);
                        }
                    },
                    {
                        // 热搜词 / 历史点击 → 直接发起搜索。同样不回写输入框 value
                        //（见提交分支注释：SetText 打断 IME 组合 → stowed exception 崩溃）。
                        let set_keyword = set_search_keyword.clone();
                        let set_page = set_search_page.clone();
                        let set_route = set_route.clone();
                        move |w: String| {
                            let kw = w.trim().to_string();
                            if kw.is_empty() {
                                return;
                            }
                            diag(format!("[search] word \"{kw}\""));
                            search_history_push(&kw);
                            let _ = set_keyword.call(kw.clone());
                            let _ = set_page.call(1);
                            let _ = set_route.call(Route::Search(kw));
                        }
                    },
                    {
                        // 滚动触底加载更多：append 模式（replace=false → effect 里 extend）。
                        let set_page = set_search_page.clone();
                        let set_replace = search_replace.clone();
                        move || {
                            *set_replace.lock().unwrap() = false;
                            let _ = set_page.call(search_page + 1);
                        }
                    },
                    {
                        // 分页栏跳转：整页替换当前结果（replace=true → effect 里清空
                        // 后写入，避免与旧结果拼接错位）。页码越界由 UI 按钮 enabled
                        // 约束，这里只保下限。
                        let set_page = set_search_page.clone();
                        let set_replace = search_replace.clone();
                        move |p: u32| {
                            diag(format!("[search] goto page {p}"));
                            *set_replace.lock().unwrap() = true;
                            let _ = set_page.call(p.max(1));
                        }
                    },
                    search_hover,
                    {
                        let set = set_search_hover.clone();
                        move |h: Option<usize>| {
                            let _ = set.call(h);
                        }
                    },
                );
                if search_log {
                    diag("[render] Search DONE");
                }
                search_page_el
            }
            Route::Live => {
                // 列数随窗口宽度连续自适应（同首页）：内容区宽 = 窗口客户区宽
                // - 导航栏 200 - scroll_viewer 内边距 32 - 滚动条 ~12；卡片最大宽
                // 240（列间距 16）。直播封面 16:9，随列宽变化。col_w 由上方去抖提供。
                let cover_height = col_w / 16.0 * 9.0;
                // 渲染路径持锁借用（不 clone 整表）：直播列表随分区可达数百条，
                // 滚动虚拟化窗口每帧 on_scroll 都触发重渲染，旧实现每次把整表
                // 连同全部 String 深拷贝一遍。guard 存活到本分支结束。
                // （先取它再做缓存清理：清理要按"当前列表长度"做守卫，顺带避免
                // 重复加锁；锁序也与 live_list_ui 内部"先 rooms 后 handlers"一致。）
                let live_items = live_rooms.lock().unwrap();
                // 直播卡片事件回调缓存死键惰性清理（切换分区后旧 room_id 残留）：
                // **只在"缓存比列表还长"时才建 alive 集合 + retain**——否则每帧
                // 无条件做一次 O(n) 堆分配 + 全表扫描，一个死键都没有也照做
                //（首页同款逻辑有这个长度守卫，直播分支漏了）。
                {
                    let cache = live_handlers.clone();
                    let mut map = cache.lock().unwrap();
                    if map.len() > live_items.len() {
                        let alive: HashSet<u64> = live_items.iter().map(|i| i.room_id).collect();
                        map.retain(|k, _| alive.contains(k));
                    }
                }
                // **持锁借用**（与上面 `live_items` 同款）：`live_list_ui` 的 `tabs` 形参本就是
                // 切片签名，旧实现却每次渲染把整张分区表（13 条 × 2 个 String）
                // 深拷贝一遍。虚拟化滚动每帧触发重渲染 ⇒ 每帧一次整表拷贝。
                let live_tabs_guard = live_tabs.lock().unwrap();
                let live_tabs_snapshot: &[LiveAreaTab] = &live_tabs_guard;
                let live_error_snapshot = live_error.lock().unwrap().clone();
                // 忙态 + "首屏请求是否已发起"快照（每帧读一次当前值即可）：
                // `live_list_ui` 用它把"加载中 / 请求结束但没内容 / 失败"三态分开
                //——旧实现只看 `items.is_empty() && error.is_none()`，把"空且不忙"
                // 也当成加载中（后台任务被拒绝时 error 根本没人填）→ 空列表永远转圈。
                // `live_init`（首屏请求是否已发起）用于区分本路由首帧：首帧跑在
                // `live-first-load` effect 之前，busy 仍是 false。
                let live_busy_now = *self.live_busy.lock().unwrap();
                let live_requested = *live_init.lock().unwrap();
                // 按 room_id 缓存稳定卡片回调（同首页 home_card_handlers）：三个
                // Callback 只构建一次，跨渲染复用同一 Rc（Callback PartialEq 是
                // Rc::ptr_eq 或 identity 相等）→ 省掉每张卡每次的闭包构造与
                // `SetRoutedCallback` 表替换。注意这**不是**"跳过 diff"：reactor
                // 不存在 `can_skip_update`，"未变化子树跳过 reconcile"本身没实现。
                let live_card_handlers = {
                    let cache = live_handlers.clone();
                    let set_hover = set_live_hover.clone();
                    move |room_id: u64| -> ui::page::live::LiveHandlers {
                        let mut map = cache.lock().unwrap();
                        if let Some(h) = map.get(&room_id) {
                            return h.clone();
                        }
                        let tapped = Callback::<()>::new(move |()| {
                            diag(format!("[live] 点击直播卡片 room_id={room_id}，直接弹窗"));
                            open_live_window(room_id);
                        });
                        let set = set_hover.clone();
                        let entered = Callback::<PointerEventInfo>::new(move |_| {
                            let _ = set.call(Some(room_id));
                        });
                        let set = set_hover.clone();
                        let exited = Callback::<()>::new(move |()| {
                            let _ = set.call(None);
                        });
                        let h = (tapped, entered, exited);
                        map.insert(room_id, h.clone());
                        h
                    }
                };
                Grid::new()
                    .columns([GridLength::STAR])
                    .rows([GridLength::STAR])
                    .children((ui::page::live::live_list_ui(
                        cols,
                        cover_height,
                        &live_items,
                        live_error_snapshot,
                        // 列表非空时的翻页失败会在 tab 栏下方渲染紧凑错误条，
                        // 这两项决定"列表为空时"是加载中还是真没内容。
                        live_busy_now,
                        live_requested,
                        live_tabs_snapshot,
                        live_cur,
                        {
                            // 切换分区：更新共享槽 + 重置页码/列表 → fire 重拉。
                            let set = set_live_cur.clone();
                            let cur_ref = live_cur_ref.clone();
                            let page = live_page.clone();
                            let has_more = live_has_more.clone();
                            let rooms = live_rooms.clone();
                            let error = live_error.clone();
                            let fire = fire_live.clone();
                            move |tab: i32| {
                                if tab == *cur_ref.lock().unwrap() {
                                    return; // 同 tab 忽略
                                }
                                *cur_ref.lock().unwrap() = tab;
                                *page.lock().unwrap() = 1;
                                *has_more.lock().unwrap() = true;
                                // 清空旧列表 → 内容区进入 loading 态
                                rooms.lock().unwrap().clear();
                                error.lock().unwrap().take();
                                // **先 fire 再 set**：两条消息入队顺序决定渲染顺序。
                                // `fire()` 让 `LiveFire` 在 `update` 里把忙槽置位，
                                // `set(tab)` 才是触发重渲染的状态变更——反过来则会
                                // 出现"列表已清空、忙槽还没置位"的一拍，那一拍在
                                // `live_list_ui` 里落进"不忙且空"的中性态，用户会看到
                                // 一闪而过的"暂时没有直播内容"。拉取读的是 `cur_ref`
                                //（上面已同步写好），与消息顺序无关。
                                fire();
                                let _ = set.call(tab);
                            }
                        },
                        live_hover,
                        live_card_handlers,
                        // ⚠️ 滚动观察锚点已删（2026-10-24），理由同首页。
                        live_scroll,
                        // 视口高：ScrollViewer 真实值（首帧回退窗口内高），同首页
                        virtual_viewport_h(live_viewport_h, inner_h),
                        {
                            let fire = fire_live.clone();
                            move || fire()
                        },
                    ),))
                    .into()
            }
            Route::Me => {
                if !logged_in {
                    // 未登录：居中登录引导（点击弹登录窗）
                    ui::page::me::login_prompt({
                        let set_open = set_login_open.clone();
                        move || {
                            let _ = set_open.call(true);
                        }
                    })
                } else {
                    // 已登录：完整"我的"页（身份卡 + 历史 / 收藏 / 收藏详情 / 稍后再看）。
                    // 数据源与回调仍是 app.rs 原有的那套共享槽；自己的 UP 空间本体
                    // 走开窗总线（`ui::page::me::me_ui` 的 `on_open_my_space`），见上方
                    // "「我的」页 / UP 空间挂载方式" 注释。
                    // 持锁借用切片（**不再 clone 整表**）：guard 活到本次调用结束，
                    // 冻结的是"这一拍渲染用的快照"。首页/直播早就是这个写法
                    // （`home_list_ui(&feed_items)`），"我的"页此前是唯一漏网的：
                    // ME_HISTORY_CAP=3000、每项 4 个 String → 每次重渲染约 1.2 万次
                    // 堆分配 / 0.5MB 拷贝，而 idle 时任何一次重渲染都会走到这里。
                    // 原来那条 TODO（me_ui 按值收 Vec）已随 `me_ui` 改切片签名消除。
                    let me_folders_guard = me_folders.lock().unwrap();
                    let me_fav_videos_guard = me_fav_videos.lock().unwrap();
                    let me_history_guard = me_history.lock().unwrap();
                    let me_toview_guard = me_toview.lock().unwrap();
                    ui::page::me::me_ui(
                        logged_in,
                        self.me_acct.clone(),
                        me_view,
                        me_folders_guard.as_slice(),
                        me_fav_videos_guard.as_slice(),
                        me_fav_cur.lock().unwrap().1.clone(),
                        me_history_guard.as_slice(),
                        me_cols,
                        me_cover_h,
                        me_history_cursor.lock().unwrap().is_some(),
                        // 分页浏览：页码 + 上一页 / 下一页（**翻页替换**，不累加）。
                        me_history_page,
                        me_fav_page,
                        me_toview_page,
                        {
                            // 上一页：从页缓存里取（游标分页无法倒着走）。
                            let sender = cx.sender();
                            move || {
                                let _ = sender.send(RootMsg::MePagePrev);
                            }
                        },
                        {
                            // 下一页：拉下一页数据并**替换**当前列表。
                            let sender = cx.sender();
                            move || {
                                let _ = sender.send(RootMsg::MePageNext);
                            }
                        },
                        me_toview_guard.as_slice(),
                        me_error.lock().unwrap().clone(),
                        *me_busy.lock().unwrap(),
                        me_hover_idx,
                        {
                            let set = set_me_hover_idx.clone();
                            move |h: Option<usize>| {
                                let _ = set.call(h);
                            }
                        },
                        {
                            let set_open = set_login_open.clone();
                            move || {
                                let _ = set_open.call(true);
                            }
                        },
                        {
                            let set_logged = set_logged_in.clone();
                            move || {
                                let _ = logout();
                                // buvid 补种走网络，放后台线程（见 `spawn_buvid_reseed`）：
                                // 同步做会冻结整个 UI 线程一整个 RTT。
                                spawn_buvid_reseed();
                                let _ = set_logged.call(false);
                            }
                        },
                        {
                            let set_route = set_route.clone();
                            move || {
                                let _ = set_route.call(Route::Settings);
                            }
                        },
                        move |bvid: String| player::open_player_window(bvid),
                        {
                            // 点击收藏夹卡片：同夹再点 = 收起；异夹 = 切换展开并加载
                            let cur = me_fav_cur.clone();
                            let set_req = set_fav_detail_req.clone();
                            let req_now = fav_detail_req;
                            move |id: u64, title: String| {
                                let mut c = cur.lock().unwrap();
                                if c.0 == id {
                                    *c = (0, String::new());
                                } else {
                                    *c = (id, title);
                                }
                                drop(c);
                                let _ = set_req.call(req_now + 1);
                            }
                        },
                        {
                            // 返回概览
                            let set_view = set_me_view.clone();
                            move || {
                                let _ = set_view.call(MeView::Overview);
                            }
                        },
                        {
                            // 重试 / 刷新：递增 me_refresh → "me-load" effect 的 dep
                            // 变化 → 重新拉取三套数据。
                            // 光改共享槽不够：那不会让 Root 变脏 → view 不重跑 →
                            // `use_effect("me-load", (.., *me_refresh.lock()..))` 的
                            // dep 永远不会重新求值，按钮点了完全没有反应。因此顺手
                            // 投一条 `Refresh`——它不改任何 state，只请求 reactor
                            // 重新 view 一次（与后台任务写完共享槽后投 Refresh 同源）。
                            let refresh = me_refresh.clone();
                            let sender = cx.sender();
                            move || {
                                *refresh.lock().unwrap() += 1;
                                let _ = sender.send(RootMsg::Refresh);
                            }
                        },
                        {
                            let set_view = set_me_view.clone();
                            move |v: MeView| {
                                let _ = set_view.call(v);
                            }
                        },
                        // 点身份卡 → 打开自己的 UP 空间独立窗口（mid 来自 nav 缓存）
                        move || {
                            if space_mid != 0 {
                                open_up_window(space_mid);
                            }
                        },
                        // 内嵌的「我的空间」视图（`UpWindow` 的内嵌模式）：**由组合根
                        // 构造后注入**，`ui` 层因此不再直接认识 `window` 层——这正是
                        // `ui::page::me ↔ window::up` 那个环的解（me.rs 侧只负责把它
                        // 放进树里原来的位置）。mid 仍取已就绪的登录态（与
                        // `me_ui` 收到的 `acct` 同源同拍）；acct 未就绪时为 None，
                        // 概览页照旧回落到身份卡。
                        self.me_acct.as_ref().map(|u| {
                            View::component::<UpWindow>(
                                UpInput {
                                    mid: u.mid,
                                    embedded: true,
                                    // 内嵌视图的卡片列数完全由这个宽度决定，而组件
                                    // 自己不能订阅 `on_window_size`（Root 已订阅，
                                    // 再注册会 `DuplicateWindowSizeObservation`
                                    // **终止进程**）。所以这里每帧写一次。
                                    // 槽是 `Arc<AtomicU64>`，不是 input 里的数值 ——
                                    // input 是一次性的，宽度是每帧变的连续量。
                                    host_width_slot: Some(self.up_host_width.clone()),
                            })
                        }),
                    )
                }
            }
            Route::Settings => {
                ui::page::settings::settings_ui(
                    *cdn_busy.lock().unwrap(),
                    {
                        let set_version = set_cdn_version.clone();
                        move |names: Vec<String>| {
                            select_multi(&names);
                            let _ = set_version.call(cdn_version + 1); // 即时反馈选中态
                        }
                    },
                    {
                        let set_req = set_cdn_test_request.clone();
                        move || {
                            let _ = set_req.call(cdn_test_request + 1);
                        }
                    },
                    get(),
                    {
                        // 打开「外观」设置窗口。材质 / 浓度 / 透明度 / 边框 / 圆角
                        // 都在那边改，改完由 `appearance::set` 广播回本窗口重绘。
                        move || request(WindowRequest::Appearance)
                    },
                    {
                        // 性能诊断浮层开关（默认关）：读改写 `appearance` 再 `set`。
                        //
                        // `set` 内部已经广播给所有窗口——播放窗口订阅了外观变更
                        // （`PlayerMsg::AppearanceChanged`），所以正在播放的窗口会
                        // **立刻**跟着显隐，不需要重开播放页。
                        //
                        // 这里同时 bump 一次本窗口的版本号：本拍传下去的
                        // `current_appearance` 是渲染时读的旧值，立刻重绘才能让
                        // `ToggleSwitch` 的受控声明值（`is_on`）跟上，否则下一拍
                        // reconcile 会把它拨回旧状态。
                        let set_version = set_cdn_version.clone();
                        move |on: bool| {
                            let mut next = get();
                            next.debug_overlay = on;
                            set(next);
                            let _ = set_version.call(cdn_version + 1);
                        }
                    },
                    prefer_qn,
                    {
                        // 偏好画质切换：持久化 + 更新 state（即时反馈选中态）。
                        // 播放窗口 detail 拉流时从文件读取生效。
                        let set_prefer = set_prefer_qn.clone();
                        let set_version = set_cdn_version.clone();
                        move |qn: u64| {
                            playback::save(qn);
                            let _ = set_prefer.call(qn);
                            let _ = set_version.call(cdn_version + 1);
                        }
                    },
                    // 免登录 1080P：落盘 + bump 版本号让开关即时回显。
                    // 只影响**之后**的取流（已打开的视频不变），所以不需要通知
                    // 播放窗口。
                    playback::no_login_1080p(),
                    {
                        let set_version = set_cdn_version.clone();
                        move |on: bool| {
                            playback::set_no_login_1080p(on);
                            let _ = set_version.call(cdn_version + 1);
                        }
                    },
                    // 默认视频编码：落盘 + bump 版本号让下拉即时回显。同上，
                    // 只影响**之后**的取流；正在播的视频用控制栏按钮切。
                    playback::codec(),
                    {
                        let set_version = set_cdn_version.clone();
                        move |c: crate::model::Codec| {
                            playback::set_codec(c);
                            let _ = set_version.call(cdn_version + 1);
                        }
                    },
                    // 明暗主题三态：写进 `appearance` 再 `set`。
                    //
                    // `set` 内部会广播给**所有**窗口（订阅者列表），所以播放/直播/
                    // UP 窗口会立刻跟着换配色，不必重开。而配色真源
                    // `ui::kit::*` 是每次调用现算的，缺的只是"已渲染的元素不会
                    // 自己重新声明颜色"——那正是这次广播要解决的。
                    //
                    // 这里还额外 bump 一次本窗口版本号：本拍传下去的 `theme_mode`
                    // 是渲染时读的旧值，立刻重绘才能让 ComboBox 的受控选中值跟上。
                    get().theme,
                    {
                        let set_version = set_cdn_version.clone();
                        move |mode: crate::prefs::appearance::ThemeMode| {
                            let mut next = get();
                            next.theme = mode;
                            set(next);
                            let _ = set_version.call(cdn_version + 1);
                        }
                    },
                    // ===== 主题色 / 音质偏好 =====
                    accent_argb(),
                    {
                        // 强调色切换（预设色块/选色盘）：持久化 + 立即生效
                        let set_version = set_cdn_version.clone();
                        move |argb: u32| {
                            set_accent(argb);
                            let _ = set_version.call(cdn_version + 1);
                        }
                    },
                    // 音质偏好：传 state（与 prefer_qn 同款；state 由持久化恢复、切换时同步写盘）
                    audio_qn,
                    {
                        // 音质偏好切换：持久化 + 即时反馈
                        let set_aq = set_audio_qn.clone();
                        let set_version = set_cdn_version.clone();
                        move |aq: u64| {
                            audio::save(aq);
                            let _ = set_aq.call(aq);
                            let _ = set_version.call(cdn_version + 1);
                        }
                    },
                    // ===== 空降助手（SponsorBlock）=====
                    snapshot(),
                    {
                        let set_version = set_cdn_version.clone();
                        move |s: Settings| {
                            sponsorblock::save(s);
                            let _ = set_version.call(cdn_version + 1);
                        }
                    },
                    // ===== 首页推荐算法：传 state（由持久化恢复、切换时同步写盘）=====
                    feed_mode_state,
                    {
                        let set_mode = set_feed_mode_state.clone();
                        let set_version = set_cdn_version.clone();
                        move |m: u8| {
                            save_u8(m);
                            let _ = set_mode.call(m);
                            let _ = set_version.call(cdn_version + 1);
                        }
                    },
                    // ===== 弹幕合并（core::danmaku_merge）=====
                    //
                    // 传值 + 回调：本页只渲染。`save_merge` 除了落盘还会**递增
                    // 进程内的合并版本号**——播放窗口的 500ms 轮询据此发现变化，
                    // 用内存里的原始弹幕重新合并一次（改完设置立刻生效，不需要
                    // 重开视频）。`load_merge` 每次渲染读一次文件（与
                    // `sponsorblock::snapshot` 同款），保证切走再回来是磁盘真值。
                    load_merge(),
                    {
                        let set_version = set_cdn_version.clone();
                        move |m: DanmakuMergeSettings| {
                            save_merge(&m);
                            let _ = set_version.call(cdn_version + 1);
                        }
                    },
                )
                .into()
            }
            Route::About => ui::page::settings::about_ui({
                let set_route = set_route.clone();
                move || {
                    let _ = set_route.call(Route::Settings);
                }
            }),
            Route::Season(season_type_ref) => {
                // `match &route` 让载荷是引用；下游全按值用（`pgc_ui` 收 `i32`、
                // `HashMap` 的 key 要 `i32`），所以这里解一次引用。
                let season_type = *season_type_ref;
                // 渲染期读一次该 season_type 的槽快照。克隆而非持锁传引用：PGC
                // 页**不参与虚拟化**（全榜约 100 条，一次性建树），克隆 100 个
                // 小结构比给整页生命周期套一把锁简单得多，也不用担心渲染中途
                // 后台任务回填时被观察到半更新状态。
                let cards = self
                    .season_cards
                    .lock()
                    .unwrap()
                    .get(&season_type)
                    .cloned()
                    .unwrap_or_default();
                let days = self
                    .season_days
                    .lock()
                    .unwrap()
                    .get(&season_type)
                    .cloned()
                    .unwrap_or_default();
                let err = self
                    .season_error
                    .lock()
                    .unwrap()
                    .get(&season_type)
                    .cloned();
                let busy = self
                    .season_busy
                    .lock()
                    .unwrap()
                    .get(&season_type)
                    .copied()
                    .unwrap_or(false);
                let requested = self
                    .season_init
                    .lock()
                    .unwrap()
                    .get(&season_type)
                    .copied()
                    .unwrap_or(false);
                let has_more = self
                    .season_has_more
                    .lock()
                    .unwrap()
                    .get(&season_type)
                    .copied()
                    .unwrap_or(true);
                let busy_more = self
                    .season_more_busy
                    .lock()
                    .unwrap()
                    .get(&season_type)
                    .copied()
                    .unwrap_or(false);
                ui::page::pgc_rank::pgc_ui(
                    &days,
                    &cards,
                    // 与首页瀑布流同一套可用宽（`content_w`），列数才和首页
                    // 视觉一致；减去 PGC 页自己那 32 DIP 内边距。
                    (content_w - 32.0).max(200.0),
                    season_type,
                    err,
                    busy,
                    requested,
                    has_more,
                    busy_more,
                    // ⚠️ 滚动观察锚点已删（2026-10-24），理由同首页；那段
                    // `use_effect("season-scroll-observe")` 也早已不在。
                    {
                        // 点卡片进已有的 PGC 详情窗口（season_id）。
                        move |season_id: u64| {
                            crate::window::pgc::open_pgc_window(season_id);
                        }
                    },
                )
            }
        };
        // 页面级 key（旧 `.with_key("page:xxx")`）：新版 `.with_key` 已删除，
        // 等价写法是把页面包进 keyed fragment —— key 仍按路由取，reconciler
        // 因此能把"换页"识别为替换而非就地 diff（旧注释：避免首页重影搜索内容）。
        //
        // 换页淡入就挂在这一层：`Border` 是**全站唯一支持 `opacity_transition` 的
        // 元素**（reactor 只对 `Border` 暴露 `UIElement.OpacityTransition`，见
        // `native/winui/generated.rs` 的 `BorderOpacityTransition` 分支），所以页面
        // 内容必须包进一个 Border 才有隐式透明度补间。key 变化 → 这层 Border 连同
        // 页面一起被替换 → 它以 `opacity = page_fade`（换页那一拍 = 0）挂载，下一拍
        // `RootMsg::PageFadeIn` 只改 opacity 一个属性，WinUI 组合层就把 0→1 补间出来。
        // 时长**不写死在这里**：`kit::motion(MotionRole::Page)` 读「外观」里的动画
        // 档位（标准档 150ms；档位设成「关闭」时它返回 `None` → 这里不挂过渡，
        // `begin_page_fade` 也不会复位 → 换页直接硬切）。
        // 同 tag 内重渲染时 key 不变、Border 复用、opacity 恒为 1 → 不重放动画。
        // Stretch 必须显式写：NavigationView 的 Content 区只有一层 ContentPresenter，
        // 包裹层一旦收缩到内容尺寸，页面里的 ScrollViewer 就没了有限高约束。
        // ⚠️ 迁移：新版没有 `View::keyed_fragment`，改由 Grid 承载——**不能用
        // StackPanel**：它沿垂直方向给子元素无限高约束，Content 区会塌陷、页面里的
        // ScrollViewer 失去有限高（见下方顶栏 tab 那段的说明）。Grid 的 Star 行
        // 给的是"填满且有限高"，与原 fragment 的语义等价。
        let page: View = Grid::new()
            .columns([GridLength::Star(1.0)])
            .rows([GridLength::Star(1.0)])
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Stretch)
            .keyed_children([KeyedView::new(
                selected_tag.clone(),
                Border::new()
                    // ⚠️ **换页淡入暂时停用**（2026-09-14 用户实测：启动后整窗黑屏 +
                    // UI 线程无响应，日志显示首页只渲染了一帧 `render 14.36ms/帧 ×
                    // 1帧/s` 就再无活动，而本轮唯一动到渲染根路径的改动就是这里）。
                    // 现在只声明 `opacity`（值恒为 1，见 `begin_page_fade`），
                    // **不挂 `opacity_transition`** —— 没有隐式过渡就不会出现"元素以
                    // 0 挂载后停在那里"的中间态。等动画专项复核给出安全实现后再恢复。
                    .opacity(self.page_fade)
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .vertical_alignment(VerticalAlignment::Stretch)
                    .content(content),
            )])
            .into();

        // ★ 顶栏 tab（直播 / 推荐 / 热门 / 分区 / 番剧 / 影视）。
        //
        // **它与左侧 NavigationView 的导航栏是两层**：导航栏切"去哪个页面"
        // （首页/搜索/直播/我的/设置），这一排切"看哪一路内容"。两者共存 ——
        // 与 PiliNara 一致（它的导航栏是 首页/动态/我的，顶栏另有这六个）。
        //
        // ⚠️ 两个"必须在哪一层"的约束，都踩过：
        // 1. **必须在 keyed fragment 之外**（即所有路由之外）。写进 `Route::Home`
        //    分支里的话，直播/番剧/影视三个页面一条 tab 都看不到（用户实测）；
        //    而且番剧↔影视共用一个 "season" tag，放进 fragment 里会跟着页面一起
        //    被替换重建，切一次闪一次。
        // 2. **必须在页面的 Star 行之上**（`Auto` 行）。页面里的 ScrollViewer
        //    需要有限高约束：放 `Auto` 行会让它拿到无限高、滚动范围直接消失。
        // 画不画由 `home_tab_bar` 自己按路由白名单决定（搜索/我的/设置不画：
        // 那些页面各有自己的标题与操作区）。
        let tab_bar = home_tab_bar(&route, self.home_tab, &set_route, &set_tab);
        let content: View = Grid::new()
            .columns([GridLength::Star(1.0)])
            .rows([GridLength::Auto, GridLength::Star(1.0)])
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Stretch)
            .children((
                Border::new().grid_row(0).grid_column(0).content(tab_bar),
                Border::new().grid_row(1).grid_column(0).content(page),
            )).into();

        // 导航项：新版 `NavViewItem` 已删除 → `NavigationViewItem::new()` +
        // `.slot(NavigationViewItemSlot::Icon, SymbolIcon::new().symbol(..))`；
        // 选中态不再由 `NavigationView::selected_tag` 指定（该 API 不存在），
        // 改为逐项 `.is_selected(tag == selected_tag)`，事件走
        // `on_selected_tag_changed`（payload 是 Option<String>）。
        // 注意：`NavigationViewItem` 的槽位方法（`slot`/`slots`）会消费 builder
        // 并返回 View，必须最后调用。
        let nav_item = |label: &str, symbol: Symbol, tag: &'static str| -> KeyedView {
            KeyedView::new(
                tag,
                NavigationViewItem::new()
                    .tag(tag)
                    .is_selected(selected_tag == tag)
                    .content(label)
                    .icon(Icon::symbol(symbol)),
            )
        };
        let menu_items = vec![
            nav_item("首页", Symbol::Home, "home"),
            // 搜索独立入口：点击即进入搜索页。`on_selected_tag_changed` 走的是
            // NavigationView 的 SelectionChanged（选中项变化才触发），所以
            // **每次从别的页面切进来**都会落到搜索首页（走 `RootMsg::SearchHome`：
            // 空关键词 = 搜索首页 tab + 热搜 + 历史），不再带上上次的关键词。
            // 结果页 → 搜索首页的"返回"入口需要 search.rs 侧加按钮（复用同一条
            // SearchHome 消息），见该消息的说明。
            nav_item("搜索", Symbol::Find, "search"),
            nav_item("直播", Symbol::Video, "live"),
            nav_item("我的", Symbol::Contact, "me"),
            nav_item("设置", Symbol::Setting, "settings"),
            // 关于：独立导航项（WinUI Gallery 同款位置——导航末尾）
            nav_item("关于", Symbol::Help, "about"),
        ];

        // 自定义标题栏 + NavigationView 主体 + FPS 面板（右下角）
        // 必须用 grid 双行（Auto/STAR）而非 vstack：vstack 沿垂直方向给子元素无限
        // 高度约束，NavigationView 高度=内容高度 → Content 区塌陷 → ScrollViewer
        // 被内容撑开、scrollable=0，首页永远滚不动。STAR 行给有限高约束，NavigationView
        // 填满窗口剩余高度，Content 区内的 ScrollViewer 才能滚动/分页。
        // 属性/槽位一律在 `.children(..)` 之前挂：新版 builder 的 `children()` /
        // `slot()` 会消费 builder 并返回 `View`。
        // 内容区让材质透出来。
        //
        // NavigationView 默认模板把 Content 底画成一层半透明的
        // `NavigationViewContentBackground`，它盖住整个客户区——材质就算生效也只在
        // 标题栏一条缝里看得见，这是"切换四种材质毫无区别"的直接原因。模板通过本
        // 元素的资源查找链解析这个键，所以覆写它即可；材质不可用时保持原样，
        // 让系统主题底显示出来。
        //
        // 判据直接走 `material_is_live()`（不再单独取一个 `transparent_content`：
        // 曾经有两个同名判据的变量分别存在，内容区改了而卡片没改，就是从这里分叉的）。

        // ★ 覆写值是**全透明**，让材质原样透上来。
        //
        // ## ⚠️ 这里曾经被改成 `0x4D` + 中性色，已回退（2026-10-06）
        //
        // 那次改动的理由是照抄 BiliDesk 的 `AppBackgroundBrush`（`0x4D` + `#202020`
        // 深 / `0x4D` + `#ECEDEF` 浅，`ThemeService.cs:499`），想让内容区有一层稳定
        // 基底、不至于"发飘"。**但它把播放器的材质全盖没了** —— 用户截图指出右侧
        // 「相关视频 / 评论」栏与左下简介框变成不透明，而改动前是透的。
        //
        // 根因与 `kit::card_bg` 那次是同一个：那个推理只考虑了**主窗口**的布局，
        // 忘了播放器是同一个窗口壳，`NavigationView` 的内容底会一路铺到播放器
        // 侧栏底下。于是"给主窗口加一层基底"变成了"给所有面板加一层基底"。
        //
        // 教训：**全局半透明底色是可见度最高的一类改动** —— 它看起来只改了一个
        // 资源键，实际影响窗口里每一个元素。要动它必须实机截图比对，不能只照抄
        // 别的项目的取值。
        // ⚠️ 新版 `resource_overrides()` 只收 `ResourceOverrides`（不再收 `Option`），
        // 所以"材质不可用时不覆写"改用**空覆写**表达：没有任何键被改写，等价于不覆写。
        let content_bg_override = if get().material_is_live() {
            ResourceOverrides::new().set(
                "NavigationViewContentBackground",
                Color {
                    a: 0,
                    r: 0,
                    g: 0,
                    b: 0,
                },
            )
        } else {
            ResourceOverrides::new()
        };

        let main_content: View = Grid::new()
            .columns([GridLength::STAR])
            .rows([GridLength::Auto, GridLength::STAR])
            // 内容区中性底色由上面的 `content_bg_override` 决定（见那里的说明）。
            .children((
                TitleBar::new()
                    .title("Bili-rs")
                    .is_back_button_visible(false)
                    .grid_row(0),
                NavigationView::new()
                    .pane_title("Bili-rs")
                    .pane_display_mode(NavigationViewPaneDisplayMode::Left)
                    .open_pane_length(200.0)
                    .is_settings_visible(false)
                    .is_back_button_visible(NavigationViewBackButtonVisible::Collapsed)
                    // 没有 Header 槽位时关掉常驻表头，否则内容区上方会留一块
                    // 空表头（官方 gallery shell.rs 同款设置）。
                    .always_show_header(false)
                    .resource_overrides(content_bg_override)
                    // `IsPaneOpen` 是受控属性：必须每次渲染声明 + 用反馈事件回写
                    // state，否则汉堡按钮切换后 Pane 宽度与菜单项视觉会脱节
                    // （左侧空白、只剩图标）。见 `Root::pane_open` 的说明。
                    .is_pane_open(self.pane_open)
                    .on_is_pane_open_changed(cx.callback(RootMsg::SetPaneOpen))
                    .grid_row(1)
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .vertical_alignment(VerticalAlignment::Stretch)
                    .on_selected_tag_changed({
                        let set_route = set_route.clone();
                        // 导航「搜索」= 回搜索首页（热搜榜 + 最近搜索），**不带**上次
                        // 关键词：`search.rs` 只在关键词为空时才渲染搜索首页（它那边
                        // 靠 `Route::Search` 的关键词做这个分支），旧实现把上次的
                        // `search_keyword` 塞进去 → 只要搜过一次就再也回不到热搜页
                        //（关键词只在内存里，重启才恢复）。
                        // 走 `SearchHome` 消息而不是「路由 + 关键词」两条 Set：清
                        // 关键词 / 页码 / 错误是一个原子状态复位，也是结果页那个
                        // "返回搜索首页"按钮将来要复用的同一条入口。
                        // `ViewContext::callback` 要的是 `Fn(T) -> Message`（函数或
                        // 闭包），**不能**直接把枚举变体当函数传（unit 变体不是
                        // 函数项）——包一层闭包，T 取 `()`（调用点是 `.call(())`）。
                        let set_search_home = cx.callback(|_: ()| RootMsg::SearchHome);
                        move |tag: Option<Rc<str>>| {
                            let Some(tag) = tag else { return };
                            let tag = tag.to_string();
                            diag(format!("[nav] selected {tag}"));
                            match tag.as_str() {
                                "home" => {
                                    let _ = set_route.call(Route::Home);
                                }
                                // 空关键词进搜索首页（tab + 热搜 + 历史）：见上方说明
                                "search" => {
                                    let _ = set_search_home.call(());
                                }
                                "live" => {
                                    let _ = set_route.call(Route::Live);
                                }
                                "me" => {
                                    // 重新进入"我的"回到概览（子视图状态保留，再进时展示）
                                    let set_me_view = set_me_view.clone();
                                    let _ = set_me_view.call(MeView::Overview);
                                    let _ = set_route.call(Route::Me);
                                }
                                "settings" => {
                                    let _ = set_route.call(Route::Settings);
                                }
                                "about" => {
                                    let _ = set_route.call(Route::About);
                                }
                                _ => {}
                            }
                        }
                    })
                    .keyed_menu_items(menu_items)
                    .content(content),
            ))
            .into();
        // 首页浮动刷新按钮（仅首页显示，右下角）：点击重置分页回第一页重拉。
        // 叠加在主窗口根 grid（与 FPS 面板同层）——scroll_viewer 上叠放浮动
        // 控件交互不可靠且随滚动区裁剪，根 grid 层固定视口右下角。
        //
        // 「分区」tab 不出这个按钮：分区榜（`ranking/v2`）一次固定 100 条、
        // 没有分页，切分区本身就会重拉，刷新拉到的还是同一批榜单；而分区
        // tab 里的 PGC 项（番剧/影视…）内容走 `spawn_zone_pgc` 通道，这个按钮
        // 触发的 `spawn_feed` 根本碰不到那份数据。
        let home_refresh: View = if matches!(&route, Route::Home) && self.home_tab != HOME_TAB_ZONE {
            // 加载中显示白色转圈（ProgressRing），完成后恢复 ↻——给点击明确的
            // 动画反馈，避免"以为没反应"连点触发多次刷新。
            // 旧写法 `matches!(&feed_mutation, MutationState::Loading)` → 读忙槽
            let loading = *feed_busy.lock().unwrap();
            let inner: View = if loading {
                // TODO(恢复): 旧代码给转圈设白色 foreground；新版 ProgressRing 未
                // 暴露 foreground（LayoutControl 里也没有），先用默认前景色。
                ProgressRing::new()
                    .is_active(true)
                    .is_indeterminate(true)
                    .width(22.0)
                    .height(22.0)
                    .into()
            } else {
                text_block("↻")
                    .font_size(22.0)
                    .foreground(Color {
                        a: 255,
                        r: 0xFF,
                        g: 0xFF,
                        b: 0xFF,
                    })
                    .horizontal_alignment(HorizontalAlignment::Center)
                    .vertical_alignment(VerticalAlignment::Center)
                    .into()
            };
            // 属性必须在 `.content(..)` 之前挂（`content()` 消费 builder 返回 View）
            Border::new()
                .background(Color {
                    a: 255,
                    r: 0xFB,
                    g: 0x72,
                    b: 0x99,
                })
                .corner_radius(24.0)
                .width(48.0)
                .height(48.0)
                .margin(16.0)
                .horizontal_alignment(HorizontalAlignment::Right)
                .vertical_alignment(VerticalAlignment::Bottom)
                // 浮动刷新按钮：**必须用 `on_tapped`**（reactor 的 Tapped 路由事件
                // 仍在：Border/Button/StackPanel/Grid/Image 都有 `on_tapped`，
                // 见 `window/player.rs` 里同一条说明）。不要改成
                // `on_pointer_released`：它在**右键**、以及**按下后拖出控件再松手**
                //（含滚动后抬手）时也会触发 → 浮动刷新按钮会多打一次刷新。
                .on_tapped({
                    let fire = fire_feed.clone();
                    let refresh_flag = feed_refresh.clone();
                    let set_visible = set_feed_pull_visible.clone();
                    let set_distance = set_feed_pull_distance.clone();
                    move || {
                        if loading {
                            // 已经在刷新：本次点击不成立，别把指示器留在停靠位
                            //（下拉手势松手时已经吸附过，这里要一并归零）。
                            let _ = set_distance.call(0.0);
                            return;
                        }
                        *refresh_flag.lock().unwrap() = true;
                        // 显示"正在刷新…"指示器（与下拉手势、分隔卡同一套状态：
                        // 内容不动，指示器滑入到停靠位后转圈，刷新完成收回）。
                        let _ = set_visible.call(true);
                        fire();
                    }
                })
                .content(inner)
                .into()
        } else {
            StackPanel::new().into()
        };
        Grid::new()
            .children((
                main_content,
                home_refresh,
                ui::page::login::login_dialog(ui::page::login::LoginInput {
                    open: login_open,
                    // LoginInput 的两个回调是 `Callback<()>`（不是裸闭包）：
                    // cx.message(..) 返回的 callback 每次调用 clone 消息入队。
                    on_close: cx.message(RootMsg::SetLoginOpen(false)),
                    on_logged_in: cx.message(RootMsg::SetLoggedIn(true)),
                }),
            ))
            .into()
    }
}

/// 应用入口（`main.rs` 调用）：启动根组件 Reactor 应用。
///
/// 直接返回 `App::run_component` 的结果（`windows_core::Result<()>`，与
/// `main` 的返回类型一致）——启动失败（无活动发布、线程池提交失败等）交给
/// main 统一处理，不再在这里 unwrap 崩掉（旧写法是 `..unwrap()`）。
pub fn run() -> windows_core::Result<()> {
    // —— 全局形状 token（控件形状割裂的**根治**位置）——
    //
    // 此前宿主只能对 `Button`/`ToggleButton` 逐个数 `ControlCornerRadius`
    // （见播放页的 `PlayerWindow::control_corner`），而 `ComboBox` / `TextBox`
    // / `Slider` 这些**没有任何圆角入口**的控件永远停在 WinUI 默认的 4px
    // —— 同一条播放控制条上 6px 的按钮紧挨着 4px 的下拉框，用户看到的
    // "有的圆角有的直角"就是这么来的，应用侧无解。
    //
    // `App::theme_resources` 把 token 写进 `Application.Resources` 的自身条目
    // （查找优先级高于合并进来的 `XamlControlsResources`），于是**没被显式设过
    // 圆角的控件全部跟随**。元素级值仍优先，因此各处显式的 `corner_radius(8.0)`
    // （卡片、`kit::chip` 胶囊）不受影响。
    //
    // 取值：控件 6px —— 与播放页控制条、操作栏同一档；浮层 8px —— 与卡片同一档
    // （WinUI `OverlayCornerRadius` 默认也是 8，这里显式声明以免随系统版本漂移）。
    // ⚠️ **全局形状 token 暂缓启用**（2026-09-14 实测定位）。
    //
    // 原先是：
    //     App::theme_resources(ResourceOverrides::new()
    //         .control_corner_radius(6.0)
    //         .overlay_corner_radius(8.0))
    //         .run_component::<Root>(())
    // 目的是让 `ComboBox` / `TextBox` / `Slider` 这些**应用侧无法设置圆角**的控件
    // 也跟随全站 6px（消除"同一条控制条上按钮 6px、紧邻的下拉框 4px"的割裂）。
    //
    // 但它导致**启动即崩**：`%TEMP%\bili-rs-crash.txt` 的调用栈落在
    // `SerializeEffectDescription` → `MsgBlobCreateShared` → `CoreUICallSend`
    // → `CallWindowProcW`（**合成器 / DWM 一侧**），UI 只渲染一帧就随进程消失。
    // 去掉它之后同一份代码完全正常（实测：首页 40 卡片、29fps、进程
    // `Responding=True`、RSS 210MB、无崩溃文件）。
    //
    // 现状（2026-09-14 复核后更新）：**不需要**这条全局注入也能做到统一——
    // `D:\Projects\windows-rs` 侧已把元素级能力补齐：`corner_radius()` 现覆盖
    // Border / Button / Slider / ProgressBar / ToggleSwitch / ToggleButton /
    // ComboBox 共 7 个控件，`resource_overrides()` 覆盖 10 个。于是圆角仍由
    // **应用侧逐处显式声明**，但已经能做到"要么全设、要么不设"：
    // 播放页控制条统一取 `PlayerWindow::CONTROL_RADIUS_PX` = 6px（按钮走
    // `resource_overrides`，下拉框走元素级 `CornerRadius`，两条路径同源同值），
    // 设置页统一取 `CARD_RADIUS` = 8px。
    //
    // 这条全局注入路径在库侧**保留但禁止使用**：`App::theme_resources` 的文档里
    // 已写明实测崩溃现象、调用栈与 `HRESULT 0x80040111`。**不要在应用侧再试一次**。
    App::run_component::<Root>(())
}

/// 主窗口 UI 帧计数（FPS 面板）
static MAIN_UI_FRAMES: AtomicU64 = AtomicU64::new(0);

/// 首页"上次看到这里"刷新时间戳：直接从系统取本地时间 `MM-DD HH:MM`
fn now_break_time() -> String {
    #[repr(C)]
    struct SystemTime {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }
    unsafe extern "system" {
        fn GetLocalTime(lp_system_time: *mut SystemTime);
    }
    let mut t = SystemTime {
        year: 0,
        month: 0,
        day_of_week: 0,
        day: 0,
        hour: 0,
        minute: 0,
        second: 0,
        milliseconds: 0,
    };
    unsafe { GetLocalTime(&mut t) };
    format!("{:02}-{:02} {:02}:{:02}", t.month, t.day, t.hour, t.minute)
}

// ---- 搜索历史（本地文件持久化：static 单例 + 写盘同步）----

fn search_history_path() -> PathBuf {
    data_dir().join("search_history.txt")
}

fn search_history_load() -> Vec<String> {
    read_to_string(search_history_path())
        .ok()
        .map(|s| {
            s.lines()
                .filter(|l| !l.trim().is_empty())
                .map(|l| l.to_string())
                .collect()
        })
        .unwrap_or_default()
}

/// 搜索历史单例（惰性载入；供顶部搜索框下拉空态读取）
fn search_history_cell() -> &'static Mutex<Vec<String>> {
    static CELL: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
    CELL.get_or_init(|| Mutex::new(search_history_load()))
}

/// 记录一条搜索历史（去重置顶 + 上限 20 + 写盘）。UI 线程调用。
fn search_history_push(kw: &str) {
    let kw = kw.trim();
    if kw.is_empty() {
        return;
    }
    let mut h = search_history_cell().lock().unwrap();
    h.retain(|x| x != kw);
    h.insert(0, kw.to_string());
    h.truncate(20);
    let _ = write(search_history_path(), h.join("\n"));
}

/// 删除单条搜索历史（按索引；越界忽略）+ 写盘。UI 线程调用。
fn search_history_remove(idx: usize) {
    let mut h = search_history_cell().lock().unwrap();
    if idx >= h.len() {
        return;
    }
    h.remove(idx);
    let _ = write(search_history_path(), h.join("\n"));
}

/// 清空全部搜索历史 + 写盘。UI 线程调用。
fn search_history_clear() {
    let mut h = search_history_cell().lock().unwrap();
    h.clear();
    let _ = write(search_history_path(), String::new());
}

/// 按 bvid 去重（保留首次出现顺序）。
///
/// 首页瀑布流卡片的 keyed 集合 key 直接取 bvid（`src/ui/page/home.rs` 的
/// `children.push((item.bvid.clone(), ..))`），而上游 `feed_page` 不保证唯一、
/// 刷新分支又会把游标重置回已用区间（`(13, 2)`）——重复 bvid 会撞 reactive
/// keyed 集合的唯一约束（reactor `DuplicateKey`：**整个窗口被关掉**——声明期由
/// `reject_pending_window` 关该窗口的 pump，若它是最后一个窗口则直接退出 UI
/// 线程；运行期直接 `exit_ui_thread()`。**不是"丢一帧"那么轻**），
/// 用户侧表现为同一张卡片出现两次、列表卡住不动。
fn dedup_feed(list: Vec<FeedItem>) -> Vec<FeedItem> {
    // 用 bvid 的 String 副本做索引：`HashSet<&str>` 会把 `list` 借出去，
    // 之后就没法把元素搬进结果集了（元素本身不复制）。
    let mut seen: HashSet<String> =
        HashSet::with_capacity(list.len());
    list.into_iter()
        .filter(|item| seen.insert(item.bvid.clone()))
        .collect()
}

// ===== 后台任务与定时器（非 trait 方法，单独一个 impl 块）=====
// 旧 `trigger.fire(闭包)` 的"后台执行"半边：任务体跑在线程池上
// （`spawn_background` 要求闭包 Send + 'static），完成消息由 update 处理。
impl Root {
    /// 换页淡入的第一拍：把内容区透明度复位到 0，并排一拍定时器到
    /// `RootMsg::PageFadeIn` 把它抬回 1。
    ///
    /// 效果来源是 WinUI 的 `UIElement.OpacityTransition`（隐式动画）：新页内容
    /// 外层 `Border` 以 `opacity = 0` + 当前档位时长的 `opacity_transition` 挂载，
    /// 下一拍同元素只改 `opacity = 1` —— 组合层自己把 0→1 补间出来，不需要逐帧
    /// 渲染（也就不会像 `on_rendering` 那样把整棵树拖进每帧 reconcile）。
    ///
    /// 只在**页面 tag 真的换了**时复位：同一 tag 内的重渲染（首页滚动分页、
    /// hover、每秒 FPS…）若也重放淡入，整页会周期性闪。
    ///
    /// 时长与开关走 [`kit::motion`]：用户在「外观」里把动画档位设成「关闭」时这里
    /// 直接不复位（`page_fade` 保持 1），换页就是硬切——不会有"挂在半透明的页面上
    /// 等一拍"的中间态。
    fn begin_page_fade(&mut self, _cx: &ComponentContext<Self>, _next: &Route) {
        // ⚠️ **暂时停用换页淡入**（2026-09-14 用户实测：启动后整窗黑屏 + UI 线程
        // 无响应，首页只渲染一帧后日志再无输出）。
        //
        // 原实现：内容区包一层 `Border` + `opacity_transition`，换页那一拍把
        // `page_fade` 置 0、排一个 16ms 定时器到 `RootMsg::PageFadeIn` 再抬回 1，
        // 靠 WinUI 的组合层补间出淡入。问题在于**它把整页挂在 0 透明度上等一拍**
        // ——只要那一拍没来（定时器没跑 / UI 线程已忙 / 组合层没把挂载时的
        // opacity 当作"变化"去补间），页面就永久停在不可见。
        //
        // 现在恒等：`page_fade` 保持 1、不排任何定时器。恢复时要先解决
        // "定时器不来如何兜底"这个问题（例如订阅渲染帧回调校验），而不是直接
        // 把这段打开——详见动画专项的结论。
        self.page_fade = 1.0;
    }

    /// 启动 / 续接 tick 自唤醒链：一拍 `set_timeout`，到点在 `update` 里
    /// 消费开窗总线并续下一拍。
    ///
    /// `ComponentTimer` 取出即 Drop（Drop = cancel），所以必须存在字段里；
    /// 续约前先 take() 显式取消上一拍，避免同一时刻存在两条链。
    /// 排下一拍"封面 / 开窗"检查。
    ///
    /// 用 `cx.set_timeout_checked`（reactor 新增）：`decide` 在**到点时于 UI 线程**
    /// 执行，返回 `None` 就**不投递消息、不标脏、不重渲染** —— 链的"最后一拍"
    /// （下载刚结束、已经没有在途封面）不再白跑一次全量 `view()`。
    ///
    /// 三分支：
    /// - 有新封面落盘（`COVER_READY`）→ 投递 `RootMsg::Tick`（消费 + 重渲染，
    ///   并在 Tick 处理里续拍）；
    /// - 还有封面在途 → 也投递：完成信号只能靠这轮轮询发现（`on_done` 在后台
    ///   线程，UI 侧没有跨线程唤醒原语），续拍逻辑在 Tick 处理里；
    /// - 两者都没有 → `None`，链停在这里（下一次由 `window_bus` / `image_cache`
    ///   的唤醒器重新拉起）。
    ///
    /// `COVER_READY` 的 `swap(false)` 放在 `decide` 里是安全的：它只在 UI 线程跑，
    /// 且 `Tick` 处理里仍保留一次 swap 作为"window_bus 唤醒器直接送 Tick"的兜底。
    fn arm_tick(&mut self, cx: &ComponentContext<Self>) {
        if let Some(t) = self.tick_timer.take() {
            t.cancel();
        }
        // ⚠️ 迁移：新版没有 `set_timeout_checked`（旧 API 用 `-> Option<Message>`
        // 表达"到点不投递 = 链自然终止"），`set_timeout` 必须给一条消息，返回
        // `ComponentTimer`（失败用 `is_rejected()` 判）。于是这里**总是**投
        // `Tick`：是否续拍由 `RootMsg::Tick` 处理里那段
        // `cover_ready || in_flight_count() > 0` 决定（判断本来就在那儿），
        // 语义等价；代价只是链终止那一次多投一拍消息（多一次重渲染）。
        let timer = cx.set_timeout(Duration::from_millis(COVER_POLL_MS), RootMsg::Tick);
        if timer.is_rejected() {
            // 定时器创建失败（ThreadPoolTimer 分配失败）：链断在本拍，之后
            // 开窗 / 封面唤醒都收不到 tick —— 留诊断便于定位。
            diag("[tick] 定时器创建失败，tick 链中断");
        } else {
            self.tick_timer = Some(timer);
        }
    }

    /// 武装 resize 去抖自唤醒链的一拍（250ms）。
    ///
    /// **到点才决定要不要唤醒组件**（`set_timeout_checked`）：`decide` 在 UI
    /// 线程上跑，返回 `None` = **不投递消息 = 组件不标脏 = 不重渲染**。
    /// 判据是 `resize_pending` 是否已被事件侧清空：
    ///
    /// - 这 250ms 内又来了尺寸事件 → 事件侧已置位 → 投递 `CommitContentW`
    ///   （真正提交新尺寸）并在处理时续拍下一拍；
    /// - 这 250ms 内没有新事件 → 清位并返回 `None` → **链自然终止**，
    ///   整树重建 0 次。这就是"拖拽期间每帧只置位、松手后提交一次"的实现。
    ///
    /// 语义与旧的"每次尺寸变化重启 250ms 定时器"完全一致（都是在最后一次
    /// 尺寸变化后 250ms 提交），区别只在于**不再为中间每一次尺寸事件付一次
    /// 整树重建**。定时器不可用时退化为立即提交（宁可多排一次也不能让列宽
    /// 永远停在旧值）。
    fn arm_resize_debounce(&mut self, cx: &ComponentContext<Self>) {
        let live_w = (self.inner_size.lock().unwrap().0 - 244.0).max(220.0);
        self.pending_content_w = Some(live_w);
        // ⚠️ 迁移：新版没有 `set_timeout_checked`（旧 API 用 `-> Option<Message>`
        // 表达"到点不投递 = 链自然终止"），`set_timeout` 必须给一条消息、返回
        // `ComponentTimer`。于是这里**总是**投 `CommitContentW`，"期间有没有新的
        // 尺寸事件"改由该消息的处理分支判（`resize_pending` 未置位 → 停链 + 清
        // `chained`，与旧 `None` 分支等价）。
        let timer = cx.set_timeout(
            Duration::from_millis(RESIZE_DEBOUNCE_MS),
            RootMsg::CommitContentW,
        );
        if timer.is_rejected() {
            // 定时器不可用：直接把本次尺寸当"停顿后的最终值"提交，
            // 免得 resize 之后列宽永远停在旧值。
            diag("[resize] 去抖定时器创建失败，直接提交");
            self.resize_pending.set(false);
            // **必须放开 `chained`**：没有定时器就等于没有链，而事件侧看到
            // `chained == true` 就不会再发消息 —— 尺寸事件将永远传不到提交
            // （列宽冻在旧值，且再也起不来）。放开后下一个尺寸事件会重新起链。
            self.resize_chained.set(false);
            self.commit_content_w();
        } else {
            self.resize_timer = Some(timer);
        }
    }

    /// 提交去抖后的 content_w（`CommitContentW` 与"定时器不可用"两条路径共用）。
    fn commit_content_w(&mut self) {
        if let Some(w) = self.pending_content_w.take() {
            // 已在提交值附近（<0.5px）不重复提交，避免无谓重排
            if !self
                .content_w_committed
                .is_some_and(|c| (c - w).abs() < 0.5)
            {
                self.content_w_committed = Some(w);
            }
        }
        // 窗口尺寸记忆：resize 停顿（去抖）之后写一次盘。复用这条去抖路径而不是
        // 另起一个定时器——`WindowResized` 每帧触发，逐帧写盘是真实的磁盘 IO。
        // 值没变（例如只是切换了列宽提交）则不写。
        let size = *self.inner_size.lock().unwrap();
        if self.last_saved_window_size != Some(size) {
            self.last_saved_window_size = Some(size);
            save_window_state(size.0, size.1);
        }
    }

    /// 首页数据源切换（切顶栏 tab / 换分区）时的**整体复位**。
    ///
    /// 复位三样：列表、游标、错误。漏任何一样都会串味：
    /// - 漏列表 → 加载态里先闪出**上一个 tab 的内容**（最糟，用户以为没点动）；
    /// - 漏游标 → 新数据源接着旧页码往后翻，服务端早换了数据源，刷不出内容；
    /// - 漏错误 → 上一轮失败的文案会挂在**新内容**上面（"加载失败"配满屏卡片）。
    ///
    /// 抽出来是因为 `SetRegion` 与 `SetHomeTab` 两处要一模一样的复位——写两遍
    /// 的话，加一样东西时一定会漏一处（且漏的那处不会立刻暴露）。
    fn reset_feed_state(&self) {
        *self.feed.lock().unwrap() = Vec::new();
        *self.feed_cursor.lock().unwrap() = (1, 1);
        *self.feed_refresh.lock().unwrap() = false;
        *self.feed_break_time.lock().unwrap() = None;
        *self.feed_error.lock().unwrap() = None;
    }

    /// PGC 页（番剧 / 影视）榜单拉取。
    ///
    /// 走 `spawn_background_with_rejection`（UI 线程绝不碰网络），三态槽按
    /// `season_type` 分开存（见字段说明）。
    ///
    /// ⚠️ **不做触底分页**：`/pgc/web/rank/list` 一次返回全榜（实测
    /// `season_type=1` 给 99 条），没有"下一页"，再拉一次拿到的还是同一批。
    fn spawn_season(&self, cx: &ComponentContext<Self>, season_type: i32) {
        let cards = self.season_cards.clone();
        let days = self.season_days.clone();
        let err = self.season_error.clone();
        let busy = self.season_busy.clone();
        let init = self.season_init.clone();
        let page_cell = self.season_page.clone();
        let more_cell = self.season_has_more.clone();
        // 首屏：页码复位、列表清空、`has_next` 置真（先假设有，拉回来再判）。
        page_cell.lock().unwrap().insert(season_type, 1);
        more_cell.lock().unwrap().insert(season_type, true);
        cards.lock().unwrap().remove(&season_type);
        busy.lock().unwrap().insert(season_type, true);
        cx.spawn_background(
            move |_cancel| {
                // 时间表失败**不**记进错误槽：UI 上时间表与索引库是两块独立内容，
                // 时间表挂了就该是"那条不画"，而不是让整页顶一条错误条。
                //
                // ⚠️ 必须用 `match` 而不是 `if let Ok(..) = .. else if let Err(..)`
                // ——后者在 Err 分支会把 `index_page` **再调一次**（等于每次失败
                // 都发两遍请求）。
                match api::season_rank::index_page(season_type, 1) {
                    Ok(list) => {
                        cards.lock().unwrap().insert(season_type, list);
                        err.lock().unwrap().remove(&season_type);
                    }
                    Err(e) => {
                        err.lock().unwrap().insert(season_type, e);
                    }
                }
                // 时间表：影视没有（`has_timeline` 拦下、不发请求），番剧有。
                if let Ok(d) = api::season_timeline::timeline(season_type, 7) {
                    days.lock().unwrap().insert(season_type, d);
                }
                init.lock().unwrap().insert(season_type, true);
                busy.lock().unwrap().insert(season_type, false);
                RootMsg::SeasonDone(season_type)
            });
    }

    /// PGC 索引**翻页**（触底时调）。
    ///
    /// 与 [`Self::spawn_season`]（首屏）分开：首屏要清列表、复位页码、拉时间表，
    /// 翻页只追加下一页。共用一条路的话，"要不要清列表"就得靠一个布尔参数分叉，
    /// 那种写法很容易在某一支漏掉复位（表现是"翻页把已有内容清空了"）。
    ///
    /// ⚠️ 命中 `has_more == false` 时**直接返回**，不发请求——这是"触底不再
    /// 无限重拉"的唯一守卫。
    fn spawn_season_more(&self, cx: &ComponentContext<Self>, season_type: i32) {
        if !self
            .season_has_more
            .lock()
            .unwrap()
            .get(&season_type)
            .copied()
            .unwrap_or(false)
        {
            return;
        }
        // 防连发（滚动的 ViewChanged 每帧都触发，不设守卫会连发请求）。
        {
            let mut m = self.season_more_busy.lock().unwrap();
            if m.get(&season_type).copied().unwrap_or(false) {
                return;
            }
            m.insert(season_type, true);
        }
        let cards = self.season_cards.clone();
        let err = self.season_error.clone();
        let page_cell = self.season_page.clone();
        let more_cell = self.season_has_more.clone();
        let more_busy = self.season_more_busy.clone();
        let next = self
            .season_page
            .lock()
            .unwrap()
            .get(&season_type)
            .copied()
            .unwrap_or(1)
            + 1;
        cx.spawn_background(
            move |_cancel| {
                match api::season_rank::index_page(season_type, next) {
                    Ok(list) => {
                        let mut guard = cards.lock().unwrap();
                        let slot = guard.entry(season_type).or_default();
                        // 去重：索引接口在边界页可能给出与上一页重叠的条目，
                        // 而重复 `season_id` 会撞 keyed 唯一约束（reactor 遇重复
                        // key 会直接关掉那个窗口的 pump —— 不是丢一帧那么轻）。
                        let known: std::collections::HashSet<u64> =
                            slot.iter().map(|c| c.season_id).collect();
                        let added = list.iter().filter(|c| !known.contains(&c.season_id)).count();
                        slot.extend(list.into_iter().filter(|c| !known.contains(&c.season_id)));
                        page_cell.lock().unwrap().insert(season_type, next);
                        // ⚠️ 用**去重后**的条数判"这一页有没有新东西"：整页
                        // 都是重复的话（理论上不该发生），继续翻下去会死循环。
                        more_cell.lock().unwrap().insert(season_type, added > 0);
                    }
                    Err(e) => {
                        // 翻页失败**不动** `has_more`：下次触底会重试这一页
                        // （把 has_more 置 false 会让一次网络抖动变成"没有更多了"，
                        // 用户再也没法往下看）。
                        err.lock().unwrap().insert(season_type, e);
                    }
                }
                more_busy.lock().unwrap().insert(season_type, false);
                RootMsg::SeasonDone(season_type)
            });
    }

    /// 首页拉取（PiliPlus 式统一通道）：游标指向哪页拉哪页；刷新时新推荐整体
    /// 置顶、旧内容续尾（旧列表过长只留前 50）、交界插"上次看到这里"分隔卡、
    /// 分页游标重置回第 2 页。所有状态走 `Arc<Mutex>`（任务闭包要求 `Send`）。
    fn spawn_feed(&self, cx: &ComponentContext<Self>) {
        let feed = self.feed.clone();
        let err = self.feed_error.clone();
        let break_ref = self.feed_break.clone();
        let cursor = self.feed_cursor.clone();
        let refresh_flag = self.feed_refresh.clone();
        let region_cell = self.feed_region.clone();
        let hot_cell = Arc::new(Mutex::new(self.home_tab == HOME_TAB_HOT));
        let break_time = self.feed_break_time.clone();
        cx.spawn_background(
            move |_cancel| {
                // 刷新标志**读取即消费**：只在成功分支清位的话，`Err(e)` 分支
                // 漏清 → 标志永久为 true → 之后所有分页/触底都按 refresh 语义
                // 执行（旧列表续尾、插分隔卡、游标重置），列表与游标全乱。
                // take() 让"谁读到谁负责"，被拒绝的任务（任务体不跑）也不会
                // 把标志留在错误状态上。
                let is_refresh = take(&mut *refresh_flag.lock().unwrap());
                let (fresh_idx, fetch_row) = *cursor.lock().unwrap();
                // 首屏（游标 (1,1)）一次拉多页合并：瀑布流需要内容远超一屏，
                // 否则 ScrollViewer scrollable=0 → 滚轮无效、分页永不触发。
                // ⚠️ 推荐流与分区流**共用**这一个判据：两者都用 `fetch_row` 计数，
                // 复位后都回到 (1,1)，所以"是不是首屏"的含义一致。
                let is_first = !is_refresh && (fresh_idx, fetch_row) == (1, 1);

                // ★ 分区浏览分流：`Some(rid)` 走 `/x/web-interface/ranking/v2`，`None` 走推荐流。
                //
                // 为什么不把分区塞进下面推荐流那几条分支里：推荐流的分页是
                // `(fresh_idx, fetch_row)` 游标 + 首屏多页合并 + 保留上限
                // `FEED_PAGE_CAP`，而 `ranking/v2` **一次就返回 100 条、没有分页参数**
                // （实测 2026-10-07：14 个 rid 全部 code=0 / 100 条）。两条链的
                // 分页语义不同，混着写会出现"分区也受 FEED_PAGE_CAP 限制"这类
                // 串味。所以这里是**并列的第一条分支**，
                // 各自产出 `fetched` 后共用后面那一整段去重/追加/游标推进。
                let region = *region_cell.lock().unwrap();
                let fetched: Result<Vec<FeedItem>, String> = if let Some(rid) = region {
                    // `ranking/v2` 一次给 100 条（≈5~6 屏），**没有分页参数**。
                    // 所以既不用首屏多页合并、也不用 `fetch_row` 推页——它对
                    // 这条链没有意义。100 条一次到位，瀑布流够滚。
                    //
                    // 触底时再调一次拿到的还是同一批（榜单不是时间序，没有"下
                    // 一页"），所以**分区页不参与触底分页**——见下方游标推进
                    // 那段对 region 的短路。
                    api::zone::zone_feed(rid)
                } else if *hot_cell.lock().unwrap() {
                    // 顶栏「热门」tab：全站热门 `/x/web-interface/popular`。
                    //
                    // **与分区榜共用后面那一整段去重/追加/游标推进**是有意的：
                    // 热门流**真的有 pn 页码**，所以分页语义与推荐流一致（分区榜
                    // 才是一次性 100 条）。
                    let mut acc = Vec::new();
                    let mut fatal = None;
                    // 首屏多页合并（与推荐流同款理由：瀑布流需要远超一屏的内容，
                    // 否则 ScrollViewer scrollable=0 → 滚轮无效、分页永不触发）；
                    // 分页时只取游标那一页。
                    let pages = if is_first { HOME_FIRST_PAGES } else { 1 };
                    let first_page = if is_first { 1 } else { fetch_row };
                    for i in 0..pages {
                        match api::popular::popular_feed(first_page + i, HOT_PAGE_SIZE) {
                            Ok(l) => {
                                if l.is_empty() {
                                    break; // 到末尾，后面几页不必再问
                                }
                                acc.extend(l);
                            }
                            Err(e) => {
                                fatal = Some(e);
                                break;
                            }
                        }
                    }
                    if acc.is_empty() {
                        Err(fatal.unwrap_or_else(|| "热门流没有内容".to_string()))
                    } else {
                        Ok(acc)
                    }
                } else if is_first {
                    let mut acc = Vec::new();
                    let mut fatal = None;
                    if mode_u8() == 1 {
                        // APP 接口：单次请求返回 8-10 条，首屏只调一次
                        // （循环多次会触发限频导致空响应）
                        match api::video::feed_page(1, 1, is_refresh) {
                            Ok(l) => acc = l,
                            Err(e) => fatal = Some(e),
                        }
                    } else {
                        for page in 0..HOME_FIRST_PAGES {
                            match api::video::feed_page(1 + page * 12, 1, is_refresh) {
                                Ok(mut l) => acc.append(&mut l),
                                Err(e) => {
                                    fatal = Some(e);
                                    break;
                                }
                            }
                        }
                    }
                    if acc.is_empty() {
                        Err(fatal.unwrap_or_else(|| "首屏加载失败".to_string()))
                    } else {
                        Ok(acc)
                    }
                } else if !is_refresh && feed.lock().unwrap().len() >= FEED_PAGE_CAP {
                    // 分页已达保留上限（FEED_PAGE_CAP）：跳过本次请求。不追加也
                    // 不丢弃 → 列表长度不变、ScrollViewer 内容高度不变，无滚动
                    // 跳动。用户反馈瀑布流保留"几十条"即可，过多看不过来；
                    // 想继续看新内容 → 回顶下拉刷新（新推荐整体置顶）。
                    Ok(Vec::new())
                } else {
                    api::video::feed_page(fresh_idx, fetch_row, is_refresh)
                };
                match fetched {
                    Ok(list) => {
                        // 后台并发预下载本页封面到磁盘缓存；完成后置 COVER_READY，
                        // 由根 tick 触发重渲染，把 Image 从网络 URI 换成本地
                        // file://（秒开）。
                        ensure_cached_with(
                            list.iter().map(|it| it.cover.clone()).collect(),
                            Some(Box::new(|| mark_cover_ready())),
                        );
                        let mut guard = feed.lock().unwrap();
                        if is_refresh {
                            // 刷新：新数据整体置顶，旧内容续尾，分隔卡插交界。
                            // 两侧都要按 bvid 去重：
                            //  * 新内容自身可能重复（`feed_page` 不保证唯一；
                            //    首屏更是多页合并来的）；
                            //  * 本分支又把游标重置回 `(13, 2)`——恰好落在首屏
                            //    已经用过的取值区间上，新旧列表重叠几乎是必然的。
                            // 重复 bvid 会撞 keyed 集合唯一约束（`DuplicateKey`：
                            // 关掉整个窗口 / 退出 UI 线程，不是"丢一帧"）——
                            // 语义见 `dedup_feed` 的文档注释。
                            let old = take(&mut *guard);
                            let mut combined = dedup_feed(list);
                            // 分隔卡位置 = 去重后的**新内容**长度（不是原始 list
                            // 长度：被去重掉的那几条不参与"新内容"计数）。
                            let b = combined.len();
                            // 旧内容过长只留前 50（原有语义，先截断再去重）
                            let mut old: Vec<FeedItem> = if old.len() > 200 {
                                old.into_iter().take(50).collect()
                            } else {
                                old
                            };
                            {
                                // `known` 借用 combined，作用域内不能再改 combined
                                // → 先筛 old、再 append。块结束即 drop 借用。
                                let known: HashSet<&str> =
                                    combined.iter().map(|i| i.bvid.as_str()).collect();
                                old.retain(|i| !known.contains(i.bvid.as_str()));
                            }
                            combined.append(&mut old);
                            *guard = combined;
                            drop(guard);
                            *break_ref.lock().unwrap() = Some(b);
                            *break_time.lock().unwrap() = Some(now_break_time());
                            *cursor.lock().unwrap() = (13, 2);
                            // 刷新标志已在本任务开头 take() 消费掉，这里不再清位
                            // ——否则会把"本任务进行中用户又点的刷新"意图一起抹掉。
                        } else {
                            // 分区榜单**没有分页**（`ranking/v2` 一次给 100 条，
                            // 再调一次是同一批）。所以每次都是"整体替换"，且
                            // **不动游标**——动了会让触底判定以为还有下一页，
                            // 于是滚到底无限次重拉同一批 100 条（每次都触发
                            // 一次网络 + 100 次封面解码）。
                            let is_zone = region.is_some();
                            if is_zone || (fresh_idx, fetch_row) == (1, 1) {
                                // 首屏 / 分区：整体赋值（推荐流跨页合并可能撞 bvid）
                                *guard = dedup_feed(list);
                                *break_ref.lock().unwrap() = None;
                                if !is_zone {
                                    *cursor.lock().unwrap() = (fresh_idx + 12, fetch_row + 1);
                                }
                            } else {
                                // 分页：末尾追加，但先去掉与已有列表重复的项——
                                // 重复 bvid 撞 keyed 集合唯一约束（见 `dedup_feed`）。
                                let filtered = {
                                    // `guard.iter()` 的借用必须在 extend 之前结束，
                                    // 所以把索引建在块作用域里，块结束即 drop。
                                    let known: HashSet<&str> =
                                        guard.iter().map(|i| i.bvid.as_str()).collect();
                                    dedup_feed(list)
                                        .into_iter()
                                        .filter(|i| !known.contains(i.bvid.as_str()))
                                        .collect::<Vec<_>>()
                                };
                                guard.extend(filtered);
                                // 内存 cap（FEED_PAGE_CAP 已拦截空请求，这里是兜底）：
                                // 超过上限丢弃最旧，防止 FeedItem 无限堆积 + 瀑布流
                                // 卡片全量常驻内存。
                                if guard.len() > FEED_PAGE_CAP {
                                    let excess = guard.len() - FEED_PAGE_CAP;
                                    guard.drain(..excess);
                                }
                                *cursor.lock().unwrap() = (fresh_idx + 12, fetch_row + 1);
                            }
                            drop(guard);
                        }
                        *err.lock().unwrap() = None;
                    }
                    Err(e) => {
                        *err.lock().unwrap() = Some(e);
                    }
                }
                RootMsg::FeedDone
            });
    }

    /// 直播列表拉取：按当前 tab 拉取列表 → 后台并发缓存封面（完成后置
    /// COVER_READY → 重渲染切本地 file:// URI）→ 填充列表。cur==0 走推荐
    /// （一次拉多页）；cur>0 走分区接口（每页 20 条，page==1 替换、>1 追加去重）。
    ///
    /// 忙/防连发（`live_loading`）由 `update` 的 `LiveFire` 分支在启动前置位，
    /// 任务结束时清位——旧实现在 fire 外层闭包里做同一件事。
    fn spawn_live(&self, cx: &ComponentContext<Self>) {
        let rooms = self.live_rooms.clone();
        let err = self.live_error.clone();
        let cur_ref = self.live_cur_ref.clone();
        let page_ref = self.live_page.clone();
        let has_more = self.live_has_more.clone();
        let loading = self.live_loading.clone();
        cx.spawn_background(
            move |_cancel| {
                let cur = *cur_ref.lock().unwrap();
                let page = *page_ref.lock().unwrap();
                let result = if cur == 0 {
                    api::live::live_recommend()
                } else {
                    api::live::live_room_by_area(cur, page)
                };
                *loading.lock().unwrap() = false;
                match result {
                    Ok(list) => {
                        // 首屏空列表（真 0 条分区，如深夜无人播的购物区）：
                        // 置空态文案让 UI 退出"正在加载"转圈分支——否则 items 空
                        // + error None 永远显示加载中（用户反馈"分区一直转圈"）。
                        if page == 1 && list.is_empty() {
                            *err.lock().unwrap() = Some("该分区暂无直播".to_string());
                        } else {
                            *err.lock().unwrap() = None;
                        }
                        ensure_cached_with(
                            list.iter().map(|it| it.cover.clone()).collect(),
                            Some(Box::new(|| mark_cover_ready())),
                        );
                        // 先算"是否还有更多"（list 随后被移动进列表）
                        let has_more_next = cur != 0 && list.len() >= 20;
                        let mut g = rooms.lock().unwrap();
                        if page == 1 {
                            *g = list;
                        } else {
                            // 滚动分页追加，按 room_id 去重（分区流跨页可能重复）。
                            // 用 HashSet 建一次索引再过滤，而不是对新页每一项
                            // 遍历整表 `iter().any`——那是 O(已加载 × 新页) 的
                            // 平方级扫描，分区翻到十几页后每次追加都是上万次比较。
                            // 同时 `into_iter` 直接搬走元素，省掉原来的逐项 clone。
                            //
                            // 上限：`LIVE_ROOM_CAP`（到顶不再追加，多出来的直接丢）。
                            let room = LIVE_ROOM_CAP.saturating_sub(g.len());
                            if room == 0 {
                                *has_more.lock().unwrap() = false;
                                drop(g);
                                return RootMsg::LiveDone;
                            }
                            let known: HashSet<_> =
                                g.iter().map(|x| x.room_id).collect();
                            g.extend(
                                list.into_iter()
                                    .filter(|item| !known.contains(&item.room_id))
                                    .take(room),
                            );
                        }
                        drop(g);
                        *has_more.lock().unwrap() = has_more_next;
                    }
                    Err(e) => {
                        *err.lock().unwrap() = Some(e);
                    }
                }
                RootMsg::LiveDone
            });
    }

    /// 分区 tab 里的 PGC 项：**就地**拉一页竖版卡（首屏）。
    ///
    /// 与 [`Self::spawn_season`] 的区别见 `zone_pgc_*` 字段说明。这里**不拉时间表**
    /// ——时间表只在番剧独立页（顶栏那个 tab）有意义；分区 tab 里点「番剧」是
    /// "看番剧全库"，与时间表是两件事（PiliNara 也是分开的：它的分区页无时间表）。
    fn spawn_zone_pgc(&self, cx: &ComponentContext<Self>, season_type: i32) {
        let cards = self.zone_pgc_cards.clone();
        let page_cell = self.zone_pgc_page.clone();
        let busy = self.zone_pgc_busy.clone();
        let init = self.zone_pgc_init.clone();
        let err = self.feed_error.clone();
        page_cell.lock().unwrap().0 = 1;
        { page_cell.lock().unwrap().1 = true; }
        *busy.lock().unwrap() = true;
        cx.spawn_background(
            move |_cancel| {
                match api::season_rank::index_page(season_type, 1) {
                    Ok(list) => {
                        *cards.lock().unwrap() = list;
                        *err.lock().unwrap() = None;
                    }
                    Err(e) => {
                        *cards.lock().unwrap() = Vec::new();
                        *err.lock().unwrap() = Some(e);
                    }
                }
                *init.lock().unwrap() = true;
                *busy.lock().unwrap() = false;
                RootMsg::ZonePgcDone
            });
    }

    /// 分区 tab 里的 PGC 项：翻页（触底）。
    ///
    /// 与 [`Self::spawn_season_more`] 同款守卫（`has_more` + 防连发），只是槽不同。
    fn spawn_zone_pgc_more(&self, cx: &ComponentContext<Self>, season_type: i32) {
        let next;
        {
            // 只读快照：`page.1` 判有没有下一页、`page.0` 算下一页（不写回）。
            let page = self.zone_pgc_page.lock().unwrap();
            if !page.1 {
                return; // 没有下一页
            }
            next = page.0 + 1;
        }
        {
            let mut busy = self.zone_pgc_busy.lock().unwrap();
            if *busy {
                return; // 防连发（滚动的 ViewChanged 每帧都触发）
            }
            *busy = true;
        }
        let cards = self.zone_pgc_cards.clone();
        let page_cell = self.zone_pgc_page.clone();
        let busy = self.zone_pgc_busy.clone();
        let err = self.feed_error.clone();
        cx.spawn_background(
            move |_cancel| {
                match api::season_rank::index_page(season_type, next) {
                    Ok(list) => {
                        let mut guard = cards.lock().unwrap();
                        let known: std::collections::HashSet<u64> =
                            guard.iter().map(|c| c.season_id).collect();
                        let added = list.iter().filter(|c| !known.contains(&c.season_id)).count();
                        guard.extend(list.into_iter().filter(|c| !known.contains(&c.season_id)));
                        let mut page = page_cell.lock().unwrap();
                        page.0 = next;
                        // 去重后没新东西就不能继续翻（否则会死循环）。
                        page.1 = added > 0;
                        *err.lock().unwrap() = None;
                    }
                    Err(e) => {
                        // 翻页失败不动 `has_more`（一次网络抖动不该变成"没有更多了"）。
                        *err.lock().unwrap() = Some(e);
                    }
                }
                *busy.lock().unwrap() = false;
                RootMsg::ZonePgcDone
            });
    }

    /// 直播父分区 tab 懒加载（成功才置 loaded——拉取失败可重试）。
    /// 旧实现把这个网络请求直接放在 effect（UI 线程）里同步执行，迁移到
    /// `spawn_background`：同样一次 nav 级请求，不该占 UI 线程。
    fn spawn_live_tabs(&self, cx: &ComponentContext<Self>) {
        let tabs = self.live_tabs.clone();
        let loaded = self.live_tabs_loaded.clone();
        cx.spawn_background(move |_cancel| {
            match api::live::live_area_list() {
                Ok(list) => {
                    *tabs.lock().unwrap() = list;
                    *loaded.lock().unwrap() = true;
                }
                Err(e) => diag(format!("[live] 分区列表拉取失败: {e}")),
            }
            RootMsg::Refresh
        });
    }

    /// 应用启动：拉热搜（一次；失败静默，仅影响搜索框下拉/热搜条）。
    fn spawn_hotwords(&self, cx: &ComponentContext<Self>) {
        let hot = self.search_hot.clone();
        cx.spawn_background(move |_cancel| {
            if let Ok(list) = api::video::search_hotwords() {
                *hot.lock().unwrap() = list;
            }
            RootMsg::Refresh
        });
    }

    /// 搜索：把结果写回共享槽（页 1 清空续传，其余追加）。
    ///
    /// 网络请求必须在后台线程跑：搜索接口带 WBI 签名，偶尔慢（数秒）。
    /// 原来在 UI 线程同步执行 → 提交"rust"后 UI 主线程阻塞 ~18s，用户看到
    /// "卡住不动"，XAML 文本输入管道超时 → stowed exception 崩溃
    /// （WER 异常 88000fa8）。`spawn_background` 本身就跑在线程池上，因此
    /// 不再需要旧实现里那层 `std::thread::spawn`。
    /// 并发引入"过期响应覆盖新结果"竞态：翻页/换词时旧请求可能后完成 →
    /// 用请求序号丢弃非最新响应。
    fn spawn_search(
        &self,
        cx: &ComponentContext<Self>,
        kw: String,
        page: u32,
        kind: SearchKind,
        replace: bool,
    ) {
        let items = self.search_items.clone();
        let total = self.search_total.clone();
        let err = self.search_error.clone();
        cx.spawn_background(
            move |_cancel| {
                let seq = SEARCH_REQ_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
                diag(format!(
                    "[search] bg start seq={seq} kw=\"{kw}\" p{page} kind={kind:?}"
                ));
                // catch_unwind：后台线程 panic 不再杀进程（Rust panic 若跨 FFI
                // 边界会以 stowed exception 崩溃），捕获记录后返回，UI 保持可用。
                let guarded = catch_unwind(AssertUnwindSafe(|| {
                    api::video::search_by_kind(kind, &kw, page)
                }));
                let result = match guarded {
                    Ok(r) => r,
                    Err(payload) => {
                        let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                            s.to_string()
                        } else if let Some(s) = payload.downcast_ref::<String>() {
                            s.clone()
                        } else {
                            "unknown panic".into()
                        };
                        diag(format!("[search] bg PANIC seq={seq}: {msg}"));
                        return RootMsg::SearchDone;
                    }
                };
                match result {
                    Ok((list, t)) => {
                        diag(format!(
                            "[search] bg resp ok seq={seq} {} items",
                            list.len()
                        ));
                        // 后台预下载本页封面到磁盘缓存（复用 img_cache：下次渲染
                        // local_uri 命中直接读本地文件，避免重复网络下载 + 每次渲染 stat）。
                        // on_done 在后台线程置 COVER_READY，由根 tick 触发一次重渲染。
                        let covers: Vec<String> = list.iter().map(|it| it.cover.clone()).collect();
                        ensure_cached_with(covers, Some(Box::new(|| mark_cover_ready())));
                        // 期间用户又发起新搜索/翻页（序号已递增）→ 丢弃本次过期结果
                        if SEARCH_REQ_SEQ.load(Ordering::Relaxed) != seq {
                            return RootMsg::SearchDone;
                        }
                        let mut guard = items.lock().unwrap();
                        if replace || page == 1 {
                            *guard = list;
                        } else {
                            // 追加：**绝不从头部丢弃**（旧实现在这里 drain 最旧 90 条
                            // 之外的内容，后果是用户翻到后面时列表顶部凭空消失、内容
                            // 高度反复抖动 → 触底判据反复命中 → search_page 一路失控
                            // 冲到末页）。到上限就停止追加，语义与首页 FEED_PAGE_CAP
                            // 的"到顶不再请求"一致。
                            guard.extend(list);
                            if guard.len() > SEARCH_MAX_ITEMS {
                                guard.truncate(SEARCH_MAX_ITEMS);
                            }
                        }
                        drop(guard);
                        *total.lock().unwrap() = t;
                        *err.lock().unwrap() = None;
                    }
                    Err(e) => {
                        if SEARCH_REQ_SEQ.load(Ordering::Relaxed) != seq {
                            return RootMsg::SearchDone;
                        }
                        diag(format!("[search] bg resp err seq={seq} {e:?}"));
                        *err.lock().unwrap() = Some(e);
                    }
                }
                RootMsg::SearchDone
            });
    }

    /// "我的"页：一次性拉取历史 / 收藏夹 / 稍后再看三套数据（私密 Tab 的后端；
    /// `me_refresh` 递增可重试/刷新）。
    fn spawn_me_load(&self, cx: &ComponentContext<Self>) {
        let folders = self.me_folders.clone();
        let history = self.me_history.clone();
        let history_cursor = self.me_history_cursor.clone();
        let toview = self.me_toview.clone();
        let err = self.me_error.clone();
        cx.spawn_background(
            move |_cancel| {
                // 三套独立拉取；单套失败不阻塞其余（错误聚合显示在对应 Tab）
                if let Err(e) = api::fav::history_list(None).map(|(list, next)| {
                    *history.lock().unwrap() = list;
                    *history_cursor.lock().unwrap() = next;
                }) {
                    *err.lock().unwrap() = Some(format!("历史: {e}"));
                }
                // 收藏夹 + 稍后再看
                if let Err(e) = (|| -> Result<(), String> {
                    let mid = api::auth::nav()?.map(|u| u.mid).unwrap_or(0);
                    if mid == 0 {
                        return Err("未获取到登录用户信息".to_string());
                    }
                    api::fav::fav_folders(mid).map(|list| *folders.lock().unwrap() = list)
                })() {
                    *err.lock().unwrap() = Some(format!("收藏: {e}"));
                }
                if let Err(e) =
                    api::fav::toview_list().map(|list| *toview.lock().unwrap() = list)
                {
                    *err.lock().unwrap() = Some(format!("稍后再看: {e}"));
                }
                RootMsg::MeDone
            });
    }

    /// 历史记录"下一页"（**分页浏览，替换而非追加**）。
    ///
    /// 与 `spawn_me_history_more`（追加）的区别就是这一行：拿到新页后 `*g = 新页`。
    /// 用户点「下一页」看到的永远是"这一页的 20 条"，而不是越堆越长的列表——
    /// 这正是分页浏览的语义，也规避了 `ItemsRepeater` 只 realize 首屏的限制
    /// （一页一屏放得下，所以每一页都能完整看到）。
    ///
    /// 旧页已经在 `MePageNext` 里存进 `me_history_pages`，回翻靠它。
    fn spawn_me_page_next(&self, cx: &ComponentContext<Self>) {
        let history = self.me_history.clone();
        let history_cursor = self.me_history_cursor.clone();
        let err = self.me_error.clone();
        let busy = self.me_busy.clone();
        cx.spawn_background(move |_cancel| {
            let cursor = history_cursor.lock().unwrap().clone();
            match api::fav::history_list(cursor) {
                Ok((list, next)) => {
                    // 去重：B 站历史按分 P 记录，同一稿件可能重复出现（同 bvid），
                    // 而卡片 key 用 bvid —— 重复 key 会让 reactor 直接退出整个应用。
                    let mut seen: HashSet<String> = HashSet::new();
                    let page: Vec<HistoryItemModel> = list
                        .into_iter()
                        .filter(|h| seen.insert(h.bvid.clone()))
                        .collect();
                    let n = page.len();
                    // **替换**（不是 extend）：这就是分页浏览与"加载更多"的分界。
                    *history.lock().unwrap() = page;
                    *history_cursor.lock().unwrap() = next;
                    *err.lock().unwrap() = None;
                    diag(format!("[me-history] 第 N 页加载完成：{n} 条（已替换）"));
                }
                Err(e) => {
                    *err.lock().unwrap() = Some(e);
                }
            }
            *busy.lock().unwrap() = false;
            RootMsg::MeDone
        });
    }

    /// 历史记录"加载更多"：以游标追加下一页。
    fn spawn_me_history_more(&self, cx: &ComponentContext<Self>) {
        // 已到本地保留上限就不再请求：历史游标可以一直往下拉，不拦的话列表
        // 会无界增长（见 `ME_HISTORY_CAP`）。放在最前面是为了连网络请求都省掉。
        if self.me_history.lock().unwrap().len() >= ME_HISTORY_CAP {
            return;
        }
        let history = self.me_history.clone();
        let history_cursor = self.me_history_cursor.clone();
        let err = self.me_error.clone();
        cx.spawn_background(
            move |_cancel| {
                let cursor = history_cursor.lock().unwrap().clone();
                match api::fav::history_list(cursor) {
                    Ok((list, next)) => {
                        // 游标是否延续由服务层按"原始页满页"裁决（list 可能为
                        // archive 过滤后的空集，但满页时仍有下一页）——这里
                        // 不能再按 list.is_empty() 置 None，会提前误判到底。
                        let mut g = history.lock().unwrap();
                        // ⚠️ **必须去重**：B 站历史按**分 P** 记录，同一稿件看过两个
                        // 分 P 就是两条同 bvid 的记录；而卡片的 keyed key 用 bvid ——
                        // 运行期重复 key 会让 reactor 直接 `exit_ui_thread()` **退出整个
                        // 应用**（不是丢一帧）。旧写法 `g.extend(list)` 无条件追加，
                        // 一旦某页与已加载页重叠就会踩中。
                        // 索引借用已加载列表（零 String 克隆）：`ME_HISTORY_CAP = 3000`，
                        // 旧写法每翻一页克隆全部已加载条目的 bvid（3000 次分配），
                        // 总量随页数呈 O(n²) 增长。借用不能跨 `extend`，故先挑出
                        // 本页新条目再 extend（与 `window/up.rs` 同款处理）。
                        let before = g.len();
                        if g.len() < ME_HISTORY_CAP {
                            let known: HashSet<&str> = g
                                .iter()
                                .map(|h: &HistoryItemModel| h.bvid.as_str())
                                .collect();
                            let fresh: Vec<_> = list
                                .into_iter()
                                .filter(|h| !known.contains(h.bvid.as_str()))
                                .collect();
                            g.extend(fresh);
                        }
                        let added = g.len() - before;
                        drop(g);
                        diag(format!(
                            "[me-history/app] 本页实际新增 {added} 条，共 {} 条，\
                             新游标={next:?}",
                            history.lock().unwrap().len()
                        ));
                        *history_cursor.lock().unwrap() = next;
                        *err.lock().unwrap() = None;
                    }
                    Err(e) => {
                        *err.lock().unwrap() = Some(e);
                    }
                }
                RootMsg::MeDone
            });
    }

    /// 收藏夹展开：拉该夹视频（media_id == 0 表示刚收起 → 清空即可，不清忙槽）。
    fn spawn_fav_detail(&self, cx: &ComponentContext<Self>) {
        let fav_videos = self.me_fav_videos.clone();
        let media_id = self.me_fav_cur.lock().unwrap().0;
        if media_id == 0 {
            *fav_videos.lock().unwrap() = Vec::new();
            *self.me_busy.lock().unwrap() = false;
            return;
        }
        cx.spawn_background(
            move |_cancel| {
                match api::fav::fav_folder_videos(media_id) {
                    Ok(list) => *fav_videos.lock().unwrap() = list,
                    Err(e) => diag(format!("[me] 收藏夹 {media_id} 视频拉取失败: {e}")),
                }
                RootMsg::MeDone
            });
    }

    /// CDN 测速：串行执行（并行会分薄带宽导致每测速都很慢）。
    ///
    /// ⚠️ **必须自己起线程，不能用 `cx.spawn_background`**（2026-10-16 修）：
    /// 后者跑在界面库的线程池上，而 `cdn_speed_test` 内部走 `Service::block_on`
    /// —— "在一个 tokio runtime 里再 block_on 另一个 runtime" 会直接 panic
    /// （`Cannot start a runtime from within a runtime`），而且 panic 发生在
    /// 非 unwind 的线程回调里 → **整个进程 abort**（用户看到 "bili-rs has stopped
    /// working"）。`ui/page/settings.rs::start_node_refresh` 早就因为同样的理由
    /// 自己起线程，这里是漏改的一处。
    fn spawn_cdn_test(&self, cx: &ComponentContext<Self>) {
        let busy = self.cdn_busy.clone();
        // ⚠️ 界面库的 `spawn_background` 会把 tokio runtime context 带进工作线程，
        // 而 `cdn_speed_test` 内部走 `Service::block_on` —— "在一个 runtime 里
        // 再 block_on 另一个" 必然 panic（`Cannot start a runtime from within a
        // runtime`），而且 panic 落在非 unwind 的线程回调里 → **整个进程 abort**
        //（2026-10-16 用户侧实测 "bili-rs has stopped working"）。
        //
        // 所以这里只让它做**调度**：真正的测速跑在一条**干净的线程**上（没有
        // runtime context，`block_on` 才正常工作）。
        //
        // 忙槽由那条线程自己清（不走消息）：`LocalSender` 不是 `Send`，塞不进
        // `thread::spawn`；而 `cdn_busy` 是 `Arc<Mutex<bool>>`，跨线程直接写安全。
        cx.spawn_background(move |_cancel| {
            // 起一条**干净线程**做测速（界面库的线程带 tokio context，在里面调
            // `Service::block_on` 会 panic —— 见本函数文档）。
            let handle = std::thread::Builder::new()
                .name("cdn-speed-test".to_string())
                .spawn(move || {
                    for cdn in CDN_LIST {
                        if cdn.host.is_empty() {
                            continue;
                        }
                        if let Ok(r) = api::video::cdn_speed_test(cdn) {
                            // 落盘 + 内存：设置页线路表**唯一**的数据源
                            // （见 `api::cdn_speed` 的模块头）。
                            api::cdn_speed::record(cdn.name, r.video_mbs, r.audio_mbs);
                            // 进度信号：让设置页本拍就把这条结果显示出来
                            // （Tick 链在 `cdn_busy` 为真期间持续续拍）。
                            CDN_TEST_DIRTY.store(true, Ordering::Relaxed);
                            // 追加写（原来每次覆盖 → 只剩最后一条，失败原因全丢）
                            let line = format!(
                                "{} ok V={:.2} A={:.2} MB/s\n",
                                cdn.name, r.video_mbs, r.audio_mbs
                            );
                            if let Ok(mut f) = std::fs::OpenOptions::new()
                                .create(true)
                                .append(true)
                                .open(temp_dir().join("bili-rs-cdn-test.log"))
                            {
                                use std::io::Write as _;
                                let _ = f.write_all(line.as_bytes());
                            }
                        }
                    }
                })
                .ok();
            // ⚠️ **必须等它跑完再返回消息**：这条消息是 UI 唯一的"测速结束"信号，
            // 也是唯一的跨线程重绘点（后台线程无法唤醒 UI，见
            // `ui/page/settings.rs::request_redraw` 的 ⚠️）。提前返回会让按钮立刻
            // 恢复原样、结果永远不刷新（2026-10-16 用户实测："点了之后就恢复原样，
            // 下面也没有在测速的样子"）。
            // `join` 阻塞的是界面库的调度线程，与 tokio 无关，安全。
            if let Some(h) = handle {
                let _ = h.join();
            }
            *busy.lock().unwrap() = false;
            RootMsg::CdnDone
        });
    }
}
