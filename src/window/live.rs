//! 直播播放窗口（独立 WinUI 窗口，每窗口一个组件实例）
//!
//! 点击直播列表卡片直接弹窗播放（不在主窗口内渲染直播详情页——主窗口内渲染
//! 直播页曾出现 UI 挂起/卡死）。窗口内后台拉取直播间详情（标题/主播/流地址），
//! 成功且有流则自动 open_live 播放；失败/未开播/断流/重连失败显示 overlay。
//!
//! 旧版的"单直播窗口约束"（thread_local `WindowHandle` + 开新窗先关旧窗）随新版
//! reactor 的多窗口能力一并删除：每个直播窗口 = 一个 `LiveWindow` 组件实例，
//! 开窗经 `crate::core::window_bus` 入队，由根组件在自己的 tick 里 `open_window`。

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use windows_reactor::*;

use crate::model::LiveRoomDetail;
use crate::playback::Player;
use crate::api::live::{start_danmaku_stream, LiveDanmakuEvent, LiveDanmakuStream};
use crate::ui::kit;

// 品牌色 / 文字 / 卡片色走 `crate::ui::kit` 的调色板真源（跟随系统明暗的函数）。
// 本文件此前自带一份拷贝，浅色主题下就是白底白字——不要再复制回来。
const WHITE: Color = Color {
    a: 255,
    r: 0xFF,
    g: 0xFF,
    b: 0xFF,
};

/// WinUI 标题栏标准高度（DIP）：与 WinUI TitleBar Standard 高度一致。
/// 标题栏作为**独立叠加层**放在 root 顶部（不占布局行）——TitleBar 参与 grid
/// 行布局会让所在 grid 的 measure 拿到 Infinity 约束，STAR 行退化为按内容高度
/// （直播页 video_area 会抖高/塌缩）。内容区用 padding-top 留出此高度。
const TITLEBAR_H: f64 = 32.0;

/// WinUI 标题栏文本：标题超长用感叹号省略（与播放页同款，见 `window/player.rs`）。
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

/// open_live 后等待真正播放的宽限期：Erika 的 `open` 是异步提交（返回 OK 只是
/// 排队后台 open），bg_open HTTP 连接 + FLV demux + 首帧解码需 1~2s 才真正进入
/// Playing。此期间轮询 `is_playing()=false` 会把正在连接的直播误报为断流。
/// 10s 足够覆盖慢网络；超出仍未播放才视为断流（连接失败/主播下播）。
const OPEN_CONNECT_GRACE: Duration = Duration::from_secs(10);

/// 断流自动重连：检测到 is_playing 掉线后延迟 AUTO_RECONNECT_DELAY 自动重开
/// 一次（复用现有 open effect 重连缓存流地址），连续 AUTO_RECONNECT_MAX 次未
/// 恢复才放弃、转手动"重新连接"按钮。直播流偶发中断（网络抖动/服务器断开）很常见，
/// 不该每次都要用户手动点。
const AUTO_RECONNECT_DELAY: Duration = Duration::from_secs(2);
const AUTO_RECONNECT_MAX: u32 = 3;

/// 自动重连**全局预算**（跨"连上了又断"的抖动流）。
///
/// 只按"单轮连续失败次数"限流是不够的：抖动流（连上几秒又断）每恢复一次就把
/// `attempts` 清零，于是以约 `OPEN_CONNECT_GRACE` 的周期**无限**自动重开——
/// 每次都是完整 open（HTTP 握手 + 探测 + 建链），对服务器是持续风暴，对用户是
/// 画面反复黑屏又亮起。故再加一层预算：预算窗口内累计自动重开 ≤
/// AUTO_RECONNECT_BUDGET 次；只有**连续稳定播放** AUTO_RECONNECT_STABLE 才认定
/// 流真的恢复了、预算清零。抖动流永远达不到"稳定"，几次之后就不再自动重开，
/// 转给用户手动决定（overlay 的"重新连接"会重拉详情换新流地址）。
const AUTO_RECONNECT_BUDGET: u32 = 5;
const AUTO_RECONNECT_STABLE: Duration = Duration::from_secs(60);

/// 直播播放器 UI 状态（按钮/音量快照）
#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct LivePlayState {
    is_playing: bool,
    volume: f64,
    /// 用户主动暂停（区分断流：断流时 is_playing=false 但未暂停）
    paused_by_user: bool,
}

/// 断流自动重连状态（轮询内维护；真正稳定恢复播放后清零）。
/// `pending` 防 500ms 轮询每帧重复触发重连；`fire_at` 实现延迟重连。
#[derive(Debug, Clone)]
struct AutoReconnectState {
    /// 已排队待触发（检测到断流的第一帧置位）
    pending: bool,
    /// 本轮断流的连续自动重连次数（达到 AUTO_RECONNECT_MAX 后放弃本轮，转手动）
    attempts: u32,
    /// 延迟触发时刻
    fire_at: std::time::Instant,
    /// 预算窗口内累计的自动重开次数（跨"恢复又断"；达 AUTO_RECONNECT_BUDGET 即耗尽）
    window_reopens: u32,
    /// 被判定为"稳定播放"的起点（连续 playing 到超过 AUTO_RECONNECT_STABLE 才算）
    stable_since: Option<std::time::Instant>,
    /// 预算耗尽：不再自动重开，overlay 转手动"重新连接"（重拉详情换新流地址）
    exhausted: bool,
}
impl Default for AutoReconnectState {
    fn default() -> Self {
        Self {
            pending: false,
            attempts: 0,
            fire_at: std::time::Instant::now(),
            window_reopens: 0,
            stable_since: None,
            exhausted: false,
        }
    }
}

/// 弹幕面板条目（普通弹幕 / 系统消息）
#[derive(Debug, Clone, PartialEq)]
enum DanmakuItem {
    /// 普通弹幕：用户名 + 文本 + 弹幕颜色
    Danmaku {
        /// 全局递增唯一 id（reconciler key：头插后旧行按 key 复用，不全量重建）
        id: u64,
        uname: String,
        text: String,
        color: u32,
    },
    /// 系统消息（礼物/SC/进场/上舰，已格式化文本）
    System { id: u64, text: String },
}

/// 弹幕行唯一 id 分配器（新增/历史弹幕各分配一个，保证 key 全局唯一）
static NEXT_DANMAKU_ID: AtomicU64 = AtomicU64::new(1);

// 弹幕发送输入框的非受控文本缓存（打字只写入本窗口的 cell：不触发重渲染；
// 点"发送"时读取）与它绑定的回调实例，都是**组件实例字段**
// （见 `LiveWindow::danmaku_input` / `LiveWindow::danmaku_input_cb`）。
//
// 曾用进程级 `static` + `thread_local!`：而本项目支持多窗口同开，同开两个直播
// 窗时 A 窗输入的文字会被 B 窗的"发送"按钮读走（B 窗一"发送"就发出去 A 窗的
// 内容，A 窗的输入框还被清空）。归属就该是实例——`send_clear_key` 一直是实例
// 字段，两者必须同属一个窗口。
//
// 与搜索框同一套做法（见 `ui/page/search.rs`）：`on_text_changed` 的 Callback 跨
// 渲染复用同一实例只是一种**省开销**的做法——回调实例变化只带来一次事件回调表
// 替换（`SetRoutedCallback`）的开销；事件订阅本身只在 active 变化时才
// subscribe/unsubscribe，不会反复 detach/attach，也与 TSF 输入法组合无关。
// 故 Callback 在 `create` 里建一次存字段，`view` 只 clone 同一个实例。

/// 弹幕面板保留的最大条数（超出丢弃最早弹幕）
const MAX_DANMAKU_LINES: usize = 120;
/// 弹幕面板宽度（视频区右侧竖条；隐藏/无弹幕时置 0）
const DANMAKU_PANEL_WIDTH: f64 = 300.0;
/// 弹幕面板默认背景透明度（0-1，0=全透 / 1=不透明黑底）。贴近全透明的浅暗色，
/// 不压黑画面。用户可经控制条滑杆调节（范围 0-100%，持久化）。
const DANMAKU_ALPHA_DEFAULT: f64 = 0.19;
/// 一批弹幕的**合并窗口**：等到有新弹幕后再多等这么久，把窗口内到达的弹幕攒成
/// 一批一次性搬回 UI。
///
/// 为什么需要：热门房间 100 条/s，逐条投递 = 每秒上百次 `update` + 上百次弹幕面板
/// 重建。攒批把重渲染压到每秒几次；200ms 严格小于旧实现"250ms 定时器"的最坏
/// 延迟（旧：0~250ms 排队等 tick；新：固定 200ms，且不再有空房间的空转唤醒）。
const DANMAKU_BATCH_WINDOW: Duration = Duration::from_millis(200);
/// 弹幕透明度**落盘**去抖：拖动滑杆时每个步进都是一条 `SetDanmakuAlpha` 消息
/// （每秒几十条），落盘是 `create_dir_all` + 开文件/写/关，不能跟着步进跑。
/// 停手这么长时间后才写一次（内存值 + 重渲染是每步进立即生效的）。
const DANMAKU_ALPHA_SAVE_DEBOUNCE: Duration = Duration::from_millis(500);
/// 系统消息金色
const GOLD: Color = Color {
    a: 255,
    r: 0xFF,
    g: 0xC7,
    b: 0x53,
};

// ===================== 弹幕面板透明度偏好（持久化 %LOCALAPPDATA%\bili-rs\danmaku_alpha.json） =====================

static DANMAKU_ALPHA: OnceLock<Mutex<f64>> = OnceLock::new();

fn danmaku_alpha_inner() -> &'static Mutex<f64> {
    DANMAKU_ALPHA.get_or_init(|| {
        let saved = std::fs::read_to_string(danmaku_alpha_path())
            .ok()
            .and_then(|s| s.trim().parse::<f64>().ok())
            .map(|v| v.clamp(0.0, 1.0))
            .unwrap_or(DANMAKU_ALPHA_DEFAULT);
        Mutex::new(saved)
    })
}

fn danmaku_alpha_path() -> std::path::PathBuf {
    crate::core::storage::data_dir().join("danmaku_alpha.json")
}

/// 当前弹幕面板透明度（0-1）
pub fn danmaku_alpha() -> f64 {
    *danmaku_alpha_inner().lock().unwrap()
}

/// 更新弹幕面板透明度的**内存值**（0-1，不落盘）。
/// 拖动滑杆的每个步进都会走到这里：只改内存 + 由本组件重渲染（背景 alpha 立即
/// 跟手），落盘交给 [`persist_danmaku_alpha`]。
fn store_danmaku_alpha(v: f64) {
    *danmaku_alpha_inner().lock().unwrap() = v.clamp(0.0, 1.0);
}

/// 把当前弹幕透明度落到磁盘（去抖后 / 窗口关闭时才调用）。
/// 文件系统开销（建目录 + 开文件 + 写 + 关）实打实，不能在 UI 线程按拖动步进
/// 频率跑；失败也不再静默吞掉——用户改了偏好却重启后回退，得留条线索。
fn persist_danmaku_alpha() {
    let v = danmaku_alpha();
    let path = danmaku_alpha_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(e) = std::fs::write(&path, format!("{v}")) {
        crate::core::diag::diag(format!("[live_window] 弹幕透明度落盘失败: {e}"));
    }
}

/// 弹幕颜色 u32 → Color
fn danmaku_color(v: u32) -> Color {
    Color {
        a: 255,
        r: ((v >> 16) & 0xFF) as u8,
        g: ((v >> 8) & 0xFF) as u8,
        b: (v & 0xFF) as u8,
    }
}

// ===================== 交换链桥（Erika ↔ 新版 reactor） =====================
//
// 旧 API：`SwapChainPanel::panel_native_raw()` 拿 `ISwapChainPanelNative*` 交给
// `Player::attach_panel(raw, ..)`；Erika 自建 composition 交换链后自己调
// `ISwapChainPanelNative::SetSwapChain`。
//
// 新 API：`ElementRef<SwapChainPanel>` 只提供 `request_set_swap_chain(IUnknown, cb)`
// / `request_clear_swap_chain(cb)`——方向相反（宿主把交换链交给面板），且不再暴露
// 原生面板指针。下面的 [`PanelProxy`] 在两者之间搭桥：它实现最小
// `ISwapChainPanelNative` vtable，把 Erika 的 `SetSwapChain(chain)` 调用**转发**给
// 新版 reactor 的 `request_set_swap_chain(chain)`（`SetSwapChain(null)` →
// `request_clear_swap_chain`）。于是 `Player::attach_panel(代理指针, ..)` 照旧可用，
// 交换链最终仍由新版 reactor 挂到真实 SwapChainPanel 上（与 `window/player.rs` 同款桥）。
//
// 安全性契约（`unsafe` 依据）：
// - 代理对象的地址在组件生命周期内稳定（`LiveWindow::panel_proxy` 用 `Box` 持有），
//   且该字段声明在 `player` 之后；卸载时 reactor 先在 `TypedScope` 的 Drop 里
//   cleanup effects（`LiveSurfaceGuard` 停播并释放 `Player`，Erika 会经代理调
//   `SetSwapChain(null)`），再析构组件字段 → 那一刻代理必然仍存活。
// - vtable 与代理对象都只在 UI 线程使用（Erika 在 attach/detach/resize surface 时
//   同步调用）。
// - `set_swap_chain` 收到的是**借用**（Erika 未 AddRef），转发前必须先 AddRef 得到
//   一份自有引用（`IUnknown::clone`），再交给 reactor。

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
    // 代理是组件级存活对象，引用计数无意义（永不释放）。
    2
}

unsafe extern "system" fn proxy_release(_this: *mut c_void) -> u32 {
    1
}

/// 把 Erika 的 `ISwapChainPanelNative::SetSwapChain(chain)` 转发给新版 reactor。
/// `chain` 为空 = 摘链。
///
/// ⚠️ **转发不是同步生效的**（必须知道的风险，别以为这里返回 S_OK 就等于面板
/// 已经挂/摘完了）：`request_set_swap_chain` / `request_clear_swap_chain` 只是把
/// 工作排进 reactor 的 native-work 队列，由宿主在稍后的 dispatch 里执行。由此
/// Erika 依赖的两条时序保证在本桥上是**不成立**的：
///
/// 1. Erika 在 `panel_clear_swap_chain` 之后**立刻** drop / ResizeBuffers 旧链
///    （`erika/renderer/d3d11.rs` 有长注释：释放旧链前必须先摘除，否则与在飞的
///    异步 present 竞态 → 旧 backbuffer 被合成器消费 → use-after-free 闪退）。
///    本桥把"先摘除"变成了"稍后摘除"，那个窗口内旧链仍挂在面板上。
/// 2. 面板未绑定、或队列满时入队返回 false：旧实现直接丢弃返回值 → Erika 认为
///    挂链成功 → **黑屏且没有任何错误码**（用户侧只能看到一个不动的面板）。
///
/// 所以在**不改 reactor 的前提下**（那是另一个仓库的接口），本桥至少要做到
/// "如实上报"：入队被拒就返回失败 HRESULT，让 Erika 能报错/走自己的失败分支，
/// 而不是被骗成成功。至于时序（1），目前无解——只能留给后来者：真要做同步语义，
/// 得让 reactor 暴露一个可等待的完成点（或本桥自己循环泵消息等到 completion 回调）。
unsafe extern "system" fn proxy_set_swap_chain(this: *mut c_void, chain: *const c_void) -> i32 {
    if this.is_null() {
        return 0x8000_4005u32 as i32; // E_FAIL
    }
    // SAFETY: this 由本文件创建，恒为 `PanelProxy` 且存活于组件生命周期内。
    let proxy = unsafe { &*(this as *const PanelProxy) };
    let raw = chain as *mut c_void;
    // SAFETY: 借用 → 自有：`from_raw_borrowed` 不 AddRef，`clone()` 会 AddRef。
    // 新版 windows-core 把它降为 `Interface` trait 的方法（`IUnknown` 上不再有
    // 同名关联函数），故经 trait 路径调用；指针先绑定到局部量，借用才有生命周期。
    let borrowed =
        unsafe { <windows_core::IUnknown as windows_core::Interface>::from_raw_borrowed(&raw) };
    match borrowed {
        Some(unknown) => {
            let owned = unknown.clone();
            // 返回 false = 面板当前未绑定，或 native-work 队列已满拒绝入队。
            // 两种情况下面板都**没有**拿到这条链，必须让 Erika 知道。
            if !proxy.surface.request_set_swap_chain(owned, |_| {}) {
                crate::core::diag::diag(
                    "[live_window] 交换链挂载入队被拒（面板未绑定或 native-work 队列满）\
                     → 上报 E_FAIL（否则面板无链、黑屏且无错误码）",
                );
                return 0x8000_4005u32 as i32; // E_FAIL
            }
        }
        None => {
            // 摘链同理：false 无法区分"面板本来就没绑定"（无需摘）与"队列满没排上"。
            // 对 Erika 的"释放旧链前必须先摘除"这条不变量，两者都不能证明已摘除，
            // 故一律如实上报失败（Erika 收到失败会按"panel 已失效"继续释放旧链，
            // 这正是它注释里写明的兜底策略）。
            if !proxy.surface.request_clear_swap_chain(|_| {}) {
                crate::core::diag::diag(
                    "[live_window] 交换链摘除入队被拒（面板未绑定或 native-work 队列满）\
                     → 上报 E_FAIL：异步摘链本就不保证在旧链 drop 前生效",
                );
                return 0x8000_4005u32 as i32; // E_FAIL
            }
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

/// 打开直播窗口（点击直播卡片直接弹窗；room_id 用于后台拉取详情/流地址）
///
/// 新版 reactor 删掉了 `ReactorWindow` / `WindowHandle`，开窗只能由持有
/// `ComponentContext` 的组件调 `open_window`；而这里是无 ctx 的深层卡片回调，
/// 因此改为入队 `window_bus`（由根组件 tick 消费）。旧版的"单窗口约束/关闭
/// 已有窗口"逻辑随即删除——多窗口由 reactor 原生支持。
pub fn open_live_window(room_id: u64) {
    // 只留 diag：这里原本还有一条同内容的 eprintln!，等于把同一行日志写两份，
    // 且 stderr 那份会进不参与启动清理的 %TEMP%\bili-rs-stderr.log（无限增长）。
    crate::core::diag::diag(format!("[live_window] open_live_window room_id={room_id}"));
    crate::core::window_bus::request(crate::core::window_bus::WindowRequest::Live { room_id });
}

/// 直播窗口消息。
///
/// 事件回调（控件事件 / 表面事件 / 定时器）只排队消息，`update` 里改状态。
/// 需要 `Send`：详情拉取与弹幕发送走 `spawn_background`（网络 IO 不阻塞 UI，
/// 等价于旧实现的 `fire` 后台通道）。
#[derive(Debug, Clone)]
pub enum LiveMsg {
    /// 外观已变更：重绘一次，`view()` 自己重新读外观。
    AppearanceChanged,
    /// 交换链表面事件（`Metrics` 尺寸变化 / `Rendering` 每帧）
    Surface(SwapChainPanelEvent),
    /// resize 去抖到点：真正下发布局尺寸
    ApplyResize,
    /// 500ms 状态轮询 tick（`set_timeout` 自唤醒链）
    PollTick,
    /// 播放/暂停（断流时 → 重连）
    TogglePlay,
    /// 音量滑杆（0-100）
    Volume(f64),
    /// 弹幕面板透明度滑杆（0-100）：只改内存 + 重渲染，落盘去抖
    SetDanmakuAlpha(f64),
    /// 弹幕透明度落盘去抖到点：真正写文件
    PersistDanmakuAlpha,
    /// 弹幕面板显示/隐藏
    ToggleDanmakuVisible,
    /// 退出直播（关闭窗口）
    Exit,
    /// 重试/重新连接（**重新拉详情** + 重新 open）。
    /// 断流放弃自动重连后的 overlay 按钮也走这里：复用 `self.detail.stream_url`
    /// 只会在可能已失效的旧地址上重试，必须重新拉一次详情拿新流地址。
    Retry,
    /// 发送弹幕（点击"发送"）
    SendDanmaku,
    /// 后台拉取详情完成
    DetailLoaded(std::result::Result<LiveRoomDetail, String>),
    /// 后台发送弹幕完成
    DanmakuSent(std::result::Result<(), String>),
}

/// 直播窗口组件：旧 `live_window(cx, room_id)` 根渲染函数的组件化。
/// 所有旧 `use_state` / `use_ref` / `use_reducer` 状态都搬到这里成为普通字段。
pub struct LiveWindow {
    /// 房间号（`Input` 副本；后台任务/日志用）
    room_id: u64,
    /// 播放器句柄（UI 线程创建/驱动）。`Arc<Mutex<_>>`：卸载守卫也要能停它。
    /// **槽位可能暂时为空**：`try_open_live` 会把 `Player` take 出去做阻塞网络
    /// IO（见那里的注释），期间所有访问者看到 None 即跳过。
    player: Arc<Mutex<Option<Player>>>,
    /// `open_live` 是否正在进行（此时 `player` 槽位为空）：禁止重入 open、
    /// 禁止重建 Player（会与在飞的 open 抢同一块面板）。
    open_in_flight: bool,
    /// 交换链桥代理（`Player::attach_panel` 的 `ISwapChainPanelNative*` 入参）。
    /// 字段顺序必须在 `player` 之后：`Player` 析构时会经代理摘交换链，代理须仍存活。
    panel_proxy: Option<Box<PanelProxy>>,
    /// 播放器 UI 状态（按钮/音量快照）
    play_state: LivePlayState,
    /// open 期间（`player` 槽位为空）用户拖动音量暂存的待写值：
    /// open 完成后补写内核，否则下一轮 poll 回读内核真值会把音量拨回去。
    pending_volume: Option<f64>,
    /// 用户暂停状态（轮询读最新值，旧 `use_ref` 快照会停在 effect 创建时）
    paused: bool,
    /// 断流标记（!is_playing && 非用户暂停 && 已成功 open）
    disconnected: bool,
    /// open 失败原因（显示 overlay）
    open_error: Option<String>,
    /// 连接宽限期起点（Player 创建 / open_live 成功 / 重连时刷新）。宽限期内
    /// 轮询不报断流——open 为异步提交，真正 Playing 前 is_playing=false。
    open_grace: Option<std::time::Instant>,
    /// 直播间详情（后台拉取）：标题/主播/流地址
    detail: Arc<Mutex<Option<LiveRoomDetail>>>,
    /// 详情拉取错误
    detail_err: Arc<Mutex<Option<String>>>,
    /// 详情拉取触发计数（诊断 + 重试递增）
    detail_req: u32,
    /// 详情是否加载中
    detail_loading: bool,
    /// 标题/主播名（详情拉取成功后更新显示）
    title: String,
    up_name: String,
    /// 实时弹幕：后台线程维持 WS（自动重连），由弹幕面板子组件
    /// （[`DanmakuPanel`]）派等待任务按需搬运（新弹幕在头部，保留最近
    /// MAX_DANMAKU_LINES 条）。
    danmaku_stream: Arc<Mutex<Option<Arc<LiveDanmakuStream>>>>,
    /// 弹幕列表（新弹幕在头部）。
    ///
    /// 用 `VecDeque` 而不是 `Vec`：实时弹幕是**头插**（最新的显示在最上面）。
    /// `Vec::insert(0, ..)` 每次都要把整个列表（最多 120 项、每项含两个 String）
    /// 向尾部 memmove，而一批搬运一次能到几十条——等于在 UI 线程里连着做几十次
    /// O(n) 元素搬移。`VecDeque::push_front` 是 O(1)（环形缓冲，一个元素都不搬），
    /// 且正序迭代仍是"最新 → 最旧"、`truncate` 保留前 N 条的语义也与 `Vec` 一致，
    /// 渲染侧无需改动。
    danmaku_items: Arc<Mutex<VecDeque<DanmakuItem>>>,
    /// 弹幕列表的**版本号**：只在"父组件自己往队列里塞了东西"（历史弹幕合并）
    /// 时 +1——它随 `Input` 传给弹幕面板子组件（[`DanmakuPanel`]）；实时弹幕由
    /// 子组件自己搬运、自己重组，不经过这里。
    danmaku_version: u64,
    /// 弹幕发送输入框的非受控文本缓存（**本窗口私有**，见文件顶部说明）
    danmaku_input: Arc<Mutex<String>>,
    /// 与输入框绑定的稳定回调实例（`create` 建一次；跨渲染 clone 同一个 Rc，
    /// 重复新建会打断输入法 TSF 组合 → 中文上不了屏）
    danmaku_input_cb: Callback<String>,
    /// 弹幕面板可见性（弹幕行 💬 按钮切换；隐藏时宽度 0 但仍收集弹幕，重开即恢复）
    danmaku_visible: bool,
    /// 弹幕面板背景透明度（0-1，控制条滑块调节 + 持久化）
    danmaku_alpha: f64,
    /// 弹幕发送状态提示（`Ok` "已发送" / `Err` 失败原因）。
    ///
    /// 注意显式 `std::result::Result`：windows_reactor::* 的 `Result` 别名只收
    /// 1 个泛型参数（错误类型固定），两个泛型的发送结果必须用 std 的。
    send_status: Option<std::result::Result<String, String>>,
    /// 弹幕发送是否进行中（发送中按钮 disabled，不重复触发）
    send_loading: bool,
    /// **已删除**：`send_clear_key`（"发送成功就自增、逼 reconciler 重建一个空
    /// TextBox"）。
    ///
    /// 它是给"非受控输入框"打的补丁，而它**自己就是元凶**：重建 `TextBox` 会丢
    /// 焦点、打断中文输入法候选。改成受控（`.text(danmaku_input 的当前值)`）之后，
    /// 清空只是把真源置空、下一帧自动声明空串 —— 见 `view` 里那个输入框的注释。
    /// 断流自动重连状态（轮询内维护）
    reconnect_state: AutoReconnectState,
    /// 待处理的交换链尺寸：**(宽, 高) 是 DIP**，即直接取
    /// `SwapChainPanelEvent::Metrics` 的 width/height（**不乘**合成缩放）；
    /// 第三项是该事件的合成缩放，只交给内核把弹幕/字幕视口从逻辑单位
    /// 换算回物理像素（`Player::resize(w, h, scale)` 的 scale 参数）。
    ///
    /// **按 DIP 建链是刻意的，不是漏乘缩放**：SwapChainPanel 把交换链内容按
    /// DIP 坐标映射到面板，按物理像素建链会让内容比面板大 scale 倍、屏幕上
    /// 只剩左上角一块（历史 bug；150% 缩放下必现）。
    /// 注：`Player::attach_panel` / `Player::resize` 的文档仍写"物理像素"，
    /// 与实现相反——以本处（DIP）为准，那两处待另一个改动统一。
    pending_size: Option<(u32, u32, f64)>,
    /// 交换链面板引用（挂/摘交换链 + 表面事件观察）
    surface: ElementRef<SwapChainPanel>,
    /// 交换链**帧消息**在飞标志（节流用，见 `view` 里 observe_surface 的注释）：
    /// 每帧一条 `Surface(Rendering)` 消息 = 一次 `update` + 一次全树重建；
    /// 重建比一帧慢时消息会无限堆积。置位由事件回调做，复位在 `view()` 末尾。
    /// `Arc<AtomicBool>`：回调要跨渲染持有（`Fn + 'static`）。
    render_msg_in_flight: Arc<std::sync::atomic::AtomicBool>,
    /// 500ms 轮询 timer（自唤醒链：每次 tick 末尾 arm 下一个）
    poll_timer: Option<ComponentTimer>,
    /// resize 去抖 timer（一次性）
    resize_timer: Option<ComponentTimer>,
    /// 弹幕透明度落盘去抖 timer（一次性：停手 500ms 后写文件）
    danmaku_alpha_timer: Option<ComponentTimer>,
    /// 状态翻转日志节流 key（照抄旧实现静态 LAST_KEY 的语义，改为实例字段）
    last_state_key: u64,
}

/// 卸载守卫：观察退订 + 交换链摘除 + 播放器/弹幕流停止。
///
/// `use_effect_guard` 的 guard 在组件移除时（effect cleanup）被 drop →
/// 面板销毁前先 `request_clear_swap_chain`（铁律：卸载前必须摘除交换链），
/// 再退订表面观察（字段 drop 顺序晚于本 Drop）。
struct LiveSurfaceGuard {
    /// 表面事件观察句柄（drop 即退订）
    observation: ElementObservation,
    /// 面板引用（摘交换链）
    surface: ElementRef<SwapChainPanel>,
    player: Arc<Mutex<Option<Player>>>,
    danmaku_stream: Arc<Mutex<Option<Arc<LiveDanmakuStream>>>>,
}

impl Drop for LiveSurfaceGuard {
    fn drop(&mut self) {
        crate::core::diag::diag("[live_window] 卸载：解绑交换链 + 停渲染循环 + release 播放器");
        // 卸载前必须摘除交换链（未挂也安全：面板已解绑时 request 返回 false）
        let _ = self.surface.request_clear_swap_chain(|_| {});
        Self::teardown(&self.player, &self.danmaku_stream);
    }
}

impl LiveSurfaceGuard {
    /// 停播 + take 释放 Player（照抄 `window/player.rs` 的修复：只 stop 不 take 会因
    /// 闭包仍持引用导致 Erika runtime 滞留不释放），并关掉弹幕后台线程。
    /// 幂等：字段已是 None 时全部空转。
    fn teardown(
        player: &Arc<Mutex<Option<Player>>>,
        danmaku_stream: &Arc<Mutex<Option<Arc<LiveDanmakuStream>>>>,
    ) {
        let mut guard = player.lock().unwrap();
        if let Some(p) = guard.as_mut() {
            p.stop();
        }
        *guard = None;
        drop(guard);
        if let Some(s) = danmaku_stream.lock().unwrap().take() {
            crate::core::diag::diag("[live_window] 关闭实时弹幕流");
            s.stop();
        }
    }
}

impl Drop for LiveWindow {
    fn drop(&mut self) {
        // 兜底清理（守卫可能已先跑过，幂等）
        LiveSurfaceGuard::teardown(&self.player, &self.danmaku_stream);
        // 落盘去抖的尾巴：关窗前最后一段拖动还在 500ms 计时里，定时器随组件
        // 一起被取消 → 不补这一次，用户刚调好的透明度就丢了（下次开窗回退）。
        persist_danmaku_alpha();
    }
}

impl LiveWindow {
    /// 重新武装一个 `set_timeout` 定时器（新库唯一的定时器 API，替代旧
    /// `DispatcherTimer`）。旧 timer 直接丢弃即可：`ComponentTimer` 的 `Drop`
    /// 本身就是"取消投递"（`impl Drop for ComponentTimer { drop → cancel() }`），
    /// 显式再 `cancel()` 一次等于每个 tick 多跑一遍 WinRT `Stop`。
    fn rearm(
        slot: &mut Option<ComponentTimer>,
        cx: &ComponentContext<Self>,
        delay: Duration,
        msg: LiveMsg,
    ) {
        *slot = None;
        match cx.set_timeout(delay, msg) {
            Ok(t) => *slot = Some(t),
            Err(e) => crate::core::diag::diag(format!("[live_window] set_timeout 失败: {e}")),
        }
    }

    /// 启动/续接 500ms 状态轮询（自唤醒链：定时器到点投递 tick，update 再起下一个）。
    ///
    /// 这是本窗口**唯一**的周期定时器：播放状态只能靠轮询内核拿（Erika 不为
    /// is_playing/音量提供事件），而弹幕搬运是事件驱动的（见 [`DanmakuPanel`]）
    /// ——不再有一条 250ms 链陪着空转。
    fn arm_poll(&mut self, cx: &ComponentContext<Self>) {
        Self::rearm(
            &mut self.poll_timer,
            cx,
            Duration::from_millis(500),
            LiveMsg::PollTick,
        );
    }

    /// 后台拉取直播间详情（进入窗口 / 重试）。
    fn spawn_detail(cx: &ComponentContext<Self>, room_id: u64) {
        crate::core::diag::diag(format!(
            "[live_window] live_room_detail 后台开始 room_id={room_id}"
        ));
        let _ = cx.spawn_background(move |_cancel| {
            LiveMsg::DetailLoaded(crate::api::live::live_room_detail(room_id))
        });
    }

    /// 面板就绪后创建 `Player` 并把交换链桥挂到面板（旧 `on_mounted` 的等价物）。
    fn create_player(&mut self) {
        // open 进行中禁止重建：此时 `player` 槽位是空的（`try_open_live` 把
        // Player take 出去做网络 IO），但面板仍是绑定状态——重建会再挂一条交换链
        // 到同一块面板，并与在飞的 open 互相覆盖（放回时谁赢、谁的链被丢都不确定）。
        if self.open_in_flight {
            crate::core::diag::diag("[live_window] open 进行中，跳过 Player 重建");
            return;
        }
        if self.player.lock().unwrap().is_some() {
            return; // 幂等
        }
        // `Player::attach_panel` 收的是 `ISwapChainPanelNative*`：新版 reactor 不再
        // 暴露原生面板指针，改由 `PanelProxy` 代理把 Erika 的 `SetSwapChain(chain)`
        // 转发给 `ElementRef<SwapChainPanel>::request_set_swap_chain`（见文件顶部
        // "交换链桥" 一节，与 `window/player.rs` 同款）。代理在 `create` 里就已就位。
        let Some(proxy) = self.panel_proxy.as_ref() else {
            crate::core::diag::diag("[live_window] 面板代理缺失，跳过创建 Player");
            return;
        };
        let raw = (&**proxy as *const PanelProxy) as *mut c_void;
        crate::core::diag::diag("[live_window] 面板就绪：开始创建 Player");
        let mut p = match Player::new() {
            Ok(p) => p,
            Err(e) => {
                crate::core::diag::diag(format!("[live] Player::new failed: {e}"));
                return;
            }
        };
        crate::core::diag::diag("[live_window] Player::new 完成，attach_panel（交换链经代理挂到面板）");
        // 初始尺寸只是占位：Metrics 一到就会用真实（DIP + 合成缩放）resize。
        // 缩放取待处理值，没有就用 1.0（首次 Metrics 通常早于本轮创建）。
        let init_scale = self.pending_size.map_or(1.0, |(_, _, scale)| scale);
        if let Err(e) = p.attach_panel(raw, 960, 540, init_scale) {
            // 同样只留 diag：下面那条已是等价信息，eprintln 是重复的第二份。
            crate::core::diag::diag(format!("[live_window] attach_panel 失败: {e}"));
            return;
        }
        *self.player.lock().unwrap() = Some(p);
        // 从 Player 创建起进入连接宽限期（open 前 / 异步 open 期间不断流）
        self.open_grace = Some(std::time::Instant::now());
        // Player 就绪 → 若详情已就绪则真正 open（旧实现递增 open_req 后由 open
        // effect 执行；详情未就绪时静默跳过，等详情到达再触发）。
        self.try_open_live();
    }

    /// open effect：详情拉到流地址 / 断流重连 / 失败重试都会走到这里。
    /// Player 尚未创建或流地址未就绪时跳过。
    ///
    /// **绝不在锁内做网络 IO**（本函数的核心约束）：`open_live` 是 UI 线程上的
    /// 同步网络 IO——`playback/mod.rs` 写得很清楚（"UI 线程同步网络 IO……4s 连接
    /// 超时 + probe"），Erika 在等待期间会泵 Win32 消息，泵出来的消息可能再次
    /// 进入本组件的回调/消息分发（`window/player.rs` 里记录过同源问题的
    /// "RefCell already borrowed" panic）。而 `Surface(Rendering)`（每帧）、
    /// `PollTick`（每 500ms）等路径都要 `lock()` 同一把 `std::sync::Mutex`——
    /// std Mutex **不可重入**，同线程重入 = 自锁死，窗口再也点不动（不是报错，
    /// 是永久假死，比 panic 更难查）。
    ///
    /// 修法与 `window/player.rs` 对齐：把 `Player` 从槽位里 `take()` 出来，锁只保护
    /// 这一次"取/放"，网络 IO 全程**不持锁**。期间的其它消息看到槽位为空即跳过
    /// （这正是期望语义：open 前后都调了 `pause_rendering`，帧消费本就该停），
    /// 而 `open_in_flight` 拦住重入 open 与 Player 重建。
    fn try_open_live(&mut self) {
        if self.open_in_flight {
            crate::core::diag::diag("[live_window] open 已在进行中，跳过重入请求");
            return;
        }
        let url = self
            .detail
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|d| d.stream_url.clone());
        let Some(url) = url else {
            crate::core::diag::diag("[live_window] open：流地址未就绪，静默跳过");
            return;
        };
        // 取出：锁只在这一条语句里被持有，之后整个 open 都不持锁。
        let Some(mut p) = self.player.lock().unwrap().take() else {
            crate::core::diag::diag("[live_window] Player 未创建（SwapChainPanel 未挂载）");
            return;
        };
        self.open_in_flight = true;
        crate::core::diag::diag("[live_window] open：执行 open_live（已把 Player take 出槽位，不持锁）");
        p.pause_rendering();
        crate::core::diag::diag("[live_window] open_live 开始（UI 线程同步网络 IO，期间不持播放器锁）");
        let result = p.open_live(&url);
        match result {
            Ok(_) => {
                p.resume_rendering();
                p.play();
                self.paused = false;
                // 刷新连接宽限期：open 为异步提交，真正 Playing 前不断流
                self.open_grace = Some(std::time::Instant::now());
                self.disconnected = false;
                self.open_error = None;
                // 音量：open 期间槽位为空，用户若此时拖过音量就先补写内核，再回读
                // （否则下面回读的是旧值，滑杆会被 500ms 轮询按内核真值拨回去）。
                let volume = match self.pending_volume.take() {
                    Some(v) => {
                        p.set_volume(v);
                        v
                    }
                    None => p.volume(),
                };
                self.play_state = LivePlayState {
                    is_playing: true,
                    volume,
                    paused_by_user: false,
                };
                crate::core::diag::diag("[live_window] 直播已连接（等 bg_open + 首帧）");
            }
            Err(e) => {
                p.resume_rendering();
                crate::core::diag::diag(format!("[live_window] open 失败: {e}"));
                self.open_error = Some(e);
            }
        }
        self.open_in_flight = false;
        // 放回槽位。正常情况槽位仍为空；若期间被别的路径占用（面板重建 →
        // create_player 建了新实例），不要把新的覆盖掉——本次取出的实例在此
        // Drop（`Player::drop` 会停掉它并释放 Erika runtime）。
        let mut slot = self.player.lock().unwrap();
        if slot.is_none() {
            *slot = Some(p);
        } else {
            crate::core::diag::diag("[live_window] open 期间播放器已被重建，丢弃本次取出的实例");
        }
    }

    /// 500ms 轮询体（旧 DispatcherTimer 闭包体）：按钮状态同步 + 断流检测 +
    /// 断流自动重连。返回 true 表示需要执行一次 open（调用方在**释放播放器锁
    /// 之后**调用 `try_open_live`，避免重入死锁）。
    ///
    /// 断流 = 已成功 open 且非播放且非用户暂停（直播流正常时一直播放；
    /// Erika 端连接关闭 → 结束态 → is_playing=false）。
    fn poll(&mut self) -> bool {
        let mut want_open = false;
        let mut guard = self.player.lock().unwrap();
        let Some(p) = guard.as_mut() else {
            return false;
        };
        let playing = p.is_playing();
        let user_paused = self.paused;
        // 宽限期内（Player 创建 / open_live 成功 / 重连后）不报断流：
        // open 异步提交，真正 Playing 前 is_playing=false。
        let within_grace = self
            .open_grace
            .map(|g| g.elapsed() < OPEN_CONNECT_GRACE)
            .unwrap_or(false);
        let p_state = p.state();
        let disc = !playing && !user_paused && !within_grace;

        // —— 断流自动重连 ——
        // 直播流偶发中断（网络抖动/服务器断开）很常见：检测到掉线后延迟
        // AUTO_RECONNECT_DELAY 自动重开一次，避免每次都要手动点"重连"。
        // 单轮连续失败达 AUTO_RECONNECT_MAX 放弃本轮；此外还有跨轮次的全局预算
        // AUTO_RECONNECT_BUDGET（防抖动流以"恢复即清零"的方式无限自动重开）。
        if disc {
            // 掉线即作废"稳定播放"计时：预算只认真·连续播放
            self.reconnect_state.stable_since = None;
            if !self.reconnect_state.pending
                && self.reconnect_state.attempts < AUTO_RECONNECT_MAX
                && !self.reconnect_state.exhausted
            {
                self.reconnect_state.pending = true;
                self.reconnect_state.fire_at =
                    std::time::Instant::now() + AUTO_RECONNECT_DELAY;
                crate::core::diag::diag(format!(
                    "[live_window] 断流 state={p_state:?} pos={:.2}s → {:.1}s 后自动重连 (attempt {}/{} 预算 {}/{})",
                    p.position(),
                    AUTO_RECONNECT_DELAY.as_secs_f64(),
                    self.reconnect_state.attempts + 1,
                    AUTO_RECONNECT_MAX,
                    self.reconnect_state.window_reopens,
                    AUTO_RECONNECT_BUDGET
                ));
            } else if self.reconnect_state.pending
                && self.reconnect_state.attempts < AUTO_RECONNECT_MAX
                && std::time::Instant::now() >= self.reconnect_state.fire_at
            {
                // 真正开之前再查一次全局预算：用完就放弃自动重开（overlay 转手动），
                // 不然抖动流会永远"恢复几秒→再断→再自动开"地打服务器。
                if self.reconnect_state.window_reopens >= AUTO_RECONNECT_BUDGET {
                    self.reconnect_state.pending = false;
                    self.reconnect_state.exhausted = true;
                    crate::core::diag::diag(format!(
                        "[live_window] 自动重连预算用尽（{}/{AUTO_RECONNECT_BUDGET} 次，未连续稳定播放 {:.0}s）→ 转手动重连",
                        self.reconnect_state.window_reopens,
                        AUTO_RECONNECT_STABLE.as_secs_f64()
                    ));
                } else {
                    self.reconnect_state.pending = false;
                    self.reconnect_state.attempts += 1;
                    self.reconnect_state.window_reopens += 1;
                    self.open_grace = Some(std::time::Instant::now());
                    want_open = true;
                    crate::core::diag::diag(format!(
                        "[live_window] 自动重连 open_live (attempt {}，预算 {}/{AUTO_RECONNECT_BUDGET})",
                        self.reconnect_state.attempts, self.reconnect_state.window_reopens
                    ));
                }
            } else if self.reconnect_state.attempts >= AUTO_RECONNECT_MAX {
                self.reconnect_state.pending = false;
            }
        } else if playing {
            // 判定"真的恢复了"：必须**连续**播放到 AUTO_RECONNECT_STABLE。
            // 只按"当前在播"清零是不够的——抖动流（连上几秒又断）每次都会走到
            // 这里把计数清掉，于是自动重连永远不放弃。
            let since = *self
                .reconnect_state
                .stable_since
                .get_or_insert_with(std::time::Instant::now);
            self.reconnect_state.pending = false;
            if since.elapsed() >= AUTO_RECONNECT_STABLE {
                if self.reconnect_state.attempts > 0 || self.reconnect_state.window_reopens > 0 {
                    crate::core::diag::diag(format!(
                        "[live_window] 稳定播放 {:.0}s，自动重连计数清零（本轮 {} 次 / 累计 {} 次）",
                        since.elapsed().as_secs_f64(),
                        self.reconnect_state.attempts,
                        self.reconnect_state.window_reopens
                    ));
                }
                self.reconnect_state.attempts = 0;
                self.reconnect_state.window_reopens = 0;
                self.reconnect_state.exhausted = false;
            } else if self.reconnect_state.attempts > 0 {
                // 恢复了但还没到"稳定"：只清本轮连续失败次数（这一轮允许再来，
                // 预算是跨轮次的）。累计预算保留，正是抖动流的判定依据。
                crate::core::diag::diag(format!(
                    "[live_window] 播放恢复（{:.1}s，未达稳定阈值），本轮计数清零、累计预算保留 {}/{}",
                    since.elapsed().as_secs_f64(),
                    self.reconnect_state.window_reopens,
                    AUTO_RECONNECT_BUDGET
                ));
                self.reconnect_state.attempts = 0;
            }
        } else {
            // 宽限期内 / 用户暂停：都不算稳定播放
            self.reconnect_state.stable_since = None;
        }

        self.disconnected = disc;
        let key = (playing as u64) << 62 | (user_paused as u64) << 61 | (within_grace as u64) << 60;
        if key == self.last_state_key {
            return want_open;
        }
        self.last_state_key = key;
        crate::core::diag::diag(format!(
            "[live_window] 轮询状态翻转 playing={playing} paused={user_paused} grace={within_grace} disc={disc} state={p_state:?} pos={:.2}s",
            p.position()
        ));
        self.play_state = LivePlayState {
            is_playing: playing,
            volume: p.volume(),
            paused_by_user: user_paused,
        };
        want_open
    }

    /// 把一批实时弹幕搬进弹幕列表（新弹幕在头部）。返回本次真正新增的条数。
    ///
    /// 搬完必须让弹幕面板重建一次：方法返回前由调用方递增版本号（见
    /// [`DanmakuPanel`] 的 `append`）。
    #[cfg(test)]
    fn append_danmaku(&mut self, events: Vec<LiveDanmakuEvent>) -> usize {
        if events.is_empty() {
            return 0;
        }
        let mut added = 0;
        {
            let mut list = self.danmaku_items.lock().unwrap();
            for ev in events {
                match ev {
                    LiveDanmakuEvent::Danmaku { uname, text, color } => {
                        list.push_front(DanmakuItem::Danmaku {
                            id: NEXT_DANMAKU_ID.fetch_add(1, Ordering::Relaxed),
                            uname,
                            text,
                            color,
                        });
                    }
                    LiveDanmakuEvent::System { text } => {
                        list.push_front(DanmakuItem::System {
                            id: NEXT_DANMAKU_ID.fetch_add(1, Ordering::Relaxed),
                            text,
                        });
                    }
                }
                if list.len() > MAX_DANMAKU_LINES {
                    list.truncate(MAX_DANMAKU_LINES);
                }
                added += 1;
            }
        }
        added
    }
}

impl Component for LiveWindow {
    type Input = u64;
    type Message = LiveMsg;

    fn create(room_id: &u64, cx: &ComponentContext<Self>) -> Self {
        let room_id = *room_id;
        // 外观变更广播：设置页改完，靠这条消息把本窗口叫醒重绘。
        //
        // 存活判据用 `is_alive()`，**不能**用 `send()` 的返回值：`false` 还有
        // 第三种原因"队列瞬时占满"（容量 4096），那时窗口还活着，据此把订阅
        // 判死会让它此后再也不响应外观变更。详见
        // `prefs::appearance::subscribe_checked` 的注释。
        let appearance_tx = cx.sender();
        crate::prefs::appearance::subscribe_checked(move || {
            if !appearance_tx.is_alive() {
                return false;
            }
            let _ = appearance_tx.send(LiveMsg::AppearanceChanged);
            true
        });
        // 弹幕输入框的非受控文本缓存 + 其稳定回调实例：都必须是**本窗口实例**
        // （曾用进程级 static，多窗口同开会串输入，见文件顶部说明）。
        let danmaku_input = Arc::new(Mutex::new(String::new()));
        let mut this = Self {
            room_id,
            player: Arc::new(Mutex::new(None)),
            open_in_flight: false,
            panel_proxy: None,
            play_state: LivePlayState::default(),
            pending_volume: None,
            paused: false,
            disconnected: false,
            open_error: None,
            open_grace: None,
            detail: Arc::new(Mutex::new(None)),
            detail_err: Arc::new(Mutex::new(None)),
            detail_req: 1,
            detail_loading: true,
            title: String::new(),
            up_name: String::new(),
            danmaku_stream: Arc::new(Mutex::new(None)),
            danmaku_items: Arc::new(Mutex::new(VecDeque::new())),
            danmaku_version: 0,
            danmaku_input: danmaku_input.clone(),
            danmaku_input_cb: Callback::new(move |s: String| {
                // 诊断：这条回调**能到达**就证明原生 `TextChanged` 绑上了、事件
                // 没被 revision 检查丢掉（用户 2026-09-29 反馈直播页"弹幕输不进
                // 字、也点不了发送"）。日志里有 → 事件通；日志空 → 事件没上来。
                // 按长度节流：打字期间可能每帧一条，逐条记会冲垮诊断日志。
                static LAST_LEN: AtomicUsize = AtomicUsize::new(usize::MAX);
                let len = s.chars().count();
                if len != LAST_LEN.swap(len, Ordering::Relaxed) {
                    crate::core::diag::diag(format!(
                        "[live_window] 弹幕输入回调到达 len={len}"
                    ));
                }
                // 只写本窗口的 cell：不重渲染、不打断 IME 组合（见文件顶部说明）
                *danmaku_input.lock().unwrap() = s;
            }),
            danmaku_visible: true,
            danmaku_alpha: danmaku_alpha(),
            send_status: None,
            send_loading: false,
            reconnect_state: AutoReconnectState::default(),
            pending_size: None,
            surface: ElementRef::new(),
            render_msg_in_flight: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            poll_timer: None,
            resize_timer: None,
            danmaku_alpha_timer: None,
            last_state_key: u64::MAX,
        };
        // 交换链桥代理：必须在任何 Player 创建之前就位（Erika attach 时要指针）。
        this.panel_proxy = Some(Box::new(PanelProxy {
            vtbl: &PANEL_PROXY_VTBL,
            surface: this.surface.clone(),
        }));
        // 进入直播间 → 启动实时弹幕后台线程（断线自动重连；窗口关闭时 stop）
        crate::core::diag::diag(format!("[live_window] 启动实时弹幕流 room_id={room_id}"));
        *this.danmaku_stream.lock().unwrap() = Some(Arc::new(start_danmaku_stream(room_id)));
        // 拉取直播间详情（旧 detail_req 初始为 1 的 effect）
        Self::spawn_detail(cx, room_id);
        // 唯一一条周期链（500ms 播放状态轮询）；弹幕搬运由弹幕面板子组件
        // （`DanmakuPanel`）自己按需派等待任务，不进这条链。
        this.arm_poll(cx);
        this
    }

    fn update(&mut self, m: LiveMsg, cx: &ComponentContext<Self>) {
        match m {
            LiveMsg::AppearanceChanged => {}
            LiveMsg::Surface(SwapChainPanelEvent::Metrics {
                // 面板绑定标识：换绑后旧绑定的延迟事件会带着旧 id 到达。这里的
                // 尺寸只是"记下最新值、150ms 后重建"，后到的本来就覆盖先到的，
                // 不需要靠它做陈旧判定。
                binding: _,
                width,
                height,
                scale_x,
                scale_y,
            }) => {
                // 记录最新尺寸，实际重建推迟到 150ms 定时器（离开 Metrics
                // 调用栈），合并拖拽期间的连续 resize，避免与 XAML 布局/合成
                // 再入触发 Microsoft.ui.xaml.dll 访问违规。
                //
                // **按 DIP 建链**（不乘合成缩放）：SwapChainPanel 把交换链内容当
                // DIP 坐标映射到面板，按物理像素建链会让内容比面板大 scale 倍、
                // 屏幕上只剩左上角一块。scale 仍留给内核换算弹幕视口。
                let scale = (scale_x.max(0.0001) as f64).max(scale_y.max(0.0001) as f64);
                let pw = width.max(1.0).round() as u32;
                let ph = height.max(1.0).round() as u32;
                self.pending_size = Some((pw, ph, scale));
                Self::rearm(
                    &mut self.resize_timer,
                    cx,
                    Duration::from_millis(150),
                    LiveMsg::ApplyResize,
                );
                // 首次 Metrics = 面板进入树（旧 on_mounted）。open 进行中槽位为空，
                // 但那是"暂时没有"而不是"从未创建"——`create_player` 内部会拦住。
                let need_create = self.player.lock().unwrap().is_none();
                if need_create {
                    self.create_player();
                }
            }
            LiveMsg::Surface(SwapChainPanelEvent::Rendering) => {
                // 渲染循环（UI 帧驱动）：每帧调 p.tick() → render_tick → 消费视频/
                // 音频帧并 Present。必须与播放窗口一致——直播窗口缺此循环时音频帧
                // 不消费，堆积 30/30 满 10 秒触发 Erika audio_output_backpressure
                // fatal → 播放器停止 → UI 误报"直播已断开"。
                //
                // 帧节流标志的**复位在 view() 末尾**（不要在 update 里复位）：一次
                // 帧消息的处理 = update(tick) + 全树重建(view)，整段跑完才算"这一帧
                // 处理完"；在 update 里复位的话，重建耗时期间到达的新帧仍会入队，
                // 队列照样堆满"每个都要重建全树"的陈旧帧消息。
                let mut guard = self.player.lock().unwrap();
                if let Some(p) = guard.as_mut() {
                    let _ = p.tick();
                }
                // open 进行中槽位为空：本帧不 tick（open 前已 pause_rendering，
                // 语义上本就该停），open 完成后帧循环自动继续。
            }
            LiveMsg::ApplyResize => {
                let Some((w, h, scale)) = self.pending_size.take() else {
                    return;
                };
                let mut guard = self.player.lock().unwrap();
                if let Some(p) = guard.as_mut() {
                    p.resize(w, h, scale);
                } else {
                    // open 进行中（Player 被 take 出槽位，见 try_open_live）：
                    // **这次尺寸绝不能丢**。交换链尺寸与面板尺寸不一致，正是
                    // "画面只剩左上角一块 / 被拉伸"那类 bug 的成因；而 Metrics 只
                    // 在尺寸变化时到达，丢了就没人再来提醒。放回待处理值 + 重新
                    // 计时（open 完成即放回播放器，重试自然接上）。
                    crate::core::diag::diag("[live_window] resize 推迟：open 进行中，播放器暂不在槽位");
                    self.pending_size = Some((w, h, scale));
                    Self::rearm(
                        &mut self.resize_timer,
                        cx,
                        Duration::from_millis(150),
                        LiveMsg::ApplyResize,
                    );
                }
            }
            LiveMsg::PollTick => {
                let want_open = self.poll();
                if want_open {
                    self.try_open_live();
                }
                self.arm_poll(cx); // 自唤醒链续接
            }
            LiveMsg::TogglePlay => {
                let disc = self.disconnected;
                let mut open_now = false;
                {
                    let mut guard = self.player.lock().unwrap();
                    if let Some(p) = guard.as_mut() {
                        if disc {
                            // 断流 → 重新 open（重连）；刷新宽限期等待 bg_open + 首帧
                            crate::core::diag::diag("[live_window] 断流重连（控制条，复用当前流地址）");
                            self.open_grace = Some(std::time::Instant::now());
                            // 用户的显式操作重新武装自动重连：否则自动重连预算
                            // 耗尽后，这条路径只会一次次在旧地址上失败，
                            // 用户看不到任何"自动恢复"的可能（overlay 的
                            // "重新连接"走的则是重拉详情，见 LiveMsg::Retry）。
                            self.reconnect_state = AutoReconnectState::default();
                            open_now = true;
                        } else if p.is_playing() {
                            crate::core::diag::diag("[live_window] 用户点击暂停");
                            p.pause();
                            self.paused = true;
                            self.play_state = LivePlayState {
                                is_playing: false,
                                volume: p.volume(),
                                paused_by_user: true,
                            };
                        } else {
                            crate::core::diag::diag("[live_window] 用户点击播放");
                            p.play();
                            self.paused = false;
                            self.play_state = LivePlayState {
                                is_playing: true,
                                volume: p.volume(),
                                paused_by_user: false,
                            };
                        }
                    }
                }
                if open_now {
                    self.try_open_live();
                }
            }
            LiveMsg::Volume(v) => {
                // **必须"写内核 + 回写状态"两件事都做**（受控属性契约）。
                // 声明值来自 `play_state.volume`（view：`Slider::value(volume * 100.0)`），
                // 只写内核不回写状态时：reconciler 每个拖动步进都会把滑杆拨回旧声明
                // 值，滑杆自己发出的回弹事件又按旧值把内核音量设回去 → 音量实际不可调。
                // 拖动步进之间 playing/paused 不翻转，`poll` 的状态 key 不变，不会有
                // "下一轮 500ms 轮询来救场"。
                let vol = (v / 100.0).clamp(0.0, 1.0);
                let mut written = false;
                {
                    let mut guard = self.player.lock().unwrap();
                    if let Some(p) = guard.as_mut() {
                        p.set_volume(vol);
                        written = true;
                    }
                }
                if !written {
                    // open 进行中（Player 被 take 出槽位）：暂存，open 完成后补写内核。
                    // 否则 500ms 轮询会回读内核旧值覆盖 play_state，滑杆被拨回去。
                    self.pending_volume = Some(vol);
                }
                self.play_state.volume = vol;
            }
            LiveMsg::SetDanmakuAlpha(v) => {
                // 内存值立即生效（背景 alpha 跟手）+ 重渲染；**落盘去抖**：
                // 拖动时每秒几十条消息，每个步进都 create_dir_all + 写文件是白白
                // 烧 UI 线程（还要和窗口消息抢）。停手 DANMAKU_ALPHA_SAVE_DEBOUNCE
                // 后才真正写一次（定时器自唤醒链，UI 线程）。
                let v = (v / 100.0).clamp(0.0, 1.0);
                self.danmaku_alpha = v;
                store_danmaku_alpha(v);
                Self::rearm(
                    &mut self.danmaku_alpha_timer,
                    cx,
                    DANMAKU_ALPHA_SAVE_DEBOUNCE,
                    LiveMsg::PersistDanmakuAlpha,
                );
            }
            LiveMsg::PersistDanmakuAlpha => {
                persist_danmaku_alpha();
            }
            LiveMsg::ToggleDanmakuVisible => {
                self.danmaku_visible = !self.danmaku_visible;
            }
            LiveMsg::Exit => {
                // 旧实现关闭 thread_local 窗口句柄；新版关闭自身窗口
                let _ = cx.window().request_close();
            }
            LiveMsg::Retry => {
                // 重试 / 重新连接：**重新拉详情 + 重新 open**。
                // 断流放弃自动重连后 overlay 的"重新连接"也走这里——只复用
                // `self.detail.stream_url` 是恢复死角：流地址已经失效（CDN 换源/
                // 签名过期/主播重开播）时，用户点多少次都只是在旧地址上再失败一遍。
                self.open_error = None;
                self.disconnected = false;
                // 清掉上一次的详情错误：否则 view 的 `detail_err` 分支会盖住
                // 加载态，用户点了"重试"却看不到任何反应。
                *self.detail_err.lock().unwrap() = None;
                self.detail_loading = true;
                // 进入宽限期：拉详情期间不报断流，也别让自动重连插进来又开一次。
                self.open_grace = Some(std::time::Instant::now());
                // 手动重试重新武装自动重连（本轮次数 + 跨轮预算都清零）
                self.reconnect_state = AutoReconnectState::default();
                self.detail_req += 1;
                crate::core::diag::diag(format!(
                    "[live_window] 拉取详情 detail_req={}",
                    self.detail_req
                ));
                Self::spawn_detail(cx, self.room_id);
            }
            LiveMsg::SendDanmaku => {
                if self.send_loading {
                    return;
                }
                if !crate::api::auth::is_logged_in() {
                    self.send_status =
                        Some(Err("未登录：请先在「我的」页扫码/短信登录".to_string()));
                    return;
                }
                let msg = self.danmaku_input.lock().unwrap().trim().to_string();
                if msg.is_empty() {
                    self.send_status = Some(Err("弹幕内容为空".to_string()));
                    return;
                }
                crate::core::diag::diag(format!("[live_window] 发送弹幕: {msg}"));
                self.send_loading = true;
                let rid = self.room_id;
                let _ = cx.spawn_background(move |_cancel| {
                    LiveMsg::DanmakuSent(crate::api::live::send_live_danmaku(rid, &msg))
                });
            }
            LiveMsg::DetailLoaded(result) => {
                self.detail_loading = false;
                match result {
                    Ok(d) => {
                        crate::core::diag::diag(format!(
                            "[live_window] live_room_detail 完成 live_status={}",
                            d.live_status
                        ));
                        self.title = d.title.clone();
                        self.up_name = d.up_name.clone();
                        // 历史弹幕合并：详情拉取成功且弹幕列表尚空时，用历史弹幕初始化
                        // （列表为旧→新；实时弹幕头插，历史垫底）。
                        let history_merged = {
                            let mut list = self.danmaku_items.lock().unwrap();
                            let merged = list.is_empty() && !d.danmaku.is_empty();
                            if merged {
                                for h in &d.danmaku {
                                    list.push_back(DanmakuItem::Danmaku {
                                        id: NEXT_DANMAKU_ID.fetch_add(1, Ordering::Relaxed),
                                        uname: h.uname.clone(),
                                        text: h.message.clone(),
                                        color: 0xFFFFFF,
                                    });
                                }
                                crate::core::diag::diag(format!(
                                    "[live_window] 合并历史弹幕 {} 条",
                                    d.danmaku.len()
                                ));
                            }
                            merged
                        };
                        // 历史弹幕同样是"内容变了"：必须递增版本号，否则弹幕面板
                        // 子组件不会重建（父组件的重组不再牵动它）——历史弹幕要等到
                        // 下一条实时弹幕到达才会出现。
                        if history_merged {
                            self.danmaku_version = self.danmaku_version.wrapping_add(1);
                        }
                        let has_stream = d.live_status == 1 && d.stream_url.is_some();
                        *self.detail.lock().unwrap() = Some(d);
                        *self.detail_err.lock().unwrap() = None;
                        if has_stream {
                            crate::core::diag::diag("[live_window] 详情成功且有流，触发 open_live");
                            self.try_open_live();
                        } else {
                            crate::core::diag::diag("[live_window] 未开播或无流地址");
                            self.open_error =
                                Some("主播当前未开播，或直播流地址获取失败".to_string());
                        }
                    }
                    Err(e) => {
                        crate::core::diag::diag(format!("[live_window] live_room_detail 失败: {e}"));
                        *self.detail.lock().unwrap() = None;
                        *self.detail_err.lock().unwrap() = Some(e);
                    }
                }
            }
            LiveMsg::DanmakuSent(result) => {
                self.send_loading = false;
                match result {
                    Ok(()) => {
                        crate::core::diag::diag("[live_window] 弹幕发送成功");
                        // 清本窗口的输入缓存（不是进程级 static：多窗口会串）。
                        // 受控输入框：置空真源即可，下一帧 `.text("")` 自动生效，
                        // **不需要**旧实现那句 `send_clear_key += 1` 去逼 reconciler
                        // 重建 TextBox —— 重建恰恰是丢焦点/打断 IME 的元凶。
                        *self.danmaku_input.lock().unwrap() = String::new();
                        self.send_status = Some(Ok("已发送".to_string()));
                    }
                    Err(e) => {
                        crate::core::diag::diag(format!("[live_window] 弹幕发送失败: {e}"));
                        self.send_status = Some(Err(format!("发送失败：{e}")));
                    }
                }
            }
        }
    }

    fn view(&self, _room_id: &u64, cx: &mut ViewContext<Self>) -> View {
        cx.window_title("Bili-rs 直播");
        cx.window_visuals(
            crate::prefs::appearance::get().apply(WindowVisuals::new().client_size(1120.0, 720.0)),
        );

        // 交换链表面：每个 mount 注册一次事件观察（Metrics / Rendering），
        // 返回值挂到 use_effect_guard 的 guard 上（卸载即退订 + 摘交换链）。
        let surface_ref = self.surface.clone();
        let guard_surface = self.surface.clone();
        let guard_player = self.player.clone();
        let guard_stream = self.danmaku_stream.clone();
        let render_gate = self.render_msg_in_flight.clone();
        let sender = cx.sender();
        cx.use_effect_guard("live-surface", (), move || {
            let observation = surface_ref.observe_surface(move |ev| {
                // **帧消息节流**：`Rendering` 是合成帧事件（~60fps），而每条消息都
                // 会走一次 `update` + 一次 `view`（整棵树重建，含 ≤120 条弹幕的
                // Grid/2×TextBlock）。全树重建一旦慢过一帧，进来多少帧就堆多少条
                // "注定只为了重建全树"的陈旧消息，UI 线程被自己烧穿。用一个在飞
                // 标志把同一时刻的帧消息限为 1 条：处理完（`view()` 末尾复位）才
                // 允许下一条。`Metrics` 不节流——尺寸变化必须一条不落。
                if matches!(ev, SwapChainPanelEvent::Rendering)
                    && render_gate.swap(true, Ordering::AcqRel)
                {
                    return; // 上一帧还没处理完
                }
                if !sender.send(LiveMsg::Surface(ev)) {
                    // 投递被拒（本地队列满 / 组件已退场）：必须立刻放行，否则标志位
                    // 永久卡死 → 渲染循环停摆 → 音频帧不再被消费 → 10s 后 Erika
                    // 音频背压 fatal（正是上面 `Rendering` 注释里那种"误报断流"）。
                    render_gate.store(false, Ordering::Release);
                }
            });
            LiveSurfaceGuard {
                observation,
                surface: guard_surface,
                player: guard_player,
                danmaku_stream: guard_stream,
            }
        });

        // ===================== 渲染 =====================
        let is_playing = self.play_state.is_playing;
        let volume = self.play_state.volume;
        let detail_err_text = self.detail_err.lock().unwrap().clone();

        // 顶部标题栏：返回 + 主播 + "● 直播中"角标（直播间标题已移到窗口 WinUI
        // 标题栏显示，避免标题出现两次）。
        let back_button = Border::new()
            .background(kit::card_bg())
            .border_brush(kit::card_border())
            .border_thickness(Thickness::uniform(1.0))
            .corner_radius(16.0)
            .width(32.0)
            .height(32.0)
            // 返回：Border 的 Tapped 路由事件（按下与抬起都落在胶囊内才触发；
            // 拖拽后抬手不误触发）。`cx.message` 给出 Callback<()>，直接可用。
            .on_tapped(cx.message(LiveMsg::Exit))
            .content(
                kit::text_block("‹")
                    .font_size(20.0)
                    .foreground(kit::text_primary())
                    .horizontal_alignment(HorizontalAlignment::Center)
                    .vertical_alignment(VerticalAlignment::Center),
            );
        let up_line = StackPanel::new()
            .spacing(2.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .children((kit::text_block(if self.up_name.is_empty() {
                String::new()
            } else {
                format!("UP：{}", self.up_name)
            })
            .font_size(12.0)
            .foreground(kit::text_secondary()),));
        let live_badge = Border::new()
            .background(kit::accent())
            .corner_radius(4.0)
            .padding(6.0)
            .content(kit::text_block("● 直播中").font_size(12.0).foreground(WHITE));
        let header = StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(12.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .grid_row(0)
            .children((back_button, up_line, live_badge));

        // 视频区：SwapChainPanel + 叠加层（固定结构防 mirror bug，见 `window/player.rs`）
        let surface: View = SwapChainPanel::new()
            .element_ref(&self.surface)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Stretch)
            .into();

        let overlay_content: View = if let Some(err) = &self.open_error {
            StackPanel::new()
                .spacing(12.0)
                .horizontal_alignment(HorizontalAlignment::Center)
                .vertical_alignment(VerticalAlignment::Center)
                .children((
                    kit::text_block("直播加载失败")
                        .font_size(18.0)
                        .font_weight(FontWeight::BOLD)
                        .foreground(WHITE),
                    kit::text_block(err)
                        .foreground(kit::text_secondary())
                        .text_wrapping(TextWrapping::Wrap),
                    Button::new()
                        .on_click(cx.message(LiveMsg::Retry))
                        .content("重试"),
                ))
        } else if self.disconnected {
            // 自动重连尚未放弃（pending 排队中 或 本轮次数未达上限 且 **跨轮预算
            // 未耗尽**）→ 提示"重连中"；放弃后才显示"直播已断开 + 重新连接"。
            let auto_reconnecting = !self.reconnect_state.exhausted
                && (self.reconnect_state.pending
                    || self.reconnect_state.attempts < AUTO_RECONNECT_MAX);
            if auto_reconnecting {
                StackPanel::new()
                    .spacing(14.0)
                    .horizontal_alignment(HorizontalAlignment::Center)
                    .vertical_alignment(VerticalAlignment::Center)
                    .children((
                        kit::text_block("直播连接中断，正在自动重连…")
                            .font_size(16.0)
                            .font_weight(FontWeight::BOLD)
                            .foreground(WHITE),
                        ProgressRing::new()
                            .is_active(true)
                            .is_indeterminate(true)
                            .width(28.0)
                            .height(28.0),
                    ))
            } else {
                StackPanel::new()
                    .spacing(12.0)
                    .horizontal_alignment(HorizontalAlignment::Center)
                    .vertical_alignment(VerticalAlignment::Center)
                    .children((
                        kit::text_block("直播已断开")
                            .font_size(18.0)
                            .font_weight(FontWeight::BOLD)
                            .foreground(WHITE),
                        kit::text_block("主播可能已下播，或网络连接中断")
                            .font_size(13.0)
                            .foreground(kit::text_secondary()),
                        // **走 `Retry`（重拉详情）而不是"只重新 open"**：
                        // 流地址可能早已失效（CDN 换源/签名过期/主播重开播），
                        // 复用 `self.detail.stream_url` 只会让用户点多少次失败多少次。
                        // 详见 `LiveMsg::Retry` 的注释。
                        Button::new()
                            .on_click(cx.message(LiveMsg::Retry))
                            .content("重新连接"),
                    ))
            }
        } else if let Some(err) = &detail_err_text {
            StackPanel::new()
                .spacing(12.0)
                .horizontal_alignment(HorizontalAlignment::Center)
                .vertical_alignment(VerticalAlignment::Center)
                .children((
                    kit::text_block("直播间加载失败")
                        .font_size(18.0)
                        .font_weight(FontWeight::BOLD)
                        .foreground(WHITE),
                    kit::text_block(err)
                        .foreground(kit::text_secondary())
                        .text_wrapping(TextWrapping::Wrap),
                    Button::new()
                        .on_click(cx.message(LiveMsg::Retry))
                        .content("重试"),
                ))
        } else if self.detail_loading {
            // 详情加载中：视频区中央加载提示（转圈 + "正在加载直播…"文字）。
            // 用户反馈纯黑无字难看——恢复带文字提示，背景透明透出材质。
            StackPanel::new()
                .spacing(12.0)
                .horizontal_alignment(HorizontalAlignment::Center)
                .vertical_alignment(VerticalAlignment::Center)
                .children((
                    ProgressRing::new()
                        .is_active(true)
                        .is_indeterminate(true)
                        .width(32.0)
                        .height(32.0),
                    kit::text_block("正在加载直播…")
                        .font_size(14.0)
                        .foreground(kit::text_secondary()),
                ))
        } else {
            View::empty()
        };
        let overlay: View = Border::new()
            .background(Color {
                // 仅在有文案层（加载中/失败/断开）时压暗视频，正常播放时全透明——
                // 固定 a=0x90 半透明黑会始终盖在画面上把直播压暗。对照
                // `window/player.rs` 播放 overlay 的 `a: if ... { 160 } else { 0 }`
                // 状态驱动写法：文案层显示时才上背景色。
                a: if self.open_error.is_some()
                    || self.disconnected
                    || detail_err_text.is_some()
                    || self.detail_loading
                {
                    0x90
                } else {
                    0
                },
                r: 0x0B,
                g: 0x0B,
                b: 0x0B,
            })
            .corner_radius(0.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Stretch)
            .content(overlay_content);

        // 弹幕面板：叠加在视频区**右侧**（grid 第二层，overlay 之下），贴近全透明的
        // 浅暗背景（透明度用户可调，见 danmaku_alpha 滑块），不把画面压黑；新弹幕在头部，保留最近
        // N 条，可滚动查看更早弹幕。无弹幕或用户关闭（💬 按钮）时宽度为 0——
        // 保持 grid 子节点数恒定，避免 Empty 触发位置型 reconcile 换位。
        //
        // 行内容交给 [`DanmakuPanel`] 子组件：弹幕的搬运与重渲染都关在它内部
        // （父组件重组时它按 `version` 判定是否需要重建），见该组件的说明。
        let danmaku_empty = self.danmaku_items.lock().unwrap().is_empty();
        let danmaku_list: View = View::component::<DanmakuPanel>(DanmakuPanelInput {
            feed: DanmakuFeed {
                items: self.danmaku_items.clone(),
                stream: self.danmaku_stream.clone(),
            },
            version: self.danmaku_version,
        });
        let danmaku_layer: View = Border::new()
            .background(Color {
                // 用户可调透明度（0-1 → 0-255）；f64 as u8 截断但 clamp 保证 0-1 安全
                a: (self.danmaku_alpha * 255.0) as u8,
                r: 0x0B,
                g: 0x0B,
                b: 0x0B,
            })
            .corner_radius(8.0)
            .width(if self.danmaku_visible && !danmaku_empty {
                DANMAKU_PANEL_WIDTH
            } else {
                0.0
            })
            .padding(Thickness::uniform(8.0))
            .horizontal_alignment(HorizontalAlignment::Right)
            .vertical_alignment(VerticalAlignment::Stretch)
            .content(
                ScrollViewer::new()
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .vertical_alignment(VerticalAlignment::Stretch)
                    .content(danmaku_list),
            );
        let video_area = Grid::new()
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Stretch)
            .grid_row(1)
            .children((surface, danmaku_layer, overlay));

        // 底部控制条：播放/暂停 + "直播" + 音量
        let control_bar = StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(14.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .grid_row(2)
            .children((
                Button::new()
                    .on_click(cx.message(LiveMsg::TogglePlay))
                    .background(kit::accent())
                    .foreground(WHITE)
                    .content(if self.disconnected {
                        "▶ 重连"
                    } else if is_playing {
                        "⏸ 暂停"
                    } else {
                        "▶ 播放"
                    }),
                kit::text_block("直播").font_size(13.0).foreground(kit::text_secondary()),
                kit::text_block("🔊").font_size(14.0).foreground(kit::text_secondary()),
                Slider::new()
                    .minimum(0.0)
                    .maximum(100.0)
                    .step_frequency(1.0)
                    .value(volume * 100.0)
                    .width(180.0)
                    .on_value_changed(cx.callback(|v: f64| LiveMsg::Volume(v))),
                // 弹幕面板透明度滑杆（◼ 图标）：0-100%，默认 19% ≈ 原 0x30/255
                kit::text_block("◼").font_size(14.0).foreground(kit::text_secondary()),
                Slider::new()
                    .minimum(0.0)
                    .maximum(100.0)
                    .step_frequency(1.0)
                    .value(self.danmaku_alpha * 100.0)
                    .width(100.0)
                    .on_value_changed(cx.callback(|v: f64| LiveMsg::SetDanmakuAlpha(v))),
            ));

        // 弹幕操作行：💬 显示/隐藏 + 非受控输入框 + 发送按钮 + 发送状态提示。
        // 输入框非受控（打字只写全局 cell，不触发重渲染/不打断 IME），点"发送"时
        // 读取；发送成功递增 key 重建空框实现清空（新版无 `.with_key`，改用
        // `KeyedView` 包一层，key 变化 → reconciler 重建）。
        // 发送状态文本。
        //
        // ⚠️ **刻意包一层 `keyed_fragment` + 固定 key**：原来是
        // `Some(..) => View::from(TextBlock)` / `None => View::empty()` 直接进
        // `danmaku_input_row` 的 `children`。那意味着这一格的 `ViewKind` 在
        // 「Empty ↔ Children」之间来回切，而它**和输入框是同一行 StackPanel 的兄弟**
        // ——本文件多处注释都记着"元素类型切换会触发 reactor 的 mirror 跟踪问题"
        // （"外层固定元素类型 + 内层动态"是这里反复用的一套路子）。
        //
        // 固定 key 之后，这一格永远是一个 Fragment，只有它的**内层**在三种内容之间
        // 变，输入框那一格的子树完全不参与这次切换。
        let send_status_text: View = View::keyed_fragment([KeyedView::new(
            "live-danmaku-send-status",
            match &self.send_status {
                Some(Ok(_)) => kit::text_block("已发送")
                    .font_size(12.0)
                    .foreground(kit::text_secondary())
                    .into(),
                Some(Err(e)) => kit::text_block(e.clone())
                    .font_size(12.0)
                    .foreground(kit::accent())
                    .into(),
                None => View::empty(),
            },
        )]);
        // ⚠️⚠️ **`.text(..)` 是这个输入框能不能用的关键,不能删**。
        //
        // 症状与播放页同源（用户 2026-09-29："直播的发弹幕也是输不进字"）：字会
        // 一闪一闪、攒不下一句完整的话。
        //
        // 机制：reactor 的 `TextBox.text` 是 `Property<String>`、默认 `""`。**不声明
        // 它，就等于每次 reconcile 都往原生框里推一个空串** —— 于是"敲一个字 →
        // 推空 → 原生 TextChanged("") → 再推空"的循环。播放页的诊断日志把这循环
        // 抓得清清楚楚：`len=1 → len=0 → len=3 → len=0 → …`，那串 `len=0` 就是
        // 框被重置回空时原生派发的事件。
        //
        // 正确写法是**受控输入框**：`danmaku_input` 是唯一真源，`TextChanged` 把它
        // 写回去，下一帧声明的就是用户刚敲的内容 —— 声明值与原生值一致，没有空串
        // 可推。全项目另一个输入框（`player.rs` 的 `composer_box` 评论/回复框）
        // 一直是这么写的，也一直是唯一打字正常的那个；本框是漏网的第二个。
        //
        // 顺带拆掉了 `send_clear_key` + `KeyedView` 那套"发送后换 key 重建空框"的
        // hack：它是为了绕开"声明值恒空"而存在的，一旦声明真值就没有存在理由，
        // 而它**自己**正是"重建 TextBox → 丢焦点 → 打断 IME 候选"的那个坑
        // （`a169fac` 之前的注释记的就是这个）。清空现在只需要把
        // `danmaku_input` 置空，下一帧自动声明空串。
        let danmaku_input: View = TextBox::new()
            .text(self.danmaku_input.lock().unwrap().clone())
            .placeholder_text(if crate::api::auth::is_logged_in() {
                "发条弹幕，参与直播互动……"
            } else {
                "登录后即可发送弹幕……"
            })
            // clone 的是本组件实例的同一个 Callback（Rc 指针不变）：每次渲染新建
            // 闭包会反复 detach/attach TextChanged → 打断 IME 组合
            .on_text_changed(self.danmaku_input_cb.clone())
            .height(32.0)
            .font_size(14.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .into();
        let danmaku_input_row = StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(10.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .grid_row(3)
            .children((
                Button::new()
                    .on_click(cx.message(LiveMsg::ToggleDanmakuVisible))
                    .content(if self.danmaku_visible {
                        "💬 弹幕开"
                    } else {
                        "💬 弹幕关"
                    }),
                danmaku_input,
                Button::new()
                    .is_enabled(!self.send_loading)
                    .on_click(cx.message(LiveMsg::SendDanmaku))
                    .content("发送"),
                send_status_text,
            ));

        // 内容区：grid 四行（Auto 头部 / STAR 视频 / Auto 控制条 / Auto 弹幕行）。
        // ⚠️ 新版 `Grid` 无 `padding` → 套 Border 提供内边距（原
        // `Thickness { top: TITLEBAR_H + 16.0, ..uniform(16.0) }`）。
        let content = Border::new()
            .padding(Thickness::new(16.0, TITLEBAR_H + 16.0, 16.0, 16.0))
            .content(
                Grid::new()
                    .rows([
                        GridLength::Auto,
                        GridLength::STAR,
                        GridLength::Auto,
                        GridLength::Auto,
                    ])
                    .row_spacing(12.0)
                    .children((header, video_area, control_bar, danmaku_input_row)),
            );

        // 窗口 WinUI 标题栏（host 自动 SetExtendsContentIntoTitleBar + SetTitleBar，
        // 替换 Windows 原生标题栏）：左上角显示直播标题，超长感叹号省略。
        // 标题栏是**叠加层**（Top 对齐、不占布局行）——参与 grid 行布局会破坏
        // video_area 的 STAR 行高度（见 TITLEBAR_H 注释）；内容区 padding-top 留位。
        let title_bar = TitleBar::new()
            .title(if self.title.is_empty() {
                "直播间".to_string()
            } else {
                title_bar_text(&self.title)
            })
            .vertical_alignment(VerticalAlignment::Top)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .height(TITLEBAR_H);

        let root: View = Grid::new()
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Stretch)
            .children((title_bar, content));

        // **帧节流标志复位**：放在 view() 末尾而不是 update 里——一次帧消息的
        // 处理 = update(tick) + 本次全树重建，整段跑完才算"这一帧处理完"。
        // 期间到达的 Rendering 事件会被 observe 回调丢掉（见那里的注释），
        // 队列里因此最多只有一条帧消息。注意：任何提前 return 都会让标志位
        // 永久卡死（渲染循环随之停摆），所以本函数必须走到这里才返回。
        self.render_msg_in_flight.store(false, Ordering::Release);
        root
    }
}

// ===================== 弹幕面板子组件 =====================

/// 弹幕面板与父组件共享的句柄（列表 + 实时弹幕流槽）。
///
/// 手写 `PartialEq` = **列表指针相等**：`VecDeque<DanmakuItem>` 的 `PartialEq` 是
/// 逐条比较（最多 120 项、每项含 2 个 String），而它会被组件 `Input` 的相等性判定
/// 调用——父组件每次重组（500ms 轮询、音量拖动、窗口缩放）都要比一次，深比较等于
/// 白白加锁扫一遍列表。流槽是共享句柄（弹幕搬运任务要等它），不参与比较。
struct DanmakuFeed {
    items: Arc<Mutex<VecDeque<DanmakuItem>>>,
    stream: Arc<Mutex<Option<Arc<LiveDanmakuStream>>>>,
}

impl Clone for DanmakuFeed {
    fn clone(&self) -> Self {
        Self {
            items: self.items.clone(),
            stream: self.stream.clone(),
        }
    }
}

impl PartialEq for DanmakuFeed {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.items, &other.items)
    }
}

/// [`DanmakuPanel`] 的入参。
#[derive(Clone, PartialEq)]
struct DanmakuPanelInput {
    feed: DanmakuFeed,
    /// 父组件自己往列表里塞了内容（历史弹幕合并）时递增：它变了才重建行。
    /// **实时弹幕不走这里**——那是子组件自己搬运、自己重组的。
    version: u64,
}

/// 弹幕面板列表（最多 [`MAX_DANMAKU_LINES`] 行）。
///
/// 为什么单独成组件：reactor 只在"组件自己收到消息"或"自己的 `Input` 变了"时才
/// 重跑 `view()`（`planner/view.rs` 的 `ViewKind::Component` 分支：`apply_input`
/// 无变化且未标记重组 → 上一棵树原样复用）。于是**弹幕的搬运与重渲染全部关在这个
/// 组件里**：父组件每 500ms 轮询、拖动音量、窗口缩放都会重组整窗，但弹幕面板只要
/// `version` 没变就一行都不重建——旧实现里父组件每一次重组都要把 ≤120 行
/// Grid/2×TextBlock 重造一遍，而弹幕每 250ms 无条件到达还会把整窗一起拖着重建。
struct DanmakuPanel {
    /// 列表（与父组件共享同一个队列：父组件要用 `is_empty()` 决定面板宽度）
    items: Arc<Mutex<VecDeque<DanmakuItem>>>,
    /// 实时弹幕流槽（与父组件共享）：搬运任务的等待对象
    stream: Arc<Mutex<Option<Arc<LiveDanmakuStream>>>>,
    /// 等待任务是否在飞（保证同一时刻最多一个等待者）
    wake_in_flight: bool,
}

/// 弹幕面板消息。
enum DanmakuPanelMsg {
    /// 一批弹幕到货（等待任务在后台把它们搬出来了）
    Batch(Vec<LiveDanmakuEvent>),
    /// 等待任务的结果**投递被拒**（本地消息队列满）：等待者已经结束，链条必须
    /// 立刻重建，否则弹幕从此停更。作用域取消 / 窗口卸载不会走这条——reactor 只在
    /// 有界投递被拒时才投递它（见 `spawn_background_with_rejection`）。
    WakeRejected,
    /// 等待者空手退出（窗口卸载 / 弹幕流已停）：放行标志，不再重排。
    Noop,
}

impl DanmakuPanel {
    /// 排一个**弹幕等待任务**：后台阻塞到"队列里有弹幕"（或窗口卸载），再在后台
    /// 把这一批搬出来投给本组件。
    ///
    /// 为什么不是"250ms 定时器 + drain"：reactor 里**任何**消息都会让组件重跑
    /// `view()`，定时器空转的代价是"房间里没人说话时，也在每 250ms 把弹幕面板
    /// （≤120 行）重建一遍"。事件驱动后，没有弹幕就一条消息都不产生。
    ///
    /// 为什么等待放在后台任务里：reactor 的消息发送器（`LocalSender`）内部是 UI
    /// 线程私有的 `Rc`，后台 WS 线程拿不到；`spawn_background` 的返回消息是后台
    /// 回到组件的唯一通道。阻塞点因此由这个任务承担，WS 线程只管入队 + 唤醒
    /// （`LiveDanmakuStream::wait_for_events` 的 `Condvar`）。
    fn arm(&mut self, cx: &ComponentContext<Self>) {
        if self.wake_in_flight {
            return; // 已有等待者在飞：重复排会越堆越多
        }
        // 流槽为空说明父组件的 `create` 还没走到建流那一步（本组件是父组件
        // `view()` 里挂载的，理论上不会发生）——保留为防御，不排任务。
        let Some(s) = self.stream.lock().unwrap().clone() else {
            return;
        };
        self.wake_in_flight = true;
        cx.spawn_background_with_rejection(
            move |cancel| {
                if !s.wait_for_events(|| cancel.is_cancelled()) {
                    // 窗口卸载（作用域取消）或弹幕流已停：不再排下一次。
                    return DanmakuPanelMsg::Noop;
                }
                // 合并窗口：等这一波到达的弹幕攒齐一起搬，避免逐条重渲染。
                std::thread::sleep(DANMAKU_BATCH_WINDOW);
                DanmakuPanelMsg::Batch(s.drain())
            },
            DanmakuPanelMsg::WakeRejected,
        );
    }

    /// 把一批事件头插进列表（保留最近 [`MAX_DANMAKU_LINES`] 条），返回新增条数。
    fn append(&mut self, events: Vec<LiveDanmakuEvent>) -> usize {
        let mut added = 0;
        let mut list = self.items.lock().unwrap();
        for ev in events {
            match ev {
                LiveDanmakuEvent::Danmaku { uname, text, color } => {
                    list.push_front(DanmakuItem::Danmaku {
                        id: NEXT_DANMAKU_ID.fetch_add(1, Ordering::Relaxed),
                        uname,
                        text,
                        color,
                    });
                }
                LiveDanmakuEvent::System { text } => {
                    list.push_front(DanmakuItem::System {
                        id: NEXT_DANMAKU_ID.fetch_add(1, Ordering::Relaxed),
                        text,
                    });
                }
            }
            if list.len() > MAX_DANMAKU_LINES {
                list.truncate(MAX_DANMAKU_LINES);
            }
            added += 1;
        }
        added
    }
}

impl Component for DanmakuPanel {
    type Input = DanmakuPanelInput;
    type Message = DanmakuPanelMsg;

    fn create(input: &Self::Input, cx: &ComponentContext<Self>) -> Self {
        let mut panel = Self {
            items: input.feed.items.clone(),
            stream: input.feed.stream.clone(),
            wake_in_flight: false,
        };
        panel.arm(cx);
        panel
    }

    fn update(&mut self, m: DanmakuPanelMsg, cx: &ComponentContext<Self>) {
        match m {
            DanmakuPanelMsg::Batch(events) => {
                // 先放行标志再排下一个等待者：顺序反了会被 `arm` 里的在飞判断挡掉，
                // 弹幕从此不再被搬运。
                self.wake_in_flight = false;
                let added = self.append(events);
                if added > 0 {
                    crate::core::diag::diag(format!("[live_window] 弹幕搬入 {added} 条"));
                }
                self.arm(cx);
            }
            DanmakuPanelMsg::WakeRejected => {
                crate::core::diag::diag("[live_window] 弹幕批量投递被拒，重建等待链");
                self.wake_in_flight = false;
                self.arm(cx);
            }
            DanmakuPanelMsg::Noop => self.wake_in_flight = false,
        }
    }

    fn view(&self, input: &DanmakuPanelInput, _cx: &mut ViewContext<Self>) -> View {
        let rows: Vec<(String, View)> = input
            .feed
            .items
            .lock()
            .unwrap()
            .iter()
            .map(|it| match it {
                // 昵称列固定（Auto）+ 弹幕文本星号列（STAR 有界宽 → wrap 生效）。
                // 不能用 hstack：hstack 内子项宽度=内容，text_block 无界宽 wrap
                // 不换行、长弹幕直接截断（用户反馈）。
                DanmakuItem::Danmaku {
                    id,
                    uname,
                    text,
                    color,
                } => (
                    format!("d{id}"),
                    Grid::new()
                        .columns([GridLength::Auto, GridLength::STAR])
                        .column_spacing(6.0)
                        .horizontal_alignment(HorizontalAlignment::Stretch)
                        .children((
                            kit::text_block(format!("{uname}："))
                                .font_size(13.0)
                                .font_weight(FontWeight::BOLD)
                                .foreground(kit::accent()),
                            kit::text_block(text)
                                .font_size(13.0)
                                .foreground(danmaku_color(*color))
                                .text_wrapping(TextWrapping::Wrap)
                                .grid_column(1),
                        )),
                ),
                DanmakuItem::System { id, text } => (
                    format!("s{id}"),
                    kit::text_block(text)
                        .font_size(13.0)
                        .foreground(GOLD)
                        .text_wrapping(TextWrapping::Wrap)
                        .into(),
                ),
            })
            .collect();
        StackPanel::new()
            .spacing(4.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .children((View::keyed_fragment(
                rows.into_iter().map(|(k, v)| KeyedView::new(k, v)),
            ),))
    }
}
