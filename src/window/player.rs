//! 独立播放窗口（独立组件窗口）
//!
//! 主窗口/搜索/UP 空间点卡片 → `open_player_window` 经 `window_bus` 入队，
//! 由 app.rs 根组件的 tick 在 `update` 里 drain 后
//! `cx.open_window(View::component::<PlayerWindow>(bvid))` 真正开窗。
//! 播放器渲染（Erika present）与控制 UI 全在该组件窗口内。
//!
//! 迁移要点（旧 → 新 windows-reactor）：
//! - 旧自由函数 `player_window(cx, bvid) -> Element` → `pub struct PlayerWindow`
//!   + `impl Component`；原 hooks 状态全部搬进 struct 字段。
//! - 事件回调不再直接改状态，只 `cx.message(..)` / `cx.callback(..)` 排队，
//!   由 `update` 统一改状态（改完自动重新 `view`）。
//! - `DispatcherTimer` → `ComponentContext::set_timeout` 自唤醒链 / 一次性延时；
//!   `Option<ComponentTimer>` 字段持有，重设前先 `cancel()`。
//! - `on_rendering` → `ElementRef<SwapChainPanel>::observe_surface` 的
//!   `SwapChainPanelEvent::Rendering`；每帧渲染仍由 UI 线程驱动。
//! - `KeyboardAccelerator`/`VirtualKey` → `KeyAccelerator`/`AcceleratorKey`；
//!   新库只暴露少数虚拟键（见快捷键段落注释中的能力缺口说明）。

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows_reactor::*;

use crate::model::{
    CommentItem, FavFolderModel, PageModel, SubtitleTrackModel, VideoDetailModel, fmt_count,
    fmt_duration, fmt_duration_ms,
};
use crate::playback::{NetworkDiag, Player, policy};
use crate::api;

/// 双泛型 `Result` 别名：`use windows_reactor::*` 会把 `Result` 遮蔽为单泛型
/// 别名（`windows_core::Result`），本文件凡是「值 + 错误串」的地方都用它。
type Res<T> = std::result::Result<T, String>;

#[allow(non_snake_case)]
fn BILI_PINK() -> Color {
    crate::prefs::theme::accent()
}
// 文字/卡片色与主窗口一致：背景是深色亚克力材质，正文用浅色
// （透明卡片 + 浅色文字浮在深色亚克力上，见 ui/home.rs 注释）。
const TEXT_PRIMARY: Color = Color {
    a: 255,
    r: 0xEF,
    g: 0xEF,
    b: 0xF3,
};
const TEXT_SECONDARY: Color = Color {
    a: 255,
    r: 0xA2,
    g: 0xA7,
    b: 0xB0,
};
const CARD_BG: Color = Color {
    a: 0,
    r: 0xF6,
    g: 0xF7,
    b: 0xFB,
};

/// 简介区固定高度（DIP）：长简介内部滚动，不撑爆左列 Auto 行 → 播放器 Star
/// 行稳定不被挤压。13px 字约 5 行可见，更多内容滚轮查看。
const DESC_AREA_HEIGHT: f64 = 96.0;

/// 信息区（UP主行 + 操作栏 + 简介 + 浮窗）所在左列行的固定高度（DIP）。
/// 左列行由 Auto 改 Pixel 固定：收藏/分享浮窗（高可变）作为溢出层显示在
/// 上方视频区，不参与布局 → 打开浮窗时播放器 Star 行不会被挤压。
const INFO_AREA_H: f64 = 240.0;

/// WinUI 标题栏标准高度（DIP）：与 WinUI TitleBar Standard 高度一致。
/// 标题栏作为**独立叠加层**放在 root 顶部（不占布局行）——实测 TitleBar
/// 控件参与 grid 行布局会让所在 grid 的 measure 拿到 Infinity 约束，STAR 行
/// 退化为按内容高度（封面 Image 撑出 3965px、播放后塌缩为 0，视频高度抖动）。
/// 内容区（body）用 padding-top 留出此高度，避免被标题栏盖住。
const TITLEBAR_H: f64 = 32.0;

/// 评论区内存上限（主评论 + 楼中楼回复各自独立计）：无限滚动只增不减，
/// 长视频评论区可达数千条，每条是 Vec 元素 + XAML 控件树（TextBlock 等）
/// 双份占用，不设上限会随观看时长线性增长（与首页/搜索 90 上限同款策略）。
/// 达到上限后置 is_end 停止拉取，切视频/切排序会整体替换自然重置。
const COMMENTS_CAP: usize = 300;

/// 滚动加载阈值（DIP）：列表滚动到距底部这么近时自动拉下一页。
/// 判据是 `vertical + viewport_height >= extent_height - SCROLL_LOAD_MARGIN`
/// （`ScrollOffsets` 全部为 DIP），阈值给一屏左右的高度，用户滑到底之前
/// 下一页就已经在路上了。
const SCROLL_LOAD_MARGIN: f64 = 160.0;

/// 自愈候选源全部失败后，"重拉 play_url" 的最小间隔（ms）。
///
/// 那段逻辑跑在 500ms 轮询里：候选源（主源 / 官方直链 / 兜底镜像）都失败通常意味着
/// **不是 CDN 问题而是 B 站接口层风控**（`code=87008/-352` 之类），此时换线路、
/// 换镜像全都无效，每半秒重拉一次只会把风控越踩越深。节流到 30 秒一次。
const HEAL_RELOAD_INTERVAL_MS: u64 = 30_000;

/// WinUI 标题栏文本：标题超长时截取前 N-1 个字符并以 "!" 收尾（感叹号省略），
/// 避免长标题把自绘标题栏挤爆。按字符数截断（中文/emoji 均为一个 char），
/// 不看像素——够用即可。WinUI 自带省略号截断，用户要的是感叹号风格。
fn title_bar_text(title: &str) -> String {
    const MAX_TITLE_CHARS: usize = 48;
    if title.chars().count() > MAX_TITLE_CHARS {
        let mut s: String = title.chars().take(MAX_TITLE_CHARS - 1).collect();
        s.push('!');
        s
    } else {
        title.to_string()
    }
}

/// 浮窗底板：不透明深色（收藏/分享浮窗承载面板）。旧实现用 CARD_BG（a=0
/// 全透明）导致"寂寞"空窗，改为实底后浮窗才有实体感。
const POPUP_BG: Color = Color {
    a: 255,
    r: 0x22,
    g: 0x23,
    b: 0x28,
};

/// 播放器 UI 状态（轮询 Erika 刷新）
#[derive(Clone, PartialEq)]
pub struct PlayState {
    pub is_playing: bool,
    pub position: f64,
    pub duration: f64,
    pub volume: f64,
    pub rate: f64,
    pub danmaku_on: bool,
    /// 缓冲中（open/拉流中，未就绪）
    pub buffering: bool,
}

impl Default for PlayState {
    fn default() -> Self {
        Self {
            is_playing: false,
            position: 0.0,
            duration: 0.0,
            volume: 1.0,
            rate: 1.0,
            danmaku_on: true,
            buffering: false,
        }
    }
}

/// 请求状态（旧 `MutationState` 的本地等价物）。
///
/// 新版 reactor 删除了 `MutationState`/`use_mutation`：这里用一个普通枚举把
/// 「空闲 / 进行中 / 成功 / 失败」建模为组件字段 + 消息，语义与旧实现一致
/// （`Success(_)` 仍被用作「详情/评论/弹幕等数据已就绪」的信号）。
#[derive(Clone, PartialEq)]
pub enum ReqState<T> {
    Idle,
    Loading,
    Success(T),
    Error(String),
}

impl<T> Default for ReqState<T> {
    fn default() -> Self {
        Self::Idle
    }
}

impl<T> ReqState<T> {
    fn loading() -> Self {
        Self::Loading
    }
    fn is_success(&self) -> bool {
        matches!(self, Self::Success(_))
    }
    fn is_loading(&self) -> bool {
        matches!(self, Self::Loading)
    }
    fn error(&self) -> Option<&str> {
        match self {
            Self::Error(e) => Some(e.as_str()),
            _ => None,
        }
    }
}

/// 「成功且无净荷」——旧 `MutationState::Success(())` 的等价物。
///
/// 写成**具体类型**的自由函数而不是 `impl<T> ReqState<T>::ok()`：后者要让
/// `T` 参与推断，而 `req_ok()` 的调用点全都不带类型标注，泛型版会报
/// `expected type parameter T, found ()`（旧实现里 `MutationState` 是**非泛型**
/// 枚举，`Success` 恒为 `Success(())`）。需要泛型 `loading()` 的地方仍用
/// `ReqState::<T>::loading()`。
fn req_ok() -> ReqState<()> {
    ReqState::Success(())
}

/// 操作栏账号动作（点赞/投币/分享）：真实接口，状态反馈到按钮
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayAction {
    Like,
    Coin,
}

/// 分享面板操作项（本地操作，无需登录；参考 PiliPlus actionShareVideo）
#[derive(Clone, Copy)]
pub enum ShareAction {
    CopyLink,
    CopyPrecise,
    CopyText,
    OpenBrowser,
}

// ===================== 交换链桥（Erika ↔ 新版 reactor） =====================
//
// 旧 API：`SwapChainPanel::panel_native_raw()` 拿 `ISwapChainPanelNative*`，
// 交给 `Player::attach_panel(raw, ..)`；Erika 自建 composition 交换链后由它
// 自己 `ISwapChainPanelNative::SetSwapChain`。
//
// 新 API：`ElementRef<SwapChainPanel>` **不再暴露原生面板指针**，只提供
// `request_set_swap_chain(IUnknown, cb)` / `request_clear_swap_chain(cb)`
// ——方向反了（宿主把交换链交给面板）。
//
// 下面的 [`PanelProxy`] 在两者之间搭桥：它实现最小 `ISwapChainPanelNative`
// vtable，把 Erika 的 `SetSwapChain(chain)` 调用**转发**给新版 reactor 的
// `request_set_swap_chain(chain)`（`SetSwapChain(null)` → `request_clear_swap_chain`）。
// 因此 `Player::attach_panel(代理指针, ..)` 依然可用，且最终交换链仍由新版
// reactor 挂到真实 SwapChainPanel 上。
//
// 安全性契约（`unsafe` 依据）：
// - 代理对象的地址在 `PlayerWindow` 生命周期内稳定（`Box` 持有），且
//   **声明顺序在 `player` 之后**（字段按声明序 drop），保证 `Player` 先析构：
//   Erika 的 `detach_surface` 仍会经代理调用 `SetSwapChain(null)`，此时代理必
//   须仍存活。
// - vtable 与代理对象都只在 UI 线程使用（Erika 的 d3d11 renderer 在
//   `attach_surface` / `detach_surface` / `resize_surface` 时同步调用）。
// - `set_swap_chain` 收到的交换链是**借用**（Erika 未 AddRef），转发前必须
//   先 AddRef 得到一份自有引用（`IUnknown::clone`），再交给 reactor。

/// 最小 `ISwapChainPanelNative` vtable 布局（COM 约定：前 3 项为 IUnknown）。
#[repr(C)]
struct PanelProxyVtbl {
    base: windows_core::IUnknown_Vtbl,
    set_swap_chain: unsafe extern "system" fn(*mut c_void, *const c_void) -> i32,
}

/// 面板代理对象（vtable 指针必须在首位，`this` 即指向本结构）。
#[repr(C)]
struct PanelProxy {
    vtbl: *const PanelProxyVtbl,
    /// 真实面板引用（转发目标）。只在 UI 线程使用。
    surface: ElementRef<SwapChainPanel>,
}

unsafe extern "system" fn proxy_query_interface(
    _this: *mut c_void,
    _iid: *const windows_core::GUID,
    out: *mut *mut c_void,
) -> windows_core::HRESULT {
    // Erika 从不 QI 面板对象；明确返回 E_NOINTERFACE。
    if !out.is_null() {
        // SAFETY: out 非空且调用方保证可写。
        unsafe { *out = std::ptr::null_mut() };
    }
    windows_core::HRESULT(0x8000_4002u32 as i32)
}

unsafe extern "system" fn proxy_add_ref(_this: *mut c_void) -> u32 {
    // 代理是窗口级静态存活对象，引用计数无意义（永不释放）。
    2
}

unsafe extern "system" fn proxy_release(_this: *mut c_void) -> u32 {
    1
}

/// 把 Erika 的 `ISwapChainPanelNative::SetSwapChain(chain)` 转发给新版 reactor。
/// `chain` 为空 = 摘链。
unsafe extern "system" fn proxy_set_swap_chain(
    this: *mut c_void,
    chain: *const c_void,
) -> i32 {
    if this.is_null() {
        return 0x8000_4005u32 as i32; // E_UNEXPECTED
    }
    // SAFETY: this 由本文件创建，恒为 `PanelProxy` 且存活于窗口生命周期内。
    let proxy = unsafe { &*(this as *const PanelProxy) };
    let raw = chain as *mut c_void;
    // SAFETY: 借用 → 自有：`from_raw_borrowed` 不 AddRef，`clone()` 会 AddRef。
    // 新版 windows-core 把它降为 `Interface` trait 的方法（`IUnknown` 上不再有
    // 同名关联函数），故经 trait 路径调用；指针先绑定到局部量，借用才有生命周期。
    let borrowed = unsafe { <windows_core::IUnknown as windows_core::Interface>::from_raw_borrowed(&raw) };
    match borrowed {
        Some(unknown) => {
            let owned = unknown.clone();
            let _ = proxy.surface.request_set_swap_chain(owned, |_| {});
        }
        None => {
            let _ = proxy.surface.request_clear_swap_chain(|_| {});
        }
    }
    0 // S_OK
}

static PANEL_PROXY_VTBL: PanelProxyVtbl = PanelProxyVtbl {
    base: windows_core::IUnknown_Vtbl {
        QueryInterface: proxy_query_interface,
        AddRef: proxy_add_ref,
        Release: proxy_release,
    },
    set_swap_chain: proxy_set_swap_chain,
};

// ===================== 组件消息 =====================
//
// 事件回调只能排队消息，`update` 改状态；改完自动重新 `view`。
// 需要 `spawn_background`（后台干完活回 UI 线程）→ 整个枚举必须 `Send`。
/// 播放窗口消息。
#[derive(Clone)]
pub enum PlayerMsg {
    /// 外观（材质 / 浓度 / 透明度 / 边框 / 圆角）已变更：重绘一次即可，
    /// `view()` 自己会重新读 `crate::prefs::appearance::get()` 并发布窗口视觉。
    AppearanceChanged,
    // ── 交换链 / 窗口 ──
    /// SwapChainPanel 事件：Metrics（尺寸/缩放）或 Rendering（每帧）
    Surface(SwapChainPanelEvent),
    /// 尺寸去抖到期：真正重建交换链/缩放画面
    SurfaceResize,

    // ── 生命周期 ──
    /// 视频切换（相关视频/结束横幅/合集/分P列表）
    SetBvid(String),
    /// 详情加载完成
    DetailDone(Res<()>),
    /// 播放 URL 后台预探测完成（仅诊断参考）
    ProbeDone(bool),
    /// 用户点播放（播放请求 +1 → 触发 open）
    RequestPlay,

    // ── 播放状态 ──
    /// 整值替换（500ms 轮询 / 结束态 / 缓冲态）
    SetPlayState(PlayState),
    /// 仅置 is_playing（乐观反馈）
    SetPlaying(bool),
    /// 仅置 buffering
    SetBuffering(bool),
    /// 仅置倍速
    SetRate(f64),
    /// 仅置音量
    SetVolume(f64),
    /// 音量**增量**（↑/↓ 快捷键）。必须是增量而不是渲染期算好的绝对值：
    /// 加速键闭包只在重渲染时才重建，闭包捕获的绝对值会在同一渲染帧内的
    /// 连续按键里反复发同一个目标值（按第二下等于没按）。增量由 `update`
    /// 在 UI 线程读**内核当前音量**后叠加。
    AdjustVolume(f64),
    /// 仅置弹幕开关
    SetDanmakuOn(bool),
    /// 切画质过渡提示
    SetSwitchNotice(Option<String>),
    /// 画质切换（AUTO_QN = 进自动模式）
    SetQn(u64),
    /// 分P 切换
    SetPage(u64),
    /// 弹幕时间线后台拉取完成（数据已写进 Arc 槽，UI 线程消费）
    DanmakuDone(Res<()>),
    /// 画质/分P 新流地址已就绪（detail 已回写）→ 重开
    StreamReady,
    /// 画质/分P 拉流失败
    StreamFailed(String),
    /// 自愈链耗尽后"按 default 重拉 play_url"的**后台**结果。
    ///
    /// 重拉是一次网络往返（慢网数秒），绝不能同步跑在 UI 线程上（消息泵会被
    /// 堵死，整窗卡住）。后台线程拉完把新 URL 写回 detail，回这条消息：
    /// `Ok(Some(提示))` = 成功且原镜像被临时降级（要落一条浮层提示）；
    /// `Ok(None)` = 成功；两种都重新走 `maybe_open`（此时 deadline/候选链
    /// 都按新 URL 重建）。`Err` = 失败，只记日志。
    HealReload(Res<Option<String>>),
    /// 结束态
    SetEnded(bool),
    /// 全屏
    SetFullscreen(bool),
    /// 500ms 播放轮询（自唤醒链）
    Poll,
    /// 1s FPS/诊断采样（自唤醒链）
    Fps,
    /// open 提交后的 100ms 收尾（原 timer100）
    OpenSettled,
    /// 重开后恢复渲染（policy 重开路径的一次性 100ms）
    ResumeRender,

    // ── 控制条显隐 ──
    /// 视频区/控制条上有指针移动
    ControlsActivity,
    /// 1s 静止检查（自唤醒链）
    ControlsTick,
    /// 200ms 离开延迟确认
    ControlsExit,

    // ── 诊断 ──
    SetDiagOpen(bool),
    SetDiagNet(NetworkDiag),
    SetDiagStats(Box<erika::presenter::PresenterStats>),

    // ── 字幕 ──
    SubtitleSelect(usize),
    SetSubtitleStyle(Box<crate::prefs::subtitle::SubtitleStyle>),
    SetStyleOpen(bool),
    SetColorPickerOpen(bool),

    // ── 弹幕样式 / 弹幕发送 ──
    SetDanmakuStyle(Box<crate::prefs::danmaku::DanmakuStyle>),
    SetDanmakuStyleOpen(bool),
    SetDanmakuInputOpen(bool),
    SendDanmaku,
    DanmakuTyped(String),
    DanmakuSendDone(Res<()>),

    // ── 评论区 ──
    CommentSeq(u64),
    /// 主评论列表滚动到近底（滚动观察回调排的消息）→ 自动拉下一页
    CommentAutoLoad,
    CommentSort(u32),
    /// 主评论页拉取完成（列表/游标已由后台线程写回各自 Arc 槽）
    CommentPageDone(Res<()>),
    OpenThread(CommentItem),
    CloseThread,
    ReplySeq(u64),
    /// 回复列表滚动到近底 → 自动拉下一页（同 `CommentAutoLoad`）
    ReplyAutoLoad,
    /// 楼中楼回复页拉取完成（同上）
    ReplyPageDone(Res<()>),
    CommentTyped(String),
    SendComment,
    ReplyTyped(String),
    OpenReply((i64, i64, String)),
    SendReply,
    CancelReply,
    CommentSendDone(Res<()>),
    SetActiveTab(u32),

    // ── 账号互动 ──
    Toview,
    ToviewDone(Res<()>),
    Action(PlayAction),
    ActionDone(Res<PlayAction>),
    RelationDone(Res<(bool, bool, bool)>),
    SetShareOpen(bool),
    ShareAction(ShareAction),
    SetShareFeedback(Option<String>),
    ToggleFollow,
    FollowQueryDone(Res<bool>),
    FollowDone(Res<()>),
    ToggleFav,
    FavLoad,
    FavLoaded(Res<Vec<FavFolderModel>>),
    AddFav(u64),
    FavAddDone(Res<()>),

    // ── 其它 UI ──
    SetDragTip(u32),
    SetCoverHover(bool),
    /// 指针停在进度条上（`Slider` 自身没有指针事件，由包一层的 `Border` 上报）
    SetSliderHover(bool),
    SetSbToast(Option<(String, Instant)>),
    /// 绝对 seek 到指定毫秒（空降助手"手动跳过"按钮；旧实现是渲染期闭包内
    /// 直接 `p.seek(end)`，新版渲染期不持有 Player 借用 → 排队到 update）
    SbSkipManual(u32),
    /// 相对 seek（键盘 ← / → 的 ±5s；旧实现是快捷键回调内直接
    /// `p.seek(p.position() ± 5.0)`，同上改为排队）
    SeekBy(f64),
    /// 切换静音（旧 M 快捷键；新库没有 M 键 → 控制条静音按钮走这里）
    ToggleMute,
    /// 播放/暂停切换（空格键 / 控制条播放键）
    ///
    /// 旧实现是回调闭包内直接操作 Player：在播 → `pause()`；已 open 过 →
    /// `play()`；否则递增播放请求触发 open。新版回调不能持 Player 借用，
    /// 把这段判定搬进 `update`。
    TogglePlay,
    /// 什么都不做。
    ///
    /// 新版事件回调是 `Callback<T>`（映射闭包**必须有返回值**），而有些分支
    /// 语义上就是"不排队任何消息"——旧实现的 `DispatcherTimer` 闭包可以直接
    /// `return`。这里有两条路：直接省略 `.on_*` 绑定（会丢掉订阅），或发一条
    /// 空消息。后者更安全，也让"忽略本次事件"的意图在代码里显式可见。
    Noop,
}

// ===================== 组件 =====================

/// 播放窗口组件（`Input` = 初始 bvid；可经 `window_bus` 开窗）。
pub struct PlayerWindow {
    // ── 输入 ──
    /// 当前视频 bvid（相关视频/合集切换会改写）
    bvid: String,

    // ── 播放器内核句柄（`!Send`，留 UI 线程） ──
    player: Rc<RefCell<Option<Player>>>,
    /// 交换链桥代理（字段顺序必须在 `player` 之后，保证 `Player` 先析构）
    panel_proxy: Option<Box<PanelProxy>>,
    /// SwapChainPanel 类型化引用（`observe_surface` / 挂链 / 摘链）
    surface: ElementRef<SwapChainPanel>,
    /// 面板合成缩放（DPI）：DIP → 物理像素换算
    surface_scale: Rc<Cell<f32>>,
    /// 待处理的可视尺寸（物理像素 + 同一份 DPI 缩放）；由 150ms 去抖 timer 消费。
    /// 缩放必须与尺寸一起带过去：内核用它换算弹幕/字幕视口（见 `Player::resize`）。
    pending_size: Rc<Cell<Option<(u32, u32, f64)>>>,
    /// 主评论列表 `ScrollViewer` 的类型化引用（无限滚动的滚动观察绑定它）
    comment_scroll_ref: ElementRef<ScrollViewer>,
    /// 楼中楼回复列表 `ScrollViewer` 的类型化引用（同上）
    thread_scroll_ref: ElementRef<ScrollViewer>,
    /// "已在近底区"的边沿标记：滚动观察回调只在**进入近底**时排一次
    /// `CommentAutoLoad`（避免每个滚动像素都排队）
    comment_scroll_armed: Rc<Cell<bool>>,
    /// 楼中楼回复列表的同款边沿标记
    thread_scroll_armed: Rc<Cell<bool>>,

    // ── 详情 ──
    detail: Arc<Mutex<Option<VideoDetailModel>>>,
    /// 当前期望详情的 bvid（防陈旧响应写回）：拉详情 fire 无 generation 机制，
    /// 快速连点相关视频 B→C 时 B 的慢响应晚到会把 C 的详情覆盖成 B 的
    ///（标题/相关视频错位）。fire 闭包写回前与它比对，过期即丢弃。
    expected_bvid: Arc<Mutex<String>>,
    detail_error: bool,
    /// 详情请求状态（旧 `detail_mutation`）
    detail_state: ReqState<()>,

    // ── 播放状态 ──
    play_state: PlayState,
    /// 弹幕开关真实源：播放轮询每次用快照重建 play_state，若硬编码
    /// danmaku_on: true 会覆盖用户 toggle（"弹幕消失一下又重新出现"）。
    danmaku_enabled: Rc<Cell<bool>>,
    /// 倍速真实源：与弹幕开关同理——轮询重建会覆盖 rate（按钮跳回"1.00x"）。
    rate_ref: Rc<Cell<f64>>,
    /// 播放请求计数（渲染信号）：递增会让 `maybe_open` 重跑 open/play。
    /// 实时值另存 AtomicU32：open 完成的 100ms timer 读它判断"用户点过播放
    /// 才 play"，否则旧 timer 读到构建时的 0，把用户刚点的播放误判成 preload。
    play_requested: u32,
    play_req_atomic: Arc<AtomicU32>,
    /// open 已处理的播放请求数：区分"用户新点播放"与无关重跑
    last_handled_play_req: Arc<AtomicU32>,
    /// self-heal 换源后待补发 preload 的标记
    preload_pending: Arc<AtomicBool>,
    /// self-heal 换源续播：播放中 fatal（Error）换源重开后，poll 检测到 Ready
    /// 时补发 play + seek 回换源前位置（避免"进度归零 + 需重新点播放"）。
    resume_after_heal: Arc<AtomicBool>,
    heal_resume_pos_ms: Arc<AtomicU64>,
    /// open 失败自愈：候选源队列（主源/官方直链/兜底镜像）+ 重试游标
    retry_sources: Arc<Mutex<Vec<(String, Option<String>)>>>,
    retry_index: Arc<AtomicUsize>,
    /// 自愈候选耗尽标志：耗尽后 poll 不再每 500ms 重复执行耗尽分支
    heal_exhausted: Arc<AtomicBool>,
    /// 耗尽后"重拉 play_url"的节流时间戳（ms）。
    ///
    /// 那一段在 500ms 轮询里，不加节流就是每半秒打一次 play_url —— 遇到**风控**
    /// （87008/-352 之类，换 CDN 完全无效）时等于一直踩风控，越试越坏。这里限成
    /// 30 秒一次。
    heal_reload_at: Arc<AtomicU64>,
    /// 画质切换请求（0 = 无）
    switch_qn: u64,
    /// 画质"自动"模式（ABR 升降档的依据）：**由用户显式选择，绝不默认开启**。
    /// 初始值跟随设置页画质偏好；播放器画质菜单可临时切换，不回写偏好。
    auto_qn: Rc<Cell<bool>>,
    /// 画质/分P 切换过渡提示（"正在切换画质…"）
    switch_notice: Option<String>,
    /// 分P 切换请求（cid，0 = 无）
    switch_page: u64,
    /// 播放 URL 预探测结果（后台 HEAD，写 Arc；仅诊断参考）
    url_probe: Arc<Mutex<Option<(String, bool)>>>,
    probe_state: ReqState<()>,
    /// 最近一次有效播放位置（ms）：self-heal 进入 Error 时 Erika 已把
    /// media_time 清零，用它作换源续播回退点才是用户真实位置。
    last_good_pos_ms: Arc<AtomicU64>,
    /// URL 有效期（`deadline`，绝对 Unix 毫秒）：B 站 playurl 直链带签名 +
    /// deadline，过期即 403（实测约 2h13m）。
    ///
    /// ⚠️ **当前只有写、没有读**：写入点在 `open-effect`（见那里的注释），
    /// 而"临近过期主动重拉"的判定（`playback::url_ttl::deadline_ms_expiring`）
    /// **尚未接线**——所以过期后仍靠「403 → Error → 自愈链重拉」兜底。
    /// 详见 `src/playback/url_ttl.rs` 模块头的「接线状态」。
    play_url_deadline_ms: Arc<AtomicU64>,
    /// 已为哪个 deadline 值触发过刷新（去重）。同样**尚未被读取**
    /// （见上），先保留字段以承接未来的接线。
    deadline_refresh_token: Arc<AtomicU64>,

    // ── 空降助手（SponsorBlock） ──
    sb_segments: Arc<Mutex<Vec<bpi_rs::sponsorblock::SegmentItem>>>,
    /// 跳过 Toast（文本 + 时刻，3s 自动消失）
    sb_toast: Option<(String, Instant)>,
    /// "跳过一次"已消费 UUID
    sb_skipped_once: Arc<Mutex<HashSet<String>>>,
    /// 手动跳过按钮当前激活片段（uuid, start, end, 标签）
    sb_manual: Arc<Mutex<Option<(String, f64, f64, String)>>>,

    // ── 播放源策略锚点（阈值/判据全在 src/player/policy.rs） ──
    recovered_ticks: Arc<AtomicU32>,
    abr_last_downshift_ms: Arc<AtomicU64>,
    stall_ticks: Arc<AtomicU32>,
    stall_last_pos_ms: Arc<AtomicU64>,
    stall_last_reopen_ms: Arc<AtomicU64>,
    starve_ticks: Arc<AtomicU32>,
    healthy_ticks: Arc<AtomicU32>,
    /// 起播缓冲门槛兜底放行时刻（ms；0 = 未拦截）
    start_gate_deadline_ms: Arc<AtomicU64>,
    net_notice_active: Arc<AtomicBool>,
    /// 当前源打开时刻（ms）：缓冲爬坡宽限与双流停滞基准的起点
    source_opened_at_ms: Arc<AtomicU64>,
    /// 轮询去重键 `(playing, shown_pos_ms)`：与上次相同时提前返回，不再重写
    /// `play_state`（避免无变化的重渲染）。
    ///
    /// **实例字段而不是进程级 static**：本项目允许同时开多个播放窗口（见
    /// `open_player_window` 注释——旧版"单播放窗口"约束已随新版 reactor 删除）。
    /// 进程级去重会让两个窗口互相压制：后开的窗口把键置成自己的值，先开的窗口
    /// 每 tick 都判定"与上次相同"直接返回 → 它的 `play_state` 再不被写入
    /// （进度/时间冻住）。`Cell` 足够——`poll_tick` 只在 UI 线程跑。
    poll_last_key: Cell<u64>,
    /// 上一 tick 是否在播（新播放 run 的边沿检测）。
    ///
    /// **必须是实例字段**：进程级 static 下两个播放窗口同时播放时，
    /// `if playing && !PREV.swap(true)` 的第二个窗口恒为 false → 它永远不写
    /// `source_opened_at_ms` → `opened_ms == 0` → `since_open_sec` 恒 0 →
    /// `is_starving` / `is_healthy` / `is_recovered`（都要求过 `RAMP_GRACE_SEC`）
    /// 全部恒 false → `decide` 只剩 `ReopenFrozen`：**换 host / 升降档 /
    /// 「网络较慢」提示对该窗口全部 Hold**（自动策略永久失效）。
    prev_playing: Cell<bool>,
    /// 双流累计下载字节（上一 tick）与「上次增长时刻」：停滞秒的基线。
    ///
    /// **必须是实例字段**（同 [`PlayerWindow::prev_playing`]）：两个窗口的 poll
    /// 在同一 UI 线程交替执行，进程级 static 会让 `swap` 把彼此的基线互相覆盖
    /// → `downloaded_bytes > 上次` 变成**跨窗口比较**，`stalled_sec` 要么每 tick
    /// 被刷新（真死流检不出来）要么算出巨值（无收益换 host、给健康 host 记
    /// 失败分、甚至触发整流重开）。
    last_video_dl: Cell<u64>,
    last_audio_dl: Cell<u64>,
    last_video_growth_ms: Cell<u64>,
    last_audio_growth_ms: Cell<u64>,
    /// 换 host / 重开共用锚点（`since_switch_ms` 冷却基准）与升档独立锚点
    /// （`since_upshift_ms`）。同样必须是实例字段：多窗口共用一个冷却锚点时，
    /// 一个窗口换 host 会把另一个窗口的冷却一起重置（冷却形同虚设）。
    last_source_switch_ms: Cell<u64>,
    last_upshift_ms: Cell<u64>,
    /// 预载期停滞自愈（未点播放时）的三个锚点：字节基线 / 上次增长 / 上次换源。
    /// 同属"多窗口会互相覆盖基线"的量，一并为实例字段。
    last_preload_dl: Cell<u64>,
    last_preload_growth_ms: Cell<u64>,
    last_preload_switch_ms: Cell<u64>,
    /// 「结束」判定的一次性去重标志（见 [`PlayerWindow::poll_tick`] 结尾分支）。
    /// 进程级 static 会让第二个播放窗口的结束横幅被吞。
    ended_marked: Cell<bool>,

    // ── 弹幕时间线 ──
    danmaku: Arc<Mutex<Option<erika::danmaku::DanmakuTimeline>>>,
    danmaku_state: ReqState<()>,

    // ── 全屏 / 结束 / 已播 ──
    fullscreen: bool,
    ended: bool,
    /// 视频是否已开始播放过（任一时刻 playing=true）：暂停时 overlay 需保留
    /// 视频最后一帧而不是显示封面——封面只在**从未播放**时显示。
    ever_played: bool,
    ever_played_ref: Arc<AtomicBool>,

    // ── FPS 面板 / 诊断浮窗 ──
    fps_text: String,
    diag_open: bool,
    diag_net: NetworkDiag,
    diag_stats: erika::presenter::PresenterStats,

    // ── 恢复进度 / open 状态 ──
    /// 恢复播放进度（秒；open 完成后 seek）
    resume_pos: Rc<Cell<f64>>,
    /// 当前媒体已 open 过（true → 点播放直接 play，不从新 open 从头播）
    opened_once: Rc<Cell<bool>>,
    /// 画质/分P 切换前的播放状态（Some(是否在播放)）：重开完成时按它决定
    /// play/保持暂停，配合 resume_pos seek 回原位置。用一次即清。
    switch_playing: Rc<Cell<Option<bool>>>,

    // ── 控制栏显隐（PiliPlus 桌面端逻辑） ──
    /// 初始隐藏；鼠标进入/移动 → 显示 + 刷新交互时间戳；静止 3s → 自动隐藏；
    /// 移出 → 短延迟确认后隐藏；拖进度条中不自动隐藏。
    controls_visible: bool,

    // ── 字幕 ──
    subtitle_tracks: Arc<Mutex<Vec<SubtitleTrackModel>>>,
    /// 当前选中索引（0=关闭字幕，1..= 轨道列表第 idx-1 项）
    subtitle_idx: Rc<Cell<usize>>,
    /// 后台下载完成待应用（track_id, vtt_path）
    pending_subtitle: Arc<Mutex<Option<(u64, String)>>>,
    subtitle_style: crate::prefs::subtitle::SubtitleStyle,
    style_open: bool,
    /// 字幕面板内"自定义颜色"子视图开关
    color_picker_open: bool,

    // ── 弹幕样式 ──
    danmaku_style: crate::prefs::danmaku::DanmakuStyle,
    /// 实时值（500ms 轮询重设兜底：自愈重建后 presenter 用默认 config）
    danmaku_style_ref: Rc<RefCell<crate::prefs::danmaku::DanmakuStyle>>,
    danmaku_style_open: bool,

    // ── 评论区（M4 楼中楼） ──
    /// 主评论列表。**内层是 `Arc<Vec<_>>`**：写侧整体替换（后台线程构造新表），
    /// 渲染侧只 clone 一次 Arc——旧实现每次渲染都深拷贝整个 Vec（上限
    /// `COMMENTS_CAP`=300 条、每条 4 个 String），而播放中每 500ms 就重渲染一次。
    comments: Arc<Mutex<Arc<Vec<CommentItem>>>>,
    /// 评论游标（游标式分页）：next_offset + 是否到底 + 拉取触发序号
    comment_cursor: Arc<Mutex<Option<String>>>,
    comment_is_end: Arc<AtomicBool>,
    comment_fetch_seq: u64,
    /// 评论请求**代际**：每次发请求 +1，响应回来比一次，不一致即丢弃。
    /// 旧实现只比 bvid——切排序后旧排序那一页仍满足"bvid 相同"，会被当成
    /// 合法追加塞进新列表（重复 rpid → keyed key 重复 → DuplicateKey）。
    comments_gen: Arc<AtomicU64>,
    /// 评论排序：0=热度（默认，like）｜1=时间（官方时序）
    comment_sort: u32,
    comment_total: Arc<Mutex<u64>>,
    comment_error: Arc<Mutex<Option<String>>>,
    comment_state: ReqState<()>,
    /// 楼中楼下钻视图：Some(root) = 正在查看该楼回复
    thread_root: Option<CommentItem>,
    /// 楼中楼回复列表（内层同样 `Arc<Vec<_>>`，理由见 `comments`）
    thread_replies: Arc<Mutex<Arc<Vec<CommentItem>>>>,
    thread_loaded_pages: Arc<AtomicU32>,
    thread_total: Arc<Mutex<u64>>,
    thread_is_end: Arc<AtomicBool>,
    thread_fetch_seq: u64,
    thread_state: ReqState<()>,
    /// 楼中楼请求代际（换楼后旧的在飞响应必须整条丢弃，否则回复会串台）
    thread_gen: Arc<AtomicU64>,
    /// 右侧 tab：0=相关视频，1=评论，2=播放列表，3=合集
    active_tab: u32,

    // ── 稍后再看 ──
    toview_req: u32,
    toview_state: ReqState<()>,

    // ── 互动状态（点赞/投币/收藏） ──
    has_like: bool,
    has_coin: bool,
    has_fav: bool,
    rel_state: ReqState<()>,
    /// 分享面板开关 + 操作结果反馈文字
    share_open: bool,
    share_feedback: Option<String>,
    /// 操作栏账号动作（点赞/投币）请求 + 状态
    action_req: Option<(PlayAction, u32)>,
    action_state: ReqState<PlayAction>,

    // ── 关注 UP 主 ──
    followed: bool,
    follow_query_state: ReqState<()>,
    follow_action_req: u32,
    follow_state: ReqState<()>,

    // ── 弹幕发送 ──
    /// 输入受控但值存 Arc：on_text_changed 写它（同步、不触发重渲染），
    /// 渲染读它传 value。reconciler 对相同 Text 不 set → 不丢输入、不循环。
    danmaku_input: Arc<Mutex<String>>,
    /// 弹幕输入框的**重建版本号**（`KeyedView` 的 key 用它，而不是输入内容）。
    ///
    /// 旧实现拿"输入是否为空"当 key（`danmaku-input-0/1`）：用户敲下第一个字符
    /// 后，下一次重渲染（播放中每 500ms 必有一次）key 就从 0 变 1 → `KeyedView`
    /// 重建 `TextBox` → **焦点与中文输入法候选一起丢失**（用户反馈"敲第一个字
    /// 就丢焦点"）。版本号只在"输入已被发送清空"时自增：重建时机与旧意图一致
    /// （清空后要重建出一个空框，因为 TextBox 是非受控的），打字期间 key 恒定。
    danmaku_input_rev: u32,
    danmaku_send_state: ReqState<()>,
    danmaku_input_open: bool,
    /// 弹窗与播放联动：打开时暂停并记录原状态，关闭时若原先在播则恢复
    danmaku_was_playing: Rc<Cell<bool>>,

    // ── 评论 / 回复发送 ──
    comment_input: Arc<Mutex<String>>,
    reply_input: Arc<Mutex<String>>,
    /// 记录当前展开回复框的 (root 一级 rpid, parent 二级 rpid, 被回复用户名)
    reply_target: Option<(i64, i64, String)>,
    /// 待发送评论：(内容, root, parent, 被回复用户名)
    pending_comment: Arc<Mutex<Option<(String, i64, i64, String)>>>,
    comment_send_req: u32,
    comment_send_state: ReqState<()>,
    /// 发送成功的 rpid + 内容 + root（后台风控检测线程读取）
    sent_rpid: Arc<Mutex<Option<(u64, String, i64)>>>,

    // ── 收藏到收藏夹 ──
    fav_open: bool,
    fav_folders: Arc<Mutex<Vec<FavFolderModel>>>,
    fav_load_req: u32,
    fav_state: ReqState<()>,
    /// 待加入收藏夹：(aid, media_id)
    fav_add_req: Option<(u64, u64)>,
    fav_add_state: ReqState<()>,

    // ── 进度条 / 封面交互 ──
    /// 拖拽进度条时的 tooltip 显示位置（ms）
    drag_tip_ms: u32,
    /// 进度条实测宽度（DIP）：`Slider::on_size_changed` 回调写入。
    /// 自绘拖拽 tooltip 要跟随 thumb 定位（`value/max × 宽度`）、缓存条长度也要按
    /// 实际宽度换算，因此必须知道真实宽度（首帧回调到达前用 `SLIDER_W_EST` 兜底）。
    slider_width: Rc<Cell<f64>>,
    cover_hover: bool,
    /// 指针停在进度条上（`SetSliderHover` 落状态）：hover（未拖拽）时也显示
    /// 时间 tooltip。
    slider_hover: bool,

    // ── 一次性小状态 ──
    /// detail 数据加载完成前"立即进播放页"失败提示的兜底
    warm_bvid: Rc<RefCell<String>>,
    /// info_section 浮窗打开瞬间的按钮水平位置（估算 x）：浮窗打开期间按钮
    /// 文案变化不影响浮窗水平定位（避免跳动）
    popup_anchor_x: Rc<Cell<(f64, f64)>>,

    // ── 定时器（全部由组件持有；重设前先 cancel） ──
    /// 500ms 播放轮询
    poll_timer: Option<ComponentTimer>,
    /// 1s FPS/诊断采样
    fps_timer: Option<ComponentTimer>,
    /// 1s 控制条静止检查
    controls_timer: Option<ComponentTimer>,
    /// 150ms 交换链 resize 去抖
    resize_timer: Option<ComponentTimer>,
    /// 一次性定时器注册表：**容量上限 + 淘汰最旧**（防缓慢内存泄漏）
    one_shot_timers: Vec<(u64, ComponentTimer)>,
}
impl PlayerWindow {
    // ===================== 定时器（自唤醒链） =====================

    /// 启动/续接 500ms 播放轮询（自唤醒链：update 收到 Tick 后再起下一个）。
    fn arm_poll(&mut self, cx: &ComponentContext<Self>) {
        if let Some(t) = self.poll_timer.take() {
            t.cancel();
        }
        self.poll_timer = cx
            .set_timeout(Duration::from_millis(500), PlayerMsg::Poll)
            .ok();
    }

    /// 启动/续接 1s FPS + 诊断采样。
    fn arm_fps(&mut self, cx: &ComponentContext<Self>) {
        if let Some(t) = self.fps_timer.take() {
            t.cancel();
        }
        self.fps_timer = cx
            .set_timeout(Duration::from_secs(1), PlayerMsg::Fps)
            .ok();
    }

    /// 启动/续接 1s 控制条静止检查（静止超 3s 自动隐藏）。
    fn arm_controls(&mut self, cx: &ComponentContext<Self>) {
        if let Some(t) = self.controls_timer.take() {
            t.cancel();
        }
        self.controls_timer = cx
            .set_timeout(Duration::from_millis(1000), PlayerMsg::ControlsTick)
            .ok();
    }

    /// 注册一个一次性定时器（容量 16、淘汰最旧——防缓慢内存泄漏）。
    fn arm_one_shot(&mut self, cx: &ComponentContext<Self>, delay: Duration, msg: PlayerMsg) {
        if let Ok(timer) = cx.set_timeout(delay, msg) {
            self.one_shot_timers
                .push((ONE_SHOT_TID.fetch_add(1, Ordering::Relaxed), timer));
            while self.one_shot_timers.len() > 16 {
                // `Vec::remove` 返回被淘汰的 `ComponentTimer`（`#[must_use]`）——
                // 它的 Drop 会取消定时器，这里显式丢弃即为"淘汰即取消"。
                let _ = self.one_shot_timers.remove(0);
            }
        } else {
            eprintln!("[play] Player 未创建（SwapChainPanel 未挂载）");
        }
    }
}

// ===================== Component =====================

impl Component for PlayerWindow {
    type Input = String;
    type Message = PlayerMsg;

    fn create(input: &String, cx: &ComponentContext<Self>) -> Self {
        let bvid = input.clone();
        // 外观变更广播：设置页改完，靠这条消息把本窗口叫醒重绘。
        let appearance_tx = cx.sender();
        crate::prefs::appearance::subscribe(move || {
            let _ = appearance_tx.send(PlayerMsg::AppearanceChanged);
        });
        let mut window = Self {
            bvid: bvid.clone(),
            player: Rc::new(RefCell::new(None)),
            panel_proxy: None,
            surface: ElementRef::new(),
            surface_scale: Rc::new(Cell::new(1.0f32)),
            pending_size: Rc::new(Cell::new(None)),
            comment_scroll_ref: ElementRef::new(),
            thread_scroll_ref: ElementRef::new(),
            comment_scroll_armed: Rc::new(Cell::new(false)),
            thread_scroll_armed: Rc::new(Cell::new(false)),
            detail: Arc::new(Mutex::new(None)),
            expected_bvid: Arc::new(Mutex::new(bvid.clone())),
            detail_error: false,
            detail_state: ReqState::Idle,
            play_state: PlayState::default(),
            danmaku_enabled: Rc::new(Cell::new(true)),
            rate_ref: Rc::new(Cell::new(1.0f64)),
            play_requested: 1,
            // **初值给 1（= 用户已经表达了播放意图）**：播放窗口只会由
            // `window_bus::WindowRequest::Player` 打开，而那来自用户点击卡片
            // ——"点了就是要看"，不该让 open 完成、内核 Ready 之后停在那里
            // 等用户再点一次播放（旧实现初值 0 → `wants_play` 恒 false →
            // 进来黑屏转圈、必须手点播放才开始）。
            play_req_atomic: Arc::new(AtomicU32::new(1)),
            last_handled_play_req: Arc::new(AtomicU32::new(0)),
            preload_pending: Arc::new(AtomicBool::new(false)),
            resume_after_heal: Arc::new(AtomicBool::new(false)),
            heal_resume_pos_ms: Arc::new(AtomicU64::new(0)),
            retry_sources: Arc::new(Mutex::new(Vec::new())),
            retry_index: Arc::new(AtomicUsize::new(0)),
            heal_exhausted: Arc::new(AtomicBool::new(false)),
            heal_reload_at: Arc::new(AtomicU64::new(0)),
            switch_qn: 0,
            auto_qn: Rc::new(Cell::new(crate::prefs::playback::is_auto())),
            switch_notice: None,
            switch_page: 0,
            url_probe: Arc::new(Mutex::new(None)),
            probe_state: ReqState::Idle,
            last_good_pos_ms: Arc::new(AtomicU64::new(0)),
            play_url_deadline_ms: Arc::new(AtomicU64::new(0)),
            deadline_refresh_token: Arc::new(AtomicU64::new(0)),
            sb_segments: Arc::new(Mutex::new(Vec::new())),
            sb_toast: None,
            sb_skipped_once: Arc::new(Mutex::new(HashSet::new())),
            sb_manual: Arc::new(Mutex::new(None)),
            recovered_ticks: Arc::new(AtomicU32::new(0)),
            abr_last_downshift_ms: Arc::new(AtomicU64::new(0)),
            stall_ticks: Arc::new(AtomicU32::new(0)),
            stall_last_pos_ms: Arc::new(AtomicU64::new(u64::MAX)),
            stall_last_reopen_ms: Arc::new(AtomicU64::new(0)),
            starve_ticks: Arc::new(AtomicU32::new(0)),
            healthy_ticks: Arc::new(AtomicU32::new(0)),
            start_gate_deadline_ms: Arc::new(AtomicU64::new(0)),
            net_notice_active: Arc::new(AtomicBool::new(false)),
            source_opened_at_ms: Arc::new(AtomicU64::new(0)),
            // u64::MAX = 哨兵（任何真实键都不可能等于它），首个 tick 必定写入
            poll_last_key: Cell::new(u64::MAX),
            prev_playing: Cell::new(false),
            // 与原来的进程级 static 初值一致：u64::MAX 表示"还没有基线"
            last_video_dl: Cell::new(u64::MAX),
            last_audio_dl: Cell::new(u64::MAX),
            last_video_growth_ms: Cell::new(0),
            last_audio_growth_ms: Cell::new(0),
            // 0 = "从未动作过"（宿主读时映射成冷却 u64::MAX）
            last_source_switch_ms: Cell::new(0),
            last_upshift_ms: Cell::new(0),
            last_preload_dl: Cell::new(u64::MAX),
            last_preload_growth_ms: Cell::new(0),
            last_preload_switch_ms: Cell::new(0),
            ended_marked: Cell::new(false),
            danmaku: Arc::new(Mutex::new(None)),
            danmaku_state: ReqState::Idle,
            fullscreen: false,
            ended: false,
            ever_played: false,
            ever_played_ref: Arc::new(AtomicBool::new(false)),
            fps_text: "UI -- fps".to_string(),
            diag_open: false,
            diag_net: NetworkDiag::default(),
            diag_stats: erika::presenter::PresenterStats::default(),
            resume_pos: Rc::new(Cell::new(0.0f64)),
            opened_once: Rc::new(Cell::new(false)),
            switch_playing: Rc::new(Cell::new(None)),
            // 打开播放器时先显示控制条（PiliPlus / 网页端同款）：用户需要立刻看到
            // 播放与进度控件；随后 3 秒无鼠标活动会由 ControlsExit/超时逻辑自动隐藏。
            controls_visible: true,
            subtitle_tracks: Arc::new(Mutex::new(Vec::new())),
            subtitle_idx: Rc::new(Cell::new(0usize)),
            pending_subtitle: Arc::new(Mutex::new(None)),
            subtitle_style: crate::prefs::subtitle::load(),
            style_open: false,
            color_picker_open: false,
            danmaku_style: crate::prefs::danmaku::load(),
            danmaku_style_ref: Rc::new(RefCell::new(crate::prefs::danmaku::load())),
            danmaku_style_open: false,
            comments: Arc::new(Mutex::new(Arc::new(Vec::new()))),
            comment_cursor: Arc::new(Mutex::new(None)),
            comment_is_end: Arc::new(AtomicBool::new(false)),
            comment_fetch_seq: 0,
            comments_gen: Arc::new(AtomicU64::new(0)),
            comment_sort: 0,
            comment_total: Arc::new(Mutex::new(0)),
            comment_error: Arc::new(Mutex::new(None)),
            comment_state: ReqState::Idle,
            thread_root: None,
            thread_replies: Arc::new(Mutex::new(Arc::new(Vec::new()))),
            thread_loaded_pages: Arc::new(AtomicU32::new(0)),
            thread_total: Arc::new(Mutex::new(0)),
            thread_is_end: Arc::new(AtomicBool::new(false)),
            thread_fetch_seq: 0,
            thread_state: ReqState::Idle,
            thread_gen: Arc::new(AtomicU64::new(0)),
            active_tab: 0,
            toview_req: 0,
            toview_state: ReqState::Idle,
            has_like: false,
            has_coin: false,
            has_fav: false,
            rel_state: ReqState::Idle,
            share_open: false,
            share_feedback: None,
            action_req: None,
            action_state: ReqState::Idle,
            followed: false,
            follow_query_state: ReqState::Idle,
            follow_action_req: 0,
            follow_state: ReqState::Idle,
            danmaku_input: Arc::new(Mutex::new(String::new())),
            danmaku_input_rev: 0,
            danmaku_send_state: ReqState::Idle,
            danmaku_input_open: false,
            danmaku_was_playing: Rc::new(Cell::new(false)),
            comment_input: Arc::new(Mutex::new(String::new())),
            reply_input: Arc::new(Mutex::new(String::new())),
            reply_target: None,
            pending_comment: Arc::new(Mutex::new(None)),
            comment_send_req: 0,
            comment_send_state: ReqState::Idle,
            sent_rpid: Arc::new(Mutex::new(None)),
            fav_open: false,
            fav_folders: Arc::new(Mutex::new(Vec::new())),
            fav_load_req: 0,
            fav_state: ReqState::Idle,
            fav_add_req: None,
            fav_add_state: ReqState::Idle,
            drag_tip_ms: 0,
            slider_width: Rc::new(Cell::new(0.0f64)),
            cover_hover: false,
            slider_hover: false,
            warm_bvid: Rc::new(RefCell::new(String::new())),
            popup_anchor_x: Rc::new(Cell::new((0.0f64, 0.0f64))),
            poll_timer: None,
            fps_timer: None,
            controls_timer: None,
            resize_timer: None,
            one_shot_timers: Vec::new(),
        };
        // 交换链桥代理：必须在任何 Player 创建之前就位（Erika attach 时要指针）。
        window.panel_proxy = Some(Box::new(PanelProxy {
            vtbl: &PANEL_PROXY_VTBL,
            surface: window.surface.clone(),
        }));
        // 进入窗口即拉详情（open 等在后面）
        window.load_detail(cx);
        window.arm_poll(cx);
        window.arm_fps(cx);
        window.arm_controls(cx);
        window
    }

    fn update(&mut self, msg: PlayerMsg, cx: &ComponentContext<Self>) {
        match msg {
            PlayerMsg::AppearanceChanged => {}
            // ── 交换链 / 尺寸 ──
            PlayerMsg::Surface(ev) => self.on_surface(ev, cx),
            PlayerMsg::SurfaceResize => self.on_surface_resize(),

            // ── 生命周期 ──
            PlayerMsg::SetBvid(bvid) => self.switch_bvid(bvid, cx),
            PlayerMsg::DetailDone(result) => self.on_detail_done(result, cx),
            PlayerMsg::ProbeDone(_ok) => {
                self.probe_state = req_ok();
            }
            PlayerMsg::DanmakuDone(result) => {
                self.danmaku_state = req_state(result);
                if self.danmaku_state.is_success() {
                    self.feed_danmaku();
                }
            }
            PlayerMsg::RequestPlay => {
                // 播放请求 +1 → 触发 open（实时计数供 open 完成的 timer 判定）
                self.play_req_atomic.fetch_add(1, Ordering::Relaxed);
                self.play_requested = self.play_requested.wrapping_add(1);
                self.maybe_open(cx);
            }

            // ── 播放状态 ──
            PlayerMsg::SetPlayState(state) => self.play_state = state,
            PlayerMsg::SetPlaying(playing) => self.play_state.is_playing = playing,
            PlayerMsg::SetBuffering(buffering) => self.play_state.buffering = buffering,
            PlayerMsg::SetRate(rate) => {
                self.rate_ref.set(rate);
                self.play_state.rate = rate;
            }
            // 音量：必须同时写内核。`poll_tick` 每 500ms 用 `p.volume()`
            // 回读内核真值覆盖 `play_state.volume`——只改状态会在下一轮询
            // 被拨回（滑块弹回原位、音量实际不可调）。
            PlayerMsg::SetVolume(volume) => {
                if let Ok(mut guard) = self.player.try_borrow_mut()
                    && let Some(p) = guard.as_mut()
                {
                    p.set_volume(volume);
                }
                self.play_state.volume = volume;
            }
            // 音量增量（↑/↓）：读内核**当前**值再叠加，并同步回写状态。
            // 内核读取失败（借用冲突）时整条跳过：宁可这半秒不调音量，也不能
            // 写一个与内核不一致的状态（下一轮询会用 p.volume() 拨回）。
            PlayerMsg::AdjustVolume(delta) => {
                if let Ok(mut guard) = self.player.try_borrow_mut()
                    && let Some(p) = guard.as_mut()
                {
                    let next = (p.volume() + delta).clamp(0.0, 1.0);
                    p.set_volume(next);
                    self.play_state.volume = next;
                }
            }
            PlayerMsg::SetDanmakuOn(on) => {
                self.danmaku_enabled.set(on);
                self.play_state.danmaku_on = on;
            }
            PlayerMsg::SetSwitchNotice(notice) => self.switch_notice = notice,
            PlayerMsg::SetQn(qn) => self.switch_qn_request(qn, cx),
            PlayerMsg::SetPage(cid) => self.switch_page_request(cid, cx),
            PlayerMsg::StreamReady => self.maybe_open(cx),
            PlayerMsg::HealReload(result) => match result {
                Ok(notice) => {
                    if let Some(text) = notice {
                        self.switch_notice = Some(text);
                    }
                    // 新 URL 已写回 detail → 重新走 open（本轮 open 已在上次
                    // 进入时提前返回，没有拿旧 URL 开流）
                    self.maybe_open(cx);
                }
                Err(e) => crate::core::diag::diag(format!("[open] 降级重拉 play_url 失败: {e}")),
            },
            PlayerMsg::StreamFailed(e) => {
                crate::core::diag::diag(format!("[switch] 拉流失败: {e}"));
                let mut prev = self.play_state.clone();
                prev.is_playing = false;
                prev.buffering = false;
                self.play_state = prev;
                // 失败必须把"切换态"清干净：
                // - `switch_notice` 是渲染期的"正在切换画质…"浮层，不清就**永久挂屏**；
                // - `switch_playing` 是 `open_settled` 用来恢复播放/暂停的"切换前
                //   状态"，残留的 `Some(false)` 会命中那条 `else if switch_now ==
                //   Some(false)` 分支 → 用户之后真正点的那次播放被吞掉（点了不播）；
                // - `switch_qn` 归 0 = 无待处理切换。
                self.switch_notice = None;
                self.switch_playing.set(None);
                self.switch_qn = 0;
            }
            PlayerMsg::SetEnded(ended) => self.ended = ended,
            PlayerMsg::SetFullscreen(on) => {
                self.fullscreen = on;
                apply_fullscreen(&self.player, on);
            }
            PlayerMsg::Poll => {
                self.poll_tick(cx);
                self.arm_poll(cx);
            }
            PlayerMsg::Fps => {
                let (net, stats) = self.fps_tick();
                // 诊断快照经消息落状态（见 fps_tick 尾部注释）
                let _ = cx.sender().send(PlayerMsg::SetDiagNet(net));
                let _ = cx.sender().send(PlayerMsg::SetDiagStats(Box::new(stats)));
                self.arm_fps(cx);
            }
            PlayerMsg::OpenSettled => self.open_settled(cx),
            PlayerMsg::ResumeRender => {
                if let Ok(mut guard) = self.player.try_borrow_mut()
                    && let Some(p) = guard.as_mut()
                {
                    p.resume_rendering();
                }
            }

            // ── 控制条显隐 ──
            PlayerMsg::ControlsActivity => {
                // 单调钟（policy_now_ms）：CONTROLS_LAST_ACTIVE_AT 只用于
                // **间隔测量**（自动隐藏判定），墙钟被回拨/校时会把它变成
                // "永远刚交互过"→ 控制条永不自动隐藏。全部读写点已统一到
                // 这个时钟（此处 + ControlsExit + controls_tick）。
                CONTROLS_LAST_ACTIVE_AT.store(policy_now_ms(), Ordering::Relaxed);
                self.controls_visible = true;
            }
            PlayerMsg::ControlsTick => {
                self.controls_tick();
                self.arm_controls(cx);
            }
            PlayerMsg::ControlsExit => {
                // 鼠标离开视频区/控制条：**200ms 延迟确认**——期间若落到另一热点
                // （视频区↔控制条跨界，CONTROLS_LAST_ACTIVE_AT 被 on_pointer_moved
                // 刷新），到达时 idle < 200ms → 不隐藏，避免跨界闪烁。旧实现是
                // `schedule_controls_exit_delay` 里的 `DispatcherTimer::new_one_shot(200ms)`，
                // 新版用 `arm_one_shot` 注册一次性定时器，到点再发一条同消息复核。
                // 与写入端同用单调钟（见 ControlsActivity 分支说明）
                let now = policy_now_ms();
                let idle = now.saturating_sub(CONTROLS_LAST_ACTIVE_AT.load(Ordering::Relaxed));
                if idle < 200 {
                    self.arm_one_shot(cx, Duration::from_millis(200), PlayerMsg::ControlsExit);
                    return;
                }
                diag_log(&format!("[controls] exit-hide idle={idle}ms"));
                self.controls_visible = false;
            }

            // ── 诊断 ──
            PlayerMsg::SetDiagOpen(open) => self.diag_open = open,
            PlayerMsg::SetDiagNet(net) => self.diag_net = net,
            PlayerMsg::SetDiagStats(stats) => self.diag_stats = *stats,

            // ── 字幕 ──
            PlayerMsg::SubtitleSelect(sel) => self.subtitle_select(sel),
            PlayerMsg::SetSubtitleStyle(style) => {
                if let Ok(mut guard) = self.player.try_borrow_mut()
                    && let Some(p) = guard.as_mut()
                {
                    p.apply_subtitle_style(&style);
                }
                crate::prefs::subtitle::save(&style);
                self.subtitle_style = *style;
            }
            PlayerMsg::SetStyleOpen(open) => self.style_open = open,
            PlayerMsg::SetColorPickerOpen(open) => self.color_picker_open = open,

            // ── 弹幕样式 / 发送 ──
            PlayerMsg::SetDanmakuStyle(style) => {
                *self.danmaku_style_ref.borrow_mut() = (*style).clone();
                if let Ok(mut guard) = self.player.try_borrow_mut()
                    && let Some(p) = guard.as_mut()
                {
                    p.apply_danmaku_style(&style);
                }
                crate::prefs::danmaku::save(&style);
                self.danmaku_style = *style;
            }
            PlayerMsg::SetDanmakuStyleOpen(open) => self.danmaku_style_open = open,
            PlayerMsg::SetDanmakuInputOpen(open) => self.set_danmaku_input_open(open),
            PlayerMsg::SendDanmaku => self.send_danmaku(cx),
            PlayerMsg::DanmakuTyped(s) => {
                *self.danmaku_input.lock().unwrap() = s;
            }
            PlayerMsg::DanmakuSendDone(result) => self.danmaku_send_state = req_state(result),

            // ── 评论区 ──
            PlayerMsg::CommentSeq(seq) => {
                self.comment_fetch_seq = seq;
                self.fetch_comments(cx);
            }
            // 滚动近底自动加载：守卫都放在这里判——到底 / 加载中 / 已达内存
            // 上限时**必须**不拉（游标为 None 会被 `fetch_comments` 当成首页，
            // 整体替换列表 → 已读评论丢失）。
            PlayerMsg::CommentAutoLoad => {
                if !self.comment_state.is_loading()
                    && !self.comment_is_end.load(Ordering::Relaxed)
                    && self.comments.lock().unwrap().len() < COMMENTS_CAP
                {
                    self.comment_fetch_seq = self.comment_fetch_seq.wrapping_add(1);
                    self.fetch_comments(cx);
                }
            }
            PlayerMsg::CommentSort(sort) => self.comment_sort_request(sort, cx),
            PlayerMsg::CommentPageDone(result) => self.on_comment_page(result),
            PlayerMsg::OpenThread(root) => self.open_thread(root, cx),
            PlayerMsg::CloseThread => self.thread_root = None,
            PlayerMsg::ReplySeq(seq) => {
                self.thread_fetch_seq = seq;
                self.fetch_replies(cx);
            }
            // 回复列表滚动近底自动加载（守卫同 `CommentAutoLoad`；`fetch_replies`
            // 自身也会挡"已到底 / 已达上限"，这里再挡一层"正在加载"防重入）
            PlayerMsg::ReplyAutoLoad => {
                if !self.thread_state.is_loading() {
                    self.thread_fetch_seq = self.thread_fetch_seq.wrapping_add(1);
                    self.fetch_replies(cx);
                }
            }
            PlayerMsg::ReplyPageDone(result) => self.on_reply_page(result),
            PlayerMsg::CommentTyped(s) => {
                *self.comment_input.lock().unwrap() = s;
            }
            PlayerMsg::SendComment => self.send_comment(cx),
            PlayerMsg::ReplyTyped(s) => {
                *self.reply_input.lock().unwrap() = s;
            }
            PlayerMsg::OpenReply(target) => {
                *self.reply_input.lock().unwrap() = String::new();
                self.reply_target = Some(target);
            }
            PlayerMsg::SendReply => self.send_reply(cx),
            PlayerMsg::CancelReply => self.reply_target = None,
            PlayerMsg::CommentSendDone(result) => self.on_comment_send_done(result, cx),
            PlayerMsg::SetActiveTab(tab) => self.active_tab = tab,

            // ── 账号互动 ──
            PlayerMsg::Toview => self.request_toview(cx),
            PlayerMsg::ToviewDone(result) => self.toview_state = req_state(result),
            PlayerMsg::Action(action) => self.request_action(action, cx),
            PlayerMsg::ActionDone(result) => self.on_action_done(result),
            PlayerMsg::RelationDone(result) => self.on_relation_done(result),
            PlayerMsg::SetShareOpen(open) => self.share_open = open,
            PlayerMsg::ShareAction(action) => {
                // 分享结果是本地字符串（复制链接/打开浏览器），经 `SetShareFeedback`
                // 落状态——与 UI 只排队消息的纪律一致（也避免重复分支逻辑）。
                let fb = self.run_share_action(action);
                let _ = cx.sender().send(PlayerMsg::SetShareFeedback(Some(fb)));
            }
            PlayerMsg::SetShareFeedback(fb) => self.share_feedback = fb,
            PlayerMsg::ToggleFollow => self.request_follow(cx),
            PlayerMsg::FollowQueryDone(result) => self.on_follow_query_done(result),
            PlayerMsg::FollowDone(result) => self.on_follow_done(result),
            PlayerMsg::ToggleFav => self.toggle_fav(cx),
            PlayerMsg::FavLoad => self.load_fav_folders(cx),
            PlayerMsg::FavLoaded(result) => self.on_fav_loaded(result),
            PlayerMsg::AddFav(media_id) => self.add_fav(media_id, cx),
            PlayerMsg::FavAddDone(result) => self.on_fav_add_done(result),

            // ── 其它 UI ──
            PlayerMsg::SetDragTip(ms) => self.drag_tip_ms = ms,
            PlayerMsg::SetCoverHover(hover) => self.cover_hover = hover,
            PlayerMsg::SetSliderHover(hover) => self.slider_hover = hover,
            PlayerMsg::SetSbToast(toast) => self.sb_toast = toast,
            // 空降助手"手动跳过"：seek 到片段尾（旧实现是渲染期闭包直接
            // `p.seek(end)`；渲染期不持有 Player 借用，改在 update 里执行）
            PlayerMsg::SbSkipManual(ms) => {
                if let Ok(mut guard) = self.player.try_borrow_mut()
                    && let Some(p) = guard.as_mut()
                {
                    p.seek(ms as f64 / 1000.0);
                }
            }
            // 键盘 ← / →：±5s（旧实现直接在快捷键回调里改播放器位置）
            PlayerMsg::SeekBy(delta) => {
                if let Ok(mut guard) = self.player.try_borrow_mut()
                    && let Some(p) = guard.as_mut()
                {
                    p.seek((p.position() + delta).max(0.0));
                }
            }
            // 静音切换（旧 M 快捷键；新库 AcceleratorKey 无 M → 控制条按钮）
            PlayerMsg::ToggleMute => {
                if let Ok(mut guard) = self.player.try_borrow_mut()
                    && let Some(p) = guard.as_mut()
                {
                    let next = if p.volume() > 0.01 { 0.0 } else { 1.0 };
                    p.set_volume(next);
                    self.play_state.volume = next;
                }
            }
            // 播放/暂停切换（空格键 / 控制条播放键）。旧实现是回调闭包内
            // 直接操作 Player：在播 → pause；已 open 过 → play；否则递增
            // 播放请求计数触发 open（`maybe_open` 会完整走一次拉流）。
            PlayerMsg::TogglePlay => {
                // 乐观反馈：内核操作成功时记下新状态，随后用 `SetPlaying` 回写
                // 渲染快照（按钮文案 / 暂停版式立刻翻转），500ms 轮询再读回内核
                // 真实状态做校验——两边一致。
                let mut optimistic: Option<bool> = None;
                let handled = if let Ok(mut guard) = self.player.try_borrow_mut()
                    && let Some(p) = guard.as_mut()
                {
                    if p.is_playing() {
                        p.pause();
                        optimistic = Some(false);
                        true
                    } else if self.opened_once.get() {
                        p.play();
                        optimistic = Some(true);
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                if let Some(playing) = optimistic {
                    let _ = cx.sender().send(PlayerMsg::SetPlaying(playing));
                }
                if !handled {
                    // 未 open 过（或借用冲突）：走完整 open 流程
                    self.play_req_atomic.fetch_add(1, Ordering::Relaxed);
                    self.play_requested = self.play_requested.wrapping_add(1);
                    self.maybe_open(cx);
                }
            }
            // 显式空消息：回调里"忽略本次事件"的分支走这里（见枚举注释）
            PlayerMsg::Noop => {}
        }
    }

    fn view(&self, _input: &String, cx: &mut ViewContext<Self>) -> View {
        cx.window_title("Bili-rs 播放");
        // presenter 随 `self.fullscreen` 声明式发布：全屏状态变化 → update →
        // 重渲染 → visuals 里的 presenter 变为 FullScreen/Default → reactor 调
        // `AppWindow.SetPresenter(..)`（值不变时 reactor 不重复调系统 API）。
        // 这是**窗口本身**的呈现策略（去边框/去标题栏/铺满显示器），与
        // `render_body` 的布局退让互补（后者管窗口内布局）。
        cx.window_visuals(
            crate::prefs::appearance::get().apply(WindowVisuals::new().client_size(1120.0, 820.0))
                .presenter(if self.fullscreen {
                    WindowPresenter::FullScreen
                } else {
                    WindowPresenter::Default
                }),
        );

        // ===== 交换链观察（Erika 渲染表面）=====
        // 每个 mount 注册一次；返回的 `ElementObservation` 挂 guard，卸载即退订。
        // Rendering 事件**不排队**（每帧排队会让整棵树每帧重渲染）：直接在回调
        // 里 tick Erika（与原 `on_rendering` 回调同语义，仅 UI 线程节拍）。
        let surface = self.surface.clone();
        let player = self.player.clone();
        let sender = cx.sender();
        cx.use_effect_guard("player-surface", (), move || {
            let player = player.clone();
            let sender = sender.clone();
            surface.observe_surface(move |ev| match ev {
                SwapChainPanelEvent::Rendering => {
                    UI_FRAMES.fetch_add(1, Ordering::Relaxed);
                    // **try_borrow_mut 防闪退**：渲染回调每帧触发，其他 UI 回调
                    //（如 open 的 borrow_mut 持有期间消息泵重入）可能正持有借用。
                    // 冲突时跳过本帧，绝不能 panic——reactor 把回调 panic 视为
                    // 致命错误直接 abort。
                    let Ok(mut guard) = player.try_borrow_mut() else {
                        return;
                    };
                    if let Some(p) = guard.as_mut()
                        && let Some(d) = p.tick()
                    {
                        TICK_US.store(d.as_micros() as u64, Ordering::Relaxed);
                    }
                }
                other => {
                    sender.send(PlayerMsg::Surface(other));
                }
            })
        });

        // ===== 卸载铁律：窗口/surface 销毁前必须摘链 =====
        // 面板释放后仍在跑的帧 present 会命中悬垂 ISwapChainPanelNative
        // （Microsoft.ui.xaml.dll 访问违规 0xc0000005）。停渲染循环由 Rendering
        // 观察退订承担（guard 卸载），这里补摘除交换链。
        let detach_surface = self.surface.clone();
        cx.use_effect("player-surface-detach", (), move || {
            Some(Box::new(move || {
                if !detach_surface.request_clear_swap_chain(|_| {}) {
                    crate::core::diag::diag("[surface] 卸载摘链被拒（面板已退订）");
                } else {
                    crate::core::diag::diag("[surface] 卸载摘链 OK");
                }
            }))
        });

        // ===== 卸载：保存进度 + 停播 + 释放 Player =====
        let teardown_player = self.player.clone();
        let teardown_detail = self.detail.clone();
        cx.use_effect("player-teardown", (), move || {
            let player = teardown_player.clone();
            let detail = teardown_detail.clone();
            Some(Box::new(move || {
                eprintln!("[player-window] cleanup 执行：保存进度 + stop");
                // try_borrow 防闪退（本文件统一约定：`borrow()` 在 UI 线程重入
                // 时会 panic → 进程 abort）。冲突时取不到位置 → saved_pos=0 →
                // 跳过保存；5s 心跳已把进度压到 ≤5s 丢失窗口，不会更差。
                let saved_pos = player
                    .try_borrow()
                    .ok()
                    .and_then(|g| g.as_ref().map(|p| p.position()))
                    .unwrap_or(0.0);
                let info = detail
                    .lock()
                    .unwrap()
                    .clone()
                    .map(|d| (d.bvid, d.aid, d.current_cid));
                if let Some((bvid, aid, cid)) = info
                    && saved_pos > 10.0
                {
                    save_progress(&bvid, saved_pos);
                    // 服务端兜底上报（fn 自带后台线程；未登录内部跳过）
                    crate::api::video::report_watch_progress(
                        aid,
                        cid,
                        saved_pos as u64,
                    );
                }
                // 立即停止播放（关闭窗口后不得继续出声/解码）
                // **take() 释放 Player**：Player drop 即销毁 Erika runtime。
                // 同样改 try_borrow_mut：冲突时跳过 stop（闭包结束后这份 Rc 也
                // 会被丢弃 → Player 随之 drop，内核运行时一并销毁）。
                if let Ok(mut guard) = player.try_borrow_mut() {
                    if let Some(p) = guard.as_mut() {
                        p.stop();
                    }
                    *guard = None;
                } else {
                    crate::core::diag::diag("[player-window] cleanup 跳过 stop（player 正被借用）");
                }
            }))
        });

        // ===== 渲染 =====
        self.render_body(cx)
    }
}// ===================== 组件方法：交换链 / 详情 / 数据拉取 =====================

impl PlayerWindow {
    /// SwapChainPanel 事件（Rendering 已在观察回调内联处理，此处只剩 Metrics）。
    fn on_surface(&mut self, ev: SwapChainPanelEvent, cx: &ComponentContext<Self>) {
        let SwapChainPanelEvent::Metrics {
            // 面板绑定标识（见 live_window 同名处说明）：尺寸由 pending_size 的
            // 后写覆盖语义保证，不用它做陈旧判定。
            binding: _,
            width,
            height,
            scale_x,
            // 交换链按 DIP 建，纵向缩放不参与换算；仅用于日志里的合成缩放说明。
            scale_y: _,
        } = ev
        else {
            return;
        };
        self.surface_scale.set(scale_x);
        // **交换链按 DIP 建，不乘合成缩放**：WinUI 的 `SwapChainPanel` 把交换链内容
        // 当作 *DIP 坐标* 映射到面板（`CompositionScale` 只决定它取样的像素密度）。
        // 按物理像素建链会让交换链比面板"大 scale 倍"，屏幕上的表现就是**只显示
        // 视频左上角那一块**、且窗口缩放后内容错位（用户反复反馈的"截取左上区域、
        // 没有把整段视频缩放进播放区"）。缩放仍通过 `Metrics` 的 scale 供内核换算
        // 弹幕/字幕视口使用，但**不进交换链尺寸**。
        let pw = width.max(1.0).round() as u32;
        let ph = height.max(1.0).round() as u32;
        diag_log(&format!(
            "[surface] metrics DIP {width:.0}x{height:.0} scale {scale_x:.3} -> {pw}x{ph}（DIP 建链，推迟执行）"
        ));
        self.pending_size.set(Some((pw, ph, 1.0)));
        // resize 去抖 + 离屏执行：SizeChanged 内同步重建 DXGI 交换链会与 XAML 布局/
        // 合成重入（0xc0000005 已知诱因）。只记录最新尺寸，150ms 一次性 timer 合并
        // 拖拽期间的连续 resize 后执行。已有挂起 timer 则只更新尺寸（去抖）。
        if self.resize_timer.is_none()
            && let Ok(t) = cx.set_timeout(Duration::from_millis(150), PlayerMsg::SurfaceResize)
        {
            self.resize_timer = Some(t);
        }
        // 面板已发布（Metrics 在订阅时即发射）→ 创建 Player 并挂载交换链。
        self.ensure_player(cx);
    }

    /// 尺寸去抖到期：把 DIP 换算成的物理像素尺寸 + 同一份 DPI 缩放交给 Erika。
    fn on_surface_resize(&mut self) {
        self.resize_timer = None;
        let Some((pw, ph, scale)) = self.pending_size.take() else {
            return;
        };
        // **try_borrow_mut 防闪退**：UI 线程消息泵重入期间其他回调可能正持有
        // player 借用，冲突时把尺寸塞回 pending（`poll_tick` 每 500ms 补做）。
        let Ok(mut guard) = self.player.try_borrow_mut() else {
            crate::core::diag::diag("[surface] resize 跳过（player 正被借用）");
            self.pending_size.set(Some((pw, ph, scale)));
            return;
        };
        if let Some(p) = guard.as_mut() {
            // Opening 中跳过 resize：bg_open 异步拉流期间 Erika 内部锁状态未知，
            // player.resize 可能与拉流线程抢锁致 UI 线程挂起（点最大化卡死诱因）。
            // 尺寸留在 pending，`poll_tick` 在 Opening 结束后补做——否则交换链会停在
            // 旧尺寸，画面被拉伸/裁切。
            if p.state() == erika::core::PlayerState::Opening {
                self.pending_size.set(Some((pw, ph, scale)));
                crate::core::diag::diag("[surface] resize 跳过（Opening 中，保留 pending）");
                return;
            }
            p.resize(pw, ph, scale);
        } else {
            self.pending_size.set(Some((pw, ph, scale)));
        }
    }

    /// 创建 Player 并把交换链桥挂到面板上（等价旧 `on_mounted`，幂等）。
    fn ensure_player(&mut self, cx: &ComponentContext<Self>) {
        let raw = match self.panel_proxy.as_ref() {
            Some(proxy) => (&**proxy as *const PanelProxy) as *mut c_void,
            None => return,
        };
        // **try_borrow_mut 防闪退**：幂等检查前先拿借用——冲突时跳过本次挂载。
        let Ok(mut guard) = self.player.try_borrow_mut() else {
            crate::core::diag::diag("[surface] mount 跳过（player 正被借用）");
            return;
        };
        if guard.is_some() {
            return; // 幂等
        }
        let mut p = match Player::new() {
            Ok(p) => p,
            Err(e) => {
                eprintln!("Player::new failed: {e}");
                return;
            }
        };
        if let Err(e) = p.attach_panel(raw, 960, 540, self.surface_scale.get() as f64) {
            eprintln!("attach_panel failed: {e}");
            return;
        }
        // 补喂弹幕：弹幕可能在 Player 创建前就已加载完成，喂入时因 player 尚未
        // 就绪而跳过——这里补上，避免播放中 danmaku_items=0。
        // **take() 而非 clone**：热门视频时间线可达数万条（数 MB）。
        if let Some(timeline) = self.danmaku.lock().unwrap().take() {
            p.set_danmaku_timeline(timeline);
            p.set_danmaku_enabled(self.danmaku_enabled.get());
        }
        *guard = Some(p);
        drop(guard);
        // 面板就绪 → 详情若已到，open effect 之前被 gate 掉的重跑在这里补上
        self.maybe_open(cx);
    }

    // ── 详情 ──

    /// bvid 变化 → 重置播放相关 UI/共享状态（先于新详情到达）。
    fn reset_for_new_bvid(&mut self) {
        // **保留播放意图（保持 1，不清零）**：切视频的入口只有两处——点卡片
        // 开窗、点相关视频/合集/分 P——都是明确的"我要看这个"。旧实现在这里
        // `store(0)`，导致每换一个视频都要手动再点一次播放（用户反馈）。
        // 真正的"预载"语义由 `preload_pending` 单独承担，不靠这个计数区分。
        self.play_req_atomic.store(1, Ordering::Relaxed);
        self.preload_pending.store(false, Ordering::Relaxed);
        self.resume_after_heal.store(false, Ordering::Relaxed);
        self.heal_resume_pos_ms.store(0, Ordering::Relaxed);
        // 换视频必须清掉"最近有效播放位置"：self-heal 在 Error 态用它做续播
        // 回退点（此时 p.position() 已被 Erika 清零）。不清 → 新视频首源失败时
        // 会拿**上一个视频**的进度当续播目标。
        self.last_good_pos_ms.store(0, Ordering::Relaxed);
        self.play_requested = 1; // 与 play_req_atomic 同步：新视频同样是"想播"
        self.switch_page = 0;
        self.switch_qn = 0;
        self.switch_notice = None;
        self.ended = false;
        self.ever_played = false;
        self.ever_played_ref.store(false, Ordering::Relaxed);
        self.last_handled_play_req.store(0, Ordering::Relaxed);
        self.detail_error = false;
        self.opened_once.set(false);
        *self.url_probe.lock().unwrap() = None;
        self.resume_pos.set(0.0);
        self.switch_playing.set(None);
        // 重置评论区（新视频）：整体换一个空 Arc（写侧语义不变），并 +1 代际
        // ——上一支视频在飞的分页响应由此被判为陈旧、整条丢弃。
        *self.comments.lock().unwrap() = Arc::new(Vec::new());
        self.comments_gen.fetch_add(1, Ordering::Relaxed);
        *self.comment_total.lock().unwrap() = 0;
        *self.comment_cursor.lock().unwrap() = None;
        self.comment_is_end.store(false, Ordering::Relaxed);
        *self.comment_error.lock().unwrap() = None;
        self.comment_state = ReqState::Idle;
        // 重置楼中楼下钻视图（新视频）
        self.thread_root = None;
        *self.thread_replies.lock().unwrap() = Arc::new(Vec::new());
        self.thread_gen.fetch_add(1, Ordering::Relaxed);
        self.thread_loaded_pages.store(0, Ordering::Relaxed);
        *self.thread_total.lock().unwrap() = 0;
        self.thread_is_end.store(false, Ordering::Relaxed);
        self.thread_state = ReqState::Idle;
        // 空降助手状态跨视频清空：
        // - `sb_segments` 不清 → 新视频的片段拉回前，poll 会拿**上一个视频的
        //   时间点**做跳过判定，可能凭空 seek 跳片；
        // - `sb_skipped_once` 只增不清与文档「本视频本次播放跳过一次」不符
        //   （同一窗口里切走再切回，SkipOnce 段落不再跳过）；
        // - 手动跳过的激活片段同样要清（否则残留按钮指向旧视频的片段）。
        self.sb_segments.lock().unwrap().clear();
        self.sb_skipped_once.lock().unwrap().clear();
        *self.sb_manual.lock().unwrap() = None;
        // 停止旧媒体
        if let Ok(mut guard) = self.player.try_borrow_mut()
            && let Some(p) = guard.as_mut()
        {
            p.stop();
        }
    }

    /// 拉取当前 bvid 的详情（含 DASH 双流地址）。
    ///
    /// 详情 fire 闭包在后台线程执行，只允许捕获 Send 数据（Arc<Mutex>），
    /// UI 状态重置由调用方在本函数之前完成（UI 线程）。
    fn load_detail(&mut self, cx: &ComponentContext<Self>) {
        // 清空前保存旧视频进度（此刻播放器尚未被重置 effect stop，位置准确）
        // ——进度只在关窗 cleanup 保存的话，切换后 detail 即被清空会丢进度。
        {
            let d = self.detail.lock().unwrap().clone();
            if let Some(d) = d
                && let Ok(pguard) = self.player.try_borrow()
            {
                let pos = pguard.as_ref().map(|p| p.position()).unwrap_or(0.0);
                if pos > 10.0 {
                    save_progress(&d.bvid, pos);
                }
            }
        }
        // **切换生效帧先清旧详情**：否则下游（open/进度恢复/字幕/空降助手）
        // 会全部拿旧视频的数据跑（"点了相关视频、标题换了还是上一个在播"根因）。
        *self.detail.lock().unwrap() = None;
        *self.expected_bvid.lock().unwrap() = self.bvid.clone();
        self.detail_error = false;
        self.detail_state = ReqState::loading();
        // 偏好画质（PiliPlus defaultVideoQa 策略）：拉流直接按偏好档请求，
        // 一次选定——不做"先最高再降档"的二次切换（切档=重开流=跳回开头）。
        let prefer_qn = crate::prefs::playback::load();
        // 自动模式标志**随每次开视频从设置偏好重新同步**：设置页是唯一权威
        // （用户定规——选固定档绝不自动降级）。窗口内画质菜单的选择仍可临时
        // 覆盖（不回写设置页）。
        self.auto_qn.set(crate::prefs::playback::is_auto());
        let detail = self.detail.clone();
        let expected = self.expected_bvid.clone();
        let bvid = self.bvid.clone();
        crate::core::diag::diag(format!("[detail] 开始拉取 bvid={bvid}"));
        cx.spawn_background(move |_| match api::video::video_detail(&bvid, prefer_qn) {
            Ok(d) => {
                // 陈旧响应丢弃：写回时若期望 bvid 已变（期间又点了别的视频），
                // 本次结果覆盖上去就是新一轮错位，直接扔掉。
                if *expected.lock().unwrap() != bvid {
                    crate::core::diag::diag(format!(
                        "[detail] 丢弃陈旧响应 bvid={bvid}（当前期望 {}）",
                        expected.lock().unwrap()
                    ));
                    return PlayerMsg::DetailDone(Err("陈旧响应".to_string()));
                }
                *detail.lock().unwrap() = Some(d);
                PlayerMsg::DetailDone(Ok(()))
            }
            Err(e) => PlayerMsg::DetailDone(Err(e)),
        });
    }

    /// 详情加载完成 → 同步 UI 状态 + 启动所有下游拉取。
    fn on_detail_done(&mut self, result: Res<()>, cx: &ComponentContext<Self>) {
        match result {
            Ok(()) => {
                // 纵深防御：详情必须对应当前 bvid（陈旧响应已被 load_detail 丢弃，
                // 但 DetailDone 可能晚于新 bvid 的 reset 到达）。
                let matches = self
                    .detail
                    .lock()
                    .unwrap()
                    .as_ref()
                    .map(|d| d.bvid == self.bvid)
                    .unwrap_or(false);
                if !matches {
                    return;
                }
                self.detail_state = req_ok();
                // 恢复上次播放进度（若保存过且未接近片尾）
                let (saved_addr, saved_server, dur) = {
                    let g = self.detail.lock().unwrap();
                    let d = g.as_ref().expect("checked");
                    let saved = load_progress(&d.bvid)
                        .max(d.server_progress_secs.unwrap_or(0) as f64);
                    let dur = d
                        .pages
                        .first()
                        .map(|p| p.duration_secs as f64)
                        .unwrap_or(f64::MAX);
                    (saved, d.server_progress_secs.unwrap_or(0), dur)
                };
                let _ = saved_server;
                if saved_addr > 10.0 && saved_addr < dur - 30.0 {
                    self.resume_pos.set(saved_addr);
                }
                self.kick_detail_dependent(cx);
                self.kick_account_queries(cx);
                crate::core::diag::diag("[detail] 就绪 → open");
                self.maybe_open(cx);
            }
            Err(e) => {
                if e == "陈旧响应" {
                    return;
                }
                self.detail_error = true;
                self.detail_state = ReqState::Error(e);
            }
        }
    }

    /// 切换视频（相关视频 / 结束横幅 / 合集 / 分P 列表点击）。
    fn switch_bvid(&mut self, bvid: String, cx: &ComponentContext<Self>) {
        if bvid == self.bvid {
            return;
        }
        // **必须在 reset 之前存进度**：`reset_for_new_bvid` 内部会 `p.stop()`，
        // 而 `load_detail` 的"切前存进度"读的是那次 stop 之后的 `position()`
        // ——恒为 0，那段保存实际是死代码：**暂停中切视频会整段丢进度**
        // （5s 心跳只在 playing 时写，暂停期间没有任何兜底）。
        self.save_progress_now();
        self.bvid = bvid;
        self.reset_for_new_bvid();
        self.load_detail(cx);
    }

    /// 保存当前视频进度（切视频前调用；读播放器实时位置 = 权威值）。
    ///
    /// 阈值与轮询心跳/关窗保存一致（>10s 才有保存价值）。`try_borrow` 防闪退
    /// （本文件统一约定）：借不到播放器就跳过本次保存，绝不 panic。
    fn save_progress_now(&self) {
        let Some((bvid, pos)) = self
            .detail
            .lock()
            .unwrap()
            .as_ref()
            .map(|d| d.bvid.clone())
            .zip(self.player.try_borrow().ok().and_then(|g| {
                g.as_ref().map(|p| p.position()).filter(|pos| *pos > 10.0)
            }))
        else {
            return;
        };
        save_progress(&bvid, pos);
        crate::core::diag::diag(format!("[progress] 切视频前保存 {bvid} @{pos:.1}s"));
    }

    /// 详情就绪后的下游拉取（与原 hooks 区各 effect 的依赖一致）：
    /// 子标题轨道 / 空降助手片段 / 弹幕时间线 / 评论区 / URL 预探测 /
    /// 多源候选预热。
    fn kick_detail_dependent(&mut self, cx: &ComponentContext<Self>) {
        self.probe_play_url(cx);
        self.fetch_subtitle_tracks();
        self.fetch_sb_segments();
        self.fetch_danmaku(cx);
        self.fetch_comments(cx);
        self.warm_cdn();
    }

    /// 详情就绪后查询账号互动状态（点赞/投币/收藏）与 UP 关注状态。
    fn kick_account_queries(&mut self, cx: &ComponentContext<Self>) {
        let Some(bvid) = self.detail.lock().unwrap().as_ref().map(|d| d.bvid.clone()) else {
            return;
        };
        if bvid.is_empty() {
            return;
        }
        self.rel_state = ReqState::loading();
        cx.spawn_background(move |_| {
            match crate::api::video::video_relation(&bvid) {
                Ok(v) => PlayerMsg::RelationDone(Ok((v.like, v.coin > 0, v.favorite))),
                Err(e) => {
                    eprintln!("[relation] 互动状态查询失败: {e}");
                    PlayerMsg::RelationDone(Err(e))
                }
            }
        });
        let Some(fid) = self.detail.lock().unwrap().as_ref().map(|d| d.up_mid) else {
            return;
        };
        if fid == 0 {
            return;
        }
        self.follow_query_state = ReqState::loading();
        cx.spawn_background(move |_| match crate::api::video::up_followed(fid) {
            Ok(v) => PlayerMsg::FollowQueryDone(Ok(v)),
            Err(e) => {
                eprintln!("[follow] 关注状态查询失败: {e}");
                PlayerMsg::FollowQueryDone(Err(e))
            }
        });
    }

    /// 后台拉取弹幕时间线（写入 Arc 槽；UI 线程消费）。
    fn fetch_danmaku(&mut self, cx: &ComponentContext<Self>) {
        let Some((cid, bvid)) = self
            .detail
            .lock()
            .unwrap()
            .as_ref()
            .map(|d| (d.current_cid, d.bvid.clone()))
        else {
            return;
        };
        self.danmaku_state = ReqState::loading();
        let dm = self.danmaku.clone();
        let expected = self.expected_bvid.clone();
        cx.spawn_background(move |_| {
            match api::video::danmaku_timeline(cid) {
                Ok(timeline) => {
                    // 陈旧响应丢弃：期间已切别的视频，旧弹幕喂进去会错屏
                    if *expected.lock().unwrap() != bvid {
                        return PlayerMsg::DanmakuDone(Err("陈旧响应".to_string()));
                    }
                    *dm.lock().unwrap() = Some(timeline);
                    // 弹幕加载通常在播放开始前完成，进度本就为 0；**必须保留
                    // prev 状态**（播放中弹幕加载完成时用 Default 重建会把
                    // position 重置为 0 → 之后切画质/降档 resume 读到 0 → 新流
                    // 从 0 播）。此处只置 danmaku_on。
                    PlayerMsg::DanmakuDone(Ok(()))
                }
                Err(e) => PlayerMsg::DanmakuDone(Err(e)),
            }
        });
    }

    /// 把已拉到的弹幕时间线喂给 Erika（UI 线程）。
    fn feed_danmaku(&mut self) {
        // 借用必须**先拿到再 take 时间线**：旧实现先 `take()` 再 `try_borrow_mut()`，
        // 借用冲突时时间线既没喂进内核、槽里也没了（没有任何路径会重新拉取）
        // → 整段视频一条弹幕都没有。现在冲突就直接返回，时间线原样留在槽里，
        // 下一次 `DanmakuDone`/`ensure_player` 补喂时照常取用。
        let Ok(mut guard) = self.player.try_borrow_mut() else {
            crate::core::diag::diag("[danmaku] 喂入跳过（player 正被借用，时间线留在槽内）");
            return;
        };
        // 播放器还没创建（面板未挂载）：留槽给 `ensure_player` 补喂。
        let Some(p) = guard.as_mut() else {
            return;
        };
        let Some(timeline) = self.danmaku.lock().unwrap().take() else {
            return;
        };
        p.set_danmaku_timeline(timeline);
        // 喂入 timeline 可能重置 Player 的 enabled 标志——重新同步用户偏好
        p.set_danmaku_enabled(self.danmaku_enabled.get());
        self.play_state.danmaku_on = self.danmaku_enabled.get();
    }

    /// 后台预探测播放地址（HEAD，写 Arc 槽；仅诊断参考，不再参与选源）。
    fn probe_play_url(&mut self, cx: &ComponentContext<Self>) {
        let Some(url) = self
            .detail
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|d| d.dash_video_url.clone())
        else {
            return;
        };
        let probe = self.url_probe.clone();
        let url2 = url.clone();
        cx.spawn_background(move |_| {
            let ok = api::video::probe_url(&url2).is_ok();
            *probe.lock().unwrap() = Some((url2, ok));
            PlayerMsg::ProbeDone(ok)
        });
    }

    /// 后台拉取字幕轨道列表（PiliPlus 式：登录播放信息接口 / 未登录 dmView）。
    fn fetch_subtitle_tracks(&mut self) {
        let Some((bvid, cid)) = self
            .detail
            .lock()
            .unwrap()
            .as_ref()
            .map(|d| (d.bvid.clone(), d.current_cid))
        else {
            return;
        };
        let tracks = self.subtitle_tracks.clone();
        let expected = self.expected_bvid.clone();
        // HookRef(!Send) 的时代结束：这里直接写 Arc<Mutex> 槽，渲染读得到。
        self.subtitle_idx.set(0);
        tracks.lock().unwrap().clear();
        std::thread::spawn(move || match api::video::subtitle_tracks(&bvid, cid) {
            Ok(list) => {
                // 陈旧响应丢弃：期间已切别的视频，旧字幕列表会残留到新视频
                if *expected.lock().unwrap() != bvid {
                    return;
                }
                crate::core::diag::diag(format!("[subtitle] 轨道 {} 条", list.len()));
                *tracks.lock().unwrap() = list;
            }
            Err(e) => crate::core::diag::diag(format!("[subtitle] 拉取失败: {e}")),
        });
    }

    /// 后台拉取空降助手（SponsorBlock）片段（数据写 Arc 槽，poll 消费）。
    fn fetch_sb_segments(&mut self) {
        if !crate::prefs::sponsorblock::enabled() {
            return;
        }
        let Some((bvid, cid)) = self
            .detail
            .lock()
            .unwrap()
            .as_ref()
            .map(|d| (d.bvid.clone(), Some(d.current_cid)))
        else {
            return;
        };
        let segs = self.sb_segments.clone();
        let expected = self.expected_bvid.clone();
        // **新片段到达前先清空旧片段**：fetch 是后台网络往返（慢网数秒到十几
        // 秒），期间旧视频/旧分P 的片段若留在容器里，poll 会按**上一个视频的
        // 时间点** seek 跳片（用户看到"莫名跳到某处"）。手动按钮的激活片段
        // 同理必须清。
        self.sb_segments.lock().unwrap().clear();
        *self.sb_manual.lock().unwrap() = None;
        std::thread::spawn(move || match crate::prefs::sponsorblock::fetch_segments(&bvid, cid) {
            Ok(list) => {
                // 陈旧响应丢弃：期间已切别的视频，旧片段写回会按错时间点跳过
                if *expected.lock().unwrap() != bvid {
                    return;
                }
                crate::core::diag::diag(format!("[sb] 拉取到 {} 个片段", list.len()));
                *segs.lock().unwrap() = list;
            }
            // 无片段（404）或失败：清空即可（不打扰播放）
            Err(_) => {
                if *expected.lock().unwrap() == bvid {
                    *segs.lock().unwrap() = Vec::new();
                }
            }
        });
    }

    /// 后台预热多源候选缓存：detail 就绪（dash 双流 URL 已定）即并行测速，
    /// 用户点播放时 open_streams 命中 CANDIDATE_CACHE → 无需在 UI 线程同步
    /// 测速冻结。同视频仅预热一次。
    fn warm_cdn(&mut self) {
        let bvid_now = self.bvid.clone();
        if *self.warm_bvid.borrow() == bvid_now {
            return;
        }
        let Some((v, a)) = self
            .detail
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|d| match (&d.dash_video_url, &d.dash_audio_url) {
                (Some(v), Some(a)) => Some((v.clone(), a.clone())),
                _ => None,
            })
        else {
            return;
        };
        let names = crate::api::cdn::current_names();
        *self.warm_bvid.borrow_mut() = bvid_now;
        std::thread::spawn(move || {
            let _ = crate::playback::build_cdn_candidates(&v, &names);
            let _ = crate::playback::build_cdn_candidates(&a, &names);
        });
    }

    // ── 画质 / 分P 切换 ──

    /// 画质选择：AUTO_QN → 进自动模式（ABR 接管升降档，不立即切流）；
    /// 具体档位 → 退出自动、切流 + 记忆该档。
    fn switch_qn_request(&mut self, qn: u64, cx: &ComponentContext<Self>) {
        if qn == AUTO_QN {
            self.auto_qn.set(true);
            crate::core::diag::diag("[abr] 画质切为自动（ABR 接管升降档）");
            return;
        }
        self.auto_qn.set(false);
        self.switch_notice = Some("正在切换画质…".to_string());
        self.switch_qn = qn;
        // 只借出当前画质与 cid（一次加锁）：画质未变即早退
        let snapshot = self
            .detail
            .lock()
            .unwrap()
            .as_ref()
            .map(|d| (d.current_qn, d.cid));
        let Some((current_qn, d_cid)) = snapshot else {
            return;
        };
        if current_qn == qn {
            self.switch_notice = None;
            return;
        }
        // 记录切换前播放位置 + 播放状态：重开后 seek 回原位置、保持播放/暂停
        //（否则重开从头播 + 画面跳回开头，就是用户看到的"切画质鬼畜"）。
        // 位置**直接从播放器取**（权威值）：连环降档时轮询快照可能还是上一次
        // 重开尚未恢复位置时的 0。
        let live_position = self
            .player
            .try_borrow()
            .ok()
            .and_then(|guard| guard.as_ref().map(|p| p.position()));
        let resume = match live_position {
            Some(pos) if pos > 1.0 => pos,
            _ if self.play_state.position > 1.0 => self.play_state.position,
            _ => 0.0,
        };
        self.resume_pos.set(resume);
        crate::core::diag::diag(format!(
            "[switch] qn→{qn} 续播位={resume:.1}s（live={live_position:?} 快照={:.1}）",
            self.play_state.position
        ));
        self.switch_playing.set(Some(self.play_state.is_playing));
        self.opened_once.set(false); // 新地址 → 重新 open
        let detail = self.detail.clone();
        let bvid = self.bvid.clone();
        let cid = if self.switch_page != 0 {
            self.switch_page
        } else {
            d_cid
        };
        cx.spawn_background(move |_| {
            match api::video::play_stream_for_qn(&bvid, cid, qn) {
                Ok(stream) => {
                    let mut guard = detail.lock().unwrap();
                    if let Some(model) = guard.as_mut() {
                        model.dash_video_url = stream.dash_video;
                        model.dash_audio_url = stream.dash_audio;
                        model.alt_video_url = stream.alt_video_url;
                        model.alt_audio_url = stream.alt_audio_url;
                        model.current_qn = stream.actual_qn;
                    }
                    drop(guard);
                    // 画质记忆（手动切换与自动降档都走这里）：持久化实际生效
                    // 画质，下次打开视频默认应用。服务端可能降级（actual_qn <
                    // qn），存生效值而非请求值。
                    if stream.actual_qn > 0 {
                        save_last_qn(stream.actual_qn);
                    }
                    PlayerMsg::StreamReady
                }
                Err(e) => PlayerMsg::StreamFailed(e),
            }
        });
    }

    /// 分P 切换：拉新 cid 地址 → 更新 detail + 重新探测 + 重开。
    fn switch_page_request(&mut self, cid: u64, cx: &ComponentContext<Self>) {
        if cid == 0 {
            return;
        }
        self.switch_page = cid;
        let current_cid = self
            .detail
            .lock()
            .unwrap()
            .as_ref()
            .map(|d| d.current_cid);
        let Some(current_cid) = current_cid else {
            return;
        };
        if current_cid == cid {
            return; // 已切换
        }
        // 记录切换前播放位置 + 播放状态（同画质切换）
        self.resume_pos.set(if self.play_state.position > 1.0 {
            self.play_state.position
        } else {
            0.0
        });
        self.switch_playing.set(Some(self.play_state.is_playing));
        // 分P 切换 = 换一条流：清掉"最近有效位置"（新分P 首源失败时不能拿
        // 上一条流的进度续播）。
        self.last_good_pos_ms.store(0, Ordering::Relaxed);
        self.opened_once.set(false); // 新媒体 → 重新 open
        let detail = self.detail.clone();
        let probe = self.url_probe.clone();
        let bvid = self.bvid.clone();
        cx.spawn_background(move |_| {
            // 分P 切换沿用当前画质（详情页默认即该视频最高可用档）
            let qn = detail
                .lock()
                .unwrap()
                .as_ref()
                .map(|m| m.current_qn)
                .unwrap_or(120)
                .max(16);
            match api::video::play_stream_for_qn(&bvid, cid, qn) {
                Ok(stream) => {
                    let mut guard = detail.lock().unwrap();
                    if let Some(model) = guard.as_mut() {
                        model.dash_video_url = stream.dash_video;
                        model.dash_audio_url = stream.dash_audio;
                        model.alt_video_url = stream.alt_video_url;
                        model.alt_audio_url = stream.alt_audio_url;
                        model.current_qn = stream.actual_qn;
                        model.current_cid = cid;
                    }
                    drop(guard);
                    *probe.lock().unwrap() = None; // 重新探测
                    PlayerMsg::StreamReady
                }
                Err(e) => PlayerMsg::StreamFailed(e),
            }
        });
    }

    // ── 字幕 ──

    /// 字幕选择：0=关闭；≥1 → 后台下载正文转 VTT 写临时文件，存 pending，
    /// UI 轮询加载（跨线程只能走 Arc<Mutex>）。
    fn subtitle_select(&mut self, sel: usize) {
        self.subtitle_idx.set(sel);
        if sel == 0 {
            if let Ok(mut guard) = self.player.try_borrow_mut()
                && let Some(p) = guard.as_mut()
            {
                p.disable_subtitle();
            }
            return;
        }
        let track = self
            .subtitle_tracks
            .lock()
            .unwrap()
            .get(sel - 1)
            .cloned();
        let Some(track) = track else { return };
        let pending = self.pending_subtitle.clone();
        std::thread::spawn(move || match api::video::subtitle_vtt(&track.url) {
            Ok(vtt) => {
                let path = std::env::temp_dir().join(format!("bili-rs-sub-{}.vtt", track.id));
                if let Err(e) = std::fs::write(&path, vtt) {
                    crate::core::diag::diag(format!("[subtitle] 写临时文件失败: {e}"));
                    return;
                }
                *pending.lock().unwrap() = Some((track.id, path.display().to_string()));
                crate::core::diag::diag(format!("[subtitle] 已下载待应用: {}", path.display()));
            }
            Err(e) => crate::core::diag::diag(format!("[subtitle] 下载失败: {e}")),
        });
    }

    // ── 弹幕发送 ──

    /// 发弹幕弹窗开关：打开时暂停视频并记录原状态，关闭时若原先在播则恢复。
    /// 用户要求"点发弹幕先暂停"、"发送后弹幕飘过"——暂停保证输入的弹幕时间点
    /// 准确，恢复保证发完接着看。
    fn set_danmaku_input_open(&mut self, open: bool) {
        self.danmaku_input_open = open;
        if let Ok(mut guard) = self.player.try_borrow_mut()
            && let Some(p) = guard.as_mut()
        {
            if open {
                self.danmaku_was_playing.set(p.is_playing());
                if p.is_playing() {
                    p.pause();
                }
            } else {
                let was = self.danmaku_was_playing.get();
                if was && !p.is_playing() {
                    p.play();
                }
            }
        }
    }

    /// 发送弹幕：乐观回显（不等网络结果）+ 后台真实接口。
    ///
    /// 旧实现把回显挂在 mutation Success 分支——网络差时失败/超时则永不进入
    /// Success → 用户看不到自己的弹幕飘过。现在注入/清输入/收弹窗在请求发出时
    /// 即完成，请求结果只影响面板的"发送失败，重试"提示。
    fn send_danmaku(&mut self, cx: &ComponentContext<Self>) {
        let msg = self.danmaku_input.lock().unwrap().clone();
        if msg.trim().is_empty() {
            return;
        }
        let Some((bvid, cid)) = self
            .detail
            .lock()
            .unwrap()
            .as_ref()
            // **current_cid 而不是 cid**：`cid` 恒为第一个分P 的 cid，分P 切换
            // 只更新 `current_cid` → 旧写法会把 P2 的弹幕发到 P1 上（文件内
            // 其它弹幕链路——拉取时间线/心跳上报——都用 current_cid）。
            .map(|d| (d.bvid.clone(), d.current_cid))
        else {
            return;
        };
        // 弹幕时间点 = 当前播放位置
        let progress_ms = (self.play_state.position.max(0.0) * 1000.0) as u32;
        // 乐观回显：注入自发言弹幕 + 清空输入 + 收起弹窗（触发暂停/恢复 →
        // 发完自动继续播放，弹幕飘过）。try_borrow_mut：借用冲突时跳过本地回显，
        // 服务器发送照常 fire。
        if let Ok(mut guard) = self.player.try_borrow_mut()
            && let Some(p) = guard.as_mut()
        {
            p.inject_self_danmaku(&msg, 0xFFFFFF, progress_ms as f64 / 1000.0);
        }
        *self.danmaku_input.lock().unwrap() = String::new();
        // 输入已清空 → 版本号 +1：下次渲染用新 key 重建一个空 TextBox（非受控
        // 输入框不重建就还显示上一次的文本）。打字期间该值不变，焦点/IME 稳定。
        self.danmaku_input_rev = self.danmaku_input_rev.wrapping_add(1);
        self.set_danmaku_input_open(false);
        self.danmaku_send_state = ReqState::loading();
        cx.spawn_background(move |_| {
            match crate::api::video::send_danmaku(&bvid, cid, &msg, progress_ms) {
                Ok(()) => PlayerMsg::DanmakuSendDone(Ok(())),
                Err(e) => PlayerMsg::DanmakuSendDone(Err(e)),
            }
        });
    }
}
// ===================== 组件方法：评论区 / 账号 / 控制条 / 采样 =====================

impl PlayerWindow {
    // ── 主评论列表（游标式拉取；首页替换、后续追加） ──

    fn fetch_comments(&mut self, cx: &ComponentContext<Self>) {
        let Some((aid, bvid_owner)) = self
            .detail
            .lock()
            .unwrap()
            .as_ref()
            .map(|d| (d.aid, d.bvid.clone()))
        else {
            return;
        };
        let hot = self.comment_sort == 0;
        let offset = self.comment_cursor.lock().unwrap().clone();
        let is_first_page = offset.is_none();
        // 内存上限（COMMENTS_CAP）：追加模式已达上限 → 不再发请求，
        // 置 is_end 让 UI 显示"已加载上限"。
        if !is_first_page && self.comments.lock().unwrap().len() >= COMMENTS_CAP {
            self.comment_is_end.store(true, Ordering::Relaxed);
            return;
        }
        self.comment_state = ReqState::loading();
        let detail = self.detail.clone();
        let comments = self.comments.clone();
        let total = self.comment_total.clone();
        let cursor = self.comment_cursor.clone();
        let is_end = self.comment_is_end.clone();
        let error = self.comment_error.clone();
        // 代际快照（bvid + 排序 + 本次请求序号三者的等价物）：每次发请求取一个
        // 新代际，响应回来先比代际、不一致整条丢弃。旧实现只比 bvid——切排序时
        // 旧排序那一页仍然满足"bvid 相同"，会被当成**合法追加**塞进刚被替换的
        // 新排序列表：同一批 rpid 出现两次 → keyed 列表 key 重复 → 运行期
        // `DuplicateKey` 会让 UI 线程退出（不是"丢一帧"那么轻）。
        // 局部名避开 `gen`（Rust 2024 的保留关键字，标识符位置直接报错）。
        let epoch = self.comments_gen.clone();
        let page_epoch = epoch.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        cx.spawn_background(move |_| {
            let result = api::comment::list(aid, hot, offset);
            // 网络往返期间用户可能已切排序 / 换视频 / 重试（那都会 +1 代际）
            if epoch.load(Ordering::Relaxed) != page_epoch {
                crate::core::diag::diag("[comment] 丢弃陈旧分页响应（代际已变）");
                return PlayerMsg::Noop;
            }
            match result {
                Ok(page) => {
                    // 陈旧响应丢弃：只比 bvid 字段（详情已被清空时同样丢弃）
                    let cur = detail.lock().unwrap().as_ref().map(|c| c.bvid.clone());
                    if cur.as_ref() != Some(&bvid_owner) {
                        return PlayerMsg::CommentPageDone(Err("陈旧响应".to_string()));
                    }
                    // 首页替换（切排序/换视频）；后续页追加（无限滚动）。
                    // **整体替换 `Arc`**：写侧在后台线程构造新表，渲染侧由此只
                    // clone Arc——省掉播放中每 500ms 一次的全量深拷贝。
                    let mut slot = comments.lock().unwrap();
                    // 按 rpid 去重（保留首次出现）：分页并发/重试会把同一批评论
                    // 追加两遍，keyed 列表 key 重复 → DuplicateKey 直接让 UI 线程
                    // 退出。首页也走同一套（服务端偶发页内重复同样致命）。
                    let mut seen: HashSet<i64> = if is_first_page {
                        HashSet::with_capacity(page.items.len())
                    } else {
                        slot.iter().map(|c| c.rpid).collect()
                    };
                    let mut merged: Vec<CommentItem> = if is_first_page {
                        Vec::with_capacity(page.items.len())
                    } else {
                        slot.iter().cloned().collect()
                    };
                    for item in page.items {
                        if seen.insert(item.rpid) {
                            merged.push(item);
                        }
                    }
                    *slot = Arc::new(merged);
                    drop(slot);
                    *total.lock().unwrap() = page.total;
                    *cursor.lock().unwrap() = page.next_offset;
                    is_end.store(page.is_end, Ordering::Relaxed);
                    // 成功必须清 error：否则上次失败会把这次正常评论误显示成
                    // "评论加载失败"。
                    *error.lock().unwrap() = None;
                    PlayerMsg::CommentPageDone(Ok(()))
                }
                Err(e) => {
                    eprintln!("[comment] list aid={aid} hot={hot} 失败: {e}");
                    *error.lock().unwrap() = Some(e.clone());
                    PlayerMsg::CommentPageDone(Err(e))
                }
            }
        });
    }

    fn on_comment_page(&mut self, result: Res<()>) {
        self.comment_state = req_state(result);
    }

    /// 切排序：重置游标 + 触发重拉（热度/时间）。
    fn comment_sort_request(&mut self, sort: u32, cx: &ComponentContext<Self>) {
        if sort == self.comment_sort {
            return;
        }
        diag_log(&format!(
            "[comment] 排序切为 {}（重置游标）",
            if sort == 1 { "时间" } else { "热度" }
        ));
        *self.comment_cursor.lock().unwrap() = None;
        self.comment_is_end.store(false, Ordering::Relaxed);
        self.comment_sort = sort;
        self.comment_fetch_seq = self.comment_fetch_seq.wrapping_add(1);
        self.fetch_comments(cx);
    }

    // ── 楼中楼下钻视图：回复分页懒加载 ──

    fn open_thread(&mut self, root: CommentItem, cx: &ComponentContext<Self>) {
        *self.thread_replies.lock().unwrap() = Arc::new(Vec::new());
        self.thread_loaded_pages.store(0, Ordering::Relaxed);
        *self.thread_total.lock().unwrap() = 0;
        self.thread_is_end.store(false, Ordering::Relaxed);
        self.thread_fetch_seq = self.thread_fetch_seq.wrapping_add(1);
        self.thread_root = Some(root);
        // 换楼必须清掉"正在加载"：否则 `fetch_replies` 的重入守卫会把这次
        // 新楼的首次拉取挡掉（楼永远是空的）。上一栋楼在飞的响应由代际
        // 失效丢弃，不会串台、也不会写回本楼的加载态。
        self.thread_state = ReqState::Idle;
        self.fetch_replies(cx);
    }

    fn fetch_replies(&mut self, cx: &ComponentContext<Self>) {
        let Some(root) = self.thread_root.clone() else {
            return; // 未打开任何楼
        };
        if self.thread_is_end.load(Ordering::Relaxed) {
            return; // 已到底
        }
        // 重入守卫：同页并发拉两次会把同一批回复追加两遍（keyed key 重复）。
        // 页码（thread_loaded_pages）只在响应成功时才前进，所以"正在加载"期间
        // 任何再次进入（ReplySeq / ReplyAutoLoad）都必须直接返回。
        if self.thread_state.is_loading() {
            return;
        }
        // 内存上限：该楼已加载回复达上限 → 视为到底
        if self.thread_replies.lock().unwrap().len() >= COMMENTS_CAP {
            self.thread_is_end.store(true, Ordering::Relaxed);
            return;
        }
        let Some(aid) = self.detail.lock().unwrap().as_ref().map(|d| d.aid) else {
            return;
        };
        let page = self.thread_loaded_pages.load(Ordering::Relaxed) + 1;
        let root_rpid = root.rpid;
        self.thread_state = ReqState::loading();
        let list = self.thread_replies.clone();
        let total = self.thread_total.clone();
        let pages = self.thread_loaded_pages.clone();
        let end = self.thread_is_end.clone();
        // 代际：换楼（open_thread 又会发一次请求）后，上一栋楼的在飞响应必须
        // 整条丢弃——旧实现只清列表、不校验，旧楼的回复会被追加进新楼的列表。
        // 局部名避开 `gen`（Rust 2024 保留关键字）。
        let epoch = self.thread_gen.clone();
        let page_epoch = epoch.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        cx.spawn_background(move |_| {
            let result = api::comment::replies_page(aid, root_rpid, page);
            if epoch.load(Ordering::Relaxed) != page_epoch {
                crate::core::diag::diag("[comment] 丢弃陈旧的楼中楼响应（代际已变）");
                return PlayerMsg::Noop;
            }
            match result {
                Ok(p) => {
                    let mut guard = list.lock().unwrap();
                    // 整体替换 Arc（同主评论列表）：后台线程构造新表，渲染侧只
                    // clone Arc。追加同样按 rpid 去重（保留首次出现）。
                    let mut seen: HashSet<i64> = guard.iter().map(|c| c.rpid).collect();
                    let mut merged: Vec<CommentItem> = guard.iter().cloned().collect();
                    for item in p.items.iter() {
                        if seen.insert(item.rpid) {
                            merged.push(item.clone());
                        }
                    }
                    let fetched = merged.len() as u64;
                    *guard = Arc::new(merged);
                    if p.total > 0 {
                        *total.lock().unwrap() = p.total;
                    }
                    pages.store(page, Ordering::Relaxed);
                    // 判底：空页 / 累计拉满该楼总数 / 本页不满一页
                    let done = p.items.is_empty()
                        || (p.total > 0 && fetched >= p.total)
                        || p.items.len() < 20;
                    end.store(done, Ordering::Relaxed);
                    drop(guard);
                    PlayerMsg::ReplyPageDone(Ok(()))
                }
                Err(e) => {
                    eprintln!(
                        "[comment] replies_page aid={aid} root={root_rpid} page={page} 失败: {e}"
                    );
                    PlayerMsg::ReplyPageDone(Err(e))
                }
            }
        });
    }

    fn on_reply_page(&mut self, result: Res<()>) {
        self.thread_state = req_state(result);
    }

    // ── 发评论 / 回复 ──

    fn send_comment(&mut self, cx: &ComponentContext<Self>) {
        // 输入框内容：先校验再克隆。输入框保留原文（发送失败可重试），
        // 故 pending 需要独立一份。
        if self.comment_input.lock().unwrap().trim().is_empty() {
            return;
        }
        let msg = self.comment_input.lock().unwrap().clone();
        *self.pending_comment.lock().unwrap() = Some((msg, 0, 0, String::new()));
        self.reply_target = None; // 收起楼中楼回复框
        self.comment_send_req = self.comment_send_req.wrapping_add(1);
        self.dispatch_comment_send(cx);
    }

    fn send_reply(&mut self, cx: &ComponentContext<Self>) {
        let msg = self.reply_input.lock().unwrap().clone();
        if msg.trim().is_empty() {
            return;
        }
        let Some((root, parent, name)) = self.reply_target.clone() else {
            return;
        };
        *self.pending_comment.lock().unwrap() = Some((msg, root, parent, name));
        self.reply_target = None;
        self.comment_send_req = self.comment_send_req.wrapping_add(1);
        self.dispatch_comment_send(cx);
    }

    /// 评论/回复真实接口 + 发送后风控双遍延迟检测线程。
    fn dispatch_comment_send(&mut self, cx: &ComponentContext<Self>) {
        let Some((msg, root, parent, _name)) = self.pending_comment.lock().unwrap().take() else {
            return;
        };
        let Some(d) = self.detail.lock().unwrap().clone() else {
            return;
        };
        let aid = d.aid;
        let video_title = d.title.clone();
        self.comment_send_state = ReqState::loading();
        let sent_arc = self.sent_rpid.clone();
        cx.spawn_background(move |_| {
            match crate::api::comment::add(aid, &msg, root, parent) {
                Ok(rpid) => {
                    // 风控检测用：把 add 的 rpid 存入共享槽
                    *sent_arc.lock().unwrap() = Some((rpid, msg.clone(), root));
                    // **发送后风控双遍延迟检测**（PiliPlus biliSendCommAntifraud
                    // 同款）：15s 首检（初步放行）+ 10min 复检（AI 审核长延迟），
                    // 结果走 Windows 系统通知。独立线程不占 UI。
                    let sent_arc2 = sent_arc.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_secs(15));
                        let sent = sent_arc2.lock().unwrap().clone();
                        let Some((rpid, msg, root)) = sent else {
                            return; // 发送失败，无需检测
                        };
                        let run_check = |round: &str, notify_always: bool| {
                            let result =
                                crate::api::comment::check_comment(aid, rpid, &msg, root);
                            let (ok, body) = match result {
                                Ok(text) => (true, text),
                                Err(text) => (false, text),
                            };
                            crate::core::diag::diag(format!(
                                "[comment-check] {round} aid={aid} rpid={rpid} ok={ok} {body}"
                            ));
                            // 通知策略：首检必通知；复检只在异常时通知（正常静默）。
                            // 结论落诊断日志：reactor 未导出系统通知 API（全仓库
                            // grep 无 `send_app_notification` 之类条目），此处只写
                            // `crate::diag`，不弹系统通知。
                            if notify_always || !ok {
                                let shown = match video_title.chars().count() {
                                    n if n > 24 => format!(
                                        "{}…",
                                        video_title.chars().take(24).collect::<String>()
                                    ),
                                    _ => video_title.clone(),
                                };
                                crate::core::diag::diag(format!("[comment-notify] 评论检查（{round}）· {shown} → {body}"));
                            }
                        };
                        run_check("15秒", true);
                        std::thread::sleep(Duration::from_secs(600));
                        run_check("10分钟", false);
                    });
                    PlayerMsg::CommentSendDone(Ok(()))
                }
                Err(e) => PlayerMsg::CommentSendDone(Err(e)),
            }
        });
    }

    /// 发送成功 → 重置游标刷新第一页（新评论/回复上屏）。
    fn on_comment_send_done(&mut self, result: Res<()>, cx: &ComponentContext<Self>) {
        self.comment_send_state = req_state(result);
        if !self.comment_send_state.is_success() {
            return;
        }
        *self.comment_cursor.lock().unwrap() = None;
        self.comment_is_end.store(false, Ordering::Relaxed);
        self.comment_fetch_seq = self.comment_fetch_seq.wrapping_add(1);
        self.fetch_comments(cx);
        // 楼中楼详情开着 → 同步刷新回复列表
        if self.thread_root.is_some() {
            *self.thread_replies.lock().unwrap() = Arc::new(Vec::new());
            self.thread_loaded_pages.store(0, Ordering::Relaxed);
            *self.thread_total.lock().unwrap() = 0;
            self.thread_is_end.store(false, Ordering::Relaxed);
            self.thread_fetch_seq = self.thread_fetch_seq.wrapping_add(1);
            // 同 open_thread：清加载态，免得重入守卫把这次刷新挡掉
            self.thread_state = ReqState::Idle;
            self.fetch_replies(cx);
        }
    }

    // ── 账号动作 ──

    fn request_toview(&mut self, cx: &ComponentContext<Self>) {
        self.toview_req = self.toview_req.wrapping_add(1);
        let bvid = self.bvid.clone();
        self.toview_state = ReqState::loading();
        cx.spawn_background(move |_| match crate::api::fav::add_toview(&bvid) {
            Ok(()) => PlayerMsg::ToviewDone(Ok(())),
            Err(e) => PlayerMsg::ToviewDone(Err(e)),
        });
    }

    fn request_action(&mut self, action: PlayAction, cx: &ComponentContext<Self>) {
        let n = self.action_req.map(|(_, n)| n + 1).unwrap_or(0);
        self.action_req = Some((action, n));
        let Some(bvid) = self.detail.lock().unwrap().as_ref().map(|d| d.bvid.clone()) else {
            return;
        };
        let like_val = self.has_like;
        self.action_state = ReqState::loading();
        cx.spawn_background(move |_| {
            let result = match action {
                // 点赞 toggle：已赞 → 取消赞，未赞 → 点赞
                PlayAction::Like => crate::api::video::like_video(&bvid, !like_val),
                PlayAction::Coin => crate::api::video::coin_video(&bvid),
            };
            match result {
                Ok(()) => PlayerMsg::ActionDone(Ok(action)),
                Err(e) => {
                    crate::core::diag::diag(format!("[action] {action:?} 失败: {e}"));
                    PlayerMsg::ActionDone(Err(e))
                }
            }
        });
    }

    fn on_action_done(&mut self, result: Res<PlayAction>) {
        match result {
            Ok(act) => {
                // 点赞/投币成功 → 本地更新状态与计数（服务器已生效）
                match act {
                    PlayAction::Like => {
                        let new_like = !self.has_like;
                        self.has_like = new_like;
                        if let Some(d) = self.detail.lock().unwrap().as_mut() {
                            d.like =
                                (d.like as i64 + if new_like { 1 } else { -1 }).max(0) as u64;
                        }
                    }
                    PlayAction::Coin => {
                        self.has_coin = true;
                        if let Some(d) = self.detail.lock().unwrap().as_mut() {
                            d.coin = d.coin.saturating_add(1);
                        }
                    }
                }
                self.action_state = ReqState::Success(act);
            }
            Err(e) => self.action_state = ReqState::Error(e),
        }
    }

    fn on_relation_done(&mut self, result: Res<(bool, bool, bool)>) {
        match result {
            Ok((like, coin, favorite)) => {
                self.has_like = like;
                self.has_coin = coin;
                self.has_fav = favorite;
                self.rel_state = req_ok();
            }
            Err(e) => self.rel_state = ReqState::Error(e),
        }
    }

    /// 分享（本地操作，无需登录）：复制链接 / 精确分享 / 浏览器打开。
    fn run_share_action(&self, act: ShareAction) -> String {
        let snapshot = self
            .detail
            .lock()
            .unwrap()
            .as_ref()
            .map(|d| (d.bvid.clone(), d.title.clone(), d.up_name.clone()));
        let Some((bvid, title, up_name)) = snapshot else {
            return "视频信息未就绪".to_string();
        };
        let link = format!("https://www.bilibili.com/video/{bvid}");
        let pos = self.play_state.position;
        let fb: Res<()> = match act {
            ShareAction::CopyLink => copy_to_clipboard(&link),
            // 精确分享：带当前播放时间（PiliPlus 同款 ?t= 秒）
            ShareAction::CopyPrecise => {
                copy_to_clipboard(&format!("{}?t={}", link, pos.max(0.0) as u64))
            }
            ShareAction::CopyText => {
                copy_to_clipboard(&format!("{title} UP主: {up_name} - {link}"))
            }
            ShareAction::OpenBrowser => open_browser(&link),
        };
        match fb {
            Ok(()) => match act {
                ShareAction::OpenBrowser => "已在默认浏览器打开".to_string(),
                _ => "已复制到剪贴板".to_string(),
            },
            Err(e) => format!("操作失败: {e}"),
        }
    }

    fn request_follow(&mut self, cx: &ComponentContext<Self>) {
        self.follow_action_req = self.follow_action_req.wrapping_add(1);
        let Some(fid) = self.detail.lock().unwrap().as_ref().map(|d| d.up_mid) else {
            return;
        };
        if fid == 0 {
            return;
        }
        let target = !self.followed;
        self.follow_state = ReqState::loading();
        cx.spawn_background(move |_| match crate::api::video::follow_up(fid, target) {
            Ok(()) => PlayerMsg::FollowDone(Ok(())),
            Err(e) => PlayerMsg::FollowDone(Err(e)),
        });
    }

    fn on_follow_query_done(&mut self, result: Res<bool>) {
        match result {
            Ok(v) => {
                self.followed = v;
                self.follow_query_state = req_ok();
            }
            Err(e) => self.follow_query_state = ReqState::Error(e),
        }
    }

    fn on_follow_done(&mut self, result: Res<()>) {
        match result {
            Ok(()) => {
                // 服务器已生效 → 本地反转
                self.followed = !self.followed;
                self.follow_state = req_ok();
            }
            Err(e) => self.follow_state = ReqState::Error(e),
        }
    }

    /// 点击"⭐ 收藏"→ 面板展开（首次自动加载收藏夹）；与分享面板互斥。
    fn toggle_fav(&mut self, cx: &ComponentContext<Self>) {
        self.fav_open = !self.fav_open;
        self.share_open = false;
        self.fav_load_req = self.fav_load_req.wrapping_add(1);
        self.load_fav_folders(cx);
    }

    fn load_fav_folders(&mut self, cx: &ComponentContext<Self>) {
        self.fav_state = ReqState::loading();
        let folders = self.fav_folders.clone();
        cx.spawn_background(move |_| {
            // nav() 需要登录 cookie；未登录直接提示，不阻塞 UI 线程
            let Ok(Some(user)) = crate::api::auth::nav() else {
                return PlayerMsg::FavLoaded(Err("未登录".to_string()));
            };
            match crate::api::fav::fav_folders(user.mid) {
                Ok(list) => {
                    *folders.lock().unwrap() = list;
                    PlayerMsg::FavLoaded(Ok(Vec::new()))
                }
                Err(e) => {
                    eprintln!("[fav] 收藏夹加载失败: {e}");
                    PlayerMsg::FavLoaded(Err(e))
                }
            }
        });
    }

    fn on_fav_loaded(&mut self, result: Res<Vec<FavFolderModel>>) {
        self.fav_state = req_state(result);
    }

    fn add_fav(&mut self, media_id: u64, cx: &ComponentContext<Self>) {
        let Some(aid) = self.detail.lock().unwrap().as_ref().map(|d| d.aid) else {
            return;
        };
        self.fav_add_req = Some((aid, media_id));
        self.fav_add_state = ReqState::loading();
        cx.spawn_background(move |_| {
            match crate::api::video::favorite_video(aid, media_id) {
                Ok(()) => PlayerMsg::FavAddDone(Ok(())),
                Err(e) => PlayerMsg::FavAddDone(Err(e)),
            }
        });
    }

    fn on_fav_add_done(&mut self, result: Res<()>) {
        self.fav_add_state = req_state(result);
        if !self.fav_add_state.is_success() {
            return;
        }
        // 收藏成功后星标实心、计数+1
        self.has_fav = true;
        if let Some(d) = self.detail.lock().unwrap().as_mut() {
            d.favorite = d.favorite.saturating_add(1);
        }
    }

    // ── 控制条 / 采样 ──

    /// 1s 静止检查：距最后一次交互 <3s（鼠标在动）或正在拖进度条 → 保持显示，
    /// 下个周期再查；否则（静止无交互）→ 隐藏。对应 PiliPlus
    /// showControlDuration=3s 行为——鼠标停下控制条就消失，再动又出现。
    fn controls_tick(&mut self) {
        // 两个时钟各管一段，**不能混用**：
        // - 交互锚点（CONTROLS_LAST_ACTIVE_AT）走单调钟——间隔测量必须免疫
        //   墙钟回拨（回拨会让差值饱和成 0 → 判定"刚交互过"→ 永不自动隐藏）；
        // - LAST_VALUE_AT 由 Slider 回调以**墙钟**写入（见 on_value_changed），
        //   比它必须同用墙钟。
        let now = policy_now_ms();
        let last = CONTROLS_LAST_ACTIVE_AT.load(Ordering::Relaxed);
        // 拖进度条中不自动隐藏（PiliPlus isSeeking 保护）。LAST_VALUE_AT 仅
        // 用户真实拖拽刷新（轮询程序刷新的 ValueChanged 被时间戳过滤掉）
        let dragging = now_ms().saturating_sub(LAST_VALUE_AT.load(Ordering::Relaxed)) < 1200;
        if now.saturating_sub(last) < 3000 || dragging {
            return; // 期间有交互或在拖 → 下个周期再查
        }
        diag_log(&format!(
            "[controls] auto-hide idle={}ms",
            now.saturating_sub(last)
        ));
        self.controls_visible = false;
    }

    /// 每秒刷新 FPS 面板 + 流诊断数据（原 1s DispatcherTimer 闭包）。
    fn fps_tick(&mut self) -> (NetworkDiag, erika::presenter::PresenterStats) {
        static LAST_FRAMES: AtomicU64 = AtomicU64::new(0);
        static LAST_RENDERED: AtomicU64 = AtomicU64::new(0);
        static LAST_DECODED: AtomicU64 = AtomicU64::new(0);
        static LAST_DROPS: AtomicU64 = AtomicU64::new(0);
        static LAST_DL_V: AtomicU64 = AtomicU64::new(0);
        static LAST_DL_A: AtomicU64 = AtomicU64::new(0);
        static LAST_DL_AT: AtomicU64 = AtomicU64::new(0);
        let frames = UI_FRAMES.load(Ordering::Relaxed);
        let ui_fps = frames.saturating_sub(LAST_FRAMES.swap(frames, Ordering::Relaxed));
        let tick_ms = TICK_US.load(Ordering::Relaxed) as f64 / 1000.0;
        // 每帧 tick 耗时聚合取走（无条件取，空闲期计数清零，避免暂停后恢复时
        // avg/max 混入长时间窗的陈旧采样）
        let (tick_n, tick_avg, tick_max) = crate::core::diag::take_ticks();
        // 播放渲染帧率：rendered_video_frames 微分
        let mut video_fps = 0.0f64;
        let mut stats = erika::presenter::PresenterStats::default();
        let mut net = NetworkDiag::default();
        // try_borrow 同渲染回调：与其他回调的 borrow_mut 撞车时跳过本轮
        //（下轮 timer 再采样），不能 panic abort。
        if let Ok(g) = self.player.try_borrow()
            && let Some(p) = g.as_ref()
        {
            stats = p.stats();
            video_fps = stats.rendered_video_frames.saturating_sub(LAST_RENDERED.swap(
                stats.rendered_video_frames,
                Ordering::Relaxed,
            )) as f64;
            // 流诊断浮窗数据：网络/缓冲快照。**速度用字节差分自算**——Erika
            // est_bps 是源内 2s EMA，慢网下长时间贴底不动，观感"速度不可信"。
            let mut nd = p.network_diag();
            let now_ms_dl = now_ms();
            let at = LAST_DL_AT.swap(now_ms_dl, Ordering::Relaxed);
            let dt_s = now_ms_dl.saturating_sub(at) as f64 / 1000.0;
            if dt_s >= 0.3 {
                let v_dl = nd.video.downloaded_bytes;
                let a_dl = nd.audio.downloaded_bytes;
                let pv = LAST_DL_V.swap(v_dl, Ordering::Relaxed);
                let pa = LAST_DL_A.swap(a_dl, Ordering::Relaxed);
                nd.video.download_speed_bps = v_dl.saturating_sub(pv) as f64 / dt_s;
                nd.audio.download_speed_bps = a_dl.saturating_sub(pa) as f64 / dt_s;
            }
            // —— 播放性能 1s 汇总（[perf][CLIENT][1s] 行，实时落盘 diag 日志）——
            // 有活动播放（渲染过帧或任一流未销毁）才输出，窗口空闲不打噪音。
            if stats.rendered_video_frames > 0 || nd.video.active || nd.audio.active {
                let decode_fps = stats.decoded_video_frames.saturating_sub(LAST_DECODED.swap(
                    stats.decoded_video_frames,
                    Ordering::Relaxed,
                )) as f64;
                let drop_delta = stats.video_frame_backpressure_drops.saturating_sub(
                    LAST_DROPS.swap(stats.video_frame_backpressure_drops, Ordering::Relaxed),
                );
                let snap = p.runtime_snapshot();
                let mem = better_mimalloc_rs::ProcessInfo::get();
                let v_cached = nd.video.cache_end.saturating_sub(nd.video.cache_start);
                let a_cached = nd.audio.cache_end.saturating_sub(nd.audio.cache_start);
                let v_pct = nd
                    .video
                    .content_length
                    .map_or(0.0, |l| v_cached as f64 / l as f64 * 100.0);
                let a_pct = nd
                    .audio
                    .content_length
                    .map_or(0.0, |l| a_cached as f64 / l as f64 * 100.0);
                let pos = p.position();
                let dur = p.duration().unwrap_or(0.0);
                let state = p.state();
                crate::core::diag::event(
                    crate::core::diag::Source::Client,
                    "1s",
                    format!(
                        "state={state:?} t={pos:.1}/{dur:.1}s | 渲染 ui={ui_fps}fps tick(n={tick_n} avg={tick_avg:.2} max={tick_max:.2}ms) | 内核 视频={video_fps:.1}fps 解码={decode_fps:.1}fps 背压丢帧+{drop_delta} 导入失败={} 渲染失败={} 音频下溢累计={} 队列={:.2}s | 缓冲 v={v_pct:.0}%({:.1}MB) a={a_pct:.0}%({:.1}MB) 在飞v+a={}/{} | 网络 v={:.0}KB/s(est {:.0}) a={:.0}KB/s(est {:.0}) | mem rss={:.0}MB commit={:.0}MB",
                        stats.import_failures,
                        stats.render_failures,
                        snap.audio_output_underflow_frames,
                        snap.audio_output_queued_duration.map_or(0.0, |d| d.as_secs_f64()),
                        v_cached as f64 / 1048576.0,
                        a_cached as f64 / 1048576.0,
                        nd.video.prefetch_in_flight,
                        nd.audio.prefetch_in_flight,
                        nd.video.download_speed_bps / 1024.0,
                        nd.video.est_bps / 1024.0,
                        nd.audio.download_speed_bps / 1024.0,
                        nd.audio.est_bps / 1024.0,
                        mem.current_rss as f64 / 1048576.0,
                        mem.current_commit as f64 / 1048576.0,
                    ),
                );
            }
            net = nd;
        }
        // 诊断快照不再直接写字段：由调用点经 `SetDiagNet` / `SetDiagStats` 落状态。
        // 进程内存（WS MB）挂进 FPS 行：测"越用越多"的增长曲线
        let mem_txt = proc_working_set_mb()
            .map(|m| format!(" · mem {m:.0}MB"))
            .unwrap_or_default();
        self.fps_text = format!(
            "UI {ui_fps} fps · tick {tick_ms:.1}ms · 视频 {video_fps:.0} fps{mem_txt}"
        );
        // 诊断快照经**消息**回写（`SetDiagNet` / `SetDiagStats`）：采样本身跑在
        // 本方法里（它需要 `&mut self` 读播放器 + 写 fps_text），诊断浮窗读的
        // 两个字段则由 update 落状态——保持「回调只排队消息」的组件纪律。
        (net, stats)
    }
}
// ===================== 组件方法：open 主流程 =====================

impl PlayerWindow {
    /// 点播放 / 详情就绪 / 画质分P 切换完成 → open（probe 门禁已弱化为诊断）。
    ///
    /// 与原 `use_effect((detail_mutation, bvid, play_requested))` 的依赖一致，
    /// 只是触发点改为各状态变更处显式调用。
    fn maybe_open(&mut self, cx: &ComponentContext<Self>) {
        crate::core::diag::diag(format!(
            "[open-effect] 触发 probe={} play_req={} detail={}",
            if self.probe_state.is_success() {
                "Success"
            } else if self.probe_state.is_loading() {
                "Loading"
            } else if self.probe_state.error().is_some() {
                "Error"
            } else {
                "Idle"
            },
            self.play_requested,
            if self.detail_state.is_success() {
                "Success"
            } else {
                "not-ready"
            }
        ));
        if !self.detail_state.is_success() {
            return;
        }
        // 用户**新点击**播放（请求计数递增）→ 退出结束态：结束横幅/推荐网格
        // 消失，恢复常规播放界面。effect 也会因无关原因重跑（计数未变）——
        // 只在计数确实递增时清，防止结束横幅未点播就被弹掉。
        {
            let req_now = self.play_requested;
            if req_now > self.last_handled_play_req.load(Ordering::Relaxed) {
                self.last_handled_play_req
                    .store(req_now, Ordering::Relaxed);
                self.ended = false;
            }
        }
        // 进入窗口即 open（**不等 probe 完成**）：detail 就绪就拉流缓存。
        // probe 是后台 HEAD（无 cookie，B 站 CDN 常拒 404/405），只作 mirror
        // 参考。源不可播时由 poll 自愈按序换源兜底。
        crate::core::diag::diag("[open-effect] 放行 → open");
        let Some(d) = self.detail.lock().unwrap().clone() else {
            return;
        };
        // 纵深防御：detail 必须对应当前选中的视频（bvid 切换帧的状态可能仍是
        // 旧 Success），一旦错位还走到这里，开播 = "标题已是新视频、内容还是
        // 上一个"。不一致只等新详情。
        if d.bvid != self.bvid {
            crate::core::diag::diag(format!(
                "[open-effect] detail({})≠当前 bvid({})，跳过 open 等新详情",
                d.bvid, self.bvid
            ));
            return;
        }
        // 播放器处于 Error（流失败/自愈耗尽）：下方两条"捷径"（同 URL play /
        // 已打开 play）都不适用——play() 会被拒（Error→Playing 非法转换），必须
        // 完整重开（Error→Opening 合法）。重开前：
        // ① 当前进度种进 resume——重开后的续播从这里 seek；
        // ② 若自愈链曾耗尽 → 按 default 重拉 play_url（放弃镜像重写）。
        // **try_borrow 防闪退**（本文件统一约定）：借用冲突时按"不在 Error"处理，
        // 走下面的常规 open 路径，而不是 panic abort。
        let player_in_error = self
            .player
            .try_borrow()
            .ok()
            .and_then(|g| {
                g.as_ref()
                    .map(|p| p.state() == erika::core::PlayerState::Error)
            })
            .unwrap_or(false);
        if self.play_requested > 0
            && player_in_error
            // 自愈进行中（已提交重开、等 Ready 补播）不另起炉灶：双 open 竞态会
            // 把播放器落在"pos=0 暂停"的黑屏死态。
            && !self.resume_after_heal.load(Ordering::Relaxed)
        {
            let cur = self
                .player
                .try_borrow()
                .ok()
                .and_then(|g| g.as_ref().map(|p| p.position()))
                .unwrap_or(0.0);
            if cur > 1.0 {
                self.resume_pos.set(cur);
            }
            if self.heal_exhausted.load(Ordering::Relaxed)
                // 节流 30 秒：这段在 500ms 轮询里跑，而风控失败换 CDN 完全无效，
                // 不节流就是每半秒打一次 play_url（越试越触发风控）。
                // 锚点走单调钟（policy_now_ms）：间隔测量必须免疫墙钟回拨
                // （回拨会让差值饱和成 0 → 节流恒过 → 每 tick 踩一次风控）。
                && policy_now_ms().saturating_sub(self.heal_reload_at.load(Ordering::Relaxed))
                    >= HEAL_RELOAD_INTERVAL_MS
            {
                self.heal_reload_at.store(policy_now_ms(), Ordering::Relaxed);
                let downgrade = crate::api::cdn::current_name() != "default";
                if downgrade {
                    crate::core::diag::diag("[open] 自愈链耗尽 → 按 default 重拉 play_url（镜像临时降级）");
                } else {
                    crate::core::diag::diag("[open] 自愈链耗尽 → 重拉 play_url（换一批源）");
                }
                // **重拉必须进后台**：`play_stream_for_qn_with_cdn` 是同步网络
                // 往返，慢网数秒——旧实现在 `update`（UI 线程）里直接调，等于
                // 把消息泵堵住（点播放后整窗卡死、连控制条都不响应）。同文件
                // 其它拉流（画质切换 / 详情 / 弹幕）都走 `spawn_background`。
                let detail_slot = self.detail.clone();
                let bvid_reload = d.bvid.clone();
                let (cid_reload, qn_reload) = (d.current_cid, d.current_qn);
                let notice = downgrade.then(|| {
                    "所选镜像多次失败，本视频已临时改用官方源播放".to_string()
                });
                cx.spawn_background(move |_| {
                    let stream = crate::api::video::play_stream_for_qn_with_cdn(
                        &bvid_reload,
                        cid_reload,
                        qn_reload,
                        Some("default"),
                    );
                    match stream {
                        Ok(stream) => {
                            let (v, a) = (stream.dash_video, stream.dash_audio);
                            let (Some(v), Some(a)) = (v, a) else {
                                return PlayerMsg::HealReload(Ok(None));
                            };
                            let mut guard = detail_slot.lock().unwrap();
                            let Some(model) = guard.as_mut() else {
                                return PlayerMsg::HealReload(Ok(None));
                            };
                            // 陈旧防护：网络往返期间用户可能已切到别的视频，
                            // 别把上一支视频的流地址写到新详情上。
                            if model.bvid != bvid_reload {
                                return PlayerMsg::HealReload(Ok(None));
                            }
                            model.dash_video_url = Some(v);
                            model.dash_audio_url = Some(a);
                            model.alt_video_url = stream.alt_video_url;
                            model.alt_audio_url = stream.alt_audio_url;
                            model.current_qn = stream.actual_qn;
                            drop(guard);
                            PlayerMsg::HealReload(Ok(notice))
                        }
                        Err(e) => PlayerMsg::HealReload(Err(e)),
                    }
                });
                // 本轮回调到此为止：等后台结果（HealReload）回来重新走 open，
                // 避免拿**旧** URL（刚失效的那批）再开一次流。
                return;
            }
        }
        // 目标流：DASH 双流（本客户端只走 DASH，无 MP4 兜底——用户明确要求
        // 不使用 MP4 直链播放）。
        let dash_video = d.dash_video_url.clone();
        let dash_audio = d.dash_audio_url.clone();
        let Some(primary) = dash_video else {
            crate::core::diag::diag(format!(
                "[play] 无 DASH 视频流 bvid={} detail.play_error={:?}",
                d.bvid, d.play_error
            ));
            return;
        };
        let Some(dash_audio) = dash_audio else {
            crate::core::diag::diag(format!(
                "[play] 无 DASH 音频流 bvid={} detail.play_error={:?}",
                d.bvid, d.play_error
            ));
            return;
        };
        let opened_url = self
            .player
            .try_borrow()
            .ok()
            .and_then(|g| g.as_ref().and_then(|p| p.opened_url().map(String::from)));
        let open_key = format!("{primary}#{dash_audio}");
        if !player_in_error && opened_url.as_deref() == Some(open_key.as_str()) {
            // 已 open 同一地址。**只在用户点过播放时才 play**——effect 可能因
            // 无关重渲染而重跑，进入窗口的 preload 不该被误触发成播放。
            if self.play_requested == 0 {
                return;
            }
            let Ok(mut guard) = self.player.try_borrow_mut() else {
                return;
            };
            if let Some(p) = guard.as_mut() {
                // **Opening 中不排队裸 play**：pending_play 会在 bg_open 完成后
                // 从 0 自动开播，抢在续播 seek 之前（实测"播两三秒跳回从零"）。
                if p.state() == erika::core::PlayerState::Opening {
                    return;
                }
                let saved = self.resume_pos.get();
                if saved > 1.0 {
                    self.resume_pos.set(0.0);
                    p.seek(saved);
                }
                p.play();
            }
            return;
        }
        let opened = self.opened_once.get();
        // 已打开过（暂停后再播放）：直接 play，从暂停时刻继续。
        // 同样只在用户点过播放时 play；Error 态不走捷径。
        if !player_in_error && opened {
            if self.play_requested == 0 {
                return;
            }
            let Ok(mut guard) = self.player.try_borrow_mut() else {
                return;
            };
            if let Some(p) = guard.as_mut() {
                if p.state() == erika::core::PlayerState::Opening {
                    return;
                }
                let saved = self.resume_pos.get();
                if saved > 1.0 {
                    self.resume_pos.set(0.0);
                    p.seek(saved);
                }
                p.play();
            }
            return;
        }
        // 防双 open 竞态：open_dash 是异步的（bg_open 后台拉流，慢网 8-13s
        // 常态）。首次 open 仍在 Opening 时本函数会因无关原因重跑 → 走到这里
        // 再次 open_dash → teardown 首个引擎 + 重开（epoch 递增）。teardown 与
        // 在飞的 bg_open 线程竞态是 0xc0000005 闪退的诱因。Opening 中跳过重开。
        {
            // try_borrow 防闪退：借用冲突时按"未在 Opening"处理（继续往下走，
            // 下面的 open_dash 用 try_borrow_mut，同样冲突即放弃本轮）。
            let opening = self
                .player
                .try_borrow()
                .ok()
                .and_then(|g| {
                    g.as_ref()
                        .map(|p| p.state() == erika::core::PlayerState::Opening)
                })
                .unwrap_or(false);
            if opening {
                crate::core::diag::diag("[open] 首次 open 仍在 Opening（bg_open 未完成），跳过重开");
                return;
            }
        }
        // 未 open 过：点击播放 → 立即进入"缓冲中"（覆盖封面，反馈拉流/探测
        // 进度，避免黑屏/封面残留等待无反馈）。open 完成（100ms timer）后清除。
        // 只置 buffering，保留其余字段（position/rate/danmaku_on 等）。
        self.play_state.buffering = true;
        // probe 结果仅作诊断参考（不再参与选源）：probe HEAD 无 cookie 被拒
        // ≠ GET 拒（B 站 CDN 行为），DASH 真失败由 poll 自愈换源兜底。
        let _probe_ok = self
            .url_probe
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|(u, ok)| u == &primary && *ok);
        let (video_target, audio_target): (String, String) = (primary, dash_audio);
        // 记录本批源最早 deadline（视频/音频各自独立签名，取较早者）；
        // 新源 → 允许再次刷新（清 token）。
        //
        // ⚠️ **这两个字段当前只写不读**：判定函数
        // `playback::url_ttl::deadline_ms_expiring` 尚未接进 500ms 轮询，
        // 「到期前 120s 主动重拉」这条链路实际不生效——过期仍靠
        // 「403 → Error → 自愈链重拉」。保留写入是为了将来接线时状态已就位；
        // 状态与原因见 `src/playback/url_ttl.rs` 模块头的「接线状态」。
        self.play_url_deadline_ms.store(
            crate::playback::url_ttl::earliest_deadline_ms(&[&video_target, &audio_target]),
            Ordering::Relaxed,
        );
        self.deadline_refresh_token.store(0, Ordering::Relaxed);
        // 构建自愈候选源：poll 检测 open 失败（state=Error）时按序换源重开。
        // **三跳链**：主源 → 备用（官方直链）→ 兜底镜像。
        {
            let mut sources = self.retry_sources.lock().unwrap();
            sources.clear();
            sources.push((video_target.clone(), Some(audio_target.clone())));
            if let (Some(alt_v), Some(alt_a)) = (&d.alt_video_url, &d.alt_audio_url) {
                let alt_pair = (alt_v.clone(), Some(alt_a.clone()));
                if !sources.contains(&alt_pair) {
                    crate::core::diag::diag("[open] 登记自愈备用源（官方直链）");
                    sources.push(alt_pair);
                }
            }
            if let Some(fb_v) = crate::api::video::fallback_mirror_url(&video_target) {
                let fb_pair = (fb_v, Some(audio_target.clone()));
                if !sources.contains(&fb_pair) {
                    crate::core::diag::diag("[open] 登记自愈第三跳（兜底镜像）");
                    sources.push(fb_pair);
                }
            }
            // 候选链按源质量稳定排序：**原始 PCDN/MCDN 永远垫底**；同类内按
            // host 失败分升序（会话级熔断）。
            sources.sort_by_key(|(v, _)| {
                (
                    crate::api::video::is_pcdn_url(v) as u8,
                    crate::api::video::host_error_score(v),
                )
            });
            self.retry_index.store(0, Ordering::Relaxed);
            self.heal_exhausted.store(false, Ordering::Relaxed);
        }
        self.ended = false;
        // **try_borrow_mut 防闪退**：open_dash 在借用内做阻塞网络 IO，Erika
        // 内部等待时可能泵消息 → 其他回调（渲染/定时器/点击）重入。冲突时放弃
        // 本次 open：opened_ref 未置位，用户再点播放或 poll 自愈会重试。
        let Ok(mut guard) = self.player.try_borrow_mut() else {
            crate::core::diag::diag("[open] player 正被借用，本次 open 跳过（待重试）");
            return;
        };
        let Some(p) = guard.as_mut() else {
            eprintln!("[play] Player 未创建（SwapChainPanel 未挂载）");
            return;
        };
        p.pause_rendering();
        match p.open_dash(&video_target, &audio_target) {
            Ok(_) => crate::core::diag::diag("[open] open OK"),
            Err(e) => {
                crate::core::diag::diag(format!("[open] open 失败: {e}"));
                eprintln!("open failed: {e}");
                // 无 MP4 回退（只走 DASH）：提交期失败 → 恢复渲染，由 poll 自愈
                //（state=Error 检测）换源重试同一 DASH。
                p.resume_rendering();
                return;
            }
        }
        drop(guard);
        // open 完成（异步）→ 100ms 后收尾：按"用户是否点过播放 / 切换前状态"
        // 决定 play / preload / 保持暂停。
        self.arm_one_shot(cx, Duration::from_millis(100), PlayerMsg::OpenSettled);
    }

    /// open 提交后的 100ms 收尾（原 timer100）。
    fn open_settled(&mut self, _cx: &ComponentContext<Self>) {
        self.opened_once.set(true);
        // **try_borrow_mut 防闪退**：曾出现 "RefCell already borrowed" panic
        //（timer 闭包执行时 player 被另一处借用持有，UI 线程重入）→ 进程 abort。
        // 冲突时跳过本次，由 poll 的 Ready 续播/自愈逻辑兜底。
        let Ok(mut g) = self.player.try_borrow_mut() else {
            crate::core::diag::diag("[timer100] player 正被借用，跳过本次");
            return;
        };
        let Some(pp) = g.as_mut() else {
            return;
        };
        pp.resume_rendering();
        // 画质/分P 切换场景：切前播放状态记录在 switch_playing。重开完成后按它
        // play / 保持暂停——切换不递增 req，走 req_atomic 会误判成 preload，
        // 导致"切完不播"。用一次即清。
        let switch_now = self.switch_playing.take();
        // 用户点过播放（实时计数 >0）才真正 play；否则 preload。
        let req_now = self.play_req_atomic.load(Ordering::Relaxed);
        // open 是异步的（后台拉流）：立即返回 Ok 不代表成功。若 bg_open 已失败
        //（状态回填 Error）→ 不能盲目显示"播放中"，交播放轮询自愈换源重试。
        let p_state_now = pp.state();
        if p_state_now == erika::core::PlayerState::Error {
            crate::core::diag::diag("[timer100] open 已失败（state=Error），等自愈换源重试");
            self.switch_notice = None;
            self.play_state = PlayState {
                is_playing: false,
                buffering: false,
                ..PlayState::default()
            };
        } else if p_state_now == erika::core::PlayerState::Opening {
            // **bg_open 未完成（慢网拉流 8-13s 常态）**：此刻 seek()/play() 会
            // 失败（Erika playback 尚未创建）→ 降档/切档后从 0 播放。委托 poll：
            // Ready 后按 resume_after_heal 机制 seek 回位置 + play。
            let saved = self.resume_pos.get();
            self.resume_pos.set(0.0);
            if saved > 1.0 {
                self.heal_resume_pos_ms
                    .store((saved * 1000.0) as u64, Ordering::Relaxed);
            } else {
                self.heal_resume_pos_ms.store(0, Ordering::Relaxed);
            }
            self.resume_after_heal
                .store(switch_now == Some(true) || req_now > 0, Ordering::Relaxed);
            crate::core::diag::diag(format!(
                "[timer100] open 仍在 Opening（bg_open 未完成），委托 poll Ready 续播（resume={saved:.1}s switch={switch_now:?}）"
            ));
            // 黑屏期反馈"缓冲中"（转圈），open 完成由 poll 清
            self.play_state = PlayState {
                is_playing: false,
                buffering: true,
                ..PlayState::default()
            };
        } else if switch_now == Some(true) {
            // 切画质/分P 前在播放 → 恢复播放（seek 在下文恢复）
            self.switch_notice = None;
            let saved = self.resume_pos.get();
            if saved > 1.0 {
                self.resume_pos.set(0.0);
                pp.seek(saved);
            }
            pp.play();
            self.play_state = PlayState {
                is_playing: true,
                buffering: false,
                ..PlayState::default()
            };
        } else if switch_now == Some(false) {
            // 切画质/分P 前暂停 → 保持暂停（不 preload，避免顶掉暂停态）
            self.switch_notice = None;
            self.play_state = PlayState {
                is_playing: false,
                buffering: false,
                ..PlayState::default()
            };
        } else if req_now > 0 {
            self.switch_notice = None;
            let saved = self.resume_pos.get();
            if saved > 1.0 {
                self.resume_pos.set(0.0);
                pp.seek(saved);
            }
            pp.play();
            self.play_state = PlayState {
                is_playing: true,
                buffering: false,
                ..PlayState::default()
            };
        } else {
            // 进入窗口未点播放 → 预载第一段缓存（不播放），点播放命中缓存秒开。
            // is_playing 保持 false（否则按钮误显示"暂停"，观感像自动播放）。
            self.switch_notice = None;
            pp.preload(Duration::from_secs(60));
            self.play_state = PlayState {
                is_playing: false,
                buffering: false,
                ..PlayState::default()
            };
        }
    }
}
// ===================== 开窗入口 =====================

/// 打开播放窗口（点击卡片 / 搜索结果 / 相关视频 → 新窗口播放）。
///
/// 新版 reactor 删掉了 `ReactorWindow` / `WindowHandle`，开窗只能由持有
/// `ComponentContext` 的组件调 `open_window`；而这里是无 ctx 的深层卡片回调，
/// 因此改为入队 `window_bus`（由 app.rs 根组件 tick 消费后
/// `cx.open_window(View::component::<PlayerWindow>(bvid))`）。旧版的"单播放窗口
/// 约束/关闭已有窗口"逻辑随即删除——多窗口由 reactor 原生支持（与
/// `open_live_window` 同款约定）。
pub fn open_player_window(bvid: String) {
    eprintln!("[player_window] open_player_window: bvid={bvid}");
    crate::core::diag::diag(format!("[pw] open begin bvid={bvid}"));
    crate::core::window_bus::request(crate::core::window_bus::WindowRequest::Player { bvid });
}

// ===================== 工具函数 =====================

/// 画质"自动"档的哨兵值：画质菜单里"自动"项的 qn（真实档位远小于它）。
/// 选中即进自动模式（ABR 接管升降档，不立即切流）。
const AUTO_QN: u64 = u64::MAX;

/// 一次性定时器 ID 分配器（`one_shot_timers` 注册表的稳定键）。
static ONE_SHOT_TID: AtomicU64 = AtomicU64::new(0);

/// 把「值 + 错误串」的 `Res<T>` 转成组件的请求状态。
/// 旧实现的 `MutationState`（Idle/Loading/Success/Error）已由 [`ReqState`] 承接，
/// 后台任务完成消息统一在这里归一。
/// 净荷一律丢弃：`ReqState` 只承载「空闲/进行中/成功/失败」，成功值本身由各自的
/// 后台任务写进 `Arc` 槽（`Ok(Vec::new())` 这类空净荷是各态的真实返回）。
fn req_state<T>(result: Res<T>) -> ReqState<()> {
    match result {
        Ok(_) => ReqState::Success(()),
        Err(e) => ReqState::Error(e),
    }
}

/// 复制文本到剪贴板（分享"复制链接/精确分享"用）。
///
/// 走 PowerShell `Set-Clipboard`：先写 UTF-8 临时文件再读入，规避命令行
/// 引号/中文/换行转义问题。同步等待完成（PowerShell 冷启动约 200ms，可接受）。
/// 返回类型用 `std::result::Result`：`windows_reactor::*` 会遮蔽 `Result` 为
/// 单泛型别名（windows_core::Result），写裸 `Result<(), String>` 会解析失败。
fn copy_to_clipboard(text: &str) -> std::result::Result<(), String> {
    let path = std::env::temp_dir().join("bili-rs").join("clipboard.txt");
    std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
    std::fs::write(&path, text).map_err(|e| e.to_string())?;
    let cmd = format!(
        "Get-Content -Raw -Encoding UTF8 '{}' | Set-Clipboard",
        path.to_string_lossy()
    );
    let out = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &cmd])
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// 用默认浏览器打开 URL（explorer.exe 转发给系统默认浏览器，不阻塞）
fn open_browser(url: &str) -> std::result::Result<(), String> {
    std::process::Command::new("explorer")
        .arg(url)
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// 当前进程工作集（WS，MB）。FPS 面板挂它测"越用越多"的增长曲线。
fn proc_working_set_mb() -> Option<f64> {
    use windows::Win32::processthreadsapi::GetCurrentProcess;
    use windows::Win32::psapi::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    let mut pmc = PROCESS_MEMORY_COUNTERS::default();
    // SAFETY: pmc 可写且 size 与实际结构大小一致（同一 API 约定）。
    unsafe {
        if GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut pmc,
            std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        )
        .as_bool()
            && pmc.WorkingSetSize > 0
        {
            return Some(pmc.WorkingSetSize as f64 / (1024.0 * 1024.0));
        }
    }
    None
}

// ---- 播放进度持久化（%LOCALAPPDATA%\bili-rs\progress.json 的简易 KV）----

fn progress_path() -> std::path::PathBuf {
    crate::core::storage::data_dir().join("progress.json")
}

/// 播放进度内存缓存（progress_path 全量 KV 的进程内镜像）。
/// save_progress 由进度心跳（播放中每 5s）与关窗回调调用，load_progress 在
/// 每次换视频时调用——旧实现每次都把整个 progress.json 读回解析再全量重写，
/// 文件随观看历史增长后是 UI 线程上的重复 IO。首次访问读盘一次，之后读走
/// 内存、写仍全量落盘（文件小，写一次成本可控）。
static PROGRESS_CACHE: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, f64>>,
> = std::sync::OnceLock::new();

fn progress_cache() -> &'static std::sync::Mutex<std::collections::HashMap<String, f64>> {
    PROGRESS_CACHE.get_or_init(|| {
        let map = std::fs::read_to_string(progress_path())
            .ok()
            .map(|s| {
                s.lines()
                    .filter_map(|line| {
                        let (k, v) = line.split_once('=')?;
                        Some((k.to_string(), v.trim().parse::<f64>().ok()?))
                    })
                    .collect()
            })
            .unwrap_or_default();
        std::sync::Mutex::new(map)
    })
}

/// 保存播放进度（关闭播放窗口 / 切换视频时）
fn save_progress(bvid: &str, secs: f64) {
    let path = progress_path();
    let _ = std::fs::create_dir_all(path.parent().unwrap());
    // 简单 KV：每行 "bvid=secs"，避免引入 JSON 依赖
    let out;
    {
        let mut map = progress_cache().lock().unwrap();
        map.insert(bvid.to_string(), secs.round());
        out = map
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("\n");
    }
    let _ = std::fs::write(&path, out);
}

/// 读取播放进度（走内存缓存，零磁盘 IO）
fn load_progress(bvid: &str) -> f64 {
    progress_cache()
        .lock()
        .unwrap()
        .get(bvid)
        .copied()
        .unwrap_or(0.0)
}

// ---- 画质记忆（码率需求表已移至 player::policy::qn_demand_bps）----

fn last_qn_path() -> std::path::PathBuf {
    crate::core::storage::data_dir().join("last_qn.txt")
}

/// 保存上次生效画质（诊断记录：手动切换或自动降档后写入）。
/// 画质初始选择已改由偏好（playback_pref）驱动，此文件仅留作观测。
fn save_last_qn(qn: u64) {
    let path = last_qn_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&path, qn.to_string());
}

// ---- FPS 面板共享计数 ----

/// UI 帧计数（渲染观察回调每帧 +1，FPS 面板微分用）
static UI_FRAMES: AtomicU64 = AtomicU64::new(0);
/// 最近一帧 `Player::tick()` 耗时（微秒）
static TICK_US: AtomicU64 = AtomicU64::new(0);
/// 全屏状态镜像（按钮与快捷键共用；回调闭包读不到渲染期快照）
static FULLSCREEN_ON: AtomicBool = AtomicBool::new(false);

/// 当前时间戳（ms）
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 墙钟当前时间戳（ms）。当作用域内 `now_ms` 已被（策略用的）`u64` 值遮蔽时，
/// 用本函数取墙钟，避免 `now_ms()` 被局部变量遮蔽导致编译失败。语义等同
/// [`now_ms`]，仅用于区分命名。
fn wall_now_ms() -> u64 {
    now_ms()
}

/// 策略子系统专用的单调时钟（ms）。与 [`now_ms`] 的墙钟不同：它基于/// `Instant`，不受系统时间跳变（NTP 大幅校时、用户手动改时间、跨夏令时）
/// 影响。所有用于「间隔测量」的策略锚点（`source_opened_at_ms`、
/// `*_GROWTH_MS`、`LAST_SEEK_AT`、各冷却时间戳）都必须走这个时钟，否则
/// 墙钟前跳会把 `stalled_sec` / `since_*` 一并放大，误触发换 host / 重开，
/// 或让 `seek_lock` 判定错乱。
///
/// 基准在进程内首次调用时固定（进程启动附近），返回「自基准起的毫秒」。
/// 其数值很小（进程运行秒数），但各锚点用 `saturating_sub` 取间隔、且以
/// `0` 表示「从未」哨兵值，与墙钟语义一致，无需改动判据。
fn policy_now_ms() -> u64 {
    use std::sync::OnceLock;
    static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
    EPOCH
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis() as u64
}

/// 内核状态 → 稳定编码（状态转换打点用：静态位存 u8 而非枚举，
/// 便于跨轮询比较；PlayerState 无 Copy 语义，编码后 swap 零分配）。
fn perf_state_code(s: erika::core::PlayerState) -> u8 {
    match s {
        erika::core::PlayerState::Idle => 0,
        erika::core::PlayerState::Opening => 1,
        erika::core::PlayerState::Ready => 2,
        erika::core::PlayerState::Playing => 3,
        erika::core::PlayerState::Paused => 4,
        erika::core::PlayerState::Stopped => 5,
        erika::core::PlayerState::Closed => 6,
        erika::core::PlayerState::Error => 7,
    }
}

/// 状态编码 → 可读名（转换打点的 prev→cur 显示）。
fn perf_state_name(code: u8) -> &'static str {
    match code {
        0 => "Idle",
        1 => "Opening",
        2 => "Ready",
        3 => "Playing",
        4 => "Paused",
        5 => "Stopped",
        6 => "Closed",
        7 => "Error",
        _ => "?",
    }
}

/// 当前 WiFi SSID（网络标识；非 WiFi/无权限返回 None）。
/// 用户要求"网络名变化 → 自动重新测速评估"：SSID 变化说明网络环境切换
/// （换 WiFi/热点/恢复），重置 ABR 冷却让画质立即按新网络的实测带宽
/// 重新评估（est_bps 由 Erika 源实时估算，2s 内跟上新网络）。
fn current_ssid() -> Option<String> {
    use windows::Networking::Connectivity::NetworkInformation;
    let profile = NetworkInformation::GetInternetConnectionProfile().ok()?;
    let details = profile.WlanConnectionProfileDetails().ok()?;
    let ssid = details.GetConnectedSsid().ok()?;
    let s = ssid.to_string_lossy();
    if s.is_empty() { None } else { Some(s) }
}

/// 全屏/控制条/渲染尺寸诊断日志（追加写临时文件；每次测试前清空，
/// 用于定位"全屏播放闪一下后视频只占左上角（L 型空白）"与"控制条
/// 全屏下常态显示"两个问题的根因）。
/// 写入走 main.rs 的异步日志线程（文件句柄常驻复用）——本函数挂在
/// pointer_moved / 1s tick 等高频路径上，旧版每次打开/关闭文件是输入
/// 链路上的同步 IO。
fn diag_log(msg: &str) {
    crate::core::diag::diag_file(
        std::env::temp_dir().join("bili-rs-fullscreen.log"),
        msg,
    );
}

/// 控制条"最后交互"时间戳（ms）：视频区/控制条的 pointer_moved 刷新。
/// 时钟：**单调钟** `policy_now_ms()`（读写在 ControlsActivity / ControlsExit /
/// controls_tick 三处，全部统一），间隔测量不能走墙钟（回拨会让差值饱和成 0 →
/// 判定"刚交互过"→ 控制条永不自动隐藏）。
static CONTROLS_LAST_ACTIVE_AT: AtomicU64 = AtomicU64::new(0);

// ⚠️ 多窗口共享状态清单（本项目允许同时开多个播放窗口，见
// `open_player_window` 注释——旧版"单播放窗口"约束已随新版 reactor 删除）。
// 判据是"进程级复用会不会破坏**功能或判定**"：会的一律挪进 `PlayerWindow`
// 实例字段，不会的（只是观感/节流）保留 static。
//
// **已挪进实例字段的**（进程级会让两个窗口互相破坏功能）：
//   - `poll_last_key`：进程级会让两个窗口互相压制 `play_state` 写入；
//   - `prev_playing`：进程级会让第二个窗口永不写 `source_opened_at_ms` →
//     `since_open_sec` 恒 0 → 自动策略（换 host / 升降档 / 慢网提示）对该
//     窗口**永久失效**；
//   - `last_video_dl` / `last_audio_dl` / `last_video_growth_ms` /
//     `last_audio_growth_ms`：进程级会让停滞判定在窗口之间跨流比较
//     （`downloaded_bytes > 上次` 比的是别的窗口的数字）；
//   - `last_source_switch_ms` / `last_upshift_ms`：进程级会让一个窗口的动作
//     重置另一个窗口的冷却；
//   - `last_preload_dl` / `last_preload_growth_ms` / `last_preload_switch_ms`：
//     预载期停滞自愈的同款基线；
//   - `ended_marked`：进程级会让第二个窗口的"播放结束"被吞（不弹结束横幅）。
//
// **仍是进程级 static 的**（下面这些进度条/拖拽相关的量 + 各处节流）：
// 多窗口下只表现为"互相影响观感 / 需重拖一次 / 日志少打几条"——
// 例如一个窗口拖进度条会把 `DRAG_ACTIVE` / `LAST_VALUE_AT` 置位，另一个窗口的
// 拖拽检测与自动隐藏跟着改变；`LAST_SHOWN_POS` 也会互相覆盖；`LAST_REPORT_AT`
// / `LAST_PROGRESS_SAVE_MS` / `LAST_NET_DIAG_AT` / `HOLD_BEATS` / `LAST_SSID_*`
// 只是节流被对方重置。不破坏判定链，暂不改。
//
// 要改就整体挪进 `PlayerWindow` 字段，`Cell` 即可：都只在 UI 线程读写。
//
/// 最近一次 Slider 值变化时间戳（ms）。任何 ValueChanged 都刷新——含轮询
/// 程序刷新（播放中持续刷新抑制 seek）；用户拖拽停止后不再刷新，轮询据此
/// 检测"松手"再 seek（on_pointer_released 被 Slider 处理，不可依赖）。
static LAST_VALUE_AT: AtomicU64 = AtomicU64::new(0);

/// 全屏切换（全屏按钮共用）：刷新镜像，窗口 presenter 由 `view()` 发布。
///
/// 真正的系统全屏由 `view()` 里的
/// `WindowVisuals::presenter(FullScreen / Default)` 声明式下发（全屏状态变化 →
/// `update` → 重渲染 → reactor 调 `AppWindow.SetPresenter(..)`）；
/// 本函数只做两件事：刷新 `FULLSCREEN_ON`（回调闭包读不到渲染期快照，控制条/
/// 渲染路径共用它）+ 记一条诊断。窗口内的布局退让（左右列/信息区行高置 0、
/// 内外边距清零、隐藏叠加标题栏）由 `render_body` 承担，与 presenter 互补。
/// `_player` 保留原参数位置（调用点语义不变）。
fn apply_fullscreen(_player: &Rc<RefCell<Option<Player>>>, on: bool) {
    FULLSCREEN_ON.store(on, Ordering::Relaxed);
    diag_log(&format!("[fullscreen] apply -> {on} ({}ms)", now_ms()));
}
// ===================== 500ms 播放轮询 =====================
//
// 旧实现是 `DispatcherTimer::new(500ms, 闭包)`；新版由 `Msg::Poll` 自唤醒链驱动
// （`arm_poll` → `set_timeout` → `update` → `poll_tick` → `arm_poll`），
// 闭包里的全部状态从 `self` 字段读，状态回写也落回字段。

/// 轮询显示的位置（ms；拖拽期间保持用户拖拽值）
static LAST_SHOWN_POS: AtomicU64 = AtomicU64::new(0);
/// 拖拽活跃：值变化停顿 600ms 且目标偏离播放位置 > 0.8s 时判定为松手，seek 一次。
static DRAG_ACTIVE: AtomicBool = AtomicBool::new(false);
/// 最近一次程序更新 Slider 的时间戳（ms）。WinUI 程序设置 Slider.Value 也触发
/// ValueChanged，且 reconciler 在下一 UI 帧**异步**应用属性——布尔标志会在
/// set.call 返回后复位、等 on_value_changed 触发时已失效。改用时间戳：
/// on_value_changed 距最近程序更新 250ms 内的值变化视为程序刷新（忽略），之外
/// 才是用户真实拖拽。若误判，拖拽判定恒为真，松手后自动 seek 回卡住的显示值 →
/// 画面反复拉回同一位置（"循环播放"根因）。
static LAST_PROG_UPDATE_AT: AtomicU64 = AtomicU64::new(0);
/// 轮询 set position 的目标值（ms）。时间戳判定在 UI 线程繁忙（全屏渲染卡顿）
/// 时可能失效——reconciler 应用 Slider.Value 延迟 >250ms，on_value_changed 触发
/// 时距 LAST_PROG_UPDATE_AT 已超 250ms → 轮询刷新被误判为用户拖拽 → 刷新
/// LAST_VALUE_AT → auto-hide 的 dragging 判定恒真 → 控制条播放中永不自动隐藏。
/// 值匹配免疫延迟：on_value_changed 收到的值与轮询目标一致 → 必为程序刷新。
static LAST_PROG_VALUE: AtomicU64 = AtomicU64::new(0);
/// seek 后进度条位置锁定时长（ms）。seek 命令异步执行、播放器从目标前关键帧
/// 追赶，期间 position 仍是旧值——锁定显示 seek 目标避免"拖拽跳回"；播放器
/// 追上目标或超时后解除（超时兜底：seek 失败/慢网络时不会卡死在目标显示）。
const SEEK_LOCK_MS: u64 = 8000;
/// 位置冻结判据：相邻两个 500ms tick 之间位置前进超过此值（ms）即视为
/// "在播"。150ms/tick ≈ 0.3× 速度以下才算冻结——正常播放每 tick 前进
/// ≈500ms，低倍速（0.5×）也是 250ms，均不会被误判。
const STALL_MOVE_MS: u64 = 150;
/// 最近一次 seek 的时间戳（ms）与目标（ms）。seek 后 shown_pos 据此锁定显示。
static LAST_SEEK_AT: AtomicU64 = AtomicU64::new(0);
static LAST_SEEK_TARGET: AtomicU64 = AtomicU64::new(0);

impl PlayerWindow {
    /// 本 tick 需要在本方法返回后（player 借用释放后）执行的外部动作。
    /// 画质/分P 切流走 `switch_*_request`，它们自己拿 `&mut self` 与 `cx`
    /// 重新同步换源，不能嵌在 player 的 `RefMut` 借用里调用（借用冲突）。
    /// 自愈候选耗尽后重拉 play_url 的最小间隔（ms）：见 heal_reload_at 的说明。

    fn poll_tick(&mut self, cx: &ComponentContext<Self>) {
        // 面板尺寸遗留待办：`on_surface_resize` 在内核 Opening 期或借用冲突时会把
        // 尺寸塞回 `pending_size` 直接返回。没有重试的话交换链会停在创建时的
        // 960x540（诊断日志 `[size-diag] backbuffer=960x540` 即此症），而视频面板
        // 实际更大 —— 画面只渲染在左上角一小块 / 被拉伸裁切。轮询里补做（无
        // pending 时零开销，`on_surface_resize` 内部自己判定是否可执行）。
        if self.pending_size.get().is_some() {
            self.on_surface_resize();
        }
        // try_borrow_mut 防闪退（同 timer100：UI 线程重入 borrow 冲突会
        // panic abort）。冲突时跳过本轮（位置/自愈等下轮，罕见场景）。
        let Ok(mut guard) = self.player.try_borrow_mut() else {
            return;
        };
        // 本 tick 产出的画质切换请求（policy 的降/升档动作）：0 = 无。
        let mut qn_action: u64 = 0;
        {
            let Some(p) = guard.as_mut() else {
                return;
            };
            // 字幕待应用（后台下载完成 → UI 线程加载外部字幕轨）
            if let Some((track_id, vtt_path)) = self.pending_subtitle.lock().unwrap().take() {
                crate::core::diag::diag(format!("[subtitle] 应用轨 #{track_id}"));
                match p.set_subtitle_vtt(&vtt_path) {
                    Ok(id) => {
                        crate::core::diag::diag(format!("[subtitle] Erika 轨道 id={id}"));
                        // 应用已保存字幕样式（新 presenter/新轨走默认样式，
                        // 重设用户保存的字号/颜色/描边/位置等）。
                        p.apply_subtitle_style(&self.subtitle_style);
                    }
                    Err(e) => crate::core::diag::diag(format!("[subtitle] 添加失败: {e}")),
                }
            }
            // 倍速双保险：播放器端若被换源/重建意外重置回 1.0，
            // 仅在偏差时重设（set_rate 幂等，重锚时钟数学等价）。
            let want_rate = self.rate_ref.get();
            if (p.rate() - want_rate).abs() > 0.01 {
                p.set_rate(want_rate);
            }
            // 弹幕样式兜底：Erika presenter 重建（自愈）/新 open 会用默认
            // config。apply_danmaku_style 增量应用——相同配置 Unchanged
            // 零开销（不重建），仅用户样式与实际不一致时才触发 PaintOnly/
            // Layout 生效。每次轮询重设读 ref 实时值，不被调节覆盖。
            p.apply_danmaku_style(&self.danmaku_style_ref.borrow());
            // 自愈：用户点过播放 + open 失败（state=Error）→ 按序换源重开。
            // open 是异步的（后台拉流），bg_open 失败（URL 404/网络）后 Erika
            // state=Error、play() 被拒（Error→Playing 非法转换）。重新 open
            // （Error→Opening 合法）→ play 在 Opening 排队 → open 完成自动播放。
            // 不盲目显示"播放中"：换源中反馈"缓冲中"，全部失败显示"未播放"。
            let wants_play = self.play_req_atomic.load(Ordering::Relaxed) > 0;
            let p_state = p.state();
            // —— 内核状态机转换打点（[perf][KERNEL]）——Erika 状态
            // 快照即内核真实状态：Opening=拉流/缓冲中、Ready=缓冲
            // 完成、Playing=播放中、Error=内核故障。仅在变化时输出
            // （本处 500ms 轮询天然去重，静态位记住上一状态），用于
            // 对齐「卡顿发生时内核处于什么状态」。哨兵初值（u8::MAX）
            // 使首个采样不输出（窗口刚开/换视频重置后的首态无对比意义）。
            {
                static LAST_POLL_STATE: AtomicU8 = AtomicU8::new(u8::MAX);
                let code = perf_state_code(p_state);
                let prev = LAST_POLL_STATE.swap(code, Ordering::Relaxed);
                if prev != code && prev != u8::MAX {
                    crate::core::diag::event(
                        crate::core::diag::Source::Kernel,
                        "state",
                        format!(
                            "{}→{} pos={:.2}s wall={}",
                            perf_state_name(prev),
                            perf_state_name(code),
                            p.position(),
                            crate::core::diag::wall_now()
                        ),
                    );
                }
            }
            if p_state == erika::core::PlayerState::Error {
                // 给刚失败的源记一次 host 失败分（会话级熔断/排序用）
                if let Some(failed) = p.opened_url().map(String::from) {
                    crate::api::video::note_host_error(&failed);
                }
                // 自愈：open 失败（state=Error）→ 按序换源重开。**未点播放也换**
                // ——进入窗口的预载同样依赖可用源：若 DASH 首选失败而不换源，
                // 预载永远无效（缓存空），用户点播放只能现下现播（黑屏缓冲）。
                if self.heal_exhausted.load(Ordering::Relaxed) {
                    // 候选链已耗尽：**只跳过换源决策**，绝不能在这里 `return`。
                    //
                    // 本方法是 `poll_tick`，后半段（同一 tick 内）还要负责：显示
                    // 位置推进（`LAST_SHOWN_POS`/`shown_pos`）、拖拽松手 seek、
                    // 播放结束检测、5s 进度心跳，以及最关键的 `self.play_state = cur`
                    // ——状态只在那一处落。旧实现写成 `return`，把这一整段连带砍掉：
                    // 自愈耗尽后进度条与时间**永久停在旧值**、拖拽也不再有任何反应，
                    // 直到用户重新点播放（tick 明明还在跑，只是不再落状态）。
                    //
                    // "不重复执行换源"（含不重复 diag / 不重复重置播放状态）由
                    // 上面的 `if heal_exhausted { ... } else { ... }` 结构承担
                    // ——原先靠 `return` 达到的正是这两点。
                } else {
                    // 自愈换源：跳过"当前正在用"的源（就是刚失败的那个）。用
                    // `opened_url()` 精确比对而非死认 index 0——排序后主源未必
                    // 在 index 0，且从 0 取会重试一遍已失败的主源（实测 08h 镜像
                    // 失败后重复 open 08h，备用官方直链永远轮不到 → 播不出来）。
                    //
                    // `opened_url()` 的结果**提前到锁外**取（旧实现在
                    // `retry_sources` 持锁期间每轮循环体都查一次内核）。
                    // 比对值必须剥 `#音频` 后缀：`opened_url()` 对 DASH 返回
                    // "视频url#音频url"，候选链存纯视频 url——不剥则比对恒 false，
                    // "跳过失败源"形同虚设（实测 08h 失败后仍重复 open 08h，
                    // 备用直链永远轮不到 → 播不出来的又一根源）。
                    let current_src: Option<&str> = p
                        .opened_url()
                        .map(|cur| cur.split('#').next().unwrap_or(cur));
                    let mut next: Option<(usize, String, Option<String>)> = None;
                    {
                        let sources = self.retry_sources.lock().unwrap();
                        loop {
                            let idx = self.retry_index.fetch_add(1, Ordering::Relaxed);
                            let Some(cand) = sources.get(idx).cloned() else {
                                break;
                            };
                            if current_src == Some(cand.0.as_str()) {
                                continue; // 跳过刚失败的那个源
                            }
                            next = Some((idx, cand.0, cand.1));
                            break;
                        }
                    }
                    if let Some((idx, v, a)) = next {
                        crate::core::diag::diag(format!(
                            "[self-heal] open 失败（state=Error），换源重试 #{idx}（{}）",
                            if wants_play { "点播" } else { "预载" }
                        ));
                        p.resume_rendering();
                        let r = match &a {
                            Some(audio) => p.open_dash(&v, audio),
                            None => p.open(&v),
                        };
                        if r.is_err() {
                            crate::core::diag::diag(format!("[self-heal] 重试 open 提交失败: {r:?}"));
                        }
                        if wants_play {
                            // 记录换源前位置 → 换源 Ready 后由 poll seek 回续播
                            // （避免"进度归零 + 重新点播放"）。**不能立即 play()**：
                            // 此刻 Erika state 还是 Error，play() 被拒（Error→Playing
                            // 非法转换，不排队 pending_play）；等 Ready 后 poll 补发。
                            // Error 态下 p.position() 已被 Erika 清零，必须用
                            // 最近有效位置（last_good_pos_ms）作为续播回退点，
                            // 否则换源后从 0 重播（"重新播放/进度归零"根因之一）。
                            let cur = self.last_good_pos_ms.load(Ordering::Relaxed) as f64 / 1000.0;
                            if cur > 1.0 {
                                self.heal_resume_pos_ms
                                    .store((cur * 1000.0) as u64, Ordering::Relaxed);
                            } else {
                                self.heal_resume_pos_ms.store(0, Ordering::Relaxed);
                            }
                            self.resume_after_heal.store(true, Ordering::Relaxed);
                            self.play_state = PlayState {
                                is_playing: false,
                                buffering: true, // 换源重试中，反馈"缓冲中"而非黑屏
                                ..Default::default()
                            };
                        } else {
                            // 预载：换源后等 Ready 补发 preload。重新 open 会清
                            // Erika 的 pending_preload（bg_open_ok 置 None），
                            // 不能依赖排队自动执行 → 置标记由下方分支补发。
                            self.preload_pending.store(true, Ordering::Relaxed);
                            self.play_state = PlayState {
                                is_playing: false,
                                buffering: false,
                                ..Default::default()
                            };
                        }
                    } else {
                        self.heal_exhausted.store(true, Ordering::Relaxed);
                        crate::core::diag::diag("[self-heal] 所有候选源均已失败，停止重试（点播放可重开）");
                        self.preload_pending.store(false, Ordering::Relaxed);
                        self.resume_after_heal.store(false, Ordering::Relaxed);
                        self.heal_resume_pos_ms.store(0, Ordering::Relaxed);
                        // 保留其余字段（position/duration/rate 等）——Default
                        // 重建会让进度/时长归零闪烁（此前鬼畜的另一半根源）
                        self.play_state.is_playing = false;
                        self.play_state.buffering = false;
                    }
                }
            } else if self.preload_pending.load(Ordering::Relaxed)
                && !wants_play
                && p_state == erika::core::PlayerState::Ready
                && !p.is_playing()
            {
                // self-heal 换源后 Ready → 补发 preload（下载第一段缓存，
                // 点播放命中缓存秒开；若 preload 中被用户 play 取消则由
                // Erika 处理，源缓存保留、demux 复位到 0 继续秒开）。
                self.preload_pending.store(false, Ordering::Relaxed);
                p.preload(Duration::from_secs(60));
                crate::core::diag::diag("[self-heal] 换源后 Ready → 补发 preload");
            } else if !wants_play
                && p_state == erika::core::PlayerState::Ready
                && !p.is_playing()
                && !self.heal_exhausted.load(Ordering::Relaxed)
            {
                // —— 预载期停滞自愈（2026-09-02）——
                // 用户进入播放页但未点播放：内核 Ready、预载/整片预载桶
                // 在后台下数据。实测出现过「在飞段 4/4 挂死 + 网络
                // 0KB/s 持续 30s+」（CDN 单 IP 并发限流惩罚连接），此时
                // 点播放只能黑屏转圈等 join 超时——而饥饿换源只在
                // playing 时生效，预载期无人监管。此分支：字节停涨
                // ≥12s 且仍有在飞段（连接挂死而非下载完成/未开始）
                // → 与 Error 自愈共用候选链换源，换完由上面的
                // preload_pending 分支补发 preload。
                let ndp = p.network_diag();
                let total_dl = ndp.video.downloaded_bytes + ndp.audio.downloaded_bytes;
                // 单调时钟：此段写 source_opened_at_ms（与策略段共用、
                // 供 since_open_sec 读），必须走 policy_now_ms 保持一致
                let now_ms = policy_now_ms();
                if self.last_preload_dl.replace(total_dl) != total_dl {
                    self.last_preload_growth_ms.set(now_ms);
                }
                // 停滞基准取「上次增长」与「本源 open」较新者：换源后
                // downloaded_bytes 从 0 重计，沿用旧基准会把新源起速期
                // 误判成停滞（与饥饿换源同款处理）。
                let growth_base = self
                    .last_preload_growth_ms
                    .get()
                    .max(self.source_opened_at_ms.load(Ordering::Relaxed));
                let stalled_ms = now_ms.saturating_sub(growth_base);
                let in_flight = ndp.video.prefetch_in_flight + ndp.audio.prefetch_in_flight;
                // `diag_trusted()`：多窗口/直播并存时 Erika 的进程级诊断槽是
                // **别人的数字**，这里的 in_flight / downloaded_bytes 同样来自
                // 那些槽——据此换源会给健康 host 记失败分（同策略段的保守降级）。
                let stalled =
                    crate::playback::diag_trusted() && stalled_ms >= 12_000 && in_flight > 0;
                // 冷却 15s：新源 open + 桶起速需要数秒，连续换只会
                // 换源风暴（与饥饿换源 20s 冷却同义，预载期无播放
                // 压力可稍短）。
                let cooldown_ok = now_ms.saturating_sub(self.last_preload_switch_ms.get()) >= 15_000;
                if stalled && cooldown_ok {
                    if let Some(failed) = p.opened_url().map(String::from) {
                        crate::api::video::note_host_error(&failed);
                    }
                    // 跳过当前源取下一候选（与 Error 自愈共用 retry_index
                    // 游标；比对剥 `#音频` 后缀，见 Error 分支注释）
                    let current = p
                        .opened_url()
                        .map(|s| s.split('#').next().unwrap_or(s).to_string());
                    let mut next: Option<(String, Option<String>)> = None;
                    {
                        let sources = self.retry_sources.lock().unwrap();
                        for _ in 0..sources.len() {
                            let idx = self.retry_index.fetch_add(1, Ordering::Relaxed);
                            let Some(cand) = sources.get(idx).cloned() else {
                                break;
                            };
                            if current.as_deref() == Some(cand.0.as_str()) {
                                continue;
                            }
                            next = Some(cand);
                            break;
                        }
                    }
                    if let Some((v, a)) = next {
                        crate::core::diag::diag(format!(
                            "[preload-heal] 预载停滞 {}s（在飞 v{}+a{}，0 字节增长）→ 换源",
                            stalled_ms / 1000,
                            ndp.video.prefetch_in_flight,
                            ndp.audio.prefetch_in_flight,
                        ));
                        p.resume_rendering();
                        let r = match &a {
                            Some(audio) => p.open_dash(&v, audio),
                            None => p.open(&v),
                        };
                        if r.is_ok() {
                            self.last_preload_switch_ms.set(now_ms);
                            self.source_opened_at_ms.store(now_ms, Ordering::Relaxed);
                            self.last_preload_growth_ms.set(now_ms);
                            // 换源后 Ready → 由 preload_pending 分支补发 preload
                            self.preload_pending.store(true, Ordering::Relaxed);
                        }
                    } else {
                        self.heal_exhausted.store(true, Ordering::Relaxed);
                        crate::core::diag::diag(
                            "[preload-heal] 候选链已尽，停止预载期换源（点播放由 open-effect 兜底重开）",
                        );
                    }
                }
            } else if self.resume_after_heal.load(Ordering::Relaxed)
                && wants_play
                && p_state == erika::core::PlayerState::Ready
            {
                // 换源续播：新源 Ready → seek 回换源前位置 + play。
                // 不加此分支用户只能看到 Ready 停住（"需重新点播放"），
                // 且从 0 重播（进度归零）。**必须先 seek 再 play**：
                // play/seek 都是异步命令，`seek()` 发送时读 `inner.state`
                // 决定 resume_after_seek——若先 play，此刻 state 仍是 Ready
                //（play 尚未被 worker 处理）→ resume_after_seek=false →
                // worker 执行 seek 后引擎转 Paused，续播失效、新源从头播。
                // 先 seek（Ready→Paused，时钟落在目标位）再 play（Paused→
                // Playing，从目标位继续）与画质/分P切换的 resume 顺序一致。
                // seek 只对 >1s 位置生效（首帧附近不 seek，避免无谓重新拉流）。
                //
                // **不能要求 `!p.is_playing()`**：切档/换源的 open 在 Erika
                // Opening 状态时排队 play（core.rs：Opening → pending_play，
                // Ready 后自动播放）——bg_open 完成后 is_playing 已是 true，
                // 原条件直接跳过 seek → 新源从头播（"播一小段跳回开头重播"
                // 的根因：降档重开后没 seek 回位置）。无论 Erika 是否已自动
                // 播放，都要 seek 归位；未播（切档前暂停）则补 play。
                // —— 起播缓冲门槛（第一段要猛，用户定规）——
                // 点播放后内核从空窗起步，直接开播=边播边从零爬坡：
                // 供给爬坡期跟不上消费就冻帧干等（实测最差体验）。
                // 窗口 <1MB 时：先 seek 到续播位（暂停态持续拉流，并行预取
                // ×3 生效），攒够或 8s 兜底到点再 seek+play——等待期 UI 显示
                // "缓冲中"转圈。
                let gate_nd = p.network_diag();
                let gate_window = gate_nd.video.cache_end.saturating_sub(gate_nd.video.cache_start);
                let gate_wall = now_ms();
                let gate_deadline = self.start_gate_deadline_ms.load(Ordering::Relaxed);
                let gate_open = gate_deadline != 0 && gate_wall >= gate_deadline;
                // 起播水位按画质分级（8s 码率）：4K≈6MB / 1080P≈2.9MB
                // / 720P≈1.9MB / 480P≈1MB——第一段缓冲要猛（用户定规）
                let gate_qn = self
                    .detail
                    .lock()
                    .unwrap()
                    .as_ref()
                    .map(|d| d.current_qn)
                    .unwrap_or(80);
                let gate_start_at = (policy::qn_demand_bps(gate_qn) as u64).max(512 * 1024);
                if gate_window < gate_start_at && !gate_open {
                    if gate_deadline == 0 {
                        self.start_gate_deadline_ms
                            .store(gate_wall + 8_000, Ordering::Relaxed);
                        let pos_ms0 = self.heal_resume_pos_ms.load(Ordering::Relaxed);
                        if pos_ms0 > 1000 {
                            p.seek(pos_ms0 as f64 / 1000.0);
                        }
                        // **不调用 p.preload**：UI 路径上的 preload 与
                        // 播放内核锁互斥（实测整窗冻结）。窗口由 demux
                        // worker 暂停态自然预读增长（并行预取仍生效）。
                        crate::core::diag::diag(format!(
                            "[start-gate] 窗口 {:.2}MB <1MB → 等待自然预读，8s 兜底放行",
                            gate_window as f64 / 1024.0 / 1024.0
                        ));
                    }
                    self.play_state.buffering = true;
                } else {
                    self.start_gate_deadline_ms.store(0, Ordering::Relaxed);
                    self.resume_after_heal.store(false, Ordering::Relaxed);
                    let pos_ms = self.heal_resume_pos_ms.load(Ordering::Relaxed);
                    let was_playing = p.is_playing();
                    if pos_ms > 1000 {
                        p.seek(pos_ms as f64 / 1000.0);
                    }
                    if !was_playing {
                        p.play();
                    }
                    crate::core::diag::diag(format!(
                        "[self-heal] 换源 Ready → 续播 @{:.1}s（{}）",
                        pos_ms as f64 / 1000.0,
                        if was_playing { "Erika 已自动播，seek 归位" } else { "补 play" }
                    ));
                    self.play_state = PlayState {
                        is_playing: true,
                        buffering: false,
                        ..Default::default()
                    };
                }
            }
            let pos = p.position();
            let playing = p.is_playing();
            let dur = p.duration().unwrap_or(0.0);
            // 记录最近有效位置：播放中且位置>0.5s 才记（避免 0/起播抖动
            // 污染）。self-heal（Error 态 position()=0）换源续播时取此值。
            if playing && pos > 0.5 {
                self.last_good_pos_ms
                    .store((pos * 1000.0) as u64, Ordering::Relaxed);
            }
            // 新播放 run 起点（上一 tick 非播放 → 本 tick 播放）→ 记录
            // 源打开时刻：它是缓冲爬坡宽限（policy RAMP_GRACE_SEC）与
            // 双流停滞基准（growth_base）的起点。换画质/重开经 Opening
            // 回到播放时同样触发，起速宽限自动重置。
            //
            // 边沿标志是**实例字段**（字段注释里有完整因果）：进程级 static
            // 下两个播放窗口同时播放时，第二个窗口的 `swap` 恒返回 true →
            // 它永不写 `source_opened_at_ms` → `since_open_sec` 恒 0 →
            // 自动策略（换 host / 升降档 / 慢网提示）对它永久失效。
            if playing && !self.prev_playing.replace(true) {
                // 单调时钟：source_opened_at_ms 同时被策略段 since_open_sec
                // 读取，必须与策略段同基准
                self.source_opened_at_ms
                    .store(policy_now_ms(), Ordering::Relaxed);
            }
            // —— 续播纠偏：heal/降档重开期间用户又点了播放 → Erika 的
            // pending_play 在 Ready 后从 0 自动开播，抢在续播 seek 之前
            //（实测"播两三秒跳回从零"鬼打墙）。在播但明显低于续播目标
            // 位 → 立即 seek 纠偏；到达/超过目标位 → 续播完成清标记。
            if self.resume_after_heal.load(Ordering::Relaxed) && playing {
                let resume_target = self.heal_resume_pos_ms.load(Ordering::Relaxed) as f64 / 1000.0;
                if resume_target > 1.0 && pos < resume_target - 5.0 {
                    p.seek(resume_target);
                    crate::core::diag::diag(format!(
                        "[resume] 播放中纠偏 {pos:.1}s → {resume_target:.1}s（pending_play 抢跑）"
                    ));
                } else {
                    self.resume_after_heal.store(false, Ordering::Relaxed);
                    self.heal_resume_pos_ms.store(0, Ordering::Relaxed);
                    self.start_gate_deadline_ms.store(0, Ordering::Relaxed);
                }
            }
            // ===== 空降助手：片段跳过（赞助/推广/过场等）=====
            // 每 tick 检查当前位置是否落在片段内，按类别动作处理：
            // 总是跳过 → 直接 seek 到片段尾；跳过一次 → 本视频只跳一次；
            // 手动跳过 → 置激活片段（控制栏上方显示"跳过片段"按钮）；
            // 禁用 → 忽略。跳过时 Toast 提示 + 按设置上报统计。
            if crate::prefs::sponsorblock::enabled() && pos > 0.5 {
                // 持锁借用而非克隆：本 tick 每 500ms 跑一次，旧实现把整个
                // 片段 Vec（含 uuid/category 等 String）复制一遍只为只读
                // 扫描。注意锁顺序固定 settings → segs → skipped_once，
                // 无反向路径（下面"执行跳过"要 insert 前必须放下前面两把锁）。
                let segs_guard = self.sb_segments.lock().unwrap();
                // `skipped_once` 只读快照**取一次**：旧实现在循环体内逐段加解锁
                // （片段多时每 tick 数十次）。
                let skipped_once = self.sb_skipped_once.lock().unwrap();
                let mut manual_now: Option<(String, f64, f64, String)> = None;
                let mut skip_to: Option<(f64, String, String)> = None; // (目标秒, 类别, uuid)
                // 设置也**只读借用**（`with_settings`）而不是 `snapshot()`：
                // 后者每 tick 把整个 Settings 克隆一遍（`HashMap<String,
                // SegmentAction>` + `user_id` String ≈ 10 次堆分配/tick），
                // 而这里只需只读扫描——闭包内零分配。
                // 闭包内**不得**调用 sponsorblock 的加锁 API（`snapshot` /
                // `save` / `load`）：本闭包正持 settings 锁，同锁重入会死锁。
                let (show_toast, track_stats) = crate::prefs::sponsorblock::with_settings(|s| {
                    for seg in segs_guard.iter() {
                        if seg.action_type != "skip" {
                            continue; // mute/full/poi/chapter 暂不处理
                        }
                        let (start, end) = (seg.segment[0], seg.segment[1]);
                        if end - start < s.min_duration {
                            continue;
                        }
                        let action = crate::prefs::sponsorblock::action_of(s, &seg.category);
                        let in_segment = pos >= start && pos < end;
                        match action {
                            crate::prefs::sponsorblock::SegmentAction::Disabled => {}
                            crate::prefs::sponsorblock::SegmentAction::AlwaysSkip
                            | crate::prefs::sponsorblock::SegmentAction::SkipOnce => {
                                let already = action
                                    == crate::prefs::sponsorblock::SegmentAction::SkipOnce
                                    && skipped_once.contains(&seg.uuid);
                                if in_segment && !already {
                                    skip_to = Some((end, seg.category.clone(), seg.uuid.clone()));
                                    break;
                                }
                            }
                            crate::prefs::sponsorblock::SegmentAction::ManualButton => {
                                if in_segment {
                                    manual_now = Some((
                                        seg.uuid.clone(),
                                        start,
                                        end,
                                        // category_label 返回 &'static str，
                                        // 原实现 .to_string() 又分配一次
                                        crate::prefs::sponsorblock::category_label(&seg.category)
                                            .to_owned(),
                                    ));
                                    break;
                                }
                            }
                        }
                    }
                    (s.show_toast, s.track_stats)
                });
                // 只读快照用完即放（下面的"执行跳过"要 insert 回同一个锁，
                // 同线程二次加锁会死锁）
                drop(skipped_once);
                drop(segs_guard);
                // 手动跳过按钮状态（渲染层 ≤500ms 延迟显示）
                {
                    let mut m = self.sb_manual.lock().unwrap();
                    if *m != manual_now {
                        *m = manual_now;
                    }
                }
                // 执行跳过（每 tick 最多一个）
                if let Some((target, category, uuid)) = skip_to {
                    p.seek(target);
                    // 只在这里为去重集合复制一份 uuid，后续上报/日志直接
                    // 用所有权转移（此前两次调用都各自克隆）
                    self.sb_skipped_once.lock().unwrap().insert(uuid.clone());
                    if show_toast {
                        // Toast 经消息落状态（`SetSbToast`）：本方法持有 player 的
                        // `RefMut`，不能直接改 self 字段之外的借用路径，且消息化
                        // 与 UI 回调的写法统一。
                        let _ = cx.sender().send(PlayerMsg::SetSbToast(Some((
                            format!(
                                "已跳过 {}（{:.0}秒）",
                                crate::prefs::sponsorblock::category_label(&category),
                                target - pos
                            ),
                            Instant::now(),
                        ))));
                    }
                    if track_stats {
                        crate::prefs::sponsorblock::report_viewed(&uuid);
                    }
                    crate::core::diag::diag(format!("[sb] 跳过 {category} 片段 → {target:.1}s"));
                }
            }
            // 观看进度上报（B 站历史记录云同步根因）：播放中每 15s 向
            // x/v2/history/report 上报一次当前位置。不报 → 账号云历史里
            // 没有本客户端看过的视频 → 我的页历史记录永远是空的。
            // 未登录/失败静默（report_watch_progress 内部处理）。
            if playing && pos > 1.0 {
                static LAST_REPORT_AT: AtomicU64 = AtomicU64::new(0);
                let rep_now = now_ms();
                if rep_now.saturating_sub(LAST_REPORT_AT.load(Ordering::Relaxed)) >= 15_000 {
                    LAST_REPORT_AT.store(rep_now, Ordering::Relaxed);
                    let meta = self.detail.lock().unwrap().as_ref().map(|d| (d.aid, d.cid));
                    if let Some((aid, cid)) = meta {
                        crate::api::video::report_watch_progress(aid, cid, pos.max(0.0) as u64);
                    }
                }
            }
            // 卡住诊断：playing 只反映 is_playing（state==Playing）。卡住时
            // pos 冻结但 state 可能仍是 Playing（worker 阻塞）或已变
            // Paused/Seeking——打完整 state 区分两种"卡住"。
            crate::core::diag::diag(format!(
                "[poll] pos={pos:.2} dur={dur:.2} playing={playing} state={:?}",
                p.state()
            ));
            // 首次进入播放态 → 标记"已播放过"（暂停时 overlay 保留最后一帧、
            // 不再回封面）。ever_ref 防重复置位（只触发一次重渲染）。
            if playing && !self.ever_played_ref.load(Ordering::Relaxed) {
                self.ever_played_ref.store(true, Ordering::Relaxed);
                self.ever_played = true;
            }
            // 播放结束：进度到末尾且停止
            // 去重标志是**实例字段**（进程级 static 下第二个窗口的"结束"会被
            // 第一个窗口的置位吞掉，不弹结束横幅）。
            if !playing && dur > 0.0 && pos >= dur - 0.8 && pos > 1.0 {
                if !self.ended_marked.replace(true) {
                    self.ended = true;
                }
            } else if playing {
                self.ended_marked.set(false);
            }
            // 进度条拖拽检测：LAST_VALUE_AT 只在**用户真实拖拽**时刷新（程序
            // 刷新的 ValueChanged 已按时间戳过滤）。用户拖拽中每次值变化
            // 刷新 → age <1200 → 显示值保持拖拽值。松手后无新值变化 → age 增长
            // → 判定"拖拽停止"，若目标偏离播放位置 > 0.8s 才 seek（避免偶发
            // 误判触发 seek 风暴）。
            // 策略全程用单调时钟：所有策略锚点的间隔测量都靠它，
            // 墙钟跳变会被放大成误判（见 policy_now_ms 注释）。
            let now_ms = policy_now_ms();
            // —— 网络变化检测（用户要求）—— 每 30s 读一次 WiFi SSID：
            // 网络名变化 = 网络环境切换 → 打日志 + 重置 ABR 冷却/计数，
            // 让画质按新网络的实测带宽立即重新评估（est_bps 由 Erika
            // 源实时估算，2s 内跟上新网络；重置冷却让升/降档不用等）。
            {
                static LAST_SSID_CHECK_AT: AtomicU64 = AtomicU64::new(0);
                static LAST_SSID: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
                if now_ms.saturating_sub(LAST_SSID_CHECK_AT.load(Ordering::Relaxed)) >= 30_000 {
                    LAST_SSID_CHECK_AT.store(now_ms, Ordering::Relaxed);
                    if let Some(ssid) = current_ssid() {
                        let mut last = LAST_SSID.lock().unwrap();
                        if last.as_deref() != Some(ssid.as_str()) {
                            crate::core::diag::diag(format!(
                                "[net] 网络切换: {:?} -> {ssid}（重置 ABR 冷却，重新评估画质）",
                                *last
                            ));
                            *last = Some(ssid);
                            self.abr_last_downshift_ms.store(0, Ordering::Relaxed);
                        }
                    }
                }
            }
            // 网络诊断节流 2s（每 500ms poll 打会刷屏）。卡住时若
            // speed≈0 且 cache 窗口不再增长 → source 供给饿死（网络卡死/
            // 连接挂起）；若 speed 正常但 pos 冻结 → 解码/渲染/时钟问题。
            static LAST_NET_DIAG_AT: AtomicU64 = AtomicU64::new(0);
            if now_ms.saturating_sub(LAST_NET_DIAG_AT.load(Ordering::Relaxed)) > 2_000 {
                LAST_NET_DIAG_AT.store(now_ms, Ordering::Relaxed);
                let nd = p.network_diag();
                let v = &nd.video;
                let a = &nd.audio;
                crate::core::diag::diag(format!(
                    "[net] V: speed={:.0}KB/s cache={:.1}/{:.1}MB pref={} dl={}B | A: speed={:.0}KB/s cache={:.1}/{:.1}MB pref={} dl={}B",
                    v.download_speed_bps / 1024.0,
                    v.cache_end.saturating_sub(v.cache_start) as f64 / 1_048_576.0,
                    v.content_length.unwrap_or(0) as f64 / 1_048_576.0,
                    v.prefetch_in_flight,
                    v.downloaded_bytes,
                    a.download_speed_bps / 1024.0,
                    a.cache_end.saturating_sub(a.cache_start) as f64 / 1_048_576.0,
                    a.content_length.unwrap_or(0) as f64 / 1_048_576.0,
                    a.prefetch_in_flight,
                    a.downloaded_bytes,
                ));
                // 槽原始快照（诊断"缓存 0%"：区分 槽未 publish / 被 drop 清空）
                let sv = erika::source::source_diag_snapshot_slot(0);
                let sa = erika::source::source_diag_snapshot_slot(1);
                crate::core::diag::diag(format!(
                    "[slot] V: cl={:?} cs={} ce={} pref={} dl={} | A: cl={:?} cs={} ce={} pref={} dl={}",
                    sv.content_length,
                    sv.cache_start,
                    sv.cache_end,
                    sv.prefetch_in_flight,
                    sv.downloaded_bytes,
                    sa.content_length,
                    sa.cache_start,
                    sa.cache_end,
                    sa.prefetch_in_flight,
                    sa.downloaded_bytes,
                ));
            }
            // ===================== 播放源策略中枢（单一决策器） =====================
            // 2026-09-02 无感化改造（design_playback_source_rework.md）：原先
            // ABR / starve / stall 三路交织在本 poll 里——三套阈值互不统辖、
            // 缓冲口径用字节（同一阈值在不同画质下对应 2s~40s 余量）、同 tick
            // 需防双开标志位。现收敛为 `player::policy::decide`（纯函数，可
            // 表驱动单测）：输入观测快照，输出唯一动作，本 tick 最多执行一个。
            //
            // 职责重划：**内核负责"换 host"**（Erika K1~K4 已做到零缓存丢失
            // 的无感切换，宿主用双流对照判据确认有收益后经
            // `request_host_switch` 触发）；**客户端只在真失败时整流重开**
            // （Error 走上方 self-heal；位置冻结 20s 且供给≈0 走 ReopenFrozen）
            // ——重开会丢弃全部缓冲、时钟归零，单次可见停顿 20s 量级，「慢」
            // 只降档：降档减少需求让缓冲回填，比重开便宜两个数量级。
            let nd2 = p.network_diag();
            // 供给 = 视频+音频源内 est_bps（2s EMA，字节/秒）×8 转 bps。
            // **绝不用宿主 0.3s 差分**（download_speed_bps）：差分在预取段
            // 传输期间不动，会把"正在缓慢下载"误判成"无供给"（历史事故：
            // 无故换源 / 连环降档的根因）。差分仅保留给诊断浮窗观感。
            let supply_bps = (nd2.video.est_bps + nd2.audio.est_bps) * 8.0;
            let auto_on = self.auto_qn.get();
            // **只取策略需要的 3 个字段，不要 clone 整模型**：
            // `VideoDetailModel` 含 `related`（20~40 项，每项多个 String）、
            // `pages`、`desc` 等大字段，整模型 clone 每 500ms 会在 UI 线程
            // 产生上百次堆分配、数百 KB 垃圾。
            //
            // 注意：下面 `d.qualities.clone()` **确实还在 clone 档位表**
            // （`Vec<(u64, String)>`，5~8 项、每项一个短 String ≈ 固定几次
            // 小分配/tick）。这与"绝不 clone"的字面承诺不完全一致，是**已知
            // 且暂时接受**的：`qualities` 定义在 `model::VideoDetailModel`
            // （`src/model/mod.rs`，不在本次改动范围内），改成共享
            // `Arc<[(u64, String)]>` 会牵连详情写回路径、序列化与画质菜单；
            // 而它是常数级小表，代价远低于整模型 clone。要优化请先动 model 层。
            //
            // 用**块作用域**把 guard 生命周期限制在此处：既不克隆整模型，又不
            // 会把锁延长到 tick 末尾（同 tick 后续 detail.lock() 会非递归
            // 锁重入自死锁，2026-09-01 AppHang 事故）。块内不调用任何
            // detail.lock()，安全。
            let (current_qn, max_qn, qualities) = {
                let guard = self.detail.lock().unwrap();
                match guard.as_ref() {
                    Some(d) => (d.current_qn, d.max_available_qn, d.qualities.clone()),
                    None => (80, 80, Vec::new()),
                }
            };
            let demand_bps = policy::qn_demand_bps(current_qn) + policy::AUDIO_DEMAND_BPS;
            // —— 双流各自的字节增长基准（拆自原合并口径）——
            // 停滞基准取「上次增长时刻」与「本源 open 时刻」的较新者：换
            // host / 重开后字节从 0 重新累计，沿用旧基准会把起速期误判成
            // 停滞（换源风暴的根因之一）。双流分开看是**双流对照判据**的
            // 基础：视频停而音频在涨 = 单 host 问题（换 host 有收益）；
            // 双流皆停 = 整体断网（换了也没用）。
            // 双流字节基线与动作锚点全部是**实例字段**（字段注释里有完整因果：
            // 进程级 static 会让两个窗口的 poll 在同一 UI 线程上互相覆盖基线，
            // `downloaded_bytes > pv` 退化成跨窗口比较 → 真死流检不出来 /
            // 算出巨值误换 host；冷却锚点共用则一个窗口换源会重置另一个窗口
            // 的冷却）。
            if playing {
                let pv = self.last_video_dl.replace(nd2.video.downloaded_bytes);
                let pa = self.last_audio_dl.replace(nd2.audio.downloaded_bytes);
                if pv == u64::MAX || nd2.video.downloaded_bytes > pv {
                    self.last_video_growth_ms.set(now_ms);
                }
                if pa == u64::MAX || nd2.audio.downloaded_bytes > pa {
                    self.last_audio_growth_ms.set(now_ms);
                }
            }
            let opened_ms = self.source_opened_at_ms.load(Ordering::Relaxed);
            let video_growth_base = self.last_video_growth_ms.get().max(opened_ms);
            let audio_growth_base = self.last_audio_growth_ms.get().max(opened_ms);
            let mut snap = policy::Snapshot {
                playing,
                seek_locked: false,
                // 多窗口 / 直播并存时，Erika 的**进程级** 2 槽诊断里是别的流的
                // 数字：策略必须停止采信（否则无收益换 host、错误升降档、误报
                // 「网络较慢」）。单窗口时恒为 true，行为不变。
                diag_trusted: crate::playback::diag_trusted(),
                auto_quality: auto_on,
                notice_active: self.net_notice_active.load(Ordering::Relaxed),
                // 源未打开过（opened_ms==0）→ 视为仍在起速宽限内
                since_open_sec: if opened_ms == 0 {
                    0.0
                } else {
                    now_ms.saturating_sub(opened_ms) as f64 / 1000.0
                },
                // **只认视频槽的候选数**：SwitchHost 动作最终只请求
                // `request_host_switch(0)`（视频槽）。若用 max(视频,音频)，
                // 当视频仅 1 个候选、音频有 3 个时会误判"有得换"——
                // 内核对单候选源直接 return，于是每 10s 空转一次并给
                // 唯一的（可能健康的）host 记失败分，污染下次开播排序。
                candidate_count: nd2.video.candidate_count,
                supply_bps,
                demand_bps,
                current_qn,
                max_qn,
                qualities,
                video: policy::StreamSide {
                    // **必须用 demux 窗**（不含整片预载桶）：桶从 0 顺序预载的
                    // 进度混进 cache_end 会把 seek 后的窗口严重高估，ABR 误判
                    // "余粮充足"不降档、starve 判不出来
                    window_bytes: nd2.video.demux_cache_end.saturating_sub(nd2.video.cache_start),
                    est_bps: nd2.video.est_bps,
                    stalled_sec: now_ms.saturating_sub(video_growth_base) as f64 / 1000.0,
                    in_flight: nd2.video.prefetch_in_flight,
                },
                audio: policy::StreamSide {
                    window_bytes: nd2.audio.demux_cache_end.saturating_sub(nd2.audio.cache_start),
                    est_bps: nd2.audio.est_bps,
                    stalled_sec: now_ms.saturating_sub(audio_growth_base) as f64 / 1000.0,
                    in_flight: nd2.audio.prefetch_in_flight,
                },
                frozen_ticks: 0,
                starving_ticks: 0,
                healthy_ticks: 0,
                recovered_ticks: 0,
                since_switch_ms: {
                    let t = self.last_source_switch_ms.get();
                    if t == 0 { u64::MAX } else { now_ms.saturating_sub(t) }
                },
                since_downshift_ms: {
                    let t = self.abr_last_downshift_ms.load(Ordering::Relaxed);
                    if t == 0 { u64::MAX } else { now_ms.saturating_sub(t) }
                },
                since_upshift_ms: {
                    let t = self.last_upshift_ms.get();
                    if t == 0 { u64::MAX } else { now_ms.saturating_sub(t) }
                },
                since_reopen_ms: {
                    let t = self.stall_last_reopen_ms.load(Ordering::Relaxed);
                    if t == 0 { u64::MAX } else { now_ms.saturating_sub(t) }
                },
            };
            // —— tick 计数器维护（冻结 / 饥饿 / 充裕）——
            // seek 锁定期不判：seek 后追赶阶段 pos 本来就冻结、供给爬坡失真。
            let seek_lock =
                now_ms.saturating_sub(LAST_SEEK_AT.load(Ordering::Relaxed)) < SEEK_LOCK_MS;
            snap.seek_locked = seek_lock;
            if playing && !seek_lock {
                // 位置冻结检测：相邻两个 tick 之间位置几乎不动。
                // 基准**每 tick 都更新**——原写法只在位移足够大时才
                // 重置基准，实际语义变成「自上次重置以来累计前进
                // ≤150ms 就一直累加」，0.3x 以下的慢速播放会被一路
                // 计到触发重开，与注释「连续 tick 位置几乎不动」不符。
                let pos_ms = (pos * 1000.0) as u64;
                let last_ms = self.stall_last_pos_ms.load(Ordering::Relaxed);
                let moved = last_ms != u64::MAX && pos_ms.abs_diff(last_ms) > STALL_MOVE_MS;
                if !moved {
                    self.stall_ticks.fetch_add(1, Ordering::Relaxed);
                } else {
                    self.stall_ticks.store(0, Ordering::Relaxed);
                }
                self.stall_last_pos_ms.store(pos_ms, Ordering::Relaxed);
                // 饥饿 / 充裕 tick 累计（判定标准见 policy 模块注释）
                if policy::is_starving(&snap) {
                    self.starve_ticks.fetch_add(1, Ordering::Relaxed);
                } else {
                    self.starve_ticks.store(0, Ordering::Relaxed);
                }
                if policy::is_healthy(&snap) {
                    self.healthy_ticks.fetch_add(1, Ordering::Relaxed);
                } else {
                    self.healthy_ticks.store(0, Ordering::Relaxed);
                }
                // 恢复计数（专供清除提示）：判据是「供给够用」而非
                // 「有 1.3× 富余」，见 policy::is_recovered
                if policy::is_recovered(&snap) {
                    self.recovered_ticks.fetch_add(1, Ordering::Relaxed);
                } else {
                    self.recovered_ticks.store(0, Ordering::Relaxed);
                }
            } else {
                self.stall_ticks.store(0, Ordering::Relaxed);
                self.starve_ticks.store(0, Ordering::Relaxed);
                self.healthy_ticks.store(0, Ordering::Relaxed);
                self.recovered_ticks.store(0, Ordering::Relaxed);
            }
            snap.frozen_ticks = self.stall_ticks.load(Ordering::Relaxed);
            snap.starving_ticks = self.starve_ticks.load(Ordering::Relaxed);
            snap.healthy_ticks = self.healthy_ticks.load(Ordering::Relaxed);
            snap.recovered_ticks = self.recovered_ticks.load(Ordering::Relaxed);
            let action = policy::decide(&snap);
            // 日志节流：每个 tick 都 format! + channel 发送会在 UI 线程
            // 产生持续分配（diag 内部还要再 format! 一次并 join 临时目录
            // 路径）。Hold 占绝大多数 tick 且无信息量，降为 5s 一次心跳；
            // 任何真实动作立即打印，决策链完整可追溯。
            {
                static HOLD_BEATS: AtomicU32 = AtomicU32::new(0);
                let is_hold = matches!(action, policy::Action::Hold);
                let emit = if is_hold {
                    HOLD_BEATS.fetch_add(1, Ordering::Relaxed) % 10 == 0
                } else {
                    HOLD_BEATS.store(0, Ordering::Relaxed);
                    true
                };
                if emit {
                    crate::core::diag::diag(format!(
                        "[policy] ratio={:.2} buf={:.1}s vstall={:.0}s astal={:.0}s frozen={} -> {:?}",
                        if snap.demand_bps > 0.0 {
                            snap.supply_bps / snap.demand_bps
                        } else {
                            0.0
                        },
                        // 缓冲秒口径与判据一致：视频 demux 窗 / **视频档**需求
                        // （不能除含音频的总需求，见 policy::buffer_sec 注释）
                        policy::buffer_sec(&snap.video, policy::qn_demand_bps(snap.current_qn)),
                        snap.video.stalled_sec,
                        snap.audio.stalled_sec,
                        snap.frozen_ticks,
                        action
                    ));
                }
            }
            match action {
                policy::Action::Hold => {}
                policy::Action::SwitchHost { note_host_error } => {
                    self.last_source_switch_ms.set(now_ms);
                    // 视频槽（slot 0）请求内核换 host：只换 URI、缓存零丢失，
                    // 对用户无感知——不置 buffering、不动 PlayState。音频槽
                    // 正常（双流对照成立）才走到这里，音频不动。
                    let switched = erika::source::request_host_switch(0);
                    // 记分放在请求之后、且仅在内核确实受理时：否则槽位缺失等
                    // 异常情况下会白白给一个健康 host 记失败分。
                    if note_host_error && switched {
                        let cur = p
                            .opened_url()
                            .map(|s| s.split('#').next().unwrap_or(s).to_string());
                        if let Some(url) = cur {
                            crate::api::video::note_host_error(&url);
                        }
                    }
                    crate::core::diag::diag(format!(
                        "[policy] 换 host：视频停滞 {:.0}s / 音频停滞 {:.0}s → 请求内核切换（生效={switched}）@{pos:.1}s",
                        snap.video.stalled_sec, snap.audio.stalled_sec
                    ));
                }
                policy::Action::Downshift { to_qn } => {
                    self.abr_last_downshift_ms.store(now_ms, Ordering::Relaxed);
                    self.starve_ticks.store(0, Ordering::Relaxed);
                    // 降档同样是全量重开（set_qn）：新源起速期供给低、
                    // 窗口小，必须重置爬坡宽限起点与双流停滞基准，否则
                    // 起速期会被当成「停滞/饥饿」反复误判。与下方
                    // ReopenFrozen 分支处理保持一致。
                    self.source_opened_at_ms.store(now_ms, Ordering::Relaxed);
                    self.last_video_growth_ms.set(now_ms);
                    self.last_audio_growth_ms.set(now_ms);
                    let nq_label = snap
                        .qualities
                        .iter()
                        .find(|(q, _)| *q == to_qn)
                        .map(|(_, l)| l.clone())
                        .unwrap_or_else(|| format!("qn={to_qn}"));
                    self.switch_notice =
                        Some(format!("网速不足，自动降到「{nq_label}」以保证流畅播放…"));
                    crate::core::diag::diag(format!(
                        "[policy] 降档 {current_qn} -> {to_qn}（供给 {:.0}Kbps < 需求 {:.0}Kbps，缓冲 {:.1}s）",
                        supply_bps / 1000.0,
                        demand_bps / 1000.0,
                        // 缓冲秒与判据同口径：视频窗 / 视频档需求
                        policy::buffer_sec(&snap.video, policy::qn_demand_bps(current_qn))
                    ));
                    qn_action = to_qn;
                }
                policy::Action::Upshift { to_qn } => {
                    // 只记升档锚点：不再重置降档锚点（否则升档选错要
                    // 等满 60s 降档冷却才能降回来）
                    self.last_upshift_ms.set(now_ms);
                    self.healthy_ticks.store(0, Ordering::Relaxed);
                    // 升档同样全量重开，重置爬坡宽限与停滞基准（同降档）
                    self.source_opened_at_ms.store(now_ms, Ordering::Relaxed);
                    self.last_video_growth_ms.set(now_ms);
                    self.last_audio_growth_ms.set(now_ms);
                    self.switch_notice = Some("正在切换画质…".to_string());
                    crate::core::diag::diag(format!(
                        "[policy] 升档 {current_qn} -> {to_qn}（供给 {:.0}Kbps 持续充裕 30s，缓冲 {:.1}s）",
                        supply_bps / 1000.0,
                        // 缓冲秒与判据同口径：视频窗 / 视频档需求
                        policy::buffer_sec(&snap.video, policy::qn_demand_bps(current_qn))
                    ));
                    qn_action = to_qn;
                }
                policy::Action::ReopenFrozen => {
                    // 整流重开当前源（最昂贵的动作）：网络瞬断/连接挂起时
                    // Erika 要等 60s body 超时才报 Error，主动重开让恢复的
                    // 网络立即续播。先 pause_rendering（open 期竞态防护，
                    // 与 open-effect 同款时序），100ms 后恢复渲染。
                    self.stall_last_reopen_ms.store(now_ms, Ordering::Relaxed);
                    self.stall_ticks.store(0, Ordering::Relaxed);
                    // 刷新源打开时刻与双流增长基准：重开后新源从 0 重新
                    // 累计下载，沿用旧基准会把起速期误判成停滞 → 又被判
                    // 饥饿 → 转圈循环
                    self.source_opened_at_ms.store(now_ms, Ordering::Relaxed);
                    self.last_video_growth_ms.set(now_ms);
                    self.last_audio_growth_ms.set(now_ms);
                    crate::core::diag::diag(format!("[policy] 位置冻结 20s 且供给≈0 → 重开当前源 @{pos:.1}s"));
                    // 同上：只取重开所需的两个 URL，不 clone 整模型
                    let dash_urls = {
                        let guard = self.detail.lock().unwrap();
                        guard.as_ref().and_then(|d| match (&d.dash_video_url, &d.dash_audio_url) {
                            (Some(v), Some(a)) => Some((v.clone(), a.clone())),
                            _ => None,
                        })
                    };
                    // URL 缺失时 `dash_urls` 为 None：此处根本没调过
                    // pause_rendering，直接跳过即可（无需 resume 兜底）
                    if let Some((v, a)) = dash_urls {
                        p.pause_rendering();
                        match p.open_dash(&v, &a) {
                            Ok(()) => {
                                // 续播标记：新源 Ready 后 poll 补 play + seek
                                self.resume_after_heal.store(true, Ordering::Relaxed);
                                self.heal_resume_pos_ms
                                    .store((pos.max(0.0) * 1000.0) as u64, Ordering::Relaxed);
                                // 100ms 后恢复渲染（原一次性 timer；新库走
                                // set_timeout 自唤醒，`opened_once` 由收尾消息置位）。
                                // 这里**不能**调 `self.arm_one_shot(..)`：本方法正持有
                                // `self.player` 的 `RefMut`（`guard`），再借 `&mut self`
                                // 会被借用检查拒绝 → 直接用 `cx.set_timeout` 注册，
                                // 并把 timer 收进同一个 `one_shot_timers` 注册表
                                //（容量 16、淘汰最旧，与 arm_one_shot 同款）。
                                if let Ok(timer) = cx
                                    .set_timeout(Duration::from_millis(100), PlayerMsg::ResumeRender)
                                {
                                    self.one_shot_timers.push((
                                        ONE_SHOT_TID.fetch_add(1, Ordering::Relaxed),
                                        timer,
                                    ));
                                    while self.one_shot_timers.len() > 16 {
                                        // 被淘汰的 timer Drop 即取消（`#[must_use]` → 显式丢弃）
                                        let _ = self.one_shot_timers.remove(0);
                                    }
                                }
                            }
                            Err(e) => {
                                crate::core::diag::diag(format!("[policy] 重开提交失败: {e}"));
                                p.resume_rendering();
                            }
                        }
                    }
                }
                policy::Action::NotifySlow { clear } => {
                    if clear {
                        // 清除条件已改为 recovered_ticks，清零它而非
                        // healthy_ticks（后者归升档逻辑自行维护）
                        self.recovered_ticks.store(0, Ordering::Relaxed);
                        if self.net_notice_active.swap(false, Ordering::Relaxed) {
                            self.switch_notice = None;
                            crate::core::diag::diag("[policy] 供给恢复 → 清除网络提示");
                        }
                    } else if !self.net_notice_active.swap(true, Ordering::Relaxed) {
                        // 不暂停（用户定规）：缓冲不足也保持播放态，内核
                        // 缓冲耗尽后自然定格末帧等数据，到位自动续播
                        self.switch_notice = Some(
                            "网络较慢，正在缓冲，稍后自动继续播放…可降低画质或更换 CDN 镜像"
                                .to_string(),
                        );
                        crate::core::diag::diag("[policy] 显示网络较慢提示");
                    }
                }
            }
            // —— 进度心跳（每 5s 落盘，PiliPlus 同款节奏）——
            // 切视频/关窗时已有进度保存，但崩溃/强杀/断电会丢掉整个
            // 会话的进度；心跳把丢失窗口压到 ≤5s。只在播放中写（暂停
            // 时位置不变，重复写无意义）。
            {
                static LAST_PROGRESS_SAVE_MS: AtomicU64 = AtomicU64::new(0);
                let wall_ms = wall_now_ms();
                if playing
                    && wall_ms.saturating_sub(LAST_PROGRESS_SAVE_MS.load(Ordering::Relaxed)) >= 5_000
                {
                    LAST_PROGRESS_SAVE_MS.store(wall_ms, Ordering::Relaxed);
                    let bvid = self.detail.lock().unwrap().as_ref().map(|d| d.bvid.clone());
                    if pos > 10.0
                        && let Some(bvid) = bvid
                    {
                        save_progress(&bvid, pos);
                        // 服务端上报由 poll 的 15s 路径负责（见
                        // report_watch_progress 既有调用点），不在此重复
                    }
                }
            }
            // LAST_VALUE_AT 由 Slider 回调以墙钟写入（见下方注释），此处
            // 读取必须同用墙钟，不能用策略单调时钟（否则差值错乱、拖拽
            // 检测失效）。策略锚点（*_GROWTH_MS / LAST_SEEK_AT / 各冷却）
            // 都在本方法内以单调时钟读写，互不影响。
            let value_age = wall_now_ms().saturating_sub(LAST_VALUE_AT.load(Ordering::Relaxed));
            let dragging = value_age < 1200;
            let shown_pos = if dragging {
                LAST_SHOWN_POS.load(Ordering::Relaxed) as f64 / 1000.0
            } else {
                // seek 后位置锁定：seek 命令异步执行（demux 等预取段）、
                // 播放器从目标前关键帧追赶，期间 position 仍是旧值。
                // 直接覆盖会把进度条拉回旧位置（"拖拽跳回去"）。seek 后
                // 一段时间内、播放器未追上目标时，显示 seek 目标；
                // 追上目标或超时后恢复跟随真实位置。
                let pos_ms = (pos * 1000.0) as u64;
                let seek_age = now_ms.saturating_sub(LAST_SEEK_AT.load(Ordering::Relaxed));
                let seek_target = LAST_SEEK_TARGET.load(Ordering::Relaxed);
                if seek_age < SEEK_LOCK_MS && pos_ms < seek_target {
                    seek_target as f64 / 1000.0
                } else {
                    LAST_SHOWN_POS.store(pos_ms, Ordering::Relaxed);
                    pos
                }
            };
            // 拖拽停止（值变化停顿 600ms）→ 一次性 seek 到最终拖拽位置。
            // on_pointer_released 会被 WinUI Slider 标记为已处理而不触发，
            // 不能依赖指针事件——用值变化停顿来判定松手。
            if value_age > 600 && DRAG_ACTIVE.swap(false, Ordering::Relaxed) {
                let target_ms = LAST_SHOWN_POS.load(Ordering::Relaxed);
                let pos_ms = (pos * 1000.0) as u64;
                if target_ms.abs_diff(pos_ms) > 800 {
                    let target = target_ms as f64 / 1000.0;
                    // 记录 seek 目标供 shown_pos 进度条锁定（seek 期间
                    // position 仍是旧值，覆盖会导致进度条跳回）
                    LAST_SEEK_AT.store(now_ms, Ordering::Relaxed);
                    LAST_SEEK_TARGET.store(target_ms, Ordering::Relaxed);
                    p.seek(target);
                }
            }
            let key = (playing as u64) << 63 | (shown_pos as u64);
            // 键相同 = 播放态与显示位置都没变（暂停中）→ 本 tick 无需重写
            // `play_state`。注意这是**窗口实例**字段：两个播放窗口各自去重，
            // 不会互相把对方的 tick 判成"无变化"（进程级 static 的问题见字段注释）。
            if key == self.poll_last_key.get() {
                return;
            }
            self.poll_last_key.set(key);
            let cur = PlayState {
                is_playing: playing,
                position: shown_pos,
                duration: dur,
                volume: p.volume(),
                // 倍速从 ref 读（默认 PlayState::default() 会把
                // rate 重置回 1.0，按钮跳回"1.00x"）
                rate: self.rate_ref.get(),
                // 弹幕开关尊重用户 toggle（从 ref 读，而非硬编码 true）
                danmaku_on: self.danmaku_enabled.get(),
                // 缓冲中：open/拉流未就绪（时长未知且未播放）。
                // 读最新 opened 值（Cell）——若用快照会永远停在
                // 创建时的 false，导致"缓冲中"从不显示
                buffering: !playing && dur <= 0.0 && self.opened_once.get(),
            };
            // 程序更新 Slider：记录时间戳与目标值。reconciler 在下一 UI 帧
            // 异步应用 Slider.Value，on_value_changed 那时才触发——布尔标志会
            // 提前复位，必须用时间戳让回调识别程序刷新（循环播放根因）。
            // 同时存目标值：全屏渲染卡顿导致应用延迟 >250ms 时时间戳判定
            // 失效，on_value_changed 用值匹配兜底识别程序刷新。
            LAST_PROG_UPDATE_AT.store(now_ms, Ordering::Relaxed);
            LAST_PROG_VALUE.store((shown_pos * 1000.0) as u64, Ordering::Relaxed);
            self.play_state = cur;
        }
        drop(guard);
        // 画质动作（policy 降/升档）：换源拉流要拿 `&mut self` 与 cx，
        // 必须等 player 借用释放后再执行。
        if qn_action != 0 {
            self.switch_qn_request(qn_action, cx);
        }
    }
}
// ===================== 渲染快照 + 渲染主体 =====================

/// 一次渲染所需的只读数据快照。
///
/// 旧实现的 `player_window(cx, bvid) -> Element` 是一个巨大的自由函数，直接从
/// 各 `HookRef` 借用渲染数据（`comments.borrow().lock()` 等）并当场构建元素树。
/// 新版把渲染拆成 `render_body` + 若干 `fn xxx(&self, cx, data) -> View` 方法，
/// 共享的渲染期快照集中在这里：`render_body` 组装一次，各分区函数按引用读取
/// （避免每个子函数各自加锁/克隆，也避免渲染期持锁跨函数）。
struct PlayerUiData {
    /// 当前视频详情（渲染期快照；`None` = 详情尚未就绪，渲染黑底占位版式）。
    /// 用 `Arc` 承载：详情每个渲染期只**深拷贝一次**（`Arc::new`），
    /// `render_body` 里再用到它就是 O(1) 的 Arc clone——旧实现同一个模型
    /// 深拷贝两遍（`PlayerUiData.detail` + 局部 `detail_data`），而模型含
    /// `related`（20~40 项多 String）/`pages`/`collection`/`qualities`，
    /// 播放中每 500ms 一次重渲染 = 每秒上千次 String 分配。
    detail: Option<Arc<VideoDetailModel>>,
    /// 详情请求状态（旧 `detail_mutation`）：仅就绪/失败两态用于渲染判定
    detail_state: ReqState<()>,
    /// 网络诊断快照（每 500ms 轮询写入）
    net: NetworkDiag,
    /// 内核性能统计快照
    stats: erika::presenter::PresenterStats,
    /// 进度条"已缓冲到的位置"（秒；PiliPlus `stream.buffer` 等价）
    buffered_secs: f64,
    /// 主评论列表（`Arc` 快照：写侧整体替换内层 Arc，渲染侧只 clone 一次
    /// Arc——旧实现每次渲染深拷贝整个 Vec，上限 `COMMENTS_CAP`=300 条 ×
    /// 每项 4 个 String）
    comments: Arc<Vec<CommentItem>>,
    /// 主评论总数
    comment_total: u64,
    /// 主评论是否正在拉取
    comment_loading: bool,
    /// 评论排序：0=热度（默认，like）｜1=时间（官方时序）——排序 chip 高亮用
    comment_sort: u32,
    /// 评论错误（后台线程写入的 Arc 槽；渲染期读快照）
    comment_error: Option<String>,
    /// 楼中楼下钻：当前根评论（`None` = 未下钻）
    thread_open: Option<CommentItem>,
    /// 楼中楼回复列表（`Arc` 快照，同 `comments`）
    thread_replies: Arc<Vec<CommentItem>>,
    /// 楼中楼回复总数
    thread_total: u64,
    /// 楼中楼是否已到底
    thread_is_end: bool,
    /// 楼中楼是否正在拉取
    thread_loading: bool,
    /// 收藏夹是否正在拉取
    fav_loading: bool,
    /// 空降助手手动跳过片段（uuid, start, end, label）
    sb_manual: Option<(String, f64, f64, String)>,
}

impl PlayerWindow {
    /// 播放窗口主渲染（旧 `player_window(cx, bvid) -> Element` 的渲染段）。
    ///
    /// 结构：
    /// 1. **detail 未就绪**：立即进播放页（PiliPlus 式）——版式与正常布局完全
    ///    一致（左列播放器 STAR + 简介区占位 + 右列 400），只有加载失败才提示。
    /// 2. **正常布局**：左右两列 grid（左 = 播放器星号行 + 信息区固定行，
    ///    右 = 相关视频/评论 tab），叠加层 = 标题栏 / FPS 面板 / 流诊断大浮窗 /
    ///    空降助手 Toast / 手动跳过按钮。
    fn render_body(&self, cx: &mut ViewContext<Self>) -> View {
        // 详情快照：**只深拷贝一次**（`Arc::new(模型.clone())`），之后
        // `PlayerUiData.detail` 与下面的 `detail_data` 共享同一份数据。
        // 旧实现 `self.detail.lock().unwrap().clone()` 拿一份，`detail` 字段又
        // `.clone()` 一份，最后 `detail_snapshot.expect(..)` 再拆出第三份所有权
        // ——同一个大模型每帧深拷贝两次（见 `PlayerUiData::detail` 注释）。
        let detail_snapshot: Option<Arc<VideoDetailModel>> = {
            let guard = self.detail.lock().unwrap();
            guard.as_ref().map(|d| Arc::new(d.clone()))
        };
        // ===================== 渲染 =====================
        // detail 未就绪：**立即进播放页**（PiliPlus 式——点击卡片直接看到播放器，
        // 加载全程在后台，不做"正在加载视频"转圈页）。**版式与正常布局完全一致**
        // （左列播放器 STAR + 简介区 + 右列 400），播放器区黑底占位——不会出现
        // 占位播放器占满整个窗口、详情区被挤没的版式跳变。只有加载失败才提示。
        let data = PlayerUiData {
            detail: detail_snapshot.clone(),
            detail_state: self.detail_state.clone(),
            net: self.diag_net.clone(),
            stats: self.diag_stats.clone(),
            buffered_secs: {
                // 已缓冲位置（秒）＝ 缓存字节末尾/总字节 × 总时长（PiliPlus
                // `stream.buffer` 等价）。控制条据此画进度条上的缓存条。
                let v = &self.diag_net.video;
                let dur = self.play_state.duration;
                match v.content_length {
                    Some(t) if t > 0 && dur > 0.0 => (v.cache_end as f64 / t as f64) * dur,
                    _ => 0.0,
                }
            },
            comments: self.comments.lock().unwrap().clone(),
            comment_total: *self.comment_total.lock().unwrap(),
            comment_loading: self.comment_state.is_loading(),
            comment_sort: self.comment_sort,
            comment_error: self.comment_error.lock().unwrap().clone(),
            thread_open: self.thread_root.clone(),
            thread_replies: self.thread_replies.lock().unwrap().clone(),
            thread_total: *self.thread_total.lock().unwrap(),
            thread_is_end: self.thread_is_end.load(Ordering::Relaxed),
            thread_loading: self.thread_state.is_loading(),
            fav_loading: self.fav_state.is_loading(),
            sb_manual: self.sb_manual.lock().unwrap().clone(),
        };
        let fullscreen = self.fullscreen;
        if data.detail.is_none() {
            // 失败反馈：detail_state 变 Error 即加载失败（bvid 无效/view 接口
            // 报错/12s 超时）。此前仅依赖 detail_error bool，但全工程没有置 true
            // 的路径 → 失败后永远停留黑屏占位，用户看到的是"点开就卡住"而非报错
            // （APP 推荐 bvid 生成算法坏掉时必现）。Error 文案多为友好中文
            // （网络/风控/超时），直接展示；异常路径兜底通用提示。
            let detail_fail_reason = data.detail_state.error().map(|e| e.to_string());
            let body: View = if self.detail_error || detail_fail_reason.is_some() {
                StackPanel::new()
                    .spacing(8.0)
                    .horizontal_alignment(HorizontalAlignment::Center)
                    .vertical_alignment(VerticalAlignment::Center)
                    .children((
                        crate::ui::kit::text_block("加载失败")
                            .font_size(18.0)
                            .font_weight(FontWeight::BOLD)
                            .foreground(TEXT_PRIMARY),
                        crate::ui::kit::text_block(
                            detail_fail_reason.as_deref().unwrap_or("请检查网络后重试"),
                        )
                        .foreground(TEXT_SECONDARY)
                        .text_wrapping(TextWrapping::Wrap),
                    ))
                    .into()
            } else {
                // 纯黑播放器区占位（无转圈无文字——PiliPlus 直进播放页）
                View::empty()
            };
            // 主布局：左列（播放器 STAR + 简介区占位）+ 右列 400 占位，与正常
            // 布局相同的 rows/cols/padding（播放器区高度 = 正常播放页的高度）。
            let body_grid = Grid::new()
                .columns([GridLength::Star(1.0), GridLength::Pixel(400.0)])
                .column_spacing(16.0)
                .children((
                    Grid::new()
                        .rows([GridLength::Star(1.0), GridLength::Pixel(INFO_AREA_H)])
                        .row_spacing(12.0)
                        .children((
                            Border::new()
                                .background(Color {
                                    a: 255,
                                    r: 0x0B,
                                    g: 0x0B,
                                    b: 0x0F,
                                })
                                .horizontal_alignment(HorizontalAlignment::Stretch)
                                .vertical_alignment(VerticalAlignment::Stretch)
                                .content(body),
                            // 简介区占位（INFO_AREA_H 高度，透明）
                            Border::new().content(View::empty()),
                        )),
                    // 右列占位（400，透明）
                    Border::new().content(View::empty()),
                ));
            // Grid 无 padding → 套 Border 提供内边距
            let body_element: View = Border::new()
                .padding(Thickness::new(16.0, TITLEBAR_H + 16.0, 16.0, 16.0))
                .content(body_grid);
            // 叠加 WinUI 标题栏（不占布局行，同正常布局）
            return Grid::new()
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .vertical_alignment(VerticalAlignment::Stretch)
                .children((
                    body_element,
                    TitleBar::new()
                        .title("Bili-rs 播放")
                        .vertical_alignment(VerticalAlignment::Top)
                        .horizontal_alignment(HorizontalAlignment::Stretch)
                        .height(TITLEBAR_H),
                ))
                .into();
        }

        // detail 已就绪：旧实现持锁借用整个渲染过程，新版把持锁范围压到"取快照"
        // 这一步（见上方 `detail_snapshot`），渲染期零锁——后台线程写回不再被渲染
        // 阻塞，也不会出现"渲染期 detail.lock() 重入自死锁"。
        // 这里只是把同一份 Arc 快照取出来（O(1)），供下方标题栏等少数几处直读；
        // `data.detail` 与它共享同一份模型（下面 `detail_data.字段` 经 Deref 直读，
        // `&detail_data` 也能直接传给要 `&VideoDetailModel` 的函数）。
        let detail_data: Arc<VideoDetailModel> = detail_snapshot.expect("checked");

        // 流诊断小浮窗（叠在视频区左上角）：实时流状态摘要，点击展开大浮窗。
        //
        // 「缓冲百分比」用 cache_end / content_length（总缓冲进度，单调递增，反映桶覆盖），
        // 而非旧版的 cache_end - cache_start（demux 滑动窗口，恒定 ~4.3MB，对用户无意义）。
        let net = data.net.clone();
        let total_mb = net
            .video
            .content_length
            .map(|b| b as f64 / 1_048_576.0)
            .unwrap_or(0.0);
        // 总缓冲进度：cache_end 已合并桶 covered_until（publish_diag 取 max），代表文件从头到缓冲前沿
        let cache_pct = match net.video.content_length {
            Some(t) if t > 0 => (net.video.cache_end as f64 / t as f64) * 100.0,
            _ => 0.0,
        };
        // demux 滑动窗口大小（技术细节，辅助判断预取是否健康）
        let cache_window_mb =
            (net.video.cache_end.saturating_sub(net.video.cache_start)) as f64 / 1_048_576.0;
        let speed_mb = net.video.download_speed_bps / 1_048_576.0;
        let audio_mb = if net.audio.active {
            Some((net.audio.cache_end.saturating_sub(net.audio.cache_start)) as f64 / 1_048_576.0)
        } else {
            None
        };
        let has_media = total_mb > 0.0;
        let status = if self.play_state.buffering {
            "● 缓冲"
        } else if self.play_state.is_playing {
            "● 播放"
        } else {
            "○ 暂停"
        };
        // 多源无缝换 host：浮窗实时显示"当前在用第几个源"，换源时随之跳动，
        // 直观确认"一家死自动切下一家"生效。
        let mhost = if net.video.candidate_count > 1 {
            format!(
                " · 源{}/{}",
                net.video.active_idx + 1,
                net.video.candidate_count
            )
        } else {
            String::new()
        };
        let diag_summary = if has_media {
            match audio_mb {
                Some(am) => format!(
                    "{status} · 缓存 {cache_pct:.1}% · 窗{cache_window_mb:.1}MB{mhost} · 音频 {am:.1}MB · {speed_mb:.1}MB/s · {n}段",
                    n = net.video.prefetch_in_flight
                ),
                None => format!(
                    "{status} · 缓存 {cache_pct:.1}% · 窗{cache_window_mb:.1}MB{mhost} · {speed_mb:.1}MB/s · {n}段",
                    n = net.video.prefetch_in_flight
                ),
            }
        } else {
            format!("{status} · 未播放")
        };
        // 流诊断小浮窗（点击展开大浮窗）：作为叠加层叠在视频区**左上角**。
        // 摘要文本由 `render_body` 算好传进来（它已经算过 net/cache 等指标，
        // 不重复计算）；点击走 `PlayerMsg::SetDiagOpen`。旧实现是
        // `diag_float: Button` 参数传入后叠放，新版参数改成摘要字符串。

        // 布局：左列（播放器/简介）+ 右列（相关视频/评论 tab 切换）。
        // 左列是 grid：播放器 Star 行（占满剩余高度）+ 简介 Auto 行（固定在下）。
        //   不能用 vstack——StackPanel 主轴不拉伸子元素，播放后 surface 的 desired
        //   高度塌缩为 0（SwapChainPanel 无内容），视频区会消失、控制栏上移。
        // 右列 400 宽固定，tab 内容（相关视频/评论）填满右列剩余高度。
        // 全屏：保持元素树结构不变（SwapChainPanel 不能重建——面板句柄挂载幂等，
        // 新面板无画面会黑屏），只把简介/侧栏的行列尺寸缩到 0，视频占满。
        // 外层 body 是单行 grid（无 rows）；顶部预留标题栏高度走 padding-top
        //（标题栏是叠加层、不参与布局，见 TITLEBAR_H 注释）。
        let (outer_cols, inner_rows) = if fullscreen {
            (
                [GridLength::Star(1.0), GridLength::Pixel(0.0)],
                [GridLength::Star(1.0), GridLength::Pixel(0.0)],
            )
        } else {
            (
                // 右列 400：评论区加宽（用户反馈 360 窄 → 440 又略宽，取 400）——
                // 正文行宽 ~330px，字号已上调（soft_wrap_column 列宽换算见其文档）
                [GridLength::Star(1.0), GridLength::Pixel(400.0)],
                // 信息区固定高度（INFO_AREA_H）：收藏/分享浮窗作为溢出层显示在
                // 上方视频区，不撑大此行 → 打开浮窗时播放器 STAR 行稳定。
                [GridLength::Star(1.0), GridLength::Pixel(INFO_AREA_H)],
            )
        };
        // info_section 返回 (操作栏, 浮窗层)。浮窗层放左列 grid 顶层（grid_row_span 2），
        // 覆盖视频+操作栏：遮罩点击关闭、浮窗锚定按钮上方（可用空间是整个左列）。
        // 两者都是 `View`（`View` 上没有 `grid_row` / `grid_column`）→ 用
        // `positioned` 套一层单格 Grid 承载定位。
        let (action_bar, popup_layer) = self.info_section(cx, &data);
        let action_bar = positioned(action_bar, 1, None, None, None);
        let popup_layer = positioned(popup_layer, 0, None, Some(0), Some(2));
        // 窗口 WinUI 标题栏：**不在 body 里**（参与布局会破坏 STAR 行高度），
        // 作为独立叠加层放在 root 顶部（见下方 root grid + TITLEBAR_H 注释）。
        // host 检测到 TitleBar widget 自动 SetExtendsContentIntoTitleBar + SetTitleBar，
        // 替换 Windows 原生标题栏；左上角显示视频标题，超长用感叹号省略。
        let body = Grid::new()
            .columns(outer_cols)
            .column_spacing(16.0)
            .children((
                Grid::new()
                    .rows(inner_rows)
                    .row_spacing(12.0)
                    .children((
                        positioned(
                            self.player_area(cx, &data, diag_summary.clone()),
                            0,
                            None,
                            None,
                            None,
                        ),
                        action_bar,
                        popup_layer,
                    )),
                positioned(self.side_panel(cx, &data), 0, None, Some(1), None),
            ));
        // 全屏去边距；非全屏顶部多留 TITLEBAR_H 给叠加标题栏（内容不被它盖住）。
        // Grid 无 padding → 套 Border。
        let body_element: View = Border::new()
            .padding(Thickness::new(
                if fullscreen { 0.0 } else { 16.0 },
                if fullscreen { 0.0 } else { TITLEBAR_H + 16.0 },
                if fullscreen { 0.0 } else { 16.0 },
                if fullscreen { 0.0 } else { 16.0 },
            ))
            .content(body);

        // FPS 面板（右上角叠加，与诊断小浮窗一起挂在窗口右上角）
        // 避开叠加标题栏（extends content 后内容到窗口顶，原 margin 8 会与
        // 最小化/最大化按钮重叠）；全屏无标题栏恢复 8
        let corner: View = Border::new()
            .background(Color {
                a: 140,
                r: 0x10,
                g: 0x10,
                b: 0x14,
            })
            .corner_radius(4.0)
            .padding(Thickness::uniform(6.0))
            .margin(Thickness::new(
                8.0,
                if fullscreen { 8.0 } else { TITLEBAR_H + 8.0 },
                8.0,
                8.0,
            ))
            .horizontal_alignment(HorizontalAlignment::Right)
            .vertical_alignment(VerticalAlignment::Top)
            .content(
                crate::ui::kit::text_block(&self.fps_text)
                    .font_size(11.0)
                    .foreground(Color {
                        a: 230,
                        r: 0xFF,
                        g: 0xFF,
                        b: 0xFF,
                    }),
            )
            .into();

        // 流诊断大浮窗（点击小浮窗展开）：覆盖播放区中央，显示完整流状态。
        // 外层固定 border（内容 Empty ↔ 面板），避免 overlay 结构切换触发 mirror bug。
        let diag_overlay = Border::new()
            .background(Color {
                a: 0,
                r: 0x10,
                g: 0x12,
                b: 0x16,
            })
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .content(if self.diag_open {
                self.diagnostic_panel(cx, &data)
            } else {
                View::empty()
            });
        // 空降助手 Toast（顶部中央，3 秒自动消失）+ 手动跳过按钮（右下角）
        let sb_toast_el: View = match &self.sb_toast {
            Some((text, at)) if at.elapsed() < std::time::Duration::from_secs(3) => Border::new()
                .background(Color {
                    a: 200,
                    r: 0x10,
                    g: 0x12,
                    b: 0x16,
                })
                .border_brush(BILI_PINK())
                .border_thickness(Thickness::uniform(1.0))
                .corner_radius(6.0)
                .padding(Thickness::new(14.0, 8.0, 14.0, 8.0))
                .horizontal_alignment(HorizontalAlignment::Center)
                .vertical_alignment(VerticalAlignment::Top)
                .margin(Thickness::new(
                    8.0,
                    if fullscreen { 12.0 } else { TITLEBAR_H + 12.0 },
                    8.0,
                    8.0,
                ))
                .content(
                    crate::ui::kit::text_block(text)
                        .font_size(13.0)
                        .foreground(Color {
                            a: 255,
                            r: 0xFF,
                            g: 0xFF,
                            b: 0xFF,
                        }),
                )
                .into(),
            _ => View::empty(),
        };
        // 手动跳过按钮：当前位置处于"手动跳过"类别片段内时显示。
        // 渲染快照已由 PlayerUiData 取出（不 clone 整个 Option）。
        let sb_manual_el: View = match &data.sb_manual {
            Some((uuid, _start, end, label)) => {
                // end 是借用字段，先拷贝成值：回调闭包要求 'static
                let end = *end;
                // 手动跳过：直接把目标时刻交给 seek（旧实现是渲染期闭包内
                // `p.seek(end)`；新版渲染期不持有 Player 借用，改为排队
                // `PlayerMsg::SbSkipManual`，由 `update` 在 UI 线程调 `p.seek`）。
                let _ = uuid;
                Border::new()
                    .background(Color {
                        a: 210,
                        r: 0x10,
                        g: 0x12,
                        b: 0x16,
                    })
                    .border_brush(BILI_PINK())
                    .border_thickness(Thickness::uniform(1.0))
                    .corner_radius(8.0)
                    .padding(Thickness::new(12.0, 8.0, 12.0, 8.0))
                    .horizontal_alignment(HorizontalAlignment::Right)
                    .vertical_alignment(VerticalAlignment::Bottom)
                    .margin(Thickness::uniform(12.0))
                    .content(
                        StackPanel::new()
                            .orientation(Orientation::Horizontal)
                            .spacing(10.0)
                            .children((
                                crate::ui::kit::text_block(format!("正在播放 {label}"))
                                    .font_size(12.0)
                                    .foreground(Color {
                                        a: 230,
                                        r: 0xFF,
                                        g: 0xFF,
                                        b: 0xFF,
                                    }),
                                Button::new()
                                    .on_click(cx.callback(move |_| {
                                        PlayerMsg::SbSkipManual((end * 1000.0) as u32)
                                    }))
                                    .content("跳过 ›"),
                            )),
                    )
                    .into()
            }
            None => View::empty(),
        };

        // ===== 键盘快捷键（挂播放窗口根元素，窗口聚焦即全局生效）=====
        // 状态经 500ms 播放轮询自动同步到 UI，回调只排队消息（回调里改状态
        // 只会改到闭包捕获的快照，必须走 update）。
        // ⚠️ 能力缺口：新版 `AcceleratorKey` 只暴露 Add/Decimal/Divide/Down/
        // Enter/Left/Multiply/N/NumberPad0-9/P/R/Right/Space/Subtract/Up
        // （见 public-api.txt），**没有 F / M / Escape**。因此原来的
        // F（全屏切换）、ESC（退出全屏）、M（静音）三个快捷键在本版无法注册，
        // 对应功能仍可用控制条上的按钮完成（全屏/静音按钮），仅快捷键缺失。
        // 音量快捷键的步进目标**不在渲染期算**：`cx.callback` 的映射闭包要求
        // `'static`（捕获不了 `&self`），而加速键只在重渲染时重建——把
        // `volume ± 0.1` 算好 move 进闭包，同一渲染帧内连按两下发出的都是同一个
        // 目标值（第二下等于没按）。改为排 `AdjustVolume(增量)`，由 `update`
        // 读内核当前音量后叠加。
        let accelerators = KeyAccelerators::new([
            // 空格：播放/暂停（未 open 过则走完整 open 流程）
            KeyAccelerator::new(
                AcceleratorKey::Space,
                AcceleratorModifiers::None,
                cx.message(PlayerMsg::TogglePlay),
            ),
            // ← / →：±5s（旧实现直接操作 Player，新版排队 PlayerMsg::SeekBy）
            KeyAccelerator::new(
                AcceleratorKey::Left,
                AcceleratorModifiers::None,
                cx.callback(|_: ()| PlayerMsg::SeekBy(-5.0)),
            ),
            KeyAccelerator::new(
                AcceleratorKey::Right,
                AcceleratorModifiers::None,
                cx.callback(|_: ()| PlayerMsg::SeekBy(5.0)),
            ),
            // ↑ / ↓：音量（增量语义，见上方注释）
            KeyAccelerator::new(
                AcceleratorKey::Up,
                AcceleratorModifiers::None,
                cx.callback(|_: ()| PlayerMsg::AdjustVolume(0.1)),
            ),
            KeyAccelerator::new(
                AcceleratorKey::Down,
                AcceleratorModifiers::None,
                cx.callback(|_: ()| PlayerMsg::AdjustVolume(-0.1)),
            ),
        ]);

        Grid::new()
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Stretch)
            .key_accelerators(accelerators)
            .children((
                body_element,
                // WinUI 标题栏叠加层：Top 对齐 + 固定高度，**不占布局行**（TitleBar 参与
                // grid 行布局会让 STAR 行退化为内容高度，见 TITLEBAR_H 注释）。全屏隐藏。
                TitleBar::new()
                    .title(title_bar_text(&detail_data.title))
                    .vertical_alignment(VerticalAlignment::Top)
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .height(if fullscreen { 0.0 } else { TITLEBAR_H }),
                corner,
                sb_toast_el,
                sb_manual_el,
                diag_overlay,
            ))
            .into()
    }
}
// ===================== 诊断面板 =====================

/// 诊断面板一行（标签左、值右，值超出宽度换行）。
fn diag_row(label: &str, value: String) -> View {
    StackPanel::new()
        .orientation(Orientation::Horizontal)
        .spacing(8.0)
        .children((
            crate::ui::kit::text_block(label)
                .font_size(12.0)
                .foreground(TEXT_SECONDARY),
            crate::ui::kit::text_block(value)
                .font_size(12.0)
                .foreground(TEXT_PRIMARY)
                .text_wrapping(TextWrapping::Wrap),
        ))
        .into()
}

impl PlayerWindow {
    /// 流诊断大浮窗（点击视频区左上角小浮窗展开）：完整流状态 + 内核统计。
    fn diagnostic_panel(&self, cx: &mut ViewContext<Self>, data: &PlayerUiData) -> View {
        let detail = match &data.detail {
            Some(d) => d,
            None => return View::empty(),
        };
        let play = &self.play_state;
        let net = &data.net;
        let stats = &data.stats;
        let pos = play.position;
        let dur = play.duration;
        let pos_pct = if dur > 0.0 {
            (pos / dur * 100.0).min(100.0)
        } else {
            0.0
        };
        let v = &net.video;
        let a = &net.audio;
        let total_mb_v = v.content_length.unwrap_or(0) as f64 / 1_048_576.0;
        let total_mb_a = a.content_length.unwrap_or(0) as f64 / 1_048_576.0;
        let cache_v_mb = (v.cache_end.saturating_sub(v.cache_start)) as f64 / 1_048_576.0;
        let cache_a_mb = (a.cache_end.saturating_sub(a.cache_start)) as f64 / 1_048_576.0;
        // 缓冲前沿 = 缓存窗口终点在文件中的绝对位置（MB）——进度条与"前沿 %"
        // 都指它，避免"已缓冲 X MB（缓存到 Y%）"里窗口大小与文件位置两个概念
        // 挤一行互相打架（用户反馈"数字对不上号"）。
        let frontier_v_mb = v.cache_end as f64 / 1_048_576.0;
        let frontier_a_mb = a.cache_end as f64 / 1_048_576.0;
        let cache_v_pct = v
            .content_length
            .map(|t| {
                if t > 0 {
                    (v.cache_end as f64 / t as f64 * 100.0).min(100.0)
                } else {
                    0.0
                }
            })
            .unwrap_or(0.0);
        let cache_a_pct = a
            .content_length
            .map(|t| {
                if t > 0 {
                    (a.cache_end as f64 / t as f64 * 100.0).min(100.0)
                } else {
                    0.0
                }
            })
            .unwrap_or(0.0);
        let speed_v_mb = v.download_speed_bps / 1_048_576.0;
        let speed_a_mb = a.download_speed_bps / 1_048_576.0;
        let downloaded_v_mb = v.downloaded_bytes as f64 / 1_048_576.0;
        let downloaded_a_mb = a.downloaded_bytes as f64 / 1_048_576.0;
        let qn_text = detail
            .qualities
            .iter()
            .find(|(q, _)| *q == detail.current_qn)
            .map(|(_, s)| s.clone())
            .unwrap_or_else(|| "未知".to_string());
        let status_text = if play.buffering {
            "缓冲中"
        } else if play.is_playing {
            "播放中"
        } else {
            "已暂停"
        };
        // 流类型：DASH 双流（video+audio m4s）优先；全无时显示具体失败原因
        // （网络/风控/权限/登录），诊断面板可直接定位
        let stream_type = if detail.dash_video_url.is_some() && detail.dash_audio_url.is_some() {
            "DASH 双流".to_string()
        } else {
            detail
                .play_error
                .as_deref()
                .map(|e| format!("无播放地址：{e}"))
                .unwrap_or_else(|| "无播放地址".to_string())
        };
        let video_host = detail
            .dash_video_url
            .as_deref()
            .and_then(|u| url::Url::parse(u).ok())
            .and_then(|u| u.host_str().map(str::to_string))
            .unwrap_or_else(|| "-".to_string());
        let audio_host = detail
            .dash_audio_url
            .as_deref()
            .and_then(|u| url::Url::parse(u).ok())
            .and_then(|u| u.host_str().map(str::to_string))
            .unwrap_or_else(|| "-".to_string());
        // 源策略（设置页 CDN 选择）：default=官方直链 / backup=备用优先 /
        // 具体镜像名=host 替换。展示当前生效模式，与视频/音频源 host 对照可
        // 直接看出"选的镜像是否真的在用"。
        let source_policy = match crate::api::cdn::current_name().as_str() {
            "default" => "官方直链（B站自动分配）".to_string(),
            "backup" => "备用 URL 优先".to_string(),
            other => format!("镜像 {other}"),
        };
        let white = Color {
            a: 255,
            r: 0xFF,
            g: 0xFF,
            b: 0xFF,
        };

        // 诊断面板行。音频行仅在存在独立音频源时显示（DASH 双流）：
        // 慢网下音频源可能"已就绪（head 拿到元信息）但尚未缓冲到数据"——
        // 此时显示"缓冲 0%"（如实反映），而非误导性的"无音频"或恒 0。
        let mut diag_body: Vec<View> = vec![
            diag_row(
                "进度",
                format!(
                    "{} / {}（{:.0}%）",
                    fmt_duration(pos as u64),
                    fmt_duration(dur as u64),
                    pos_pct
                ),
            ),
            diag_row("状态", status_text.to_string()),
            diag_row("画质", qn_text),
            diag_row("流类型", stream_type),
            diag_row("源策略", source_policy),
            diag_row(
                "当前源（视频）",
                if v.candidate_count > 1 {
                    format!(
                        "{}（{}/{} 候选 · 自动换源）",
                        if v.active_host.is_empty() {
                            "-".to_string()
                        } else {
                            v.active_host.clone()
                        },
                        v.active_idx + 1,
                        v.candidate_count
                    )
                } else {
                    format!(
                        "{}（单源）",
                        if v.active_host.is_empty() {
                            "-".to_string()
                        } else {
                            v.active_host.clone()
                        }
                    )
                },
            ),
            diag_row("视频源", video_host),
            diag_row("音频源", audio_host),
            diag_row("倍速", format!("×{:.2}", play.rate)),
            diag_row(
                "文件大小",
                format!("视频 {total_mb_v:.1} + 音频 {total_mb_a:.1} MB"),
            ),
            // 缓冲前沿 = 已下载到的文件位置；条形图即它在整个文件中的百分比
            diag_row(
                "缓冲前沿（视频）",
                format!("{frontier_v_mb:.1} / {total_mb_v:.0} MB（{cache_v_pct:.1}%）"),
            ),
            ProgressBar::new()
                .value(cache_v_pct)
                .minimum(0.0)
                .maximum(100.0)
                .height(4.0)
                .into(),
            diag_row("缓冲窗宽（视频）", format!("{cache_v_mb:.2} MB")),
        ];
        if detail.dash_audio_url.is_some() {
            diag_body.push(diag_row(
                "缓冲前沿（音频）",
                format!("{frontier_a_mb:.1} / {total_mb_a:.0} MB（{cache_a_pct:.1}%）"),
            ));
            diag_body.push(
                ProgressBar::new()
                    .value(cache_a_pct)
                    .minimum(0.0)
                    .maximum(100.0)
                    .height(4.0)
                    .into(),
            );
            diag_body.push(diag_row("缓冲窗宽（音频）", format!("{cache_a_mb:.2} MB")));
        }
        diag_body.extend([
            diag_row("下载速度（视频）", format!("{speed_v_mb:.2} MB/s")),
            diag_row("下载速度（音频）", format!("{speed_a_mb:.2} MB/s")),
            diag_row("预取 in-flight（视频）", format!("{} 段", v.prefetch_in_flight)),
            diag_row("预取 in-flight（音频）", format!("{} 段", a.prefetch_in_flight)),
            diag_row("累计下载（视频）", format!("{downloaded_v_mb:.1} MB")),
            diag_row("累计下载（音频）", format!("{downloaded_a_mb:.1} MB")),
            diag_row("解码帧", stats.decoded_video_frames.to_string()),
            diag_row("渲染帧", stats.rendered_video_frames.to_string()),
            diag_row("背压丢弃", stats.video_frame_backpressure_drops.to_string()),
            diag_row("渲染失败", stats.render_failures.to_string()),
            diag_row("音频欠载", stats.audio_failures.to_string()),
        ]);
        let body: View = StackPanel::new().spacing(8.0).keyed_children(
            diag_body
                .into_iter()
                .enumerate()
                .map(|(i, v)| (format!("diag{i}"), v)),
        );

        let header = Grid::new()
            .columns([GridLength::Star(1.0), GridLength::Auto])
            .children((
                crate::ui::kit::text_block("流诊断")
                    .font_size(15.0)
                    .font_weight(FontWeight::BOLD)
                    .foreground(white)
                    .grid_column(0)
                    .horizontal_alignment(HorizontalAlignment::Left),
                Button::new()
                    .style(ButtonStyle::Subtle)
                    .on_click(cx.message(PlayerMsg::SetDiagOpen(false)))
                    .grid_column(1)
                    .horizontal_alignment(HorizontalAlignment::Right)
                    .content("✕ 关闭"),
            ));

        Border::new()
            .background(Color {
                a: 240,
                r: 0x1A,
                g: 0x1C,
                b: 0x21,
            })
            .border_brush(Color {
                a: 255,
                r: 0x2A,
                g: 0x2D,
                b: 0x34,
            })
            .border_thickness(Thickness::uniform(1.0))
            .corner_radius(10.0)
            .padding(Thickness::uniform(16.0))
            .width(400.0)
            .content(
                StackPanel::new()
                    .spacing(10.0)
                    .children((header, body)),
            )
            .into()
    }
}
// ===================== 播放器区 / 控制条（_old_player_window_ref.rs 迁移）=====================
//
// 迁移范围（旧 → 新）：
//   fn player_area(4587-5203)            → fn player_area(&self, cx, data) -> View
//   fn control_bar(5396-5813)            → fn control_bar(&self, cx, data) -> View
//   fn quality_combo(5815-5869)          → fn quality_combo(...)
//   fn subtitle_combo(5873-5897)         → fn subtitle_combo(...)
//   fn style_slider_row(5899-5925)       → fn style_slider_row(...)
//   fn subtitle_style_panel(5927-6130)   → fn subtitle_style_panel(...)
//   fn color_picker_view(6132-6190)      → fn color_picker_view(...)
//   fn danmaku_style_panel(6192-6316)    → fn danmaku_style_panel(...)
//   fn danmaku_input_panel(7844-7895)    → fn danmaku_input_panel(...)
//
// 旧签名里的 `rendering: HookRef<Option<Rendering>>` 参数**直接忽略**：新版渲染
// 循环已由 `PlayerWindow::view()` 里的 `observe_surface` 承担（`SwapChainPanelEvent::Rendering`
// 在观察回调内联 tick Erika），不再由本函数持有渲染句柄。
//
// 旧 `swap_chain_panel().on_mounted(...)` / `.on_resize(...)` / `.on_unmounted(...)`
// 整套挂载/resize/卸载逻辑**已在 `PlayerWindow` 里实现**（见 `on_surface` /
// `on_surface_resize` / `ensure_player` / `view()` 里的 `observe_surface` /
// `use_effect_guard` / `use_effect("player-surface-detach")`），所以这里只构造
// `SwapChainPanel::new().element_ref(&self.surface)`，**不写**任何挂载/resize/
// unmounted 逻辑，也**不写** `use_effect`。

/// 进度条宽度首帧兜底值（DIP）。
///
/// `Slider::on_size_changed` 回调把滑块的**真实布局宽度（DIP）**写进
/// `PlayerWindow::slider_width`，自绘 tooltip 的 thumb 跟随定位与缓存条长度都
/// 按实际宽度换算（见 `control_bar` 里的 `slider_w`）。该回调在首帧布局完成前
/// 尚未到达，此常量只在那一帧兜底（进度条 cell 是 STAR 列，实际宽度通常 > 520）。
const SLIDER_W_EST: f64 = 520.0;

impl PlayerWindow {
    /// 播放器区：SwapChainPanel + 封面/缓冲/结束叠加层 + 控制条 + 样式面板 +
    /// 发弹幕输入层（旧 `fn player_area(...) -> Grid`）。
    ///
    /// 固定结构（surface / overlay / control_bar / diag_float / style_panel /
    /// danmaku_input 六层始终存在）——overlay 元素类型在 Empty/Image/border 间
    /// 切换会触发 reactor 的 mirror 跟踪 bug（render fault：positional reconcile
    /// out of mirror bounds，破坏组件树 → cleanup 失效 → 关闭窗口仍在播）。
    fn player_area(
        &self,
        cx: &mut ViewContext<Self>,
        data: &PlayerUiData,
        diag_summary: String,
    ) -> View {
        // 渲染期快照：旧实现从 HookRef/参数取，这里从组件字段与 `data` 取。
        let detail = match data.detail.as_ref() {
            Some(d) => d,
            // 详情未就绪（render_body 已为这一态提供黑底占位版式，不会走到这里）
            None => return View::empty(),
        };
        let play_state = &self.play_state;
        // 全屏状态由 `control_bar` 自己从 `self.fullscreen` 读（旧签名把它当参数传
        // 进来，新版每个方法都能直读组件字段）
        let is_ended = self.ended;
        let ever_played = self.ever_played;
        let controls_visible = self.controls_visible;
        let switch_notice = self.switch_notice.clone();
        let subtitle_style = self.subtitle_style.clone();
        let danmaku_style = self.danmaku_style.clone();
        let is_playing = play_state.is_playing;
        // 封面 hover（视频未播放时鼠标悬停 → 显示居中播放按钮，同首页卡片效果；
        // 点击封面/按钮 = 播放/继续播放。暂停只能用控制条播放按钮——播放中不显示）。
        let cover_hover = self.cover_hover;

        // SwapChainPanel 类型化引用：只挂 `ElementRef`，**不做**挂载/resize/卸载
        //（那些由 `view()` 的 `observe_surface` + `use_effect_guard` +
        // `use_effect("player-surface-detach")` 与 `on_surface` / `on_surface_resize`
        // / `ensure_player` 承担）。
        // 不固定 960x540：播放器区是 Star 列自适应，固定尺寸在窗口缩放/最大化时
        // 会被窗口切割（部分画面溢出不可见）。改为填充播放器区域，`on_surface`
        // 收到实际尺寸 → `Player::resize` 同步缩放画面。
        let surface: View = SwapChainPanel::new()
            .element_ref(&self.surface)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Stretch)
            .into();

        let show_play_error = !is_playing && !ever_played && detail.play_error.is_some();
        let overlay_content: View = if is_ended {
            // 播放结束推荐横幅：由 `ended_overlay` 实现（不在本文件范围）。点击
            // 推荐卡片 → `PlayerMsg::SetBvid`；「复位结束态」由 `switch_bvid` 内
            // 的 `ended = false` 承担（旧 `set_ended.call(false)` 的等价物）。
            self.ended_overlay(cx, data)
        } else if show_play_error {
            // 无播放地址：展示具体原因（网络/风控/权限/登录），比黑屏封面可操作
            StackPanel::new()
                .spacing(8.0)
                .horizontal_alignment(HorizontalAlignment::Center)
                .vertical_alignment(VerticalAlignment::Center)
                .children((
                    crate::ui::kit::text_block("无法播放")
                        .font_size(15.0)
                        .foreground(Color {
                            a: 255,
                            r: 0xFF,
                            g: 0xFF,
                            b: 0xFF,
                        }),
                    crate::ui::kit::text_block(
                        detail.play_error.as_deref().unwrap_or("未获取到播放地址"),
                    )
                    .font_size(12.5)
                    .foreground(Color {
                        a: 255,
                        r: 0xCC,
                        g: 0xCC,
                        b: 0xCC,
                    }),
                ))
        } else if play_state.buffering {
            // 缓冲中：中央小转圈（PiliPlus 式克制反馈，不盖满屏文字）。缓冲
            // 进度由进度条缓存条实时体现；视频最后一帧保留（遮罩很淡，见下方）。
            // 切画质/换流时叠加"正在切换画质…"过渡提示（用户要求：黑屏要有
            // 明确反馈，否则只看到黑屏）。open 完成后提示清除。
            let mut rows: Vec<(String, View)> = vec![(
                "spinner".to_string(),
                ProgressRing::new()
                    .is_active(true)
                    .is_indeterminate(true)
                    .width(26.0)
                    .height(26.0)
                    .into(),
            )];
            if let Some(notice) = switch_notice.as_deref() {
                rows.push((
                    "notice".to_string(),
                    crate::ui::kit::text_block(notice)
                        .font_size(13.0)
                        .foreground(Color {
                            a: 255,
                            r: 0xE8,
                            g: 0xE8,
                            b: 0xEC,
                        })
                        .into(),
                ));
            }
            StackPanel::new()
                .spacing(10.0)
                .horizontal_alignment(HorizontalAlignment::Center)
                .vertical_alignment(VerticalAlignment::Center)
                // 旧 `vstack(rows)`：动态 Vec → `keyed_children`（key 用固定字面量，
                // 每帧稳定：spinner / notice）；布局属性须在 `.keyed_children()`
                // 之前施加（它返回 `View`，`View` 上没有 `LayoutControl`）。
                .keyed_children(rows.into_iter().map(|(k, v)| (k, v)))
        } else if !is_playing {
            // 未播放：从未播放 → 封面；已播放过暂停 → 空（透出最后一帧）。
            // 两种都叠居中 hover 播放按钮（粉色圆环+白三角，同首页卡片）：
            // 点击封面/按钮 = 播放/继续播放。播放中不显示——暂停只能用控制条按钮。
            //
            // `Image::new().source(u)` 返回 `Result<Image>`（uri 非法即 Err →
            // 回退空视图），`.decode_width(720)` 限制解码宽度。
            let base: View = if ever_played {
                View::empty()
            } else {
                Image::new()
                    .source(detail.cover.clone())
                    .map(|img| {
                        // 只解码 720px 宽：整窗封面显示尺寸远小于源图，全尺寸解码
                        // 是几十 MB 的位图（旧实现 `.decode_width(720)` 同款优化）。
                        img.decode_width(720)
                            .stretch(Stretch::UniformToFill)
                            .horizontal_alignment(HorizontalAlignment::Stretch)
                            .vertical_alignment(VerticalAlignment::Stretch)
                            .into()
                    })
                    .unwrap_or_else(|_| View::empty())
            };
            let cover_white = Color {
                a: 255,
                r: 0xFF,
                g: 0xFF,
                b: 0xFF,
            };
            // hover 播放按钮：真实 `Button`——`background` / `foreground` /
            // `padding` / `resource_overrides` 都在新版 `Button` 上，粉色圆环
            // 视觉由 WinUI 轻量样式资源覆盖表达（`ControlCornerRadius` 圆角 +
            // `ButtonBorderBrush` 粉色描边 + `ButtonBorderThemeThickness` 线宽，
            // 与 samples/lightweight_resources.rs 同款）。外层 `Border` 只负责
            // hover 淡入淡出（`opacity_transition` 是 Border 的能力）。
            let play_button: View = Border::new()
                .opacity(if cover_hover { 1.0 } else { 0.0 })
                .opacity_transition(Duration::from_millis(150))
                .horizontal_alignment(HorizontalAlignment::Center)
                .vertical_alignment(VerticalAlignment::Center)
                .content(
                    Button::new()
                        .background(Color {
                            a: 110,
                            r: 0xFB,
                            g: 0x72,
                            b: 0x99,
                        })
                        .foreground(cover_white)
                        .padding(Thickness::uniform(0.0))
                        .width(48.0)
                        .height(48.0)
                        .resource_overrides(
                            ResourceOverrides::new()
                                .set("ControlCornerRadius", CornerRadius::uniform(24.0))
                                .set("ButtonBorderBrush", BILI_PINK())
                                .set("ButtonBorderThemeThickness", Thickness::uniform(2.0)),
                        )
                        .on_click(cx.message(PlayerMsg::RequestPlay))
                        .content(
                            crate::ui::kit::text_block("▶")
                                .font_size(16.0)
                                .horizontal_alignment(HorizontalAlignment::Center)
                                .vertical_alignment(VerticalAlignment::Center),
                        ),
                );
            // 封面 hover 显隐 + 点击封面播放：点击走 `on_tapped`（Tapped 路由
            // 事件：按下与抬起都在本元素内才算点击，比 on_pointer_released 更贴合
            // "点一下"的语义）；hover 进入/离开用 `on_pointer_entered/exited`
            // 排队 `PlayerMsg::SetCoverHover`。指针事件挂在 `Border` 上（
            // `on_pointer_entered/exited` 只有 Border 等控件有，Grid 没有），
            // 外层 Border 同时承载这两类事件。
            Border::new()
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .vertical_alignment(VerticalAlignment::Stretch)
                .on_pointer_entered(cx.callback(|_info: PointerEventInfo| {
                    PlayerMsg::SetCoverHover(true)
                }))
                .on_pointer_exited(cx.callback(|_info: PointerEventInfo| {
                    PlayerMsg::SetCoverHover(false)
                }))
                .on_tapped(cx.message(PlayerMsg::RequestPlay))
                .content(
                    Grid::new()
                        .rows([GridLength::Star(1.0)])
                        .columns([GridLength::Star(1.0)])
                        .horizontal_alignment(HorizontalAlignment::Stretch)
                        .vertical_alignment(VerticalAlignment::Stretch)
                        .children((base, play_button)),
                )
        } else {
            View::empty()
        };
        let overlay: View = Border::new()
            .background(Color {
                // 缓冲时用很淡的遮罩（40 vs 结束/错误 160）：保留视频最后一帧可见，
                // 中央小转圈提示缓冲，进度条缓存条反映缓冲进度（PiliPlus 式）。
                a: if is_ended || show_play_error {
                    160
                } else if play_state.buffering {
                    40
                } else {
                    0
                },
                r: 0x10,
                g: 0x10,
                b: 0x14,
            })
            .corner_radius(8.0)
            .padding(if is_ended || play_state.buffering || show_play_error {
                20.0
            } else {
                0.0
            })
            // 鼠标交互：overlay 盖在 surface 上（透明背景 Border 也参与 hit test），
            // surface 收不到指针事件——这里才是视频区指针事件的接收者。
            // PiliPlus 桌面端逻辑：移动 → 显示 + 刷新交互时间戳（3s 静止自动隐藏）；
            // 离开视频区 → 延迟确认后隐藏（跨界到控制条不闪）。
            // 新版：`ensure_controls_hide_timer` / `schedule_controls_exit_delay`
            // 已由 `arm_controls`（1s 静止检查）+ `arm_one_shot` 的 200ms 离开
            // 延迟确认承担（update 里的 ControlsActivity / ControlsExit），
            // 事件回调只需排队消息。
            .on_pointer_moved(cx.callback(|_info: PointerEventInfo| PlayerMsg::ControlsActivity))
            .on_pointer_exited(cx.callback(|_info: PointerEventInfo| PlayerMsg::ControlsExit))
            // 点击视频区 = 播放/暂停 toggle（用户要求"随便点一下随时暂停"）。
            // 渲染期不碰播放器内核（只读快照），按快照分流后排队消息：
            //   · 播放中 → `PlayerMsg::TogglePlay`（update 里 `p.pause()` 真正
            //     暂停，500ms 轮询随后读回内核状态，两边一致）；
            //   · 未播放/结束/错误 → `PlayerMsg::RequestPlay`（`maybe_open` 内部
            //     区分首次 open / 已 open 直接 play / Opening 中跳过）。
            // 缓冲中不响应点击（避免打断加载）；结束态 overlay 是推荐横幅，点卡片
            // 切视频会冒泡到这里——跳过。
            .on_pointer_released(cx.callback({
                let buffering = play_state.buffering;
                let playing = is_playing;
                move |_info: PointerEventInfo| {
                    if buffering || is_ended {
                        // 缓冲中不打断加载；结束态交给推荐卡片。回调类型是
                        // `Fn(PointerEventInfo) -> PlayerMsg`，这里用
                        // `ControlsActivity`：只刷新控制条交互时间，不改播放状态。
                        PlayerMsg::ControlsActivity
                    } else if playing {
                        PlayerMsg::TogglePlay
                    } else {
                        PlayerMsg::RequestPlay
                    }
                }
            }))
            // 不固定 960x540：播放器区是 Star 列自适应，固定尺寸会溢出被裁。
            // 改为填充播放器区，内容（结束横幅/缓冲提示/封面）在区内居中。
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Stretch)
            .content(overlay_content);

        // 控制条 + 弹幕输入条：PiliPlus 式浮层，悬浮在视频底部。
        // 显隐与视频区统一（PiliPlus 桌面端逻辑）：移动显示 + 3s 静止自动隐藏 +
        // 离开立即隐藏。is_ended 时始终显示。
        // 半透明黑底贴满视频区宽度（视频窄它也窄）。
        let control_bar_element: View = Border::new()
            .background(Color {
                a: 190,
                r: 0x10,
                g: 0x10,
                b: 0x14,
            })
            // 圆角与卡片/按钮一致（用户反馈"这些控件怎么都变成直角了"）：
            // 只圆上方两角——控制条贴视频区底边，下方圆角会露出缝隙。
            .corner_radius(CornerRadius::new(6.0, 6.0, 0.0, 0.0))
            .padding(Thickness::uniform(10.0))
            .opacity(if controls_visible || is_ended { 1.0 } else { 0.0 })
            // 悬浮在视频区底部、贴满宽度（定位属性须在 `.content()` 之前施加）
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Bottom)
            .opacity_transition(Duration::from_millis(200))
            // 控制条自身也是热点：移动 → 显示 + 刷新交互时间戳（与视频区共用
            // CONTROLS_LAST_ACTIVE_AT，跨界不闪烁）；离开 → 延迟确认后隐藏。
            // opacity 0 时 WinUI 不参与 hit test，鼠标点会穿透到 overlay 由视频区接管。
            .on_pointer_moved(cx.callback(|_info: PointerEventInfo| PlayerMsg::ControlsActivity))
            .on_pointer_exited(cx.callback(|_info: PointerEventInfo| PlayerMsg::ControlsExit))
            .content(
                StackPanel::new()
                    .spacing(8.0)
                    .children((self.control_bar(cx, data),)),
            );

        // 样式面板层（第五层）：固定 border 容器 + 内容动态（overlay 同款防
        // mirror bug）。三个面板互斥显示：字幕"自定义颜色"子视图 > 弹幕样式 >
        // 字幕样式；都关时空（透明背景高度 0，不拦截视频区点击）。
        // 打开时在控制条上方（Bottom+margin 110px）展示。
        let style_panel_content: View = if self.color_picker_open {
            Self::color_picker_view(
                &subtitle_style,
                cx.callback(|s: crate::prefs::subtitle::SubtitleStyle| {
                    PlayerMsg::SetSubtitleStyle(Box::new(s))
                }),
                cx.message(PlayerMsg::SetColorPickerOpen(false)),
            )
        } else if self.danmaku_style_open {
            Self::danmaku_style_panel(
                &danmaku_style,
                cx.callback(|s: crate::prefs::danmaku::DanmakuStyle| {
                    PlayerMsg::SetDanmakuStyle(Box::new(s))
                }),
                cx.message(PlayerMsg::SetDanmakuStyleOpen(false)),
            )
        } else if self.style_open {
            // 旧：on_close = set_style_open(false)；
            //     on_open_color = { set_style_open(false); set_color_picker(true) }
            // 新版渲染期不能"一次排两条消息"（`cx.message` 一次只带一条），
            // 「打开调色板」用 `SetColorPickerOpen(true)`，由 `update` 里的
            // 互斥分支保证样式面板同时关闭（SetColorPickerOpen 与 SetStyleOpen
            // 在 update 中是互斥的）。
            Self::subtitle_style_panel(
                &subtitle_style,
                cx.callback(|s: crate::prefs::subtitle::SubtitleStyle| {
                    PlayerMsg::SetSubtitleStyle(Box::new(s))
                }),
                cx.message(PlayerMsg::SetStyleOpen(false)),
                cx.message(PlayerMsg::SetColorPickerOpen(true)),
            )
        } else {
            View::empty()
        };
        let style_panel_layer: View = Border::new()
            .background(Color {
                a: 0,
                r: 0,
                g: 0,
                b: 0,
            })
            .horizontal_alignment(HorizontalAlignment::Right)
            .vertical_alignment(VerticalAlignment::Bottom)
            .margin(Thickness::new(0.0, 0.0, 12.0, 110.0))
            .content(style_panel_content);

        // 发弹幕输入弹窗层：控制条上方浮出输入框（仅开关打开时挂载，Enter 加速键
        // 随弹窗挂载/卸载——关闭时不拦截输入）。发送成功由外层 effect 收起
        //（新版：`send_danmaku` 内即清输入 + 收起弹窗）。
        let danmaku_input_layer: View = Border::new()
            .background(Color {
                a: 0,
                r: 0,
                g: 0,
                b: 0,
            })
            .horizontal_alignment(HorizontalAlignment::Right)
            .vertical_alignment(VerticalAlignment::Bottom)
            .margin(Thickness::new(0.0, 0.0, 12.0, 68.0))
            .content(if self.danmaku_input_open {
                self.danmaku_input_panel(cx)
            } else {
                View::empty()
            });

        // 诊断小浮窗（旧 `diag_float: Button` 参数）：实时流状态摘要，点击展开
        // 大浮窗（`diagnostic_panel`）。叠在视频区**左上角**、控制条之上。
        // 摘要文本由 `render_body` 算好传进来（它已经算过 net/cache 等指标，
        // 不重复计算）；点击走 `PlayerMsg::SetDiagOpen`。
        let diag_float: View = Button::new()
            .style(ButtonStyle::Subtle)
            .on_click(cx.message(PlayerMsg::SetDiagOpen(!self.diag_open)))
            .margin(Thickness::uniform(8.0))
            .horizontal_alignment(HorizontalAlignment::Left)
            .vertical_alignment(VerticalAlignment::Top)
            .content(diag_summary);

        // surface 固定结构（surface/overlay/control_bar/diag_float/style_panel/
        // danmaku_input 始终存在，不触发 mirror bug）。control_bar 用 Bottom 对齐
        // 悬浮在视频底部，宽度 Stretch 贴满视频区。显式 Stretch 对齐防止 grid 默认
        // Auto 列把宽度收缩到内容宽。
        let surface_element = Grid::new()
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Stretch)
            .children((
                surface,
                overlay,
                control_bar_element,
                diag_float,
                style_panel_layer,
                danmaku_input_layer,
            ));

        // 单行 grid rows/columns [Star]：视频区填满。外层也须 Star 列，否则
        // 内层 grid 按内容宽收缩，控制条不会占满视频宽度。
        // 分P 播放列表已移到侧栏"播放列表" Tab（playlist_panel）。
        // 行定位（`.grid_row(0)`）由调用点用 `positioned(..)` 的定位 Grid 施加。
        Grid::new()
            .rows([GridLength::Star(1.0)])
            .columns([GridLength::Star(1.0)])
            .children((surface_element,))
            .into()
    }

    /// 控制栏：播放/暂停、进度、音量、倍速、弹幕开关、画质、字幕、全屏
    /// 控制条按钮的统一样式资源：圆角 8px。
    ///
    /// WinUI 默认 `ControlCornerRadius` 只有 4px，控制条上一整排按钮看起来接近
    /// 直角，与卡片/浮层（8-24px 圆角）风格割裂（用户反馈"这些控件怎么都变成
    /// 直角了，而其他的控件则是圆角"）。
    fn control_corner() -> ResourceOverrides {
        ResourceOverrides::new().set("ControlCornerRadius", CornerRadius::uniform(6.0))
    }

    /// （旧 `fn control_bar(...) -> Element`）。
    fn control_bar(&self, cx: &mut ViewContext<Self>, data: &PlayerUiData) -> View {        // 渲染期快照：旧实现的 `*_ref.borrow()` 全部换成组件字段直读。
        let is_playing = self.play_state.is_playing;
        let rate = self.play_state.rate;
        let volume = self.play_state.volume;
        let danmaku_on = self.play_state.danmaku_on;
        let position = self.play_state.position;
        let duration = self.play_state.duration;
        let is_fullscreen = self.fullscreen;
        let buffered_secs = data.buffered_secs;
        let auto_qn = self.auto_qn.get();
        let detail = match data.detail.as_ref() {
            Some(d) => d,
            None => return View::empty(),
        };
        // 字幕：轨道列表 + 当前选中索引（0=关闭；1..=轨道第 idx-1 项）。
        // 控制条每帧重渲染：渲染期取一次快照（不整表克隆给每个菜单项）。
        let subtitle_list: Vec<SubtitleTrackModel> =
            self.subtitle_tracks.lock().unwrap().clone();
        let subtitle_current = self.subtitle_idx.get();
        // 面板互斥开关的当前值（渲染期快照，回调里不能借用 self）。
        let style_open = self.style_open;
        let danmaku_style_open = self.danmaku_style_open;
        let danmaku_input_open = self.danmaku_input_open;
        // 按钮 set_play 用函数式更新（Updater），基于最新状态改单字段——
        // 新版改为排队 `PlayerMsg::TogglePlay` / `RequestPlay`，由 update 落状态。
        // （`TogglePlay` 在 update 里直接 `p.pause()` / `p.play()` 改内核，
        //  并回写 `SetPlaying` 做乐观反馈。）

        let pos_text = format!(
            "{} / {}",
            fmt_duration(position as u64),
            fmt_duration(duration as u64)
        );

        // 进度条 cell：
        // - 宽度：`Slider::on_size_changed` 回调给出**真实布局宽度（DIP）**
        //   （见下方 `slider_elem` 的 `.on_size_changed(..)`），tooltip 定位与
        //   缓存条长度都按它换算，首帧回调未到才用 `SLIDER_W_EST` 兜底。
        // - 原生 thumb tooltip：`.is_thumb_tool_tip_enabled(false)` 关掉（裸秒数
        //   "1234"），改用自绘 `drag_tip` 显示时间点。
        // - hover：`Slider` 本身没有指针事件，在 cell 外包一层 `Border` 挂
        //   `on_pointer_entered/exited`（指针事件随子元素冒泡上来），进入/离开
        //   排队 `PlayerMsg::SetSliderHover` → 指针停在进度条上也显示 tooltip
        //   （旧实现是滑块局部 `hovering` 状态，语义一致）。
        let dragging_tip = now_ms().saturating_sub(LAST_VALUE_AT.load(Ordering::Relaxed)) < 600;
        // tooltip 时刻：拖拽中 = 用户正在拖的位置（on_value_changed 更新）；
        // 仅 hover（未拖拽）= 当前播放位置（LAST_SHOWN_POS，poll 每 500ms 更新）。
        let tip_ms = if dragging_tip {
            self.drag_tip_ms as u64
        } else {
            LAST_SHOWN_POS.load(Ordering::Relaxed)
        };
        let show_drag_tip = dragging_tip || self.slider_hover;
        // thumb 中心 x（DIP）= value/max × 进度条宽度。Slider 轨道自带
        // 左右内边距，thumb 起点略偏，近似定位已够用。TIP_W 是 tooltip
        // 估算宽度（文本+padding），clamp 防 tooltip 越出进度条边界。
        let ratio = if duration > 1.0 {
            ((tip_ms as f64) / (duration * 1000.0)).clamp(0.0, 1.0)
        } else {
            0.0
        };
        const TIP_W: f64 = 52.0;
        // 进度条实际宽度（DIP）：`Slider::on_size_changed` 回调实测（见下方
        // slider_elem 的 `.on_size_changed(..)`），首帧尚未回调时退回兜底常量。
        let slider_w: f64 = {
            let w = self.slider_width.get();
            if w > 1.0 { w } else { SLIDER_W_EST }
        };
        let thumb_x = ratio * slider_w;
        let tip_left = (thumb_x - TIP_W / 2.0).clamp(0.0, slider_w.max(TIP_W) - TIP_W);
        // 诊断：tooltip 时刻与定位。**必须节流**：本函数每次重渲染都跑，
        // `show_drag_tip` 期间（拖拽中 / 指针悬停）逐帧 `format!` + 投递日志
        // 通道是渲染热路径上的真实开销（旧实现无任何门控）。降成 1s 一条：
        // 拖拽这几百毫秒内的重复采样没有增量信息，排查所需的数据仍在。
        if show_drag_tip {
            static LAST_DRAGTIP_LOG_AT: AtomicU64 = AtomicU64::new(0);
            let tip_now = now_ms();
            if tip_now.saturating_sub(LAST_DRAGTIP_LOG_AT.load(Ordering::Relaxed)) >= 1_000 {
                LAST_DRAGTIP_LOG_AT.store(tip_now, Ordering::Relaxed);
                crate::core::diag::diag(format!(
                    "[dragtip] tip_ms={tip_ms} dur_ms={} ratio={ratio:.3} slider_w={slider_w:.1} tip_left={tip_left:.1}",
                    (duration * 1000.0) as u64
                ));
            }
        }
        let drag_tip: View = Border::new()
            .background(Color {
                a: 210,
                r: 0x10,
                g: 0x10,
                b: 0x14,
            })
            .corner_radius(4.0)
            .padding(Thickness::uniform(6.0))
            .opacity(if show_drag_tip { 1.0 } else { 0.0 })
            .opacity_transition(Duration::from_millis(120))
            // 定位：margin 相对 grid cell（Slider 同 cell 叠加）。**不能放
            // Canvas**——WinUI Canvas 的 Arrange 用 child.DesiredSize 定位、
            // 忽略子元素 Stretch，Slider 宽度会塌缩成窄条（进度条拖拽失效、
            // 固定在开始位置）。Grid 保留 Stretch，drag_tip 用 margin 偏移
            // 叠在 Slider 上方（负 top 溢出显示，Grid 默认不裁剪）。
            .margin(Thickness::new(tip_left, -40.0, 0.0, 0.0))
            .horizontal_alignment(HorizontalAlignment::Left)
            .vertical_alignment(VerticalAlignment::Top)
            .content(
                // tip_ms 是毫秒，jiff 版 fmt_duration_ms 直接吃毫秒——
                // 单位错误从源头消除（手写 /1000 转秒曾把 188000ms 显示成 52 小时）
                crate::ui::kit::text_block(fmt_duration_ms(tip_ms))
                    .font_size(11.0)
                    .foreground(Color {
                        a: 255,
                        r: 0xFF,
                        g: 0xFF,
                        b: 0xFF,
                    }),
            );
        // 进度条宽度实测：`Slider::on_size_changed` 现在带**新的布局宽度（DIP）**
        // 作为载荷（windows-reactor 本轮补上了这个载荷，见其 `SliderEvents::on_size_changed`
        // 与原生 `SliderSizeChanged` 的说明）——旧实现正是靠它把自绘 tooltip
        // 精确定位到 thumb 上方、并按实际宽度画缓存条。写进 `Rc<Cell>`（回调是
        // `Fn`，只能共享访问），下次渲染读它。
        let slider_w_cell = self.slider_width.clone();
        let slider_elem: View = Slider::new()
            .value(position)
            .minimum(0.0)
            .maximum(duration.max(1.0))
            .step_frequency(1.0)
            // 禁用原生 thumb tooltip（裸秒数"1234"），由自绘 drag_tip 显示时间点
            .is_thumb_tool_tip_enabled(false)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Stretch)
            .on_size_changed(cx.callback(move |w: f64| {
                slider_w_cell.set(w);
                // 宽度变化本身不改其它状态；tooltip 位置在下一次渲染读新宽度。
                PlayerMsg::Noop
            }))
            .on_value_changed(cx.callback(|v: f64| {
                let now_ms = now_ms();
                let v_ms = (v * 1000.0) as u64;
                // 程序刷新识别：时间近 或 值与轮询目标一致。
                // 全屏渲染卡顿致 reconciler 应用 Slider.Value 延迟
                // >250ms 时，时间戳判定失效、轮询刷新被误判为用户
                // 拖拽 → 刷新 LAST_VALUE_AT → auto-hide 的 dragging
                // 恒真 → 控制条播放中永不隐藏。值匹配免疫延迟。
                let recent_prog =
                    now_ms.saturating_sub(LAST_PROG_UPDATE_AT.load(Ordering::Relaxed)) < 250;
                let matches_prog = v_ms.abs_diff(LAST_PROG_VALUE.load(Ordering::Relaxed)) < 500;
                // **消费即失效**：一次程序写值最多只能吞掉一次 ValueChanged。
                //
                // `LAST_PROG_VALUE` 只在 poll 真正写值时刷新，而 poll 在 `poll_last_key`
                // 相同时会提前返回（暂停时 playing/position 都不变 → 键恒定）——
                // 于是该值**永久停在"当前播放位置"**。用户在该位置 ±500ms 内开始的
                // 任何拖拽都会被值匹配判成"程序刷新"直接忽略：不置 `DRAG_ACTIVE`、
                // 不写 `LAST_SHOWN_POS`、不发 `SetDragTip` → 拖不动，松手后进度条
                // 又被声明值拨回（用户反馈的"进度条拖不动/被拨回"根因）。
                //
                // 判定命中后立刻写 `u64::MAX`（不可能是任何真实位置）：这一次回调仍
                // 被当成程序刷新（语义不变），但同一个陈旧值再也匹配不上——拖拽的
                // 后续采样一律按用户输入处理。无需新状态机。
                if matches_prog {
                    LAST_PROG_VALUE.store(u64::MAX, Ordering::Relaxed);
                }
                if recent_prog || matches_prog {
                    // 程序刷新（轮询写值触发的 ValueChanged）：什么都不做，
                    // 返回 `PlayerMsg::Noop`——update 对它不做任何事，语义与旧
                    // 实现的 `return` 完全一致（关键是**绝不能**顺手发一条会触发
                    // 重渲染的消息：程序刷新每个 UI 帧都会来一次）。
                    return PlayerMsg::Noop;
                }
                crate::core::diag::diag(format!(
                    "[drag] v={v:.2}s v_ms={v_ms} recent_prog={recent_prog} matches_prog={matches_prog}"
                ));
                LAST_SHOWN_POS.store(v_ms, Ordering::Relaxed);
                LAST_VALUE_AT.store(now_ms, Ordering::Relaxed);
                DRAG_ACTIVE.store(true, Ordering::Relaxed);
                // 更新拖拽 tooltip 显示位置（时间点）
                PlayerMsg::SetDragTip(v_ms as u32)
            }))
            .into();
        // 已缓冲缓存条（PiliPlus `_drawBufferedBar` 等价）：叠在 Slider
        // **上方**的半透明细条。
        //
        // 显示**绝对**缓冲范围 [0 → buffered_secs]，不绑定当前播放位置。
        // 之前用 [position → buffered_secs]（相对范围），seek 回退时整条跟随
        // position 左移——用户反馈「拖回进度条时缓冲条跟着退，缓冲不应该
        // 跟着降低」。缓冲是独立于播放位置的下载状态，seek 不应影响其显示。
        // 缓冲条长度按 `slider_w`（`on_size_changed` 实测的真实宽度）换算。
        let buf_ratio = if duration > 1.0 {
            (buffered_secs / duration).clamp(0.0, 1.0)
        } else {
            0.0
        };
        // 有缓存时至少 2px 可见（慢网下缓存占总长比例极小（如 0.3%），
        // 纯按比例算宽度 <1px 完全看不到——用户反馈"缓存进度条看不到"）。
        let buf_w = (slider_w * buf_ratio.max(0.0)).max(if buffered_secs > 0.0 { 2.0 } else { 0.0 });
        // PiliPlus `bufferedBarColor = primary.withValues(alpha: 0.4)`：
        // 主题粉 40% 透明度（#FB7299 @ 40%），与已播区粉色 fill 同色系。
        let buffered_bar: View = Border::new()
            .height(4.0)
            .width(buf_w)
            .background(Color {
                a: 102,
                r: 0xFB,
                g: 0x72,
                b: 0x99,
            })
            .corner_radius(2.0)
            .margin(Thickness::uniform(0.0))
            .horizontal_alignment(HorizontalAlignment::Left)
            .vertical_alignment(VerticalAlignment::Center)
            // 缓存条不参与 hit test（`Border::is_hit_test_visible(false)`）：
            // 它盖在 Slider 轨道上方，若参与命中判定会把拖拽起点吃掉。
            .is_hit_test_visible(false)
            .content(View::empty());
        // 进度条 cell：Slider + 缓存条 + 拖拽/hover 时间 tooltip 叠加（Grid 同 cell）。
        // WinUI Slider 自带 tooltip 显示裸秒数（"1234"），已被
        // `.is_thumb_tool_tip_enabled(false)` 关掉——自绘 tooltip 显示时间点
        // （fmt_duration_ms）。tooltip 元素始终存在（opacity 切换，避免 mirror
        // bug），显示条件 = 距最近一次**用户拖拽** <600ms（LAST_VALUE_AT 只在
        // 用户拖拽时刷新，轮询程序刷新已过滤）或指针停在进度条上（`slider_hover`）。
        let slider_cell: View = Grid::new()
            .columns([GridLength::Star(1.0)])
            .height(34.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Stretch)
            // 三个子元素都不定位：Grid 无 rows/columns 时默认全部落在 (0,0)，
            // 即天然叠放（Slider + 缓存条 + tooltip）。`View` 上没有
            // `GridChildExt` / `LayoutControl`，所以不能对它们调 `grid_row`。
            .children((slider_elem, buffered_bar, drag_tip));
        // 指针 hover 探测层：`Slider` 没有指针事件，`Border` 有
        // `on_pointer_entered/exited`——包一层挂事件（子元素 Slider 的指针事件会
        // 冒泡到 Border），进入/离开排队 `PlayerMsg::SetSliderHover`。
        let slider_hover_layer: View = Border::new()
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Stretch)
            .on_pointer_entered(cx.callback(|_info: PointerEventInfo| {
                PlayerMsg::SetSliderHover(true)
            }))
            .on_pointer_exited(cx.callback(|_info: PointerEventInfo| {
                PlayerMsg::SetSliderHover(false)
            }))
            .content(slider_cell);

        // 播放/暂停按钮：真实 `Button`——`background` / `foreground` / `padding`
        // 都在（粉色底 + 白字），圆角用轻量样式资源 `ControlCornerRadius`。
        // 回调排队 `TogglePlay`（update 里 `p.pause()` / `p.play()` 真正改内核
        // 状态，500ms 轮询读回一致）；未 open 过则由 `TogglePlay` 内部走完整 open。
        let play_pause_btn: View = Button::new()
            .background(BILI_PINK())
            .foreground(Color {
                a: 255,
                r: 0xFF,
                g: 0xFF,
                b: 0xFF,
            })
            .padding(Thickness::xy(12.0, 6.0))
            .corner_radius(CornerRadius::uniform(6.0))
            .resource_overrides(Self::control_corner())
            .grid_column(0)
            .on_click(cx.callback({
                let playing = is_playing;
                move |_: ()| {
                    if playing {
                        PlayerMsg::TogglePlay
                    } else {
                        PlayerMsg::RequestPlay
                    }
                }
            }))
            .content(crate::ui::kit::text_block(if is_playing {
                "⏸ 暂停"
            } else {
                "▶ 播放"
            }));

        // col2 右侧控制组（时间/倍速/弹幕/音量/画质/全屏，靠右排）
        let right_group = StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(10.0)
            .grid_column(2)
            .children((
                crate::ui::kit::text_block(pos_text)
                    .font_size(12.0)
                    .foreground(TEXT_SECONDARY),
                // 倍速（B站风格：下拉选档位，显示当前倍速）
                {
                    const RATES: [f64; 6] = [0.5, 0.75, 1.0, 1.25, 1.5, 2.0];
                    let current_idx = RATES
                        .iter()
                        .position(|r| (*r - rate).abs() < 0.01)
                        .unwrap_or(2);
                    let items: Vec<String> = RATES.iter().map(|r| format!("{r:.2}x")).collect();
                    // `ComboBox` 的条目走 `.items_source(items)`（新版写法）；
                    // 表头标签用 `SlotView::new(ComboBoxSlot::Header, ..)` 放进
                    // `.slots()`；`selected_index` 是 `Option<usize>`（None = 清空
                    // 选择）；`on_selection_changed` 给 `Option<usize>`。
                    ComboBox::new()
                        .items_source(items)
                        .selected_index(Some(current_idx))
                        // 旧回调：写 rate_ref（真实源）+ `p.set_rate` + 更新 play_state。
                        // 新版统一排队 `PlayerMsg::SetRate`（update 里同时写 rate_ref
                        // 与 play_state，等效旧三件事）。
                        .on_selection_changed(cx.callback(|idx: Option<usize>| {
                            let r = idx.and_then(|i| RATES.get(i)).copied().unwrap_or(1.0);
                            PlayerMsg::SetRate(r)
                        }))
                        .header(crate::ui::kit::caption("倍速").foreground(TEXT_SECONDARY))
                },
                // 弹幕开关（接 Erika set_danmaku_enabled；真实源写 danmaku_enabled，
                // 供轮询/喂入读取——否则 500ms 轮询重建会把开关覆盖回开）。
                // 新版 `ToggleButton`：`.is_checked(..)` +
                // `.on_is_checked_changed(..)` + `.content(..)`，回调排队
                // `PlayerMsg::SetDanmakuOn`（update 里写 danmaku_enabled +
                // play_state + 内核）。
                ToggleButton::new()
                    .is_checked(danmaku_on)
                    .on_is_checked_changed(
                        cx.callback(|on: bool| PlayerMsg::SetDanmakuOn(on)),
                    )
                    .corner_radius(CornerRadius::uniform(6.0))
                    .resource_overrides(Self::control_corner())
                    .content("弹幕"),
                // 发弹幕（点击弹出输入框浮层，控制条上方）。与两个样式面板互斥。
                {
                    let label = if danmaku_input_open {
                        "✎ 发弹幕"
                    } else {
                        "发弹幕"
                    };
                    Button::new()
                        .on_click(cx.callback(move |_: ()| {
                            // 旧：set_style(false) + set_danmaku_style(false) +
                            // set_open(!danmaku_input_open)。新版一次回调只能排一条
                            // 消息 → 只发 `SetDanmakuInputOpen`，两个样式面板由
                            // update 里该分支的互斥逻辑（同时关闭面板）承担。
                            // `style_open` / `danmaku_style_open` 是渲染期快照，这里
                            // 仅作为"两个面板互斥"的说明性引用保留（不再改变行为）。
                            let _ = (style_open, danmaku_style_open);
                            PlayerMsg::SetDanmakuInputOpen(!danmaku_input_open)
                        }))
                        .corner_radius(CornerRadius::uniform(6.0))
                        .resource_overrides(Self::control_corner())
                        .content(label)
                },
                // 音量（旧 `Slider::new(volume).range(0.0, 1.0).step(0.05)`）；
                // 回调排队 `PlayerMsg::SetVolume(v)`（v 已是 0..1，与旧
                // `p.set_volume(v)` 单位一致）。
                Slider::new()
                    .value(volume)
                    .minimum(0.0)
                    .maximum(1.0)
                    .step_frequency(0.05)
                    .width(100.0)
                    .on_value_changed(cx.callback(|v: f64| PlayerMsg::SetVolume(v))),
                // 画质（菜单式下拉，"自动"档 + 会员档置灰）
                Self::quality_combo(detail, auto_qn, cx),
                // 字幕（PiliPlus 式：关闭 + 轨道列表，AI 字幕已标（AI））
                Self::subtitle_combo(
                    &subtitle_list,
                    subtitle_current,
                    cx.callback(|sel: usize| PlayerMsg::SubtitleSelect(sel)),
                ),
                // 字幕样式（打开调节面板；无字幕轨道也可先调好，作用于之后选中的字幕）。
                // 与弹幕面板互斥：开字幕面板先关弹幕面板。
                Button::new()
                    .on_click(cx.callback(move |_: ()| {
                        PlayerMsg::SetStyleOpen(!style_open)
                    }))
                    .corner_radius(CornerRadius::uniform(6.0))
                    .resource_overrides(Self::control_corner())
                    .content("⚙ 样式"),
                // 弹幕样式（打开调节面板：字号/透明度/描边/阴影）。与字幕面板互斥。
                Button::new()
                    .on_click(cx.callback(move |_: ()| {
                        PlayerMsg::SetDanmakuStyleOpen(!danmaku_style_open)
                    }))
                    .corner_radius(CornerRadius::uniform(6.0))
                    .resource_overrides(Self::control_corner())
                    .content("弹幕样式"),
                // 全屏（按钮切换；文案里的 F / Esc 只是提示）
                // `AcceleratorKey` 只暴露 Add/Decimal/Divide/Down/Enter/Left/
                // Multiply/N/NumberPad0-9/P/R/Right/Space/Subtract/Up，**没有
                // F / M / Escape**，因此全屏（F）、退出全屏（Esc）、静音（M）
                // 三个快捷键无法注册，全屏/静音只能点按钮完成（见 `accelerators`
                // 段落）。点击走 `PlayerMsg::SetFullscreen`。
                Button::new()
                    .on_click(cx.message(PlayerMsg::SetFullscreen(!is_fullscreen)))
                    .corner_radius(CornerRadius::uniform(6.0))
                    .resource_overrides(Self::control_corner())
                    .content(if is_fullscreen {
                        "⤢ 退出全屏 (F / Esc)"
                    } else {
                        "⛶ 全屏 (F)"
                    }),
            ));

        // 进度条 cell 的列定位：`slider_hover_layer` 已是 `View`（不能再调
        // `grid_column`）→ 外面套一层单格 Grid 承载定位。
        let slider_slot: View = Grid::new()
            .columns([GridLength::Star(1.0)])
            .grid_column(1)
            .children((slider_hover_layer,));

        // PiliPlus 式控制条布局：grid 三列让整行占满——
        // col0 播放/暂停 | col1 进度条（STAR 弹性占满）| col2 其余控制（靠右）。
        Grid::new()
            .columns([GridLength::Auto, GridLength::Star(1.0), GridLength::Auto])
            .column_spacing(10.0)
            .children((play_pause_btn, slider_slot, right_group))
    }

    /// 画质下拉（菜单式）：列表头"自动"项 + 可用档位。
    /// "自动"模式（auto_qn=true）下按钮显示"画质 自动"，ABR 按实测带宽动态
    /// 升降档；点具体档位退出自动并切流。
    ///
    /// 会员专属档位（qn > max_available_qn）用 disabled 菜单项：字灰 + 不可点。
    /// 新版菜单 API：`Menu::new([MenuItem::item(key, label),
    /// MenuItem::disabled(key, label)], cb)` + `Button::menu(menu)`（`MenuExt`）。
    /// **回调拿到的是 label（显示文本）而不是 key**（reactor 在
    /// `native/winui/mod.rs` 的 `MenuFlyoutItem::Click` 里派发 `label`，`key`
    /// 不参与派发）——所以这里按 label 反查档位，别再用 key 编码下标。
    fn quality_combo(detail: &VideoDetailModel, auto_qn: bool, cx: &mut ViewContext<Self>) -> View {
        if detail.qualities.is_empty() {
            return Button::new()
                .is_enabled(false)
                .content("画质 自动")
                .into();
        }
        let cur_desc = detail
            .qualities
            .iter()
            .find(|(qn, _)| *qn == detail.current_qn)
            .map(|(_, d)| d.clone())
            .unwrap_or_else(|| "自动".to_string());
        // 快照 (qn, 描述, 是否可用)：头部"自动"项（AUTO_QN 哨兵，恒可用）+
        // qn > max_available_qn = 会员专属 → 置灰
        let snapshot: Vec<(u64, String, bool)> =
            std::iter::once((AUTO_QN, "自动".to_string(), true))
                .chain(detail.qualities.iter().map(|(qn, desc)| {
                    (*qn, desc.clone(), *qn <= detail.max_available_qn)
                }))
                .collect();
        let items: Vec<MenuItem> = snapshot
            .iter()
            .enumerate()
            .map(|(idx, (_qn, desc, enabled))| {
                if *enabled {
                    MenuItem::item(format!("q{idx}"), desc.clone())
                } else {
                    MenuItem::disabled(format!("q{idx}"), format!("{desc}（会员）"))
                }
            })
            .collect();
        let cb_snapshot = snapshot.clone();
        Button::new()
            .content(format!(
                "画质 {}",
                // 自动模式也显示当前实际档位（用户要求：不能只显示"自动"让用户
                // 猜当前分辨率）——"自动(1080P)"随 ABR 升降档实时变化。
                if auto_qn {
                    format!("自动({cur_desc})")
                } else {
                    cur_desc
                }
            ))
            // `.menu()` 来自 `MenuExt`（`Into<View>` 的扩展 trait），返回 `View`
            // → 必须**最后**调用（`.content()` 消费 builder 并返回 `View`）。
            .menu(Menu::new(
                items,
                cx.callback(move |label: String| {
                    // ⚠️ 回调拿到的是 **label（显示文本）**，**不是 key**——
                    // reactor 的 `MenuFlyoutItem::Click` 派发的是
                    // `EventPayload::String(label)`，而 `MenuItem::Item { label,
                    // enabled, .. }` 把 `key` 忽略掉了（gallery 样例的闭包参数
                    // 同样叫 label）。旧代码按 key 解析（`strip_prefix('q')`），
                    // 于是**每次点击都落到 `unwrap_or(AUTO_QN)`** → 选 720P/4K
                    // 一律变成"自动"，画面与按钮都不变（用户反馈的"点了没反应"）。
                    // 这里按 label 反查：label 在 snapshot 内唯一（同一视频的
                    // 画质描述不重复），disabled 项本来也不触发回调。
                    let qn = cb_snapshot
                        .iter()
                        .find(|(_, desc, _)| *desc == label)
                        .map(|(qn, _, _)| *qn)
                        .unwrap_or(AUTO_QN);
                    PlayerMsg::SetQn(qn)
                }),
            ))
    }

    /// 字幕下拉（PiliPlus 式：第一项"关闭字幕"，其后为轨道列表，AI 字幕已标（AI））。
    /// 无字幕轨道时禁用（button 文案提示"字幕 无"）。
    fn subtitle_combo(
        tracks: &[SubtitleTrackModel],
        current: usize,
        on_subtitle_select: Callback<usize>,
    ) -> View {
        if tracks.is_empty() {
            return Button::new().is_enabled(false).content("字幕 无").into();
        }
        let items: Vec<String> = std::iter::once("关闭字幕".to_string())
            .chain(tracks.iter().map(|t| t.lan_doc.clone()))
            .collect();
        // `ComboBox` 表头标签：`.items_source(items)` +
        // `SlotView::new(ComboBoxSlot::Header, ..)`；`selected_index` 是
        // `Option<usize>`；回调 `Option<usize>`（None = 清空选择 → 忽略，保持旧
        // `idx >= 0` 的守卫语义）。
        ComboBox::new()
            .items_source(items)
            .selected_index(Some(current))
            .on_selection_changed(Callback::new(move |idx: Option<usize>| {
                // 旧回调 `move |idx: i32| if idx >= 0 { on_subtitle_select(idx as usize) }`。
                // 新版给 `Option<usize>`（None = 清空选择）→ 保持"仅有效选择才回传"
                // 的守卫语义（0=关闭字幕，≥1=轨道第 idx-1 项）。
                if let Some(i) = idx {
                    on_subtitle_select.call(i);
                }
            }))
            .header(crate::ui::kit::caption("字幕").foreground(TEXT_SECONDARY))
            .into()
    }

    /// 字幕样式面板的一行：标签 + Slider + 数值（字号/描边/阴影/位置共用）。
    ///
    /// 新版滑块方向是显式属性：`Slider::orientation(Orientation::Horizontal)`。
    fn style_slider_row(
        label: &str,
        min: f64,
        max: f64,
        step: f64,
        value: f64,
        format_value: impl Fn(f64) -> String + 'static,
        on_value: impl Fn(f64) + 'static,
    ) -> View {
        let slider: View = Slider::new()
            .value(value)
            .minimum(min)
            .maximum(max)
            .step_frequency(step)
            .orientation(Orientation::Horizontal)
            .width(130.0)
            // 旧 `on_value_changed(on_value)`（Fn(f64)）；新版要求
            // `IntoPayloadCallback<f64>` → 包成 `Callback::new(..)`。
            .on_value_changed(Callback::new(move |v: f64| on_value(v)))
            .into();
        StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(8.0)
            .vertical_alignment(VerticalAlignment::Center)
            .children((
                crate::ui::kit::text_block(label)
                    .font_size(12.0)
                    .foreground(TEXT_SECONDARY)
                    .width(44.0),
                slider,
                crate::ui::kit::text_block(format_value(value))
                    .font_size(11.0)
                    .width(42.0),
            ))
    }

    /// 字幕样式调节面板（控制条"⚙ 样式"按钮弹出，视频区右下、控制条上方）：
    /// 字号缩放 / 颜色预设 / 描边 / 粗体 / 阴影 / 底部位置。调节即时触发
    /// `on_change`（调用方接住：排队 `PlayerMsg::SetSubtitleStyle` → 写播放器 +
    /// 持久化 + 更新渲染状态）。
    fn subtitle_style_panel(
        style: &crate::prefs::subtitle::SubtitleStyle,
        on_change: Callback<crate::prefs::subtitle::SubtitleStyle>,
        on_close: Callback<()>,
        on_open_color: Callback<()>,
    ) -> View {
        // 回调对象按"每个事件处理器一份克隆"分配：`Callback` 是 Arc 语义，
        // clone 廉价；`on_change` 会被多个 slider/按钮的 `move` 闭包分别捕获，
        // 直接捕获同一份会因"值被移动两次"编译失败 → 每处先 clone 再 move。
        let cb_font_scale = on_change.clone();
        let cb_outline = on_change.clone();
        let cb_bold = on_change.clone();
        let cb_shadow = on_change.clone();
        let cb_pos = on_change.clone();
        let cb_reset = on_change.clone();
        // 文本色预设：白/黄/青/绿/粉/橙。字节序 0xRRGGBBAA（Erika 解析
        // to_be_bytes → [R,G,B,A]）。色块背景=颜色，文字深浅按亮度自适应；
        // 选中粉色描边。
        let color_presets: &[(u32, &str)] = &[
            (0xffff_ffff, "白"),
            (0xfff0_00ff, "黄"),
            (0x00c0_ffff, "青"),
            (0x00cc_00ff, "绿"),
            (0xff66_b2ff, "粉"),
            (0xff99_33ff, "橙"),
        ];
        // 色块：`Border` + `on_tapped`（Tapped 路由事件）切换字幕主色；
        // 回调经 `Callback::new(..)` 包成 `Callback<()>`。
        let color_cells: Vec<(String, View)> = color_presets
            .iter()
            .enumerate()
            .map(|(i, (rgba, name))| {
                let cur = style.primary_color_rgba == *rgba;
                let target = *rgba;
                let on_change = on_change.clone();
                let base = style.clone();
                let (r, g, b) = (
                    ((rgba >> 24) & 0xff) as u8,
                    ((rgba >> 16) & 0xff) as u8,
                    ((rgba >> 8) & 0xff) as u8,
                );
                let luma = 0.299 * r as f64 + 0.587 * g as f64 + 0.114 * b as f64;
                let fg = if luma > 150.0 {
                    Color {
                        a: 255,
                        r: 0x20,
                        g: 0x20,
                        b: 0x20,
                    }
                } else {
                    Color {
                        a: 255,
                        r: 0xff,
                        g: 0xff,
                        b: 0xff,
                    }
                };
                let view: View = Border::new()
                    .corner_radius(6.0)
                    .background(Color { a: 255, r, g, b })
                    .padding(Thickness::uniform(4.0))
                    .border_brush(if cur {
                        Color {
                            a: 255,
                            r: 0xFB,
                            g: 0x72,
                            b: 0x99,
                        }
                    } else {
                        Color {
                            a: 0,
                            r: 0,
                            g: 0,
                            b: 0,
                        }
                    })
                    .border_thickness(Thickness::uniform(2.0))
                    .on_tapped(Callback::new(move |()| {
                        let mut s = base.clone();
                        s.primary_color_rgba = target;
                        on_change.call(s);
                    }))
                    .content(crate::ui::kit::text_block(*name).font_size(11.0).foreground(fg));
                (format!("preset{i}"), view)
            })
            .collect();

        // 实时预览（字号/颜色/粗体直观反馈；描边/阴影 WinUI TextBlock 难表达）
        let (pr, pg, pb) = (
            ((style.primary_color_rgba >> 24) & 0xff) as u8,
            ((style.primary_color_rgba >> 16) & 0xff) as u8,
            ((style.primary_color_rgba >> 8) & 0xff) as u8,
        );
        let mut preview = crate::ui::kit::text_block("预览：字幕文字效果")
            .font_size(14.0 * style.font_scale)
            .foreground(Color {
                a: 255,
                r: pr,
                g: pg,
                b: pb,
            });
        if style.bold {
            // 粗体是显式字重：`.font_weight(FontWeight::BOLD)`。
            preview = preview.font_weight(FontWeight::BOLD);
        }

        // 关闭按钮（旧 `button("✕").on_click(move || on_close())`）
        let close_btn: View = Button::new()
            .on_click(Callback::new({
                let on_close = on_close.clone();
                move |_: ()| { on_close.call(()); }
            }))
            .content("✕");
        let custom_color_btn: View = Button::new()
            .on_click(Callback::new({
                let on_open_color = on_open_color.clone();
                move |_: ()| { on_open_color.call(()); }
            }))
            .content("自定义…");
        let reset_btn: View = Button::new()
            .on_click(Callback::new({
                let on_change = cb_reset.clone();
                move |_: ()| { on_change.call(crate::prefs::subtitle::SubtitleStyle::default()); }
            }))
            .content("重置");
        let close2_btn: View = Button::new()
            .on_click(Callback::new({
                let on_close = on_close.clone();
                move |_: ()| { on_close.call(()); }
            }))
            .content("关闭");

        let content = StackPanel::new()
            .spacing(10.0)
            // 内边距直接给 `StackPanel`（`StackPanel::padding` 在新版可用），
            // 不必再套一层 Border 撑内边距。
            .padding(Thickness::uniform(14.0))
            .children((
                // 标题行：字幕样式 + 关闭按钮
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(4.0)
                    .vertical_alignment(VerticalAlignment::Center)
                    .children((
                        crate::ui::kit::text_block("字幕样式")
                            .font_size(13.0)
                            .font_weight(FontWeight::BOLD),
                        crate::ui::kit::text_block("").width(120.0),
                        close_btn,
                    )),
                // 字号（全局缩放）
                Self::style_slider_row(
                    "字号",
                    0.5,
                    2.0,
                    0.05,
                    style.font_scale,
                    |v| format!("{:.0}%", v * 100.0),
                    {
                        let on_change = cb_font_scale.clone();
                        let base = style.clone();
                        move |v| {
                            let mut s = base.clone();
                            s.font_scale = v;
                            on_change.call(s);
                        }
                    },
                ),
                preview,
                // 文本色：预设色块 + 自定义（ColorPicker 子视图任意选色）
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(8.0)
                    .children((
                        crate::ui::kit::text_block("颜色")
                            .font_size(12.0)
                            .foreground(TEXT_SECONDARY)
                            .width(44.0),
                        StackPanel::new()
                            .orientation(Orientation::Horizontal)
                            .spacing(4.0)
                            .keyed_children(color_cells.into_iter().map(|(k, v)| (k, v))),
                        custom_color_btn,
                    )),
                // 描边
                Self::style_slider_row(
                    "描边",
                    0.0,
                    8.0,
                    0.5,
                    style.outline_width,
                    |v| format!("{v:.1}"),
                    {
                        let on_change = cb_outline.clone();
                        let base = style.clone();
                        move |v| {
                            let mut s = base.clone();
                            s.outline_width = v;
                            on_change.call(s);
                        }
                    },
                ),
                // 粗体
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(8.0)
                    .vertical_alignment(VerticalAlignment::Center)
                    .children((
                        crate::ui::kit::text_block("粗体")
                            .font_size(12.0)
                            .foreground(TEXT_SECONDARY)
                            .width(44.0),
                        {
                            let on_change = cb_bold.clone();
                            let base = style.clone();
                            ToggleSwitch::new()
                                .is_on(style.bold)
                                .on_toggled(Callback::new(move |on: bool| {
                                    let mut s = base.clone();
                                    s.bold = on;
                                    on_change.call(s);
                                }))
                        },
                    )),
                // 阴影
                Self::style_slider_row(
                    "阴影",
                    0.0,
                    8.0,
                    0.5,
                    style.shadow_depth,
                    |v| format!("{v:.1}"),
                    {
                        let on_change = cb_shadow.clone();
                        let base = style.clone();
                        move |v| {
                            let mut s = base.clone();
                            s.shadow_depth = v;
                            on_change.call(s);
                        }
                    },
                ),
                // 底部位置
                Self::style_slider_row(
                    "位置",
                    0.0,
                    240.0,
                    4.0,
                    style.margin_vertical as f64,
                    |v| format!("{v:.0}"),
                    {
                        let on_change = cb_pos.clone();
                        let base = style.clone();
                        move |v| {
                            let mut s = base.clone();
                            s.margin_vertical = v.round() as i32;
                            on_change.call(s);
                        }
                    },
                ),
                // 底部按钮：重置默认 / 关闭
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(8.0)
                    .children((reset_btn, close2_btn)),
            ));
        Border::new()
            .corner_radius(10.0)
            .background(POPUP_BG)
            .width(300.0)
            .content(content)
    }

    /// 字幕文本色自定义选择子视图：拖动色相/饱和度/明度或输 HEX 即时应用
    /// （字幕实时变色）；"完成/✕"关闭回到样式面板。
    /// 弹幕无全局颜色（数据自带）不做选择。
    fn color_picker_view(
        style: &crate::prefs::subtitle::SubtitleStyle,
        on_change: Callback<crate::prefs::subtitle::SubtitleStyle>,
        on_close: Callback<()>,
    ) -> View {
        // 当前文本色（0xRRGGBBAA）→ Color（新版 `Color { a, r, g, b }` 字面量）；
        // 取色器为 `ColorPicker::new().color(c).on_color_changed(|c: Color| ..)`
        // （回调收到 `Color`，字段直读）。
        let rgba = style.primary_color_rgba;
        let argb = Color {
            a: (rgba & 0xff) as u8,
            r: ((rgba >> 24) & 0xff) as u8,
            g: ((rgba >> 16) & 0xff) as u8,
            b: ((rgba >> 8) & 0xff) as u8,
        };
        let reset_btn: View = Button::new()
            .on_click(Callback::new({
                let on_change = on_change.clone();
                move |_: ()| { on_change.call(crate::prefs::subtitle::SubtitleStyle::default()); }
            }))
            .content("重置");
        let done_btn: View = Button::new()
            .on_click(Callback::new({
                let on_close = on_close.clone();
                move |_: ()| { on_close.call(()); }
            }))
            .content("完成");
        let picker: View = ColorPicker::new()
            .color(argb)
            .on_color_changed(Callback::new({
                let on_change = on_change.clone();
                let base = style.clone();
                move |c: Color| {
                    let mut s = base.clone();
                    s.primary_color_rgba = ((c.r as u32) << 24)
                        | ((c.g as u32) << 16)
                        | ((c.b as u32) << 8)
                        | (c.a as u32);
                    on_change.call(s);
                }
            }))
            .into();
        Border::new()
            .corner_radius(10.0)
            .background(POPUP_BG)
            .padding(Thickness::uniform(14.0))
            .content(
                StackPanel::new()
                    .spacing(10.0)
                    .children((
                        StackPanel::new()
                            .orientation(Orientation::Horizontal)
                            .spacing(4.0)
                            .vertical_alignment(VerticalAlignment::Center)
                            .children((
                                crate::ui::kit::text_block("字幕颜色")
                                    .font_size(13.0)
                                    .font_weight(FontWeight::BOLD),
                                crate::ui::kit::text_block("").width(140.0),
                                Button::new()
                                    .on_click(Callback::new({
                                        let on_close = on_close.clone();
                                        move |_: ()| { on_close.call(()); }
                                    }))
                                    .content("✕"),
                            )),
                        picker,
                        StackPanel::new()
                            .orientation(Orientation::Horizontal)
                            .spacing(8.0)
                            .children((reset_btn, done_btn)),
                    )),
            )
    }

    /// 弹幕样式调节面板（控制条"弹幕样式"按钮弹出）：字号 / 透明度 / 描边 /
    /// 阴影。B站弹幕无全局颜色（每条弹幕颜色由数据自带），样式只覆盖外观。
    /// 调节即时触发 `on_change`（调用方接住：排队 `PlayerMsg::SetDanmakuStyle` →
    /// 写播放器 + 持久化 + 更新渲染状态）。
    /// Erika `set_danmaku_config` 增量应用：字号变化 Layout 重建、透明/描边
    /// PaintOnly 刷新、相同配置零开销。
    fn danmaku_style_panel(
        style: &crate::prefs::danmaku::DanmakuStyle,
        on_change: Callback<crate::prefs::danmaku::DanmakuStyle>,
        on_close: Callback<()>,
    ) -> View {
        // 阴影样式下拉：无/柔和/中等/强（对应 Erika DanmakuShadowStyle code 0-3）
        // `ComboBox` 条目走 `.items_source(..)`；`selected_index` 是 `usize` 的
        // `Option`（clamp 保证 0..=3）；`on_selection_changed` 回调
        // `Option<usize>` → 用 `filter(0..=3)` 保住旧的 `(0..=3).contains` 守卫。
        let shadow_items: [&str; 4] = ["无", "柔和", "中等", "强"];
        let shadow_idx = style.shadow.clamp(0, 3) as usize;
        let shadow_combo: View = ComboBox::new()
            .items_source(shadow_items)
            .selected_index(Some(shadow_idx))
            .on_selection_changed(Callback::new({
                let on_change = on_change.clone();
                let base = style.clone();
                move |idx: Option<usize>| {
                    if let Some(i) = idx.filter(|i| (0..=3).contains(i)) {
                        let mut s = base.clone();
                        s.shadow = i as i32;
                        on_change.call(s);
                    }
                }
            }))
            .into();

        let close_btn: View = Button::new()
            .on_click(Callback::new({
                let on_close = on_close.clone();
                move |_: ()| { on_close.call(()); }
            }))
            .content("✕");
        let reset_btn: View = Button::new()
            .on_click(Callback::new({
                let on_change = on_change.clone();
                move |_: ()| { on_change.call(crate::prefs::danmaku::DanmakuStyle::default()); }
            }))
            .content("重置");
        let close2_btn: View = Button::new()
            .on_click(Callback::new({
                let on_close = on_close.clone();
                move |_: ()| { on_close.call(()); }
            }))
            .content("关闭");

        let content = StackPanel::new()
            .spacing(10.0)
            .children((
                // 标题行：弹幕样式 + 关闭按钮
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(4.0)
                    .vertical_alignment(VerticalAlignment::Center)
                    .children((
                        crate::ui::kit::text_block("弹幕样式")
                            .font_size(13.0)
                            .font_weight(FontWeight::BOLD),
                        crate::ui::kit::text_block("").width(140.0),
                        close_btn,
                    )),
                // 字号（CSS px，Erika 默认 30）
                Self::style_slider_row(
                    "字号",
                    12.0,
                    60.0,
                    1.0,
                    style.font_size,
                    |v| format!("{v:.0}"),
                    {
                        let on_change = on_change.clone();
                        let base = style.clone();
                        move |v| {
                            let mut s = base.clone();
                            s.font_size = v.round();
                            on_change.call(s);
                        }
                    },
                ),
                // 透明度
                Self::style_slider_row(
                    "透明",
                    0.1,
                    1.0,
                    0.05,
                    style.opacity,
                    |v| format!("{:.0}%", v * 100.0),
                    {
                        let on_change = on_change.clone();
                        let base = style.clone();
                        move |v| {
                            let mut s = base.clone();
                            s.opacity = v;
                            on_change.call(s);
                        }
                    },
                ),
                // 描边
                Self::style_slider_row(
                    "描边",
                    0.0,
                    4.0,
                    0.5,
                    style.outline_width,
                    |v| format!("{v:.1}"),
                    {
                        let on_change = on_change.clone();
                        let base = style.clone();
                        move |v| {
                            let mut s = base.clone();
                            s.outline_width = v;
                            on_change.call(s);
                        }
                    },
                ),
                // 阴影（无/柔和/中等/强）
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(8.0)
                    .vertical_alignment(VerticalAlignment::Center)
                    .children((
                        crate::ui::kit::text_block("阴影")
                            .font_size(12.0)
                            .foreground(TEXT_SECONDARY)
                            .width(44.0),
                        shadow_combo,
                    )),
                // 底部按钮：重置默认 / 关闭
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(8.0)
                    .children((reset_btn, close2_btn)),
            ));
        Border::new()
            .corner_radius(10.0)
            .background(POPUP_BG)
            .width(300.0)
            .padding(Thickness::uniform(14.0))
            .content(content)
    }

    /// 发弹幕弹窗输入：输入框 + 发送/取消（浮在控制条上方）。
    /// Enter 发送：加速键挂在容器 Grid 上，仅弹窗挂载（打开）时生效，
    /// 关闭即卸载不拦截其他输入。发送成功由 `send_danmaku` 内收起弹窗。
    ///
    /// 新版 API 对照（迁移要点，非能力缺口）：
    /// - `KeyboardAccelerator::new(VirtualKey::Enter, ..)` →
    ///   `KeyAccelerator::new(AcceleratorKey::Enter, AcceleratorModifiers::None, ..)`
    ///   包成 `KeyAccelerators::new([..])` 挂到 `Grid::key_accelerators`（只有 Grid 有）。
    /// - `Button::subtle()` → 用 `ButtonStyle::Subtle` 的 `.style(..)`。
    /// - `MutationState` 换成本地 `ReqState`；`Loading` → `.is_enabled(false)`。
    /// - 输入框**非受控**（同 live_window.rs 的弹幕输入框）：打字只写组件
    ///   `danmaku_input`（`DanmakuTyped`，不触发重渲染/不打断 IME），key 只在
    ///   "输入已被发送清空"（`danmaku_input_rev` 自增）时变化 → `KeyedView`
    ///   换 key 触发 reconciler 重建空框。
    ///   不要做成每敲一个字就换 key 的受控输入框：那会每帧重建 TextBox，打断
    ///   中文输入法候选与焦点。
    fn danmaku_input_panel(&self, cx: &mut ViewContext<Self>) -> View {
        let btn_text = match &self.danmaku_send_state {
            ReqState::Loading => "发送中…".to_string(),
            ReqState::Error(_) => "发送失败，重试".to_string(),
            _ => "发送".to_string(),
        };
        let loading = matches!(self.danmaku_send_state, ReqState::Loading);
        // key **必须与输入内容无关**：旧实现用"空/非空"造 key（末位 0/1），
        // 用户敲下第一个字符后下一次重渲染（播放中每 500ms 必有一次）key 就从
        // 0 变 1 → KeyedView 重建 TextBox → 焦点与 IME 候选一起丢（"敲第一个字
        // 就丢焦点"的根因）。版本号只在发送清空时 +1：重建时机与旧意图一致，
        // 打字期间 key 恒定。
        let input_key = format!("danmaku-input-{}", self.danmaku_input_rev);

        let input: View = View::keyed_fragment([KeyedView::new(
            input_key,
            TextBox::new()
                .placeholder_text("发个友善的弹幕见证当下…")
                // 输入回调：写 `danmaku_input` 由 update 的 DanmakuTyped 承担
                // （旧 on_danmaku_typed 闭包）。
                .on_text_changed(cx.callback(|s: String| PlayerMsg::DanmakuTyped(s)))
                .width(320.0),
        )]);
        // 内边距直接给 `StackPanel`（`StackPanel::padding` 在新版可用），
        // 不必再套一层 Border 只为了撑内边距。
        let row: View = StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(8.0)
            .padding(Thickness::uniform(10.0))
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .children((
                input,
                Button::new()
                    // 旧 `on_send` 闭包 = 读 danmaku_input + 写 pending + req+1；
                    // 新版 `send_danmaku` 已实现同一套（乐观回显 + 清输入 + 收弹窗）
                    // → 直接 `cx.message(PlayerMsg::SendDanmaku)`。
                    .is_enabled(!loading)
                    .on_click(cx.message(PlayerMsg::SendDanmaku))
                    .content(btn_text),
                // 旧 `button("取消").subtle()` → `ButtonStyle::Subtle`
                Button::new()
                    .style(ButtonStyle::Subtle)
                    .on_click(cx.message(PlayerMsg::SetDanmakuInputOpen(false)))
                    .content("取消"),
            ));
        // Enter 加速键：`key_accelerators` 只有 `Grid` 有 → 外层套一个单格 Grid
        //（visual 上等价：Grid 不引入内边距/间距，Border 直接填满该格）。
        let panel: View = Border::new()
            .background(Color {
                a: 235,
                r: 0x1a,
                g: 0x1c,
                b: 0x22,
            })
            .corner_radius(6.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .content(row);
        Grid::new()
            .rows([GridLength::Star(1.0)])
            .columns([GridLength::Star(1.0)])
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .key_accelerators(KeyAccelerators::new([KeyAccelerator::new(
                AcceleratorKey::Enter,
                AcceleratorModifiers::None,
                cx.message(PlayerMsg::SendDanmaku),
            )]))
            .children((panel,))
    }

// ============================================================================
// _port_b.rs —— PlayerWindow 右侧栏 / 信息区 / 评论区 UI 迁移产出（子任务 B）
//
// 本文件内容整体属于 `impl PlayerWindow { .. }` 内部（**不要**再包 impl 头），
// 由父任务合并进 `src/player_window.rs`。文件里除「辅助自由函数」一节外，
// 其余全部是 `PlayerWindow` 的方法。
//
// 旧 → 新 API 要点（迁移时逐条落实）：
// - `Element` → `View`；`Element::Empty` → `View::empty()`。
// - `vstack/grid/hstack` → `StackPanel::new().children(..)` /
//   `Grid::new().children(..)` / `StackPanel::new().orientation(Horizontal)..`。
// - `border(child)` → `Border::new()...content(child)`（`.content()` 必须最后调用）。
// - `on_tapped(cb)` 仍在（Border/Grid/StackPanel/Button/Image/TextBlock 都有
//   Tapped 路由事件，按下与抬起在同一元素内才触发）→ 可点卡片/行/胶囊优先用
//   `Border::new()...on_tapped(cb)`；需要按下即响应或要指针坐标时才用
//   `on_pointer_released(move |_info: PointerEventInfo| ..)`。
// - `Button` 有 `background`/`foreground`/`padding`/`resource_overrides`（无
//   `corner_radius`/`border_thickness` 这类 Border 专属属性 → 圆角/描边走
//   `resource_overrides` 里的 `ControlCornerRadius` / `ButtonBorderBrush`）；
//   `Button::style(ButtonStyle::Accent/Subtle)` 承接旧的 `.accent()/.subtle()`。
// - 动态集合不能传 `Vec` 给 `children()` → `.keyed_children(iter.map(|(k, v)| (k, v)))`。
// - `Image::new_with_uri(u)` → `Image::new().source(u)`（返回 `Result<Image>`）。
// - `MutationState` → `ReqState<T>`（`is_success()` / `is_loading()` / `error()`）。
// - `.bold()` → `.font_weight(FontWeight::BOLD)`；`.wrap()` → `.text_wrapping(TextWrapping::Wrap)`；
//   `.selectable()` → `.is_text_selection_enabled(true)`。
// - `Thickness { left, top, right, bottom }` → `Thickness::new(l, t, r, b)`。
//
// ⚠️ 本文件**不**定义 `PlayerUiData`（由 `player_window.rs` 顶部提供，
// 由 `render_body` 构建后以 `&PlayerUiData` 传入）。本文件只读它的字段。
// ============================================================================

// ===================== impl PlayerWindow：信息区 / 右侧栏 =====================

/// 信息区：UP主（真实头像 + 关注按钮）、操作栏、简介。
///
/// 返回 `(操作栏, 浮窗层)`：浮窗层由调用方放在**左列顶层**（覆盖视频 + 操作栏），
/// 见文件末尾 `popup_layer` 的注释。两层的 grid 定位由调用点用 `positioned(..)`
/// 施加（`View` 上没有 `grid_row` / `grid_column`）。
fn info_section(
    &self,
    cx: &mut ViewContext<Self>,
    data: &PlayerUiData,
) -> (View, View) {
    // 详情缺失（首帧/加载中/失败）：信息区无可渲染内容 → 两个空层。
    // 详情到达后 `update` 会重渲染，这里不必做占位（旧实现 detail 是必传参数，
    // 新版 `PlayerUiData.detail` 是 `Option` 快照）。
    let Some(detail) = data.detail.as_ref() else {
        return (View::empty(), View::empty());
    };
    // 是否已登录：未登录时禁用所有账户操作按钮（点赞/投币/收藏/分享/稍后再看/关注），
    // 避免点了才报"未登录"。登录后按钮立即可用。
    let logged_in = crate::api::auth::is_logged_in();
    // UP主头像：真实 up_face 圆形。Border 圆角会裁剪 Image 子内容（首页封面
    // 圆角已验证），radius=18 即完整圆形。face 缺失时回退灰色占位圆。
    // 旧 `.decode_width(96)`：新版 `Image::decode_width(96)` 同样只解码 96px
    //（头像显示 36px，2x 余量即可，避免整图解码）。
    //
    // 浮窗锚点：浮窗打开瞬间的按钮水平位置（估算 x）缓存在组件字段
    // `PlayerWindow::popup_anchor_x: Rc<Cell<(f64, f64)>>`（旧实现是
    // `cx.use_ref((0.0, 0.0))`）——浮窗打开期间按钮文案变化（如"收藏中…"→
    // "★ 已收藏"）不影响浮窗水平定位（避免跳动）；关闭时不清，下次打开重新记录。
    let face: View = if detail.up_face.is_empty() {
        Border::new()
            .width(36.0)
            .height(36.0)
            .background(TEXT_SECONDARY)
            .corner_radius(18.0)
            .content(View::empty())
    } else {
        Border::new()
            .width(36.0)
            .height(36.0)
            .corner_radius(18.0)
            .content(
                Image::new()
                    .source(detail.up_face.clone())
                    .map(|img| {
                        // 头像显示 36px：只解码 96px（2x 余量），避免整图解码。
                        img.decode_width(96)
                            .stretch(Stretch::UniformToFill)
                            .width(36.0)
                            .height(36.0)
                            .into()
                    })
                    .unwrap_or_else(|_| View::empty()),
            )
    };
    // UP主行：头像 + 名字/统计 靠左，关注按钮靠右（grid 两列，中间 Star 弹性）。
    // 参考 B 站播放页：名字下是简介/统计，右侧是关注。整个头像+名字区域可点击
    // → 打开 UP 主空间窗口（user.space_info + 投稿列表）。
    //
    // ⚠️ 新 reactor 只在**具体控件类型**上开放 `grid_column` 等修饰：旧写法的
    // `hstack(..).on_tapped(..)` 返回 `Element`，不能再设 grid 位置 → 改为
    // `Border` 承载点击 + `grid_column(0)`（项目内 ui/search.rs 同款做法）。
    let up_mid = detail.up_mid;
    let up_row = Grid::new()
        .columns([GridLength::Auto, GridLength::Star(1.0)])
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .children((
            Border::new()
                .grid_column(0)
                .horizontal_alignment(HorizontalAlignment::Left)
                .on_pointer_released(move |_info: PointerEventInfo| {
                    crate::window::up::open_up_window(up_mid)
                })
                .content(
                    StackPanel::new()
                        .orientation(Orientation::Horizontal)
                        .spacing(8.0)
                        .horizontal_alignment(HorizontalAlignment::Left)
                        .children((
                            face,
                            StackPanel::new()
                                .spacing(2.0)
                                .horizontal_alignment(HorizontalAlignment::Left)
                                .children((
                                    crate::ui::kit::text_block(&detail.up_name)
                                        .font_size(14.0)
                                        .font_weight(FontWeight::BOLD)
                                        .foreground(TEXT_PRIMARY),
                                    crate::ui::kit::caption(format!(
                                        "{}播放 · {}弹幕",
                                        fmt_count(detail.view),
                                        fmt_count(detail.danmaku)
                                    ))
                                    .foreground(TEXT_SECONDARY),
                                    // 第二行：发布时间 + 实时在线人数（x/player/online/total）
                                    crate::ui::kit::caption(format!(
                                        "{} 发布 · {} 人正在看",
                                        fmt_pubdate(detail.pubdate),
                                        fmt_count(detail.online)
                                    ))
                                    .foreground(TEXT_SECONDARY),
                                    // 旧 `.selectable()` → `is_text_selection_enabled(true)`
                                    //（AV/BV 号可选中复制，方便分享/排查）
                                    crate::ui::kit::text_block(format!(
                                        "AV{} · {}",
                                        detail.aid, detail.bvid
                                    ))
                                    .font_size(11.0)
                                    .is_text_selection_enabled(true)
                                    .foreground(TEXT_SECONDARY),
                                )),
                        )),
                ),
            // 关注/已关注（真实账号接口；操作中/失败反馈到文字）
            // 旧 `.accent()`（仅"未关注"时高亮）→ `Button::style(ButtonStyle::Accent)`
            // （未关注走高亮样式，已关注回落到默认样式），高亮语义保持不变。
            {
                let follow_label: String = match &self.follow_state {
                    ReqState::Loading => "操作中…".to_string(),
                    ReqState::Error(e) => err_summary(e),
                    _ if self.followed => "已关注".to_string(),
                    _ => "＋ 关注".to_string(),
                };
                let mut follow_btn = Button::new().style(if self.followed {
                    ButtonStyle::Default
                } else {
                    ButtonStyle::Accent
                });
                follow_btn = follow_btn
                    .grid_column(1)
                    .horizontal_alignment(HorizontalAlignment::Right)
                    .vertical_alignment(VerticalAlignment::Center)
                    .is_enabled(logged_in)
                    .on_click(cx.message(PlayerMsg::ToggleFollow));
                follow_btn.content(follow_label)
            },
        ));

    // 收藏到收藏夹面板（fav_open 时展开在操作栏下方）
    // has_fav（relation 查询已收藏）时按钮文案带"已收藏"，配合下方 accent 高亮
    let fav_btn_label = match &self.fav_add_state {
        ReqState::Loading => "收藏中…".to_string(),
        ReqState::Error(e) => err_summary(e),
        _ if self.has_fav => format!("★ 已收藏 {}", fmt_count(detail.favorite)),
        _ => format!("⭐ {}", fmt_count(detail.favorite)),
    };
    // 收藏浮窗内容（居中模态显示；参考 PiliPlus showFavBottomSheet + FavPanel）。
    // 打开时由下方 popup_overlay 承载，不再在操作栏下方展开占位区域。
    let fav_popup_content = {
        let mut rows: Vec<View> = Vec::new();
        rows.push(
            crate::ui::kit::text_block("收藏到收藏夹")
                .font_size(14.0)
                .font_weight(FontWeight::BOLD)
                .foreground(TEXT_PRIMARY)
                .into(),
        );
        // 加载中/失败/有列表三分支：加载态用渲染快照 `data.fav_loading`
        //（旧 `fav_load_state` 的等价物），失败原因仍取组件字段 `fav_state`
        //（快照里没有错误字符串）。
        if data.fav_loading {
            rows.push(
                crate::ui::kit::text_block("加载收藏夹中…")
                    .foreground(TEXT_SECONDARY)
                    .font_size(13.0)
                    .into(),
            );
        } else if let ReqState::Error(e) = &self.fav_state {
            rows.push(
                crate::ui::kit::text_block(format!("加载失败: {}", e.trim()))
                    .foreground(TEXT_SECONDARY)
                    .font_size(13.0)
                    .into(),
            );
        } else {
            // 收藏夹列表读取：Arc<Mutex<..>> 先取锁再克隆（锁不跨渲染分支持有）
            let folders: Vec<FavFolderModel> = {
                let guard = self.fav_folders.lock().unwrap();
                guard.clone()
            };
            // ⚠️ 每条收藏夹是一个 `Button`（新库无 MenuFlyout 便捷封装）；
            // keyed 子视图按收藏夹 id 复用（列表长度/顺序可能变）。
            let folder_rows: Vec<(String, View)> = folders
                .into_iter()
                .map(|f| {
                    let mid = f.id;
                    (
                        format!("fav-{mid}"),
                        Button::new()
                            .horizontal_alignment(HorizontalAlignment::Stretch)
                            .on_click(cx.callback(move |_| PlayerMsg::AddFav(mid)))
                            .content(format!("📂 {}", f.title)),
                    )
                })
                .collect();
            if folder_rows.is_empty() {
                rows.push(
                    crate::ui::kit::text_block("暂无收藏夹")
                        .foreground(TEXT_SECONDARY)
                        .font_size(13.0)
                        .into(),
                );
            } else {
                rows.push(
                    StackPanel::new()
                        .spacing(8.0)
                        .horizontal_alignment(HorizontalAlignment::Stretch)
                        .keyed_children(folder_rows),
                );
            }
        }
        rows.push(
            Button::new()
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .on_click(cx.message(PlayerMsg::FavLoad))
                .content("↻ 刷新收藏夹"),
        );
        // ⚠️ 新版 `Button` 无 `font_size`（全库只有 TextBlock/RichTextBlock 有）
        // → "↻ 刷新收藏夹" 保持默认字号。
        // 内边距直接给 `StackPanel`（`StackPanel::padding` 可用）。
        Border::new()
            .corner_radius(8.0)
            .background(POPUP_BG)
            .width(240.0) // 固定宽度，浮窗尺寸稳定
            .content(
                StackPanel::new()
                    .spacing(8.0)
                    .padding(Thickness::uniform(12.0))
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .keyed_children(
                        rows.into_iter()
                            .enumerate()
                            .map(|(i, v)| (format!("fav-row-{i}"), v)),
                    ),
            )
    };

    // 分享浮窗内容（居中模态显示；参考 PiliPlus actionShareVideo showDialog +
    // SimpleDialog 列表项）。本地操作反馈到浮窗内文字。
    let share_popup_content = {
        let mut rows: Vec<View> = Vec::new();
        rows.push(
            crate::ui::kit::text_block("分享")
                .font_size(14.0)
                .font_weight(FontWeight::BOLD)
                .foreground(TEXT_PRIMARY)
                .into(),
        );
        for (label, act) in [
            ("📋 复制链接", ShareAction::CopyLink),
            ("🕐 精确分享（当前时间）", ShareAction::CopyPrecise),
            ("📄 复制标题+链接", ShareAction::CopyText),
            ("🌐 浏览器打开", ShareAction::OpenBrowser),
        ] {
            // ⚠️ `Button` 无 `font_size` → 分享项保持默认字号。
            rows.push(
                Button::new()
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .on_click(cx.callback(move |_| PlayerMsg::ShareAction(act)))
                    .content(label),
            );
        }
        if let Some(fb) = &self.share_feedback {
            rows.push(
                crate::ui::kit::text_block(fb)
                    .foreground(TEXT_SECONDARY)
                    .font_size(12.0)
                    .into(),
            );
        }
        Border::new()
            .corner_radius(8.0)
            .background(POPUP_BG)
            .width(240.0) // 固定宽度，浮窗尺寸稳定
            .content(
                Border::new().padding(Thickness::uniform(12.0)).content(
                    StackPanel::new()
                        .spacing(8.0)
                        .horizontal_alignment(HorizontalAlignment::Stretch)
                        .keyed_children(
                            rows.into_iter()
                                .enumerate()
                                .map(|(i, v)| (format!("share-row-{i}"), v)),
                        ),
                ),
            )
    };

    // ---- 浮窗层：锚定在收藏/分享按钮上方的浮窗 + 点击关闭遮罩 ----
    // 旧实现是全屏居中模态（透明 CARD_BG → "寂寞"空窗）。改为：浮窗内容
    // 不透明底板（POPUP_BG），Bottom 对齐到 info_section 底部 + margin_bottom
    // 使浮窗底贴在按钮上方（高度自适应向上展开，溢出到视频区由 Grid 不裁剪
    // 承载）；遮罩负 margin 扩大覆盖到上方视频区，点击关闭。浮窗与遮罩都在
    // 同一 grid：遮罩(z 中) 高于操作栏、浮窗(z 高) 高于遮罩可交互。
    let popup_mask: View = if self.share_open || self.fav_open {
        // 点击关闭遮罩：旧实现只有一个 `on_close_popup`（同时关收藏 + 分享）；
        // 新版没有"关全部浮窗"的消息 → 两个浮窗各自发自己的关闭消息
        //（`SetShareOpen(false)` / `ToggleFav`），点空白处两个面板都会收起。
        let mask_sender = cx.sender();
        let mask_share_open = self.share_open;
        let mask_fav_open = self.fav_open;
        // 遮罩用 Border + on_pointer_released，不用 Button：WinUI Button 有
        // PointerOver 视觉状态，鼠标移到遮罩（浮窗外视频区）会整体变亮；
        // Border 无 hover 视觉，点击关闭用指针释放事件（on_tapped 也可用，
        // 这里保持与遮罩"按下即关"的手感一致）。
        Border::new()
            .background(Color {
                a: 60,
                r: 0x00,
                g: 0x00,
                b: 0x00,
            })
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Stretch)
            .on_pointer_released(move |_info: PointerEventInfo| {
                if mask_share_open {
                    mask_sender.send(PlayerMsg::SetShareOpen(false));
                }
                if mask_fav_open {
                    mask_sender.send(PlayerMsg::ToggleFav);
                }
            })
            .content(View::empty())
    } else {
        View::empty()
    };

    // 按钮水平位置（估算 x）：like/coin/fav 宽 + 累计 spacing（操作栏无 padding）。
    let like_w = est_btn_w(&format!("👍 {}", fmt_count(detail.like)));
    let coin_w = est_btn_w(&format!("投币 {}", fmt_count(detail.coin)));
    let fav_w = est_btn_w(&fav_btn_label);
    let cur_fav_x = like_w + coin_w + 16.0; // +2×spacing(8)
    let cur_share_x = like_w + coin_w + fav_w + 24.0; // +3×spacing(8)

    // 浮窗垂直锚点：浮窗层 grid_row_span(2) 覆盖整个左列，浮窗 Bottom 对齐
    // 左列底部 + margin_bottom = INFO_AREA_H - 40。按钮距左列底 = player_area
    // 高 + 12(spacing) + INFO_AREA_H - (player_area 高 + 60) = INFO_AREA_H - 48，
    // player_area 高恰好抵消 → margin_bottom 与 player_area 高无关。
    // 浮窗底 = 按钮顶 - 8，高度自适应向上展开（完全在左列内，不被裁剪）。
    let popup_anchor_bottom = INFO_AREA_H - 40.0;
    // ⚠️ `fav_popup_content` 是具体类型 `Border`，而 if-else 另一分支是
    // `View::empty()` → 两分支类型必须统一：套一层**无视觉 `Border`** 顺带承载
    // Bottom 对齐 + margin 定位（`Border` 才有 `margin`/对齐 API），两分支都是 `View`。
    let fav_floating: View = if self.fav_open {
        Border::new()
            .vertical_alignment(VerticalAlignment::Bottom)
            .horizontal_alignment(HorizontalAlignment::Left)
            .margin(Thickness::new(
                // 打开瞬间缓存的按钮 x（见按钮 on_click），避免收藏状态文案
                // 变化（"收藏中…"→"★ 已收藏"）导致浮窗水平跳动
                self.popup_anchor_x.get().0,
                0.0,
                0.0,
                popup_anchor_bottom,
            ))
            .content(fav_popup_content)
    } else {
        View::empty()
    };
    let share_floating: View = if self.share_open {
        Border::new()
            .vertical_alignment(VerticalAlignment::Bottom)
            .horizontal_alignment(HorizontalAlignment::Left)
            .margin(Thickness::new(
                self.popup_anchor_x.get().1,
                0.0,
                0.0,
                popup_anchor_bottom,
            ))
            .content(share_popup_content)
    } else {
        View::empty()
    };

    let action_bar = Grid::new()
        .rows([GridLength::Star(1.0)])
        .columns([GridLength::Star(1.0)])
        .children((
            StackPanel::new()
                .spacing(12.0)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .children((
                    up_row,
                    StackPanel::new()
                        .orientation(Orientation::Horizontal)
                        .spacing(8.0)
                        .children((
                            // 点赞：has_like（relation 查询）→ accent 高亮；点击 toggle（取消赞）
                            {
                                let mut like_btn = Button::new().style(if self.has_like {
                                    ButtonStyle::Accent
                                } else {
                                    ButtonStyle::Default
                                });
                                like_btn = like_btn
                                    .is_enabled(logged_in)
                                    // `on_click` 收 `Callback<()>`（无参事件），
                                    // 映射闭包必须自带动作：
                                    .on_click(
                                        cx.callback(|_: ()| PlayerMsg::Action(PlayAction::Like)),
                                    );
                                like_btn.content(action_btn_label(
                                    PlayAction::Like,
                                    &self.action_req,
                                    &self.action_state,
                                    format!("👍 {}", fmt_count(detail.like)),
                                ))
                            },
                            // 投币：has_coin → accent 高亮（已投过币）
                            {
                                let mut coin_btn = Button::new().style(if self.has_coin {
                                    ButtonStyle::Accent
                                } else {
                                    ButtonStyle::Default
                                });
                                coin_btn = coin_btn
                                    .is_enabled(logged_in)
                                    .on_click(
                                        cx.callback(|_: ()| PlayerMsg::Action(PlayAction::Coin)),
                                    );
                                coin_btn.content(action_btn_label(
                                    PlayAction::Coin,
                                    &self.action_req,
                                    &self.action_state,
                                    format!("投币 {}", fmt_count(detail.coin)),
                                ))
                            },
                            // 收藏到收藏夹：点击展开面板选收藏夹（真实接口 VideoFavoriteParams）
                            {
                                // 记录按钮水平位置（估算 x）供浮窗锚定 + 排队 ToggleFav。
                                // 新版一个 `Button` 只能挂一个 `on_click`，而锚点写入
                                // （`Rc<Cell>`，闭包是 `Fn` 只能共享访问）与消息排队必须
                                // 在同一回调里完成 → 先把 `cx.sender()` 取出来，闭包内
                                // `sender.send(..)` 自行排队（等价旧 `on_click` 里
                                // `anchor.borrow_mut().0 = fx; on()` 两句）。
                                let fav_anchor = self.popup_anchor_x.clone();
                                let mut fav_btn = Button::new().style(if self.has_fav {
                                    ButtonStyle::Accent
                                } else {
                                    ButtonStyle::Default
                                });
                                fav_btn = fav_btn.is_enabled(logged_in).on_click(
                                    cx.callback(move |_: ()| {
                                        let (_, sy) = fav_anchor.get();
                                        fav_anchor.set((cur_fav_x, sy));
                                        PlayerMsg::ToggleFav
                                    }),
                                );
                                fav_btn.content(fav_btn_label)
                            },
                            // 分享：本地弹窗（复制链接/精确分享/浏览器打开），无需登录
                            // 同样先记录按钮 x 再开合面板（旧实现两句话，新版合一）。
                            {
                                let share_anchor = self.popup_anchor_x.clone();
                                let share_open = self.share_open;
                                Button::new()
                                    .on_click(cx.callback(move |_: ()| {
                                        let (sx, _) = share_anchor.get();
                                        share_anchor.set((sx, cur_share_x));
                                        PlayerMsg::SetShareOpen(!share_open)
                                    }))
                                    .content(if share_open {
                                        "分享 ▾".to_string()
                                    } else {
                                        format!("🔗 {}", fmt_count(detail.share))
                                    })
                            },
                            // 稍后再看：真实接口（historytoview add_toview）；mutation 状态反馈
                            Button::new()
                                .is_enabled(logged_in)
                                .on_click(cx.message(PlayerMsg::Toview))
                                .content(match &self.toview_state {
                                    ReqState::Loading => "稍后再看…".to_string(),
                                    s if s.is_success() => "✓ 已加入".to_string(),
                                    ReqState::Error(e) => err_summary(e),
                                    _ => "📌 稍后再看".to_string(),
                                }),
                        )),
                    // 合集已并入右侧面板"合集"tab（竖直列表，条件显示）——此处不再放横条
                    // 简介：固定高度 + 内部滚动。简介特别长时不撑爆左列 → 视频区域始终固定
                    // （PlayArea 在 grid Star 行，简介在 Auto 行；Auto 行高度锁死就不会挤压播放器）。
                    Border::new()
                        .corner_radius(8.0)
                        .background(CARD_BG)
                        .padding(Thickness::uniform(12.0))
                        .horizontal_alignment(HorizontalAlignment::Stretch)
                        .content(
                            ScrollViewer::new()
                                .height(DESC_AREA_HEIGHT)
                                .horizontal_alignment(HorizontalAlignment::Stretch)
                                .vertical_scroll_bar_visibility(ScrollBarVisibility::Auto)
                                .content(
                                    crate::ui::kit::text_block(if detail.desc.is_empty() {
                                        "该视频暂无简介"
                                    } else {
                                        &detail.desc
                                    })
                                    .text_wrapping(TextWrapping::Wrap)
                                    // 鼠标选中复制（旧 `.selectable()` → 新库改名）
                                    .is_text_selection_enabled(true)
                                    .foreground(TEXT_PRIMARY)
                                    .font_size(13.0)
                                    .horizontal_alignment(HorizontalAlignment::Stretch),
                                ),
                        ),
                )),
        ));

    // 浮窗层：grid_row_span(2) 覆盖整个左列（视频 + 操作栏）。遮罩填满点击
    // 关闭；浮窗 Bottom 对齐左列底部锚定按钮上方。z：浮窗 > 遮罩 > 视频/操作栏。
    // 必须放左列顶层：在 info_section（INFO_AREA_H 高）内 Bottom 对齐 + 大
    // margin_bottom 时，Arrange 可用高度只剩 INFO_AREA_H - margin_bottom = 40px，
    // 浮窗被压到只剩标题（用户反馈的现象）；左列顶层可用空间是整个左列。
    let popup_layer = Grid::new()
        .rows([GridLength::Star(1.0)])
        .columns([GridLength::Star(1.0)])
        .children((
            popup_mask,
            if self.fav_open {
                fav_floating
            } else if self.share_open {
                share_floating
            } else {
                View::empty()
            },
        ));

    // 两层的 grid 定位由调用点用 `positioned(..)` 施加（`View` 上没有 grid 修饰）。
    (action_bar.into(), popup_layer.into())
}

/// 右侧 tab 面板：相关视频 / 评论 / 播放列表 / 合集。tab 头 + 内容容器填满右列高度。
///
/// 列定位（`.grid_column(1)`）由调用点用 `positioned(..)` 施加。
fn side_panel(
    &self,
    cx: &mut ViewContext<Self>,
    data: &PlayerUiData,
) -> View {
    // 详情里的分P / 合集（详情缺失时退化为空 → tab 条件隐藏 + 相关视频回落）
    let pages: Vec<PageModel> = data
        .detail
        .as_ref()
        .map(|d| d.pages.clone())
        .unwrap_or_default();
    let collection = data.detail.as_ref().and_then(|d| d.collection.clone());
    let active = self.active_tab;
    let content: View = if active == 0 {
        self.related_list(cx, data)
    } else if active == 1 {
        self.comment_section(cx, data)
    } else if active == 3 {
        // 合集 tab：仅在视频属于合集时可达（tab 头按条件渲染）
        match collection.as_ref() {
            Some(_) => self.collection_list(cx, data),
            None => self.related_list(cx, data),
        }
    } else if pages.len() > 1 {
        self.playlist_panel(cx, data)
    } else {
        // 单 P 且停在播放列表 tab（tab 已隐藏）：回落相关视频
        self.related_list(cx, data)
    };
    // tab 头 Auto 行 + 内容 Star 行：内容填满右列剩余高度。
    // 不能用 vstack——StackPanel 主轴不拉伸，tab 内容高度会塌缩/溢出。
    let mut tabs: Vec<View> = vec![
        self.tab_button(cx, 0, "相关视频", active == 0),
        self.tab_button(cx, 1, "评论", active == 1),
    ];
    // 播放列表 tab：仅多 P（>1）时显示——单 P 视频没有"列表"可言（用户反馈）
    if pages.len() > 1 {
        tabs.push(self.tab_button(cx, 2, "播放列表", active == 2));
    }
    // 合集 tab 条件显示：单视频/不在合集内 → 无此 tab
    if collection.is_some() {
        tabs.push(self.tab_button(cx, 3, "合集", active == 3));
    }
    // tab 头是动态集合（`Vec<View>`，随分P/合集有无变化）→ 不能用 `children`
    //（只吃静态形状），也不能 `keyed_children`（需要稳定 key）→ 用
    // `View::keyed_fragment` 包一层：key 为 tab 下标（顺序固定，稳定）。
    // ⚠️ 必须用**横向 StackPanel**承载：`keyed_fragment` 是一个"片段"（内含多个
    // tab），放进没有列定义的 `Grid` 时所有 tab 会被塞进**同一个单元格**而完全
    // 重叠（用户反馈"评论 / 相关视频两个 tab 叠在一起"）。StackPanel 会把片段的
    // 子元素依次横向排开（`ui/search.rs` 的 tab 条同款写法）。
    let tabs_row: View = StackPanel::new()
        .orientation(Orientation::Horizontal)
        .spacing(8.0)
        .horizontal_alignment(HorizontalAlignment::Left)
        .grid_row(0)
        .children((View::keyed_fragment(
            tabs.into_iter()
                .enumerate()
                .map(|(i, v)| KeyedView::new(format!("tab{i}"), v)),
        ),));
    // content 是 if-else 分支产物（已经是 `View`）：包一层 border
    // 获得具体类型再设 grid 位置（新 reactor 只在具体控件类型上开放修饰）。
    // **必须水平 Stretch**：默认 border 宽度=内容宽，评论长行/操作行超
    // 360 列时溢出右缘被窗口裁切、wrap 因无界宽失效（用户截图实锤）。
    let content_row = Border::new()
        .grid_row(1)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .content(content);
    // 列定位（`.grid_column(1)`）由调用点用 `positioned(..)` 施加；
    // `vertical_alignment(Stretch)` 让 tab 内容填满右列剩余高度。
    Grid::new()
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .rows([GridLength::Auto, GridLength::Star(1.0)])
        .row_spacing(8.0)
        .children((tabs_row, content_row))
        .into()
}

/// 相关视频列表（右侧 tab 内容；点击切换当前播放）。无标题——tab 头已标明。
fn related_list(&self, cx: &mut ViewContext<Self>, data: &PlayerUiData) -> View {
    // 详情缺失 → 空列表（详情到达后重渲染）
    let Some(detail) = data.detail.as_ref() else {
        return View::empty();
    };
    let cards = detail.related.iter().map(|item| {
        // 先把要用的字段取成局部量：闭包会整体捕获 `item`，与同一表达式里
        // 其它元素对 `item` 的字段借用会冲突（先克隆最稳）。
        let bvid = item.bvid.clone();
        let cover = item.cover.clone();
        let title = item.title.clone();
        let duration_secs = item.duration_secs;
        let view = item.view;
        (
            // key 用 bvid：相关视频顺序稳定，reconciler 按 bvid 复用原生控件
            bvid.clone(),
            Border::new()
                .corner_radius(8.0)
                .padding(Thickness::uniform(8.0))
                .on_pointer_released({
                    let bvid = bvid.clone();
                    cx.callback(move |_info: PointerEventInfo| PlayerMsg::SetBvid(bvid.clone()))
                })
                .content(
                    Grid::new()
                        .columns([GridLength::Pixel(130.0), GridLength::Star(1.0)])
                        .column_spacing(8.0)
                        .children((
                            // `.decode_width(320)`：只解码 320px，配合 Stretch +
                            // 显式宽高（相关视频卡片封面显示 130x73）。
                            Image::new()
                                .source(cover)
                                .map(|img| {
                                    // 相关视频卡片封面显示 130x73：只解码 320px。
                                    img.decode_width(320)
                                        .stretch(Stretch::UniformToFill)
                                        .width(130.0)
                                        .height(73.0)
                                        .into()
                                })
                                .unwrap_or_else(|_| View::empty()),
                            StackPanel::new()
                                .spacing(4.0)
                                .grid_column(1)
                                .children((
                                    // 标题 STAR 列有界宽：2 行上限省略号截断 + 悬停看全名
                                    row_title(&title, 13.0, TEXT_PRIMARY, true, None, true),
                                    crate::ui::kit::caption(format!(
                                        "{} · {}播放",
                                        fmt_duration(duration_secs),
                                        fmt_count(view)
                                    ))
                                    .foreground(TEXT_SECONDARY)
                                    .font_size(11.0),
                                )),
                        )),
                ),
        )
    });

    Border::new()
        .corner_radius(8.0)
        .background(CARD_BG)
        .padding(Thickness::uniform(12.0))
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .content(
            // 卡片多时内部滚动；Stretch 填满右列剩余高度。内容根包 border：
            // ScrollViewer 内容无界宽，vstack Stretch 也拿不到有界宽 → 卡片
            // 文本被右缘裁切（同评论区修复）。
            ScrollViewer::new()
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .vertical_alignment(VerticalAlignment::Stretch)
                .content(
                    Border::new()
                        .horizontal_alignment(HorizontalAlignment::Stretch)
                        .content(
                            StackPanel::new()
                                .spacing(8.0)
                                .horizontal_alignment(HorizontalAlignment::Stretch)
                                .keyed_children(cards),
                        ),
                ),
        )
}

/// 合集竖直列表（右侧面板"合集"tab）：标题 + 分集行（序号/标题/时长），
/// 当前集高亮。点击切换视频（on_switch_video → bvid 变化重走加载流程）。
fn collection_list(&self, cx: &mut ViewContext<Self>, data: &PlayerUiData) -> View {
    let Some(collection) = data.detail.as_ref().and_then(|d| d.collection.as_ref()) else {
        return View::empty();
    };
    let current_bvid = self.bvid.clone();
    let rows = collection.videos.iter().enumerate().map(|(i, v)| {
        let is_cur = v.bvid == current_bvid;
        let bvid = v.bvid.clone();
        // 集标题：空标题回落"第 N 集"；先取成具名局部量——`format!(..).as_str()`
        // 的临时量活不过 `row_title` 的借用（E0716）。
        let title = if v.title.is_empty() {
            format!("第{}集", i + 1)
        } else {
            v.title.clone()
        };
        let duration_secs = v.duration_secs;
        // 标题进 STAR 列拿有界宽 → 省略号截断生效（原 hstack 无界宽，长标题水平溢出）
        // ⚠️ `Grid` 无 `padding` → 套 Border 提供 10/8/10/8 内边距。
        (
            bvid.clone(),
            Border::new()
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .corner_radius(6.0)
                .background(if is_cur {
                    Color {
                        a: 40,
                        r: 0xFB,
                        g: 0x72,
                        b: 0x99,
                    }
                } else {
                    Color { a: 0, r: 0, g: 0, b: 0 }
                })
                .on_pointer_released({
                    let bvid = bvid.clone();
                    cx.callback(move |_info: PointerEventInfo| PlayerMsg::SetBvid(bvid.clone()))
                })
                .content(
                    Border::new()
                        .padding(Thickness::new(10.0, 8.0, 10.0, 8.0))
                        .content(
                            Grid::new()
                                .columns([
                                    GridLength::Auto,
                                    GridLength::Star(1.0),
                                    GridLength::Auto,
                                ])
                                .column_spacing(10.0)
                                .children((
                                    crate::ui::kit::text_block(format!("{}", i + 1))
                                        .font_size(12.0)
                                        .foreground(if is_cur {
                                            TEXT_PRIMARY
                                        } else {
                                            TEXT_SECONDARY
                                        })
                                        .vertical_alignment(VerticalAlignment::Center)
                                        .grid_column(0),
                                    // `row_title` 返回 `View`（不能调 `grid_column`）
                                    // → 套单格 Grid 承载列定位。
                                    Grid::new()
                                        .columns([GridLength::Star(1.0)])
                                        .grid_column(1)
                                        .children((row_title(
                                            &title,
                                            13.0,
                                            if is_cur { BILI_PINK() } else { TEXT_PRIMARY },
                                            false,
                                            None,
                                            false,
                                        ),)),
                                    crate::ui::kit::text_block(fmt_duration(duration_secs))
                                        .font_size(11.0)
                                        .foreground(TEXT_SECONDARY)
                                        .vertical_alignment(VerticalAlignment::Center)
                                        .grid_column(2),
                                )),
                        ),
                ),
        )
    });

    // 标题 Auto + 列表 STAR：列表高度受限才能滚动（用户反馈"合集右侧看不到
    // 滚动条、无法上下滚动"——scroll_viewer 在 vstack 里高度=内容撑出 STAR
    // 行被裁，滚动无触发）。
    let header: View = Border::new()
        .grid_row(0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .content(
            crate::ui::kit::text_block(format!(
                "📚 {} · 共 {} 集",
                collection.title,
                collection.videos.len()
            ))
            .font_size(14.0)
            .font_weight(FontWeight::BOLD)
            .foreground(TEXT_PRIMARY),
        );
    let list: View = Border::new()
        .grid_row(1)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .content(
            ScrollViewer::new()
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .vertical_alignment(VerticalAlignment::Stretch)
                .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible)
                .content(
                    StackPanel::new()
                        .spacing(4.0)
                        .horizontal_alignment(HorizontalAlignment::Stretch)
                        .keyed_children(rows),
                ),
        );
    Border::new()
        .padding(Thickness::uniform(8.0))
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .content(
            Grid::new()
                .rows([GridLength::Auto, GridLength::Star(1.0)])
                .row_spacing(8.0)
                .children((header, list)),
        )
}

/// 播放列表（分P 纵向列表，抄 PiliPlus 播放列表样式）。
///
/// 每行：P号 + 标题 + 时长，当前播放行高亮，点击切换分P。整个列表在
/// ScrollViewer 里滚动，放在侧栏"播放列表" Tab（一级一级分批查看）。
fn playlist_panel(&self, cx: &mut ViewContext<Self>, data: &PlayerUiData) -> View {
    let Some(detail) = data.detail.as_ref() else {
        return View::empty();
    };
    let pages = &detail.pages;
    if pages.is_empty() {
        return View::empty();
    }
    let current_cid = detail.current_cid;
    let white = Color {
        a: 255,
        r: 0xEE,
        g: 0xEE,
        b: 0xEE,
    };
    let rows = pages.iter().map(|p| {
        let cid = p.cid;
        let selected = current_cid == cid;
        let label = if p.title.is_empty() {
            format!("P{}", p.index)
        } else {
            format!("P{} {}", p.index, p.title)
        };
        // grid [Pixel(34), STAR, Auto]：标题 STAR 列有界宽 → 单行
        // 省略号 + 悬停 Tooltip（原 hstack 无界宽长标题溢出）
        // ⚠️ `Grid` 无 `padding` → 套 Border 提供 8 内边距。
        let row: View = Border::new()
            .corner_radius(6.0)
            .background(if selected {
                Color {
                    a: 255,
                    r: 0x33,
                    g: 0x33,
                    b: 0x3D,
                }
            } else {
                Color { a: 0, r: 0, g: 0, b: 0 }
            })
            .on_pointer_released({
                cx.callback(move |_info: PointerEventInfo| PlayerMsg::SetPage(cid))
            })
            .content(
                Border::new().padding(Thickness::uniform(8.0)).content(
                    Grid::new()
                        .columns([GridLength::Pixel(34.0), GridLength::Star(1.0), GridLength::Auto])
                        .column_spacing(6.0)
                        .children((
                            crate::ui::kit::text_block(format!("P{}", p.index))
                                .font_size(12.0)
                                .foreground(if selected {
                                    BILI_PINK()
                                } else {
                                    TEXT_SECONDARY
                                })
                                .vertical_alignment(VerticalAlignment::Center)
                                .grid_column(0),
                            Grid::new()
                                .columns([GridLength::Star(1.0)])
                                .grid_column(1)
                                .children((row_title(
                                    &label,
                                    12.0,
                                    white,
                                    false,
                                    Some(VerticalAlignment::Center),
                                    false,
                                ),)),
                            crate::ui::kit::text_block(fmt_duration(p.duration_secs))
                                .font_size(10.0)
                                .foreground(TEXT_SECONDARY)
                                .vertical_alignment(VerticalAlignment::Center)
                                .grid_column(2),
                        )),
                ),
            );
        // key 用 cid：分P 顺序稳定，reconciler 按 cid 复用行控件
        (format!("p{cid}"), View::from(row))
    });
    ScrollViewer::new()
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible)
        .content(
            StackPanel::new()
                .spacing(4.0)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .keyed_children(rows),
        )
}

/// 播放结束推荐横幅（叠加在播放器区）
/// 播放结束推荐（四格卡片网格，叠加在播放器区）。
///
/// 竖版卡片（封面+标题+播放量，参考首页 feed_card），2×2 网格——比横条能
/// 展示更多信息、可逐个看；相关视频不足 4 个时自动少列。
///
/// 旧签名 `(detail: &VideoDetailModel, _set_ended: SetState<bool>, on_switch)`
/// → 新版从 `&PlayerUiData` 快照取详情、`ended` 由 `PlayerMsg::SetEnded` 管，
/// 点击切换走 `PlayerMsg::SetBvid`。
fn ended_overlay(&self, cx: &mut ViewContext<Self>, data: &PlayerUiData) -> View {
    let Some(detail) = data.detail.as_ref() else {
        return View::empty();
    };
    let white = Color {
        a: 255,
        r: 0xFF,
        g: 0xFF,
        b: 0xFF,
    };
    let cards = detail.related.iter().take(4).map(|item| {
        // 先把要用的字段取成局部量（闭包整体捕获 `item` 会与其它字段借用冲突）
        let bvid = item.bvid.clone();
        let cover_uri = item.cover.clone();
        let title = item.title.clone();
        let view = item.view;
        let duration = fmt_duration(item.duration_secs);
        // 封面（grid 叠放：图片 + 右下角时长角标）
        // `.decode_width(360)`：只解码 360px，配合 Stretch + 显式高度。
        // 时长角标位置：外层 `Border::padding(6.0)` + 角标 Right/Bottom 对齐
        // 顶出右下角内缩（负 margin 也可行，这里沿用 padding 方案，与
        // ui/search.rs 时长角标同款）。
        let cover: View = Grid::new()
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .children((
                Image::new()
                    .source(cover_uri)
                    .map(|img| {
                        // 结束横幅封面显示高度 96：只解码 360px。
                        img.decode_width(360)
                            .stretch(Stretch::UniformToFill)
                            .height(96.0)
                            .horizontal_alignment(HorizontalAlignment::Stretch)
                            .into()
                    })
                    .unwrap_or_else(|_| View::empty()),
                Border::new()
                    .padding(Thickness::uniform(6.0))
                    .horizontal_alignment(HorizontalAlignment::Right)
                    .vertical_alignment(VerticalAlignment::Bottom)
                    .content(
                        Border::new()
                            .background(Color {
                                a: 150,
                                r: 0,
                                g: 0,
                                b: 0,
                            })
                            .corner_radius(4.0)
                            .padding(Thickness::uniform(3.0))
                            .content(
                                crate::ui::kit::text_block(&duration)
                                    .font_size(10.0)
                                    .foreground(white),
                            ),
                    ),
            ));
        (
            bvid.clone(),
            Border::new()
                .corner_radius(8.0)
                .background(Color {
                    a: 230,
                    r: 0x14,
                    g: 0x14,
                    b: 0x18,
                })
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .on_pointer_released({
                    let bvid = bvid.clone();
                    cx.callback(move |_info: PointerEventInfo| PlayerMsg::SetBvid(bvid.clone()))
                })
                .content(
                    // 内边距直接给 `StackPanel`（`StackPanel::padding` 可用）。
                    StackPanel::new()
                        .spacing(4.0)
                        .padding(Thickness::uniform(8.0))
                        .horizontal_alignment(HorizontalAlignment::Stretch)
                        .children((
                            cover,
                            crate::ui::kit::text_block(&title)
                                .font_size(12.0)
                                .text_wrapping(TextWrapping::Wrap)
                                .foreground(white)
                                .horizontal_alignment(HorizontalAlignment::Stretch),
                            crate::ui::kit::caption(format!("{}播放", fmt_count(view)))
                                .foreground(TEXT_SECONDARY)
                                .font_size(10.0),
                        )),
                ),
        )
    });
    // 每列最多 2 个 → 2×2 四格；不足时少列
    let cols: Vec<(String, View)> = cards
        .collect::<Vec<(String, View)>>()
        .chunks(2)
        .enumerate()
        .map(|(i, chunk)| {
            (
                // key 用该列首张卡的 bvid（列内顺序固定、bvid 稳定）
                chunk.first().map(|(k, _)| k.clone()).unwrap_or_default(),
                StackPanel::new()
                    .spacing(8.0)
                    .grid_column(i as i32)
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .children((
                        View::keyed_fragment(
                            chunk.iter().map(|(k, v)| KeyedView::new(k.clone(), v.clone())),
                        ),
                    )),
            )
        })
        .collect();
    let cols_len = cols.len();
    let cards_grid: View = if cols_len == 0 {
        View::empty()
    } else {
        // ⚠️ 旧 `std::iter::repeat_n(GridLength::Star(1.0), cols_len)` 保持不变；
        //    列数按实际列数给（相关视频不足 4 → 少列）。列内卡片靠各自
        //    `StackPanel.grid_column(i)` 落列（Grid 未声明行：WinUI 会按需建行，
        //    每列只有 1 个 StackPanel 子项，不会出现 search.rs 那种同行重叠）。
        Grid::new()
            .columns(std::iter::repeat_n(GridLength::Star(1.0), cols_len))
            .column_spacing(8.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .keyed_children(cols)
    };

    Border::new()
        .corner_radius(8.0)
        .padding(Thickness::uniform(16.0))
        .background(Color {
            a: 200,
            r: 0x10,
            g: 0x10,
            b: 0x14,
        })
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .content(
            StackPanel::new()
                .spacing(10.0)
                .horizontal_alignment(HorizontalAlignment::Center)
                .vertical_alignment(VerticalAlignment::Center)
                .children((
                    crate::ui::kit::text_block("播放结束，看看这些")
                        .font_size(14.0)
                        .font_weight(FontWeight::BOLD)
                        .foreground(white),
                    ScrollViewer::new().content(cards_grid),
                )),
        )
}

// ===================== impl PlayerWindow：评论区 =====================

/// 评论区（M4 楼中楼）：一级评论列表 + 楼中楼下钻视图。
///
/// 纯渲染：数据与回调由播放窗口传入（全部来自 `&PlayerUiData` 快照）。
/// 列表区固定高度内部滚动——评论多时不撑爆窗口、视频区不被无限挤压。
///
/// **下钻视图**（PiliPlus/官方客户端同款）：点"查看 N 条回复"→ 整个面板内容
/// 替换为【← 返回栏 + 根评论置顶 + 回复列表】；回复独立懒加载，
/// 几十上百条的楼不撑爆主列表；返回键随时回到主评论区（主列表数据保留）。
fn comment_section(&self, cx: &mut ViewContext<Self>, data: &PlayerUiData) -> View {
    // ===== 下钻视图：某楼的回复详情（覆盖主评论区）=====
    if data.thread_open.is_some() {
        return self.thread_view(cx, data);
    }

    // ===== 主评论区 =====
    // ⚠️ if-else 分支产物统一 `.into()` 成 `View`（`children()` 元组要求同类型：
    //    TextBlock vs View 不统一 → 显式转）。
    let comment_title: View =
        crate::ui::kit::text_block(format!("评论 · {}", fmt_count(data.comment_total)))
            .font_size(14.0)
            .font_weight(FontWeight::BOLD)
            .foreground(TEXT_PRIMARY)
            .into();
    let title_row = StackPanel::new()
        .orientation(Orientation::Horizontal)
        .spacing(6.0)
        .children((
            comment_title,
            if data.comment_loading {
                // ⚠️ `ProgressRing` 的 width/height 要显式给（旧 `ProgressRing::indeterminate()`
                // 默认尺寸）；分支一 `Border`、分支二 `View::empty()` 都是 `View`，
                // 否则 `children()` 元组里的 if-else 两分支类型不一致。
                Border::new()
                    .width(14.0)
                    .height(14.0)
                    .content(
                        ProgressRing::new()
                            .is_active(true)
                            .is_indeterminate(true)
                            .width(14.0)
                            .height(14.0),
                    )
            } else {
                View::empty()
            },
            // 排序切换：热度（默认）/ 时间（官方时序，最新在前）。切换即重置分页重拉
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(6.0)
                .children((
                    sort_chip(cx, "热度", data.comment_sort == 0, 0),
                    sort_chip(cx, "时间", data.comment_sort == 1, 1),
                )),
        ));

    // 顶部"发表评论"输入条（账号联动；发送中禁点，成功短暂显示 ✓）
    let send_btn_text = match &self.comment_send_state {
        ReqState::Loading => "发送中…".to_string(),
        s if s.is_success() => "✓ 已发送".to_string(),
        _ => "发送".to_string(),
    };
    let comment_input_value = {
        let guard = self.comment_input.lock().unwrap();
        guard.clone()
    };
    let top_input = StackPanel::new()
        .orientation(Orientation::Horizontal)
        .spacing(8.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .children((
            TextBox::new()
                .text(comment_input_value)
                .placeholder_text("发一条友善的评论…")
                .on_text_changed(cx.callback(|s: String| PlayerMsg::CommentTyped(s)))
                .horizontal_alignment(HorizontalAlignment::Stretch),
            Button::new()
                .is_enabled(!self.comment_send_state.is_loading())
                .on_click(cx.message(PlayerMsg::SendComment))
                .content(send_btn_text),
        ));

    // 列表区填满右列剩余高度（tab 内容），内部滚动；加载失败/暂无/有内容
    // 切换时容器高度不变，不挤压左列播放器区。
    let inner: View = if data.comments.is_empty() {
        crate::ui::kit::text_block(match &data.comment_error {
            // 显示具体原因（如"评论功能已关闭"/网络错误），不再笼统报失败
            Some(e) => format!("评论加载失败：{}", err_summary(e)),
            None => "暂无评论".to_string(),
        })
        .font_size(13.0)
        .foreground(TEXT_SECONDARY)
        .into()
    } else {
        StackPanel::new()
            .spacing(10.0)
            // 宽度撑满右列：ScrollViewer 内 vstack 默认宽度=内容，长评论的
            // text_block 因无界宽度不换行，撑出屏幕（用户反馈"字跑到屏幕外"）。
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .keyed_children(
                data.comments
                    .iter()
                    .map(|c| (format!("c{}", c.rpid), self.comment_item(cx, c, data))),
            )
    };
    // ScrollViewer 内容根 **必须用 border 包**：WinUI ScrollViewer 内容默认
    // 期望尺寸宽（unbounded），vstack 即使 Stretch 也拿不到有界宽 → 评论
    // 正文 wrap 失效、被右缘裁切（用户三连反馈）。border(content)
    // 在 ScrollViewer 中按 viewport 宽度约束子元素——wrap 才能生效。
    // **右 16px 边距**：垂直滚动条 ~12px 叠在内容右缘盖字（用户拍图实锤），
    // 内容区主动右缩，文本行终点永远落在滚动条内侧、互不接触。
    let inner_shell = Border::new()
        .padding(Thickness::new(0.0, 0.0, 16.0, 0.0))
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .content(inner);
    let list = ScrollViewer::new()
        .grid_row(2)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible)
        // 绑定类型化引用：无限滚动的滚动观察（下方 `observe_scroll_offsets`）
        // 需要 `ElementRef<ScrollViewer>` 才能在原生控件发布后订阅。
        .element_ref(&self.comment_scroll_ref)
        .content(inner_shell);

    // 无限滚动：`ElementRef<ScrollViewer>::observe_scroll_offsets` 每次视图变化
    // 报告 `ScrollOffsets { vertical, extent_height, viewport_height, .. }`（DIP），
    // `vertical + viewport_height >= extent_height - 阈值` 即"接近底部"→ 排一条
    // `CommentAutoLoad` 自动拉下一页（旧 `on_view_changed` 无限滚动的等价物）。
    // 观察句柄 drop 即退订，所以用 `use_effect_guard` 绑到组件生命周期；
    // 只在"进入近底"的上升沿发消息（`comment_scroll_armed` 边沿标记），否则
    // 每个滚动像素都会排一条消息。
    let scroll_ref = self.comment_scroll_ref.clone();
    let scroll_sender = cx.sender();
    let scroll_armed = self.comment_scroll_armed.clone();
    cx.use_effect_guard("comment-scroll", (), move || {
        scroll_ref.observe_scroll_offsets(move |offsets: ScrollOffsets| {
            // 首帧 extent/viewport 尚未测量（都是 0）→ 不判近底。
            let near_bottom = offsets.extent_height > 0.0
                && offsets.viewport_height > 0.0
                && offsets.vertical + offsets.viewport_height
                    >= offsets.extent_height - SCROLL_LOAD_MARGIN;
            if near_bottom == scroll_armed.get() {
                return;
            }
            scroll_armed.set(near_bottom);
            if near_bottom {
                let _ = scroll_sender.send(PlayerMsg::CommentAutoLoad);
            }
        })
    });

    // 页脚：加载中 / 已到底 / 已达内存上限 / 手动「加载更多」。
    // 自动加载被守卫挡下时（如观察回调未触发），显式按钮仍可手点兜底。
    // 序号语义：`CommentSeq(seq)` 的处理是 `self.comment_fetch_seq = seq; fetch_comments(..)`，
    // 所以这里发 `self.comment_fetch_seq.wrapping_add(1)`（自增页码），
    // 与旧实现 `set_seq.call(seq + 1)` 等价。
    let footer: View = if data.comment_loading {
        StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(6.0)
            .children((
                View::from(
                    ProgressRing::new()
                        .is_active(true)
                        .is_indeterminate(true)
                        .width(12.0)
                        .height(12.0),
                ),
                // `.into()` 的目标类型由 `children` 的 `IntoViews` 推断不出来
                //（多个 `View` 候选）→ 显式 `View::from(..)`。
                View::from(crate::ui::kit::caption("加载中…").foreground(TEXT_SECONDARY)),
            ))
            .into()
    } else if !data.comments.is_empty()
        && data.comments.len() as u64 >= data.comment_total
    {
        crate::ui::kit::caption("· 已到底 ·")
            .foreground(TEXT_SECONDARY)
            .into()
    } else if data.comments.len() >= COMMENTS_CAP {
        // 内存上限触发的停止加载（is_end 已置位不再拉取）——明示用户原因，
        // 否则表现为"滚到底没反应"
        crate::ui::kit::caption(format!("· 已加载上限 {} 条 ·", COMMENTS_CAP))
            .foreground(TEXT_SECONDARY)
            .into()
    } else {
        // 手动兜底：滚动自动加载（见上方 observe_scroll_offsets）之外的显式入口
        Button::new()
            .on_click(cx.message(PlayerMsg::CommentSeq(
                self.comment_fetch_seq.wrapping_add(1),
            )))
            .content("加载更多评论")
            .into()
    };

    // 列表区要在"标题/输入/页脚"夹层中填满剩余高度才能真正滚动。不能用
    // vstack——StackPanel 主轴不拉伸，scroll_viewer 高度=内容高度，长评论时
    // 整体溢出被外层 STAR 行裁剪，底部被截断（用户反馈"只能显示屏幕高度"）。
    // 用 Grid [Auto, Auto, STAR, Auto]：列表进 STAR 行 → 高度受限 → 内部滚动。
    // 滚动到底自动加载见上方 `observe_scroll_offsets`（`list` 已绑 element_ref）。
    Border::new()
        .corner_radius(8.0)
        .background(CARD_BG)
        .padding(Thickness::uniform(12.0))
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .content(
            Grid::new()
                .rows([
                    GridLength::Auto,
                    GridLength::Auto,
                    GridLength::Star(1.0),
                    GridLength::Auto,
                ])
                .row_spacing(8.0)
                .children((
                    // `title_row` / `top_input` 都是 `View`（不能调 `grid_row`）
                    // → 各套一层单格 Grid 承载行定位。
                    Grid::new()
                        .rows([GridLength::Star(1.0)])
                        .grid_row(0)
                        .children((title_row,)),
                    Grid::new()
                        .rows([GridLength::Star(1.0)])
                        .grid_row(1)
                        .children((top_input,)),
                    list,
                    // footer 是 View 分支产物：包一层 border（无视觉）获得
                    // 具体类型才能设 grid_row（注释见 side_panel 同款处理）
                    Border::new().grid_row(3).content(footer),
                )),
        )
}

/// ===== 楼中楼下钻视图 =====
/// 【← 返回栏】+【根评论置顶】+【回复列表懒加载】。
/// 整体覆盖主评论区；返回键随时回到主评论列表（主列表数据保留不重拉）。
fn thread_view(&self, cx: &mut ViewContext<Self>, data: &PlayerUiData) -> View {
    let Some(root) = data.thread_open.as_ref() else {
        // 未下钻（不应到达）：回落主评论区
        return View::empty();
    };
    let total = data.thread_total;
    // 回复条数取成局部量：下面 footer 判断 + 内层结构多次使用，避免嵌套借用
    let reply_len = data.thread_replies.len();
    let is_end = data.thread_is_end;
    let loading = data.thread_loading;
    let reply_input_value = {
        let guard = self.reply_input.lock().unwrap();
        guard.clone()
    };

    // 返回栏：← 回主评论区 + 该楼总数 + 手动「加载更多回复」
    //（滚动到近底会自动加载，见下方 `observe_scroll_offsets`；按钮是手动兜底）
    // 序号语义同样是 seq+1。
    let header = StackPanel::new()
        .orientation(Orientation::Horizontal)
        .spacing(10.0)
        .children((
            Button::new()
                .style(ButtonStyle::Subtle)
                .on_click(cx.message(PlayerMsg::CloseThread))
                .content("← 返回评论"),
            View::from(
                crate::ui::kit::text_block(format!(
                    "回复详情 · 共 {} 条",
                    fmt_count(total.max(reply_len as u64))
                ))
                .font_size(14.0)
                .font_weight(FontWeight::BOLD)
                .foreground(TEXT_PRIMARY),
            ),
            Button::new()
                .is_enabled(!loading && !is_end)
                .on_click(cx.message(PlayerMsg::ReplySeq(
                    self.thread_fetch_seq.wrapping_add(1),
                )))
                .content("加载更多回复"),
        ));

    // 根评论置顶卡片：同 comment_item 的版式，但无下钻入口；
    // 回复框 root=root.rpid, parent=0（直接回根）
    let root_rpid = root.rpid;
    let root_reply_open = self
        .reply_target
        .as_ref()
        .map(|(r, p, _)| *r == root_rpid && *p == 0)
        .unwrap_or(false);
    let root_card = Grid::new()
        .columns([GridLength::Auto, GridLength::Star(1.0)])
        .column_spacing(6.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .children((
            // 楼根头像：`.decode_width(96)` 只解码 96px + 显式 32px 显示尺寸。
            Image::new()
                .source(root.avatar.clone())
                .map(|img| {
                    // 楼根头像显示 32px：只解码 96px（全尺寸解码浪费 ~100 倍）。
                    img.decode_width(96)
                        .stretch(Stretch::UniformToFill)
                        .width(32.0)
                        .height(32.0)
                        .into()
                })
                .unwrap_or_else(|_| View::empty()),
            StackPanel::new()
                .spacing(2.0)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .grid_column(1)
                .children((
                    crate::ui::kit::text_block(&root.uname)
                        .font_size(13.0)
                        .font_weight(FontWeight::BOLD)
                        .foreground(TEXT_PRIMARY),
                    crate::ui::kit::text_block(soft_wrap_column(&root.message, 48))
                        .font_size(13.0)
                        .text_wrapping(TextWrapping::Wrap)
                        .is_text_selection_enabled(true)
                        .foreground(TEXT_PRIMARY),
                    StackPanel::new()
                        .orientation(Orientation::Horizontal)
                        .spacing(10.0)
                        .children((
                            crate::ui::kit::caption(format!(
                                "👍 {}",
                                fmt_count(root.like.max(0) as u64)
                            ))
                            .foreground(TEXT_SECONDARY),
                            crate::ui::kit::caption(fmt_comment_time(root.ctime))
                                .foreground(TEXT_SECONDARY),
                            Button::new()
                                .style(ButtonStyle::Subtle)
                                .on_click({
                                    let uname = root.uname.clone();
                                    cx.callback(move |_| {
                                        PlayerMsg::OpenReply((root_rpid, 0, uname.clone()))
                                    })
                                })
                                .content("回复"),
                        )),
                    if root_reply_open {
                        reply_input_box(
                            cx,
                            format!("回复 @{}", root.uname),
                            reply_input_value.clone(),
                        )
                    } else {
                        View::empty()
                    },
                )),
        ));

    // 分隔线（根评论与回复列表之间）
    let divider: View = Border::new()
        .height(1.0)
        .background(Color {
            a: 28,
            r: 0xFF,
            g: 0xFF,
            b: 0xFF,
        })
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .content(View::empty());

    // 回复列表 + 底部状态（加载中 / 已到底）
    // 动态列表：不能传 `Vec` 给 `children()` → keyed 子视图按 rpid 稳定复用。
    let replies_fragment: View = if reply_len == 0 && !loading {
        crate::ui::kit::text_block(if is_end { "暂无回复" } else { "" })
            .font_size(13.0)
            .foreground(TEXT_SECONDARY)
            .into()
    } else {
        StackPanel::new()
            .spacing(10.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .keyed_children(
                data.thread_replies
                    .iter()
                    .map(|r| (format!("r{}", r.rpid), self.comment_reply_item(cx, r, data))),
            )
    };
    let thread_footer: View = if loading {
        StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(6.0)
            .children((
                View::from(
                    ProgressRing::new()
                        .is_active(true)
                        .is_indeterminate(true)
                        .width(12.0)
                        .height(12.0),
                ),
                View::from(crate::ui::kit::caption("加载中…").foreground(TEXT_SECONDARY)),
            ))
            .into()
    } else if is_end && reply_len > 0 {
        crate::ui::kit::caption("· 已到底 ·")
            .foreground(TEXT_SECONDARY)
            .into()
    } else {
        View::empty()
    };

    let inner_shell = Border::new()
        .padding(Thickness::new(0.0, 0.0, 16.0, 0.0))
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .content(
            StackPanel::new()
                .spacing(10.0)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .children((
                    root_card,
                    divider,
                    replies_fragment,
                    thread_footer,
                )),
        );
    // 回复列表无限滚动：与主评论列表同款——`ElementRef<ScrollViewer>` +
    // `observe_scroll_offsets` 判"近底"上升沿 → 排 `ReplyAutoLoad` 拉下一页
    //（守卫在 update 里：加载中/已到底由 `fetch_replies` 挡）。
    let scroll_ref = self.thread_scroll_ref.clone();
    let scroll_sender = cx.sender();
    let scroll_armed = self.thread_scroll_armed.clone();
    cx.use_effect_guard("thread-scroll", (), move || {
        scroll_ref.observe_scroll_offsets(move |offsets: ScrollOffsets| {
            let near_bottom = offsets.extent_height > 0.0
                && offsets.viewport_height > 0.0
                && offsets.vertical + offsets.viewport_height
                    >= offsets.extent_height - SCROLL_LOAD_MARGIN;
            if near_bottom == scroll_armed.get() {
                return;
            }
            scroll_armed.set(near_bottom);
            if near_bottom {
                let _ = scroll_sender.send(PlayerMsg::ReplyAutoLoad);
            }
        })
    });
    let list: View = Grid::new()
        .rows([GridLength::Star(1.0)])
        .grid_row(1)
        .children((ScrollViewer::new()
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Stretch)
            .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible)
            .element_ref(&self.thread_scroll_ref)
            .content(inner_shell),));
    Border::new()
        .corner_radius(8.0)
        .background(CARD_BG)
        .padding(Thickness::uniform(12.0))
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .content(
            Grid::new()
                .rows([GridLength::Auto, GridLength::Star(1.0)])
                .row_spacing(8.0)
                .children((positioned(header, 0, None, None, None), list)),
        )
}

/// 主评论区单条一级评论：头像 + 昵称 + 正文（可选中复制）+ 元信息 +
/// 操作行（回复 / 查看 N 条回复下钻）+ 回复输入框。
fn comment_item(&self, cx: &mut ViewContext<Self>, item: &CommentItem, data: &PlayerUiData) -> View {
    let _ = data;
    let c = item;
    let rpid = c.rpid;
    // 先把要进闭包/要多次用到的字段取成局部量（`item` 仍被结构体各字段借用，
    // 直接把它 move 进闭包会与同一表达式里的字段借用冲突）。
    let uname = c.uname.clone();
    let avatar = c.avatar.clone();
    let message = c.message.clone();
    let like_n = c.like.max(0) as u64;
    let ctime = c.ctime;
    let reply_count = c.reply_count;
    let reply_input_value = {
        let guard = self.reply_input.lock().unwrap();
        guard.clone()
    };
    // 楼中楼下钻入口：只有存在回复才显示（"查看 N 条回复"）。无回复时
    // 只保留右侧"回复"按钮——避免两个"回复"按钮并列混淆（用户反馈）。
    // ⚠️ 旧 `.with_key(rpid)` 已删除 → 新版 key 由列表渲染侧 `keyed_children` /
    //    `KeyedView` 提供（`comment_section` 里已按 rpid 挂 key，reconciler 据此
    //    复用 native 控件：不变化的卡片跳过 diff 与 remount，避免整片重解码头像
    //    + 重新挂事件，首页 feed_card 同款）。
    let thread_btn: View = if reply_count > 0 {
        Button::new()
            .style(ButtonStyle::Subtle)
            .on_click({
                let item = c.clone();
                cx.callback(move |_| PlayerMsg::OpenThread(item.clone()))
            })
            .content(format!("💬 查看 {} 条回复", fmt_count(reply_count.max(0) as u64)))
    } else {
        View::empty()
    };
    // 本条评论的回复框（root=rpid, parent=0）
    let reply_is_open = self
        .reply_target
        .as_ref()
        .map(|(r, p, _)| *r == rpid && *p == 0)
        .unwrap_or(false);
    let reply_box: View = if reply_is_open {
        reply_input_box(cx, format!("回复 @{uname}"), reply_input_value.clone())
    } else {
        View::empty()
    };
    // 头像列固定（Auto）+ 文本列星号（STAR 有界宽 → message text_block 的
    // wrap 生效）。不能用 hstack：hstack 内 vstack 宽度=内容，text_block 无界
    // 宽不换行、长评论撑到屏幕外/被截断（用户反馈）。
    //
    // ⚠️ `View` 上没有 `with_key`（新版 key 走 KeyedView / keyed_children）；
    //    本函数返回 `View`，key 由调用方 `comment_section` 按 rpid 挂。
    Grid::new()
        .columns([GridLength::Auto, GridLength::Star(1.0)])
        .column_spacing(6.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .children((
            // 主评论头像显示 32px：`.decode_width(96)` 只解码 96px（全尺寸解码
            // 浪费 100 倍）+ Stretch + 显式宽高。
            Image::new()
                .source(avatar)
                .map(|img| {
                    // 主评论头像显示 32px：只解码 96px（同上）。
                    img.decode_width(96)
                        .stretch(Stretch::UniformToFill)
                        .width(32.0)
                        .height(32.0)
                        .into()
                })
                .unwrap_or_else(|_| View::empty()),
            StackPanel::new()
                .spacing(2.0)
                // 文本列 Stretch：铺满 STAR 列有界宽 → 内部操作行 grid 的 STAR 才
                // 是"剩余有限宽"（否则无约束链一路向上，回复按钮被推到列外）
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .grid_column(1)
                .children((
                    crate::ui::kit::text_block(&uname)
                        .font_size(13.0)
                        .font_weight(FontWeight::BOLD)
                        .foreground(TEXT_PRIMARY),
                    // soft_wrap_column：按右列文本域实际宽度提前换行。列宽节奏：
                    // 440 − padding 24 − 头像 32 − 间距 6 − **滚动条 12+边距 8** ≈ 358px
                    // ≈ 55 ASCII 列（13px 字）。按 48 折行保证行终点落在滚动条内侧。
                    // 选中后可 Ctrl+C / 右键"复制"（旧 `.selectable()` → 新库改名）
                    crate::ui::kit::text_block(soft_wrap_column(&message, 48))
                        .font_size(13.0)
                        .text_wrapping(TextWrapping::Wrap)
                        .is_text_selection_enabled(true)
                        .foreground(TEXT_PRIMARY),
                    // 元信息行：👍 + 时间（只两个小部件，绝无溢出）
                    StackPanel::new()
                        .orientation(Orientation::Horizontal)
                        .spacing(10.0)
                        .children((
                            crate::ui::kit::caption(format!("👍 {}", fmt_count(like_n)))
                                .foreground(TEXT_SECONDARY),
                            crate::ui::kit::caption(fmt_comment_time(ctime))
                                .foreground(TEXT_SECONDARY),
                        )),
                    // 操作行（第二行）：回复 / 查看回复——**单独一行**。按钮与时间
                    // 挤一行时总宽 > 右列内容宽（WinUI Button 最小宽），整体溢出被
                    // 窗口右缘裁切（用户截图那一竖排悬空"回复"）。拆行后每行宽度
                    // 都远低于列宽，内容必然收缩进父容器。
                    StackPanel::new()
                        .orientation(Orientation::Horizontal)
                        .spacing(8.0)
                        .children((
                            Button::new()
                                .style(ButtonStyle::Subtle)
                                .on_click({
                                    let uname = uname.clone();
                                    cx.callback(move |_| {
                                        PlayerMsg::OpenReply((rpid, 0, uname.clone()))
                                    })
                                })
                                .content("回复"),
                            thread_btn,
                        )),
                    reply_box,
                )),
        ))
        .into()
}

/// 单条二级回复（楼中楼缩进展示；不嵌套）。带"回复"按钮 + 回复框。
fn comment_reply_item(
    &self,
    cx: &mut ViewContext<Self>,
    item: &CommentItem,
    data: &PlayerUiData,
) -> View {
    let _ = data;
    let r = item;
    let rpid = r.rpid;
    // 所属楼根 rpid：旧实现由 thread_view 以参数传入（root_rpid = 根评论 rpid），
    // 新版签名不带该参数 → 直接用 `CommentItem.root`（服务端返回的根 rpid，
    // 与 thread_view 的 root_rpid 同值）。
    let root = r.root;
    let uname = r.uname.clone();
    let avatar = r.avatar.clone();
    let message = r.message.clone();
    let like_n = r.like.max(0) as u64;
    let ctime = r.ctime;
    let reply_input_value = {
        let guard = self.reply_input.lock().unwrap();
        guard.clone()
    };
    let reply_is_open = self
        .reply_target
        .as_ref()
        .map(|(rt, p, _)| *rt == root && *p == rpid)
        .unwrap_or(false);
    let reply_box: View = if reply_is_open {
        reply_input_box(cx, format!("回复 @{uname}"), reply_input_value.clone())
    } else {
        View::empty()
    };
    // 头像列固定（Auto）+ 文本列星号（STAR 有界宽 → message wrap 生效，同上）。
    // 正文选中可复制；soft_wrap 48 列与主评论一致（下钻视图全宽展示，
    // 不再缩进 36px——楼就是这里的主体列表）
    // ⚠️ 旧 `vstack(..).margin(left 4)` 的缩进用 `Border` 的 padding 表达
    //（StackPanel 也能设 margin，但这里外层已是 Border，直接给左内边距更直观）。
    Border::new()
        .padding(Thickness::new(4.0, 0.0, 0.0, 0.0))
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .content(
            Grid::new()
                .columns([GridLength::Auto, GridLength::Star(1.0)])
                .column_spacing(6.0)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .children((
                    // 楼中楼回复头像显示 28px：`.decode_width(96)` 只解码 96px。
                    Image::new()
                        .source(avatar)
                        .map(|img| {
                            // 楼中楼回复头像显示 28px：只解码 96px（同上）。
                            img.decode_width(96)
                                .stretch(Stretch::UniformToFill)
                                .width(28.0)
                                .height(28.0)
                                .into()
                        })
                        .unwrap_or_else(|_| View::empty()),
                    StackPanel::new()
                        .spacing(1.0)
                        .grid_column(1)
                        .children((
                            crate::ui::kit::text_block(&uname)
                                .font_size(12.0)
                                .font_weight(FontWeight::BOLD)
                                .foreground(TEXT_PRIMARY),
                            crate::ui::kit::text_block(soft_wrap_column(&message, 48))
                                .font_size(12.5)
                                .text_wrapping(TextWrapping::Wrap)
                                .is_text_selection_enabled(true)
                                .foreground(TEXT_PRIMARY),
                            StackPanel::new()
                                .orientation(Orientation::Horizontal)
                                .spacing(8.0)
                                .children((
                                    crate::ui::kit::caption(format!("👍 {}", fmt_count(like_n)))
                                        .foreground(TEXT_SECONDARY),
                                    crate::ui::kit::caption(fmt_comment_time(ctime))
                                        .foreground(TEXT_SECONDARY),
                                    Button::new()
                                        .style(ButtonStyle::Subtle)
                                        .on_click({
                                            let uname = uname.clone();
                                            cx.callback(move |_| {
                                                PlayerMsg::OpenReply((root, rpid, uname.clone()))
                                            })
                                        })
                                        .content("回复"),
                                )),
                            // 回复输入框：点「回复」展开（`OpenReply` 置 reply_target），
                            // 发送/取消后收起。旧实现把它排在正文之后同一列。
                            reply_box,
                        )),
                )),
        )
        .into()
}

/// tab 切换按钮：当前选中项用 accent 高亮。
///
/// ⚠️ 旧 `.subtle()` 是"所有 tab 都是弱样式、选中再加 accent"——新库一个按钮
/// 只能有一种 `ButtonStyle` → 选中用 `Accent`、未选中用 `Subtle`（视觉等价）。
fn tab_button(&self, cx: &mut ViewContext<Self>, idx: u32, label: &str, active: bool) -> View {
    Button::new()
        .style(if active {
            ButtonStyle::Accent
        } else {
            ButtonStyle::Subtle
        })
        .on_click(cx.callback(move |_| PlayerMsg::SetActiveTab(idx)))
        .content(label.to_string())
}
}

// ===================== 辅助自由函数 =====================

/// 楼中楼回复输入框：受控输入 + 发送/取消。
///
/// 字号不显式设置（`TextBox::font_size` 可用，但旧实现也没设）→ 保持默认字号。
fn reply_input_box(cx: &mut ViewContext<PlayerWindow>, placeholder: String, value: String) -> View {
    StackPanel::new()
        .orientation(Orientation::Horizontal)
        .spacing(8.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .children((
            TextBox::new()
                .text(value)
                .placeholder_text(placeholder)
                .on_text_changed(cx.callback(|s: String| PlayerMsg::ReplyTyped(s)))
                .horizontal_alignment(HorizontalAlignment::Stretch),
            Button::new()
                .on_click(cx.message(PlayerMsg::SendReply))
                .content("发送"),
            Button::new()
                .style(ButtonStyle::Subtle)
                .on_click(cx.message(PlayerMsg::CancelReply))
                .content("取消"),
        ))
        .into()
}

/// 给一个 `View` 施加 Grid 定位（行/列/跨行/跨列）。
///
/// 为什么需要它：`.grid_row(..)` / `.grid_column(..)` 来自 `GridChildExt`，
/// 而 `GridChildExt` 是 `LayoutControl` 的 blanket impl——**`View` 自己没有
/// 实现 `LayoutControl`**（只有 `Border` / `Grid` / `StackPanel` / `Button` 等
/// 具体控件有）。所以一旦某个子元素已经转成 `View`（例如 `player_area` 这类
/// 返回 `View` 的分区函数、或 `if/else` 分支产物），就无法再对它调定位方法。
/// 这里用一层**单格 Grid** 承载定位：Grid 默认不裁剪、不引入间距，子元素
/// 按 `Stretch` 填满该格，视觉上与直接定位等价。
fn positioned(
    content: View,
    row: i32,
    row_span: Option<i32>,
    column: Option<i32>,
    column_span: Option<i32>,
) -> View {
    let mut cell = Grid::new()
        .rows([GridLength::Star(1.0)])
        .columns([GridLength::Star(1.0)])
        .grid_row(row);
    if let Some(span) = row_span {
        cell = cell.grid_row_span(span);
    }
    if let Some(col) = column {
        cell = cell.grid_column(col);
    }
    if let Some(span) = column_span {
        cell = cell.grid_column_span(span);
    }
    cell.children((content,)).into()
}
//
// 说明（回执同步）：合并时请确认这些名字在 `src/player_window.rs` 里**没有**
// 重复定义（移入时实测该文件的自由函数区里 soft_wrap_column / sort_chip /
// fmt_comment_time / fmt_pubdate / civil_from_days / est_btn_w / err_summary
// 都**不存在**，所以本文件把它们一并移植进来）：
// - 本文件定义：`row_title` / `action_btn_label` / `soft_wrap_column` /
//   `sort_chip` / `fmt_comment_time` / `fmt_pubdate` / `civil_from_days` /
//   `est_btn_w` / `err_summary`。
// - 已存在、直接用：`fmt_count` / `fmt_duration` / `fmt_duration_ms`（model）、
//   `COMMENTS_CAP` / `DESC_AREA_HEIGHT` / `INFO_AREA_H` / `POPUP_BG` / `CARD_BG` /
//   `TEXT_PRIMARY` / `TEXT_SECONDARY` / `BILI_PINK`。
// - `diag_row` / `diagnostic_panel` 由他人负责（已在 player_window.rs 里），
//   本文件不定义、不调用。

/// 列表行标题：**单行省略号截断 + 悬停 Tooltip 显示全名**（移开即消失，
/// WinUI ToolTipService 原生行为）。
/// 超长视频名不再水平溢出（用户反馈合集/播放列表标题超出显示不全）。
/// **必须放在有界宽容器（grid STAR 列）内**——hstack 子元素宽度无界，
/// trimming 永不生效；调用处需用 grid 而非 hstack 排版行。
///
/// 旧实现返回 `TextBlock`（调用处还能继续链 `.bold()/.wrap()/.grid_column()`）；
/// 新版 `.tooltip()` 定义在 `TooltipExt: Into<View>` 上、**消费并返回 `View`**
/// → 只能一次把所有样式经参数传入并返回 `View`（调用处因此不能再对它链
/// TextBlock 方法）。调用处如需 grid 位置，请在调用后 `.grid_column(n)`。
fn row_title(
    text: &str,
    font_size: f64,
    color: Color,
    bold: bool,
    valign: Option<VerticalAlignment>,
    wrap: bool,
) -> View {
    let mut tb = crate::ui::kit::text_block(text)
        .font_size(font_size)
        .max_lines(1)
        .text_trimming(TextTrimming::CharacterEllipsis)
        .foreground(color);
    if bold {
        tb = tb.font_weight(FontWeight::BOLD);
    }
    if let Some(v) = valign {
        tb = tb.vertical_alignment(v);
    }
    if wrap {
        tb = tb.text_wrapping(TextWrapping::Wrap);
    }
    tb.tooltip(text)
}

/// 账号操作按钮文字：按请求状态 + 当前请求动作给出反馈。
/// 三个操作共享一个状态，用 `req` 里的动作类型区分当前在操作哪个。
/// 参考 PiliPlus ActionItem：成功**不**把按钮换成"完成"文字——保持图标+计数，
/// 高亮（accent）由 has_like/has_coin 状态驱动；只短暂显示"操作中…"。
/// 旧签名第 3 参是 `&MutationState<PlayAction>` → 新版 `&ReqState<PlayAction>`。
fn action_btn_label(
    action: PlayAction,
    req: &Option<(PlayAction, u32)>,
    state: &ReqState<PlayAction>,
    idle: String,
) -> String {
    let current = req.as_ref().map(|(a, _)| *a) == Some(action);
    match state {
        ReqState::Loading if current => "操作中…".to_string(),
        ReqState::Error(e) if current => err_summary(e),
        _ => idle,
    }
}

/// 按**注释列实际剩余宽度**提前折行（用户要求：固定宽度内永不超过父容器）。
///
/// 右列 400 − 容器 padding 12×2 − 头像 32 − 列间距 6 − 滚动条 ~12 ≈ **326px**
/// 文本域。按视觉宽度（CJK=2、ASCII=1，13px 字 ≈ 6.5px/ASCII、13px/CJK，即
/// 每行 ≈ 50 ASCII ≈ 25 CJK）软换行——长 URL/英文串在行宽到达前被 `\n`
/// 强制折断，绝不溢出右缘（WinUI Wrap 对无空格长串不断行的漏洞用本函数
/// 直接从源头消除）。尊重原始换行（如 B 站评论自带的段落）。
/// 按 **48 列**折行，留滚动条内侧余量。
fn soft_wrap_column(text: &str, col_width: usize) -> String {
    let mut out = String::with_capacity(text.len());
    let mut w = 0usize;
    for ch in text.chars() {
        if ch == '\n' {
            out.push('\n');
            w = 0;
            continue;
        }
        let cw = if ch as u32 >= 0x2E80 { 2usize } else { 1usize };
        if w + cw > col_width {
            out.push('\n');
            w = 0;
        }
        out.push(ch);
        w += cw;
    }
    out
}

/// 评论排序切换 chip：选中高亮，点击回调 idx。
/// 点击走 `on_tapped`（Tapped 路由事件：按下与抬起在同一元素内才算点击）；
/// 回调经 `cx.message(..)` 排队 `PlayerMsg::CommentSort(idx)`（事件回调不改状态）。
fn sort_chip(cx: &mut ViewContext<PlayerWindow>, label: &str, selected: bool, idx: u32) -> View {
    Border::new()
        .background(if selected {
            BILI_PINK()
        } else {
            Color {
                a: 40,
                r: 0xFB,
                g: 0x72,
                b: 0x99,
            }
        })
        .corner_radius(5.0)
        .padding(Thickness::uniform(6.0))
        .on_tapped(cx.message(PlayerMsg::CommentSort(idx)))
        .content(
            crate::ui::kit::text_block(label)
                .font_size(12.0)
                .foreground(if selected {
                    Color {
                        a: 255,
                        r: 0xFF,
                        g: 0xFF,
                        b: 0xFF,
                    }
                } else {
                    TEXT_SECONDARY
                }),
        )
}

/// 评论时间：<7 天显示相对时间，否则 "MM-DD"。
fn fmt_comment_time(ctime: i64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let diff = now.saturating_sub(ctime).max(0);
    if diff < 60 {
        "刚刚".to_string()
    } else if diff < 3600 {
        format!("{}分钟前", diff / 60)
    } else if diff < 86400 {
        format!("{}小时前", diff / 3600)
    } else if diff < 86400 * 7 {
        format!("{}天前", diff / 86400)
    } else {
        let (_, m, d) = civil_from_days(ctime.div_euclid(86400));
        format!("{m:02}-{d:02}")
    }
}

/// 发布时间 → "yyyy-MM-dd HH:mm:ss"（本地时区精确时刻，用户要求不要相对时间）。
/// jiff 处理 unix 秒 → 系统时区转换（Windows 时区正确，不写死 UTC 偏移）。
fn fmt_pubdate(secs: i64) -> String {
    match jiff::Timestamp::from_second(secs) {
        Ok(ts) => {
            let z = ts.to_zoned(jiff::tz::TimeZone::system());
            let d = z.date();
            let t = z.time();
            format!(
                "{}-{:02}-{:02} {:02}:{:02}:{:02}",
                d.year(),
                d.month(),
                d.day(),
                t.hour(),
                t.minute(),
                t.second()
            )
        }
        Err(_) => String::new(),
    }
}

/// 自 1970-01-01 的天数 → (年, 月, 日)（Howard Hinnant civil_from_days，UTC）。
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}

/// 估算按钮渲染宽度（DIP）：13px 字体 + Button 默认 padding。
/// 浮窗要锚定在收藏/分享按钮上方，但按钮文案随计数/状态变化（如
/// "⭐ 789" ↔ "★ 已收藏 123"），无法拿到精确坐标，用字符宽度估算水平
/// 位置（误差 ~10px，浮窗 240 宽足以覆盖按钮区域）。
fn est_btn_w(s: &str) -> f64 {
    const PAD: f64 = 26.0; // 默认 Button 水平 padding 合计
    let mut w = PAD;
    for c in s.chars() {
        let cw = if (c as u32) >= 0x1F000 {
            20.0 // emoji（👍⭐★📌🔗 等）
        } else if (c as u32) >= 0x2E80 {
            14.0 // CJK
        } else {
            8.0 // 数字 / 空格 / ASCII
        };
        w += cw;
    }
    w
}

/// 操作失败摘要（按钮宽度有限，取错误前缀 + 省略号）。
/// 不再用"失败（未登录）"这种固定误导文案——未登录时按钮已禁用，
/// 走到 Error 的都是"已登录但请求被拒"（如 B 站 -403 风控），如实显示原因。
/// **错误信息宽度放宽**：评论加载失败等场景误报"失败(HTTP r…)"根本看不到
/// 具体原因（用户反馈）。压缩到前 88 字符（约 280px 内），关键状态码/关键词
/// （HTTP 4xx / -412 / 风控 / 超时）完整可读。
fn err_summary(e: &str) -> String {
    let trimmed = e.trim();
    if trimmed.is_empty() {
        "失败".to_string()
    } else {
        let head: String = trimmed.chars().take(88).collect();
        format!("失败: {head}")
    }
}
