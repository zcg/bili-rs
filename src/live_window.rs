//! 直播播放窗口（独立 WinUI 窗口，每窗口一个组件实例）
//!
//! 点击直播列表卡片直接弹窗播放（不在主窗口内渲染直播详情页——主窗口内渲染
//! 直播页曾出现 UI 挂起/卡死）。窗口内后台拉取直播间详情（标题/主播/流地址），
//! 成功且有流则自动 open_live 播放；失败/未开播/断流/重连失败显示 overlay。
//!
//! 旧版的"单直播窗口约束"（thread_local `WindowHandle` + 开新窗先关旧窗）随新版
//! reactor 的多窗口能力一并删除：每个直播窗口 = 一个 `LiveWindow` 组件实例，
//! 开窗经 `crate::window_bus` 入队，由根组件在自己的 tick 里 `open_window`。

use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use windows_reactor::*;

use crate::model::LiveRoomDetail;
use crate::player::Player;
use crate::service::live::{start_danmaku_stream, LiveDanmakuEvent, LiveDanmakuStream};
use crate::ui::kit;

/// B站品牌粉
#[allow(non_snake_case)]
fn BILI_PINK() -> Color {
    crate::theme::accent()
}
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
const CARD_BORDER: Color = Color {
    a: 0x80,
    r: 0xFF,
    g: 0xFF,
    b: 0xFF,
};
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

/// WinUI 标题栏文本：标题超长用感叹号省略（与播放页同款，见 player_window）。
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
/// 恢复才放弃、转手动"重连"按钮。直播流偶发中断（网络抖动/服务器断开）很常见，
/// 不该每次都要用户手动点；真正恢复播放（is_playing=true）后计数清零。
const AUTO_RECONNECT_DELAY: Duration = Duration::from_secs(2);
const AUTO_RECONNECT_MAX: u32 = 3;

/// 直播播放器 UI 状态（按钮/音量快照）
#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct LivePlayState {
    is_playing: bool,
    volume: f64,
    /// 用户主动暂停（区分断流：断流时 is_playing=false 但未暂停）
    paused_by_user: bool,
}

/// 断流自动重连状态（轮询内维护；真正恢复播放后清零）。
/// `pending` 防 500ms 轮询每帧重复触发重连；`fire_at` 实现延迟重连。
#[derive(Debug, Clone)]
struct AutoReconnectState {
    /// 已排队待触发（检测到断流的第一帧置位）
    pending: bool,
    /// 连续自动重连次数（达到 AUTO_RECONNECT_MAX 后放弃，转手动）
    attempts: u32,
    /// 延迟触发时刻
    fire_at: std::time::Instant,
}
impl Default for AutoReconnectState {
    fn default() -> Self {
        Self {
            pending: false,
            attempts: 0,
            fire_at: std::time::Instant::now(),
        }
    }
}

/// 弹幕面板条目（普通弹幕 / 系统消息）
#[derive(Debug, Clone, PartialEq)]
enum DanmakuItem {
    /// 普通弹幕：用户名 + 文本 + 弹幕颜色
    Danmaku {
        /// 全局递增唯一 id（reconciler key：insert(0) 后旧行按 key 复用，不全量重建）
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

/// 弹幕发送输入框的非受控文本缓存：打字只写入此 cell（不触发重渲染/不打断
/// IME 组合），点"发送"时读取。与搜索框同一套做法（见 ui/search.rs）：
/// on_text_changed 的 Callback 必须是跨渲染恒定的同一实例——reconciler 按 Rc
/// 指针比较事件绑定，若每次渲染新建闭包会反复 detach/attach TextChanged，
/// 打断输入法 TSF 组合上下文 → 中文无法上屏。
static LIVE_DANMAKU_INPUT_PENDING: Mutex<String> = Mutex::new(String::new());
thread_local! {
    static ON_LIVE_DANMAKU_INPUT: Callback<String> = Callback::new(|s: String| {
        *LIVE_DANMAKU_INPUT_PENDING.lock().unwrap() = s;
    });
}

/// 弹幕面板保留的最大条数（超出丢弃最早弹幕）
const MAX_DANMAKU_LINES: usize = 120;
/// 弹幕面板宽度（视频区右侧竖条；隐藏/无弹幕时置 0）
const DANMAKU_PANEL_WIDTH: f64 = 300.0;
/// 弹幕面板默认背景透明度（0-1，0=全透 / 1=不透明黑底）。贴近全透明的浅暗色，
/// 不压黑画面。用户可经控制条滑块调节（范围 0-100%，持久化）。
const DANMAKU_ALPHA_DEFAULT: f64 = 0.19;
/// 弹幕 drain 定时器间隔
const DANMAKU_POLL_MS: u64 = 250;
/// 系统消息金色
const GOLD: Color = Color {
    a: 255,
    r: 0xFF,
    g: 0xC7,
    b: 0x53,
};

// ===================== 弹幕面板透明度偏好（持久化 %TEMP%/bili-rs/danmaku_alpha.json） =====================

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
    crate::storage::data_dir().join("danmaku_alpha.json")
}

/// 当前弹幕面板透明度（0-1）
pub fn danmaku_alpha() -> f64 {
    *danmaku_alpha_inner().lock().unwrap()
}

/// 设置弹幕面板透明度（0-1）并持久化
fn set_danmaku_alpha(v: f64) {
    let v = v.clamp(0.0, 1.0);
    *danmaku_alpha_inner().lock().unwrap() = v;
    let _ = std::fs::create_dir_all(danmaku_alpha_path().parent().unwrap());
    let _ = std::fs::write(danmaku_alpha_path(), format!("{v}"));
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
// 交换链最终仍由新版 reactor 挂到真实 SwapChainPanel 上（与 player_window.rs 同款桥）。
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
unsafe extern "system" fn proxy_set_swap_chain(this: *mut c_void, chain: *const c_void) -> i32 {
    if this.is_null() {
        return 0x8000_4005u32 as i32; // E_UNEXPECTED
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

/// 打开直播窗口（点击直播卡片直接弹窗；room_id 用于后台拉取详情/流地址）
///
/// 新版 reactor 删掉了 `ReactorWindow` / `WindowHandle`，开窗只能由持有
/// `ComponentContext` 的组件调 `open_window`；而这里是无 ctx 的深层卡片回调，
/// 因此改为入队 `window_bus`（由根组件 tick 消费）。旧版的"单窗口约束/关闭
/// 已有窗口"逻辑随即删除——多窗口由 reactor 原生支持。
pub fn open_live_window(room_id: u64) {
    eprintln!("[live_window] open_live_window: room_id={room_id}");
    crate::diag(format!("[live_window] open_live_window room_id={room_id}"));
    crate::window_bus::request(crate::window_bus::WindowRequest::Live { room_id });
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
    /// 250ms 弹幕队列 drain tick（`set_timeout` 自唤醒链）
    DanmakuTick,
    /// 播放/暂停（断流时 → 重连）
    TogglePlay,
    /// 音量滑杆（0-100）
    Volume(f64),
    /// 弹幕面板透明度滑杆（0-100）
    SetDanmakuAlpha(f64),
    /// 弹幕面板显示/隐藏
    ToggleDanmakuVisible,
    /// 退出直播（关闭窗口）
    Exit,
    /// 重试（重新拉详情 + 重新 open）
    Retry,
    /// 断流重连（仅重新 open，不重新拉详情）
    Reconnect,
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
    player: Arc<Mutex<Option<Player>>>,
    /// 交换链桥代理（`Player::attach_panel` 的 `ISwapChainPanelNative*` 入参）。
    /// 字段顺序必须在 `player` 之后：`Player` 析构时会经代理摘交换链，代理须仍存活。
    panel_proxy: Option<Box<PanelProxy>>,
    /// 播放器 UI 状态（按钮/音量快照）
    play_state: LivePlayState,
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
    /// 实时弹幕：后台线程维持 WS（自动重连），250ms `set_timeout` 批量 drain 到
    /// 弹幕列表（新弹幕在顶部，保留最近 MAX_DANMAKU_LINES 条）。
    danmaku_stream: Arc<Mutex<Option<Arc<LiveDanmakuStream>>>>,
    danmaku_items: Arc<Mutex<Vec<DanmakuItem>>>,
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
    /// 发送成功清空输入框用的 remount key：递增 → 输入框的 key 变化 →
    /// reconciler 重建空 TextBox（非受控框无法直接改 value，靠重建）
    send_clear_key: u32,
    /// 断流自动重连状态（轮询内维护）
    reconnect_state: AutoReconnectState,
    /// resize 待处理尺寸（DIP）
    /// 待处理的交换链尺寸：**物理像素**（DIP × 合成缩放）+ 同一份 DPI 缩放。
    /// 少了任何一半都会让画面/弹幕按错误倍率渲染（150% 缩放下尤其明显）。
    pending_size: Option<(u32, u32, f64)>,
    /// 交换链面板引用（挂/摘交换链 + 表面事件观察）
    surface: ElementRef<SwapChainPanel>,
    /// 500ms 轮询 timer（自唤醒链：每次 tick 末尾 arm 下一个）
    poll_timer: Option<ComponentTimer>,
    /// 250ms 弹幕 drain timer（自唤醒链）
    danmaku_timer: Option<ComponentTimer>,
    /// resize 去抖 timer（一次性）
    resize_timer: Option<ComponentTimer>,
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
        crate::diag("[live_window] 卸载：解绑交换链 + 停渲染循环 + release 播放器");
        // 卸载前必须摘除交换链（未挂也安全：面板已解绑时 request 返回 false）
        let _ = self.surface.request_clear_swap_chain(|_| {});
        Self::teardown(&self.player, &self.danmaku_stream);
    }
}

impl LiveSurfaceGuard {
    /// 停播 + take 释放 Player（照抄 player_window 的修复：只 stop 不 take 会因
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
            crate::diag("[live_window] 关闭实时弹幕流");
            s.stop();
        }
    }
}

impl Drop for LiveWindow {
    fn drop(&mut self) {
        // 兜底清理（守卫可能已先跑过，幂等）
        LiveSurfaceGuard::teardown(&self.player, &self.danmaku_stream);
    }
}

impl LiveWindow {
    /// 重新武装一个 `set_timeout` 定时器（新库唯一的定时器 API，替代旧
    /// `DispatcherTimer`）。旧 timer 显式 cancel——`ComponentTimer` 的 Drop 也会
    /// 取消投递，但保险起见照文档显式取消。
    fn rearm(
        slot: &mut Option<ComponentTimer>,
        cx: &ComponentContext<Self>,
        delay: Duration,
        msg: LiveMsg,
    ) {
        if let Some(t) = slot.take() {
            t.cancel();
        }
        match cx.set_timeout(delay, msg) {
            Ok(t) => *slot = Some(t),
            Err(e) => crate::diag(format!("[live_window] set_timeout 失败: {e}")),
        }
    }

    /// 启动/续接 500ms 状态轮询（自唤醒链：定时器到点投递 tick，update 再起下一个）。
    fn arm_poll(&mut self, cx: &ComponentContext<Self>) {
        Self::rearm(
            &mut self.poll_timer,
            cx,
            Duration::from_millis(500),
            LiveMsg::PollTick,
        );
    }

    /// 启动/续接 250ms 弹幕 drain 链。
    fn arm_danmaku(&mut self, cx: &ComponentContext<Self>) {
        Self::rearm(
            &mut self.danmaku_timer,
            cx,
            Duration::from_millis(DANMAKU_POLL_MS),
            LiveMsg::DanmakuTick,
        );
    }

    /// 后台拉取直播间详情（进入窗口 / 重试）。
    fn spawn_detail(cx: &ComponentContext<Self>, room_id: u64) {
        crate::diag(format!(
            "[live_window] live_room_detail 后台开始 room_id={room_id}"
        ));
        let _ = cx.spawn_background(move |_cancel| {
            LiveMsg::DetailLoaded(crate::service::live::live_room_detail(room_id))
        });
    }

    /// 面板就绪后创建 `Player` 并把交换链桥挂到面板（旧 `on_mounted` 的等价物）。
    fn create_player(&mut self) {
        if self.player.lock().unwrap().is_some() {
            return; // 幂等
        }
        // `Player::attach_panel` 收的是 `ISwapChainPanelNative*`：新版 reactor 不再
        // 暴露原生面板指针，改由 `PanelProxy` 代理把 Erika 的 `SetSwapChain(chain)`
        // 转发给 `ElementRef<SwapChainPanel>::request_set_swap_chain`（见文件顶部
        // "交换链桥" 一节，与 player_window.rs 同款）。代理在 `create` 里就已就位。
        let Some(proxy) = self.panel_proxy.as_ref() else {
            crate::diag("[live_window] 面板代理缺失，跳过创建 Player");
            return;
        };
        let raw = (&**proxy as *const PanelProxy) as *mut c_void;
        crate::diag("[live_window] 面板就绪：开始创建 Player");
        let mut p = match Player::new() {
            Ok(p) => p,
            Err(e) => {
                eprintln!("[live] Player::new failed: {e}");
                return;
            }
        };
        crate::diag("[live_window] Player::new 完成，attach_panel（交换链经代理挂到面板）");
        // 初始尺寸只是占位：Metrics 一到就会用真实（物理像素 + DPI 缩放）resize。
        // 缩放取待处理值，没有就用 1.0（首次 Metrics 通常早于本轮创建）。
        let init_scale = self.pending_size.map_or(1.0, |(_, _, scale)| scale);
        if let Err(e) = p.attach_panel(raw, 960, 540, init_scale) {
            eprintln!("[live] attach_panel failed: {e}");
            crate::diag(format!("[live_window] attach_panel 失败: {e}"));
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
    fn try_open_live(&mut self) {
        let url = self
            .detail
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|d| d.stream_url.clone());
        let Some(url) = url else {
            crate::diag("[live_window] open：流地址未就绪，静默跳过");
            return;
        };
        let mut guard = self.player.lock().unwrap();
        let Some(p) = guard.as_mut() else {
            crate::diag("[live_window] Player 未创建（SwapChainPanel 未挂载）");
            return;
        };
        crate::diag("[live_window] open：执行 open_live");
        p.pause_rendering();
        crate::diag("[live_window] open_live 开始（UI 线程同步）");
        match p.open_live(&url) {
            Ok(_) => {
                p.resume_rendering();
                p.play();
                self.paused = false;
                // 刷新连接宽限期：open 为异步提交，真正 Playing 前不断流
                self.open_grace = Some(std::time::Instant::now());
                self.disconnected = false;
                self.open_error = None;
                self.play_state = LivePlayState {
                    is_playing: true,
                    volume: p.volume(),
                    paused_by_user: false,
                };
                crate::diag("[live_window] 直播已连接（等 bg_open + 首帧）");
            }
            Err(e) => {
                p.resume_rendering();
                crate::diag(format!("[live_window] open 失败: {e}"));
                self.open_error = Some(e);
            }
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
        // 连续失败达上限才放弃转手动；恢复播放（is_playing=true）清零计数。
        if disc {
            if !self.reconnect_state.pending
                && self.reconnect_state.attempts < AUTO_RECONNECT_MAX
            {
                self.reconnect_state.pending = true;
                self.reconnect_state.fire_at =
                    std::time::Instant::now() + AUTO_RECONNECT_DELAY;
                crate::diag(format!(
                    "[live_window] 断流 state={p_state:?} pos={:.2}s → {:.1}s 后自动重连 (attempt {})",
                    p.position(),
                    AUTO_RECONNECT_DELAY.as_secs_f64(),
                    self.reconnect_state.attempts + 1
                ));
            } else if self.reconnect_state.pending
                && self.reconnect_state.attempts < AUTO_RECONNECT_MAX
                && std::time::Instant::now() >= self.reconnect_state.fire_at
            {
                self.reconnect_state.pending = false;
                self.reconnect_state.attempts += 1;
                self.open_grace = Some(std::time::Instant::now());
                want_open = true;
                crate::diag(format!(
                    "[live_window] 自动重连 open_live (attempt {})",
                    self.reconnect_state.attempts
                ));
            } else if self.reconnect_state.attempts >= AUTO_RECONNECT_MAX {
                self.reconnect_state.pending = false;
            }
        } else if playing {
            if self.reconnect_state.attempts > 0 {
                crate::diag(format!(
                    "[live_window] 播放恢复，自动重连计数清零（曾尝试 {} 次）",
                    self.reconnect_state.attempts
                ));
            }
            self.reconnect_state.pending = false;
            self.reconnect_state.attempts = 0;
        }

        self.disconnected = disc;
        let key = (playing as u64) << 62 | (user_paused as u64) << 61 | (within_grace as u64) << 60;
        if key == self.last_state_key {
            return want_open;
        }
        self.last_state_key = key;
        crate::diag(format!(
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

    /// 250ms 弹幕 drain：后台 WS 队列 → 弹幕列表（新弹幕在顶部）。
    fn drain_danmaku(&mut self) {
        let stream = self.danmaku_stream.lock().unwrap().clone();
        let Some(s) = stream.as_ref() else {
            return;
        };
        let mut list = self.danmaku_items.lock().unwrap();
        let mut changed = false;
        for ev in s.drain() {
            match ev {
                LiveDanmakuEvent::Danmaku { uname, text, color } => {
                    list.insert(
                        0,
                        DanmakuItem::Danmaku {
                            id: NEXT_DANMAKU_ID.fetch_add(1, Ordering::Relaxed),
                            uname,
                            text,
                            color,
                        },
                    );
                }
                LiveDanmakuEvent::System { text } => {
                    list.insert(
                        0,
                        DanmakuItem::System {
                            id: NEXT_DANMAKU_ID.fetch_add(1, Ordering::Relaxed),
                            text,
                        },
                    );
                }
            }
            if list.len() > MAX_DANMAKU_LINES {
                list.truncate(MAX_DANMAKU_LINES);
            }
            changed = true;
        }
        // 旧实现只在有新弹幕时 `trig.fire` 触发重渲染；新版 update 返回后必然重新
        // view，这里无法"无变化就不渲染"——仅保留诊断，不做多余状态写入。
        if changed {
            crate::diag(format!("[live_window] 弹幕 drain {} 条", list.len()));
        }
    }
}

impl Component for LiveWindow {
    type Input = u64;
    type Message = LiveMsg;

    fn create(room_id: &u64, cx: &ComponentContext<Self>) -> Self {
        let room_id = *room_id;
        // 外观变更广播：设置页改完，靠这条消息把本窗口叫醒重绘。
        let appearance_tx = cx.sender();
        crate::appearance::subscribe(move || {
            let _ = appearance_tx.send(LiveMsg::AppearanceChanged);
        });
        let mut this = Self {
            room_id,
            player: Arc::new(Mutex::new(None)),
            panel_proxy: None,
            play_state: LivePlayState::default(),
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
            danmaku_items: Arc::new(Mutex::new(Vec::new())),
            danmaku_visible: true,
            danmaku_alpha: danmaku_alpha(),
            send_status: None,
            send_loading: false,
            send_clear_key: 0,
            reconnect_state: AutoReconnectState::default(),
            pending_size: None,
            surface: ElementRef::new(),
            poll_timer: None,
            danmaku_timer: None,
            resize_timer: None,
            last_state_key: u64::MAX,
        };
        // 交换链桥代理：必须在任何 Player 创建之前就位（Erika attach 时要指针）。
        this.panel_proxy = Some(Box::new(PanelProxy {
            vtbl: &PANEL_PROXY_VTBL,
            surface: this.surface.clone(),
        }));
        // 进入直播间 → 启动实时弹幕后台线程（断线自动重连；窗口关闭时 stop）
        crate::diag(format!("[live_window] 启动实时弹幕流 room_id={room_id}"));
        *this.danmaku_stream.lock().unwrap() = Some(Arc::new(start_danmaku_stream(room_id)));
        // 拉取直播间详情（旧 detail_req 初始为 1 的 effect）
        Self::spawn_detail(cx, room_id);
        // 两条周期链（旧的两只 DispatcherTimer）
        this.arm_poll(cx);
        this.arm_danmaku(cx);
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
                // 首次 Metrics = 面板进入树（旧 on_mounted）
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
                let mut guard = self.player.lock().unwrap();
                if let Some(p) = guard.as_mut() {
                    let _ = p.tick();
                }
            }
            LiveMsg::ApplyResize => {
                let Some((w, h, scale)) = self.pending_size.take() else {
                    return;
                };
                let mut guard = self.player.lock().unwrap();
                if let Some(p) = guard.as_mut() {
                    p.resize(w, h, scale);
                }
            }
            LiveMsg::PollTick => {
                let want_open = self.poll();
                if want_open {
                    self.try_open_live();
                }
                self.arm_poll(cx); // 自唤醒链续接
            }
            LiveMsg::DanmakuTick => {
                self.drain_danmaku();
                self.arm_danmaku(cx); // 自唤醒链续接
            }
            LiveMsg::TogglePlay => {
                let disc = self.disconnected;
                let mut open_now = false;
                {
                    let mut guard = self.player.lock().unwrap();
                    if let Some(p) = guard.as_mut() {
                        if disc {
                            // 断流 → 重新 open（重连）；刷新宽限期等待 bg_open + 首帧
                            crate::diag("[live_window] 断流重连");
                            self.open_grace = Some(std::time::Instant::now());
                            open_now = true;
                        } else if p.is_playing() {
                            crate::diag("[live_window] 用户点击暂停");
                            p.pause();
                            self.paused = true;
                            self.play_state = LivePlayState {
                                is_playing: false,
                                volume: p.volume(),
                                paused_by_user: true,
                            };
                        } else {
                            crate::diag("[live_window] 用户点击播放");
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
                let mut guard = self.player.lock().unwrap();
                if let Some(p) = guard.as_mut() {
                    p.set_volume(v / 100.0);
                }
            }
            LiveMsg::SetDanmakuAlpha(v) => {
                // 更新 state（触发重渲染改背景 alpha）+ 持久化
                let v = (v / 100.0).clamp(0.0, 1.0);
                self.danmaku_alpha = v;
                set_danmaku_alpha(v);
            }
            LiveMsg::ToggleDanmakuVisible => {
                self.danmaku_visible = !self.danmaku_visible;
            }
            LiveMsg::Exit => {
                // 旧实现关闭 thread_local 窗口句柄；新版关闭自身窗口
                let _ = cx.window().request_close();
            }
            LiveMsg::Retry => {
                // 重试（重新拉详情 + 重新 open）
                self.open_error = None;
                self.disconnected = false;
                self.detail_loading = true;
                self.detail_req += 1;
                crate::diag(format!(
                    "[live_window] 拉取详情 detail_req={}",
                    self.detail_req
                ));
                Self::spawn_detail(cx, self.room_id);
            }
            LiveMsg::Reconnect => {
                // 刷新连接宽限期：重连同样要等 bg_open + 首帧
                self.open_grace = Some(std::time::Instant::now());
                // 手动重连清零自动重连计数：之后若再断，自动重连仍会接管
                self.reconnect_state.attempts = 0;
                self.reconnect_state.pending = false;
                crate::diag("[live_window] on_reconnect 触发重连 open_live");
                self.try_open_live();
            }
            LiveMsg::SendDanmaku => {
                if self.send_loading {
                    return;
                }
                if !crate::service::auth::is_logged_in() {
                    self.send_status =
                        Some(Err("未登录：请先在「我的」页扫码/短信登录".to_string()));
                    return;
                }
                let msg = LIVE_DANMAKU_INPUT_PENDING
                    .lock()
                    .unwrap()
                    .trim()
                    .to_string();
                if msg.is_empty() {
                    self.send_status = Some(Err("弹幕内容为空".to_string()));
                    return;
                }
                crate::diag(format!("[live_window] 发送弹幕: {msg}"));
                self.send_loading = true;
                let rid = self.room_id;
                let _ = cx.spawn_background(move |_cancel| {
                    LiveMsg::DanmakuSent(crate::service::live::send_live_danmaku(rid, &msg))
                });
            }
            LiveMsg::DetailLoaded(result) => {
                self.detail_loading = false;
                match result {
                    Ok(d) => {
                        crate::diag(format!(
                            "[live_window] live_room_detail 完成 live_status={}",
                            d.live_status
                        ));
                        self.title = d.title.clone();
                        self.up_name = d.up_name.clone();
                        // 历史弹幕合并：详情拉取成功且弹幕列表尚空时，用历史弹幕初始化
                        // （列表为旧→新；实时弹幕从顶部插入，历史垫底）。
                        {
                            let mut list = self.danmaku_items.lock().unwrap();
                            if list.is_empty() && !d.danmaku.is_empty() {
                                for h in &d.danmaku {
                                    list.push(DanmakuItem::Danmaku {
                                        id: NEXT_DANMAKU_ID.fetch_add(1, Ordering::Relaxed),
                                        uname: h.uname.clone(),
                                        text: h.message.clone(),
                                        color: 0xFFFFFF,
                                    });
                                }
                                crate::diag(format!(
                                    "[live_window] 合并历史弹幕 {} 条",
                                    d.danmaku.len()
                                ));
                            }
                        }
                        let has_stream = d.live_status == 1 && d.stream_url.is_some();
                        *self.detail.lock().unwrap() = Some(d);
                        *self.detail_err.lock().unwrap() = None;
                        if has_stream {
                            crate::diag("[live_window] 详情成功且有流，触发 open_live");
                            self.try_open_live();
                        } else {
                            crate::diag("[live_window] 未开播或无流地址");
                            self.open_error =
                                Some("主播当前未开播，或直播流地址获取失败".to_string());
                        }
                    }
                    Err(e) => {
                        crate::diag(format!("[live_window] live_room_detail 失败: {e}"));
                        *self.detail.lock().unwrap() = None;
                        *self.detail_err.lock().unwrap() = Some(e);
                    }
                }
            }
            LiveMsg::DanmakuSent(result) => {
                self.send_loading = false;
                match result {
                    Ok(()) => {
                        crate::diag("[live_window] 弹幕发送成功");
                        *LIVE_DANMAKU_INPUT_PENDING.lock().unwrap() = String::new();
                        self.send_clear_key += 1;
                        self.send_status = Some(Ok("已发送".to_string()));
                    }
                    Err(e) => {
                        crate::diag(format!("[live_window] 弹幕发送失败: {e}"));
                        self.send_status = Some(Err(format!("发送失败：{e}")));
                    }
                }
            }
        }
    }

    fn view(&self, _room_id: &u64, cx: &mut ViewContext<Self>) -> View {
        cx.window_title("Bili-rs 直播");
        cx.window_visuals(
            crate::appearance::get().apply(WindowVisuals::new().client_size(1120.0, 720.0)),
        );

        // 交换链表面：每个 mount 注册一次事件观察（Metrics / Rendering），
        // 返回值挂到 use_effect_guard 的 guard 上（卸载即退订 + 摘交换链）。
        let surface_ref = self.surface.clone();
        let guard_surface = self.surface.clone();
        let guard_player = self.player.clone();
        let guard_stream = self.danmaku_stream.clone();
        let sender = cx.sender();
        cx.use_effect_guard("live-surface", (), move || {
            let observation = surface_ref.observe_surface(move |ev| {
                sender.send(LiveMsg::Surface(ev));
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
            .background(CARD_BG)
            .border_brush(CARD_BORDER)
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
                    .foreground(TEXT_PRIMARY)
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
            .foreground(TEXT_SECONDARY),));
        let live_badge = Border::new()
            .background(BILI_PINK())
            .corner_radius(4.0)
            .padding(6.0)
            .content(kit::text_block("● 直播中").font_size(12.0).foreground(WHITE));
        let header = StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(12.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .grid_row(0)
            .children((back_button, up_line, live_badge));

        // 视频区：SwapChainPanel + 叠加层（固定结构防 mirror bug，见 player_window）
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
                        .foreground(TEXT_SECONDARY)
                        .text_wrapping(TextWrapping::Wrap),
                    Button::new()
                        .on_click(cx.message(LiveMsg::Retry))
                        .content("重试"),
                ))
        } else if self.disconnected {
            // 自动重连尚未放弃（pending 排队中 或 尝试次数未达上限）→ 提示"重连中"
            // 而非弹手动按钮；自动重连耗尽次数后才显示"直播已断开 + 重新连接"。
            let auto_reconnecting = self.reconnect_state.pending
                || self.reconnect_state.attempts < AUTO_RECONNECT_MAX;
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
                            .foreground(TEXT_SECONDARY),
                        Button::new()
                            .on_click(cx.message(LiveMsg::Reconnect))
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
                        .foreground(TEXT_SECONDARY)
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
                        .foreground(TEXT_SECONDARY),
                ))
        } else {
            View::empty()
        };
        let overlay: View = Border::new()
            .background(Color {
                // 仅在有文案层（加载中/失败/断开）时压暗视频，正常播放时全透明——
                // 固定 a=0x90 半透明黑会始终盖在画面上把直播压暗。对照
                // player_window 播放 overlay 的 `a: if ... { 160 } else { 0 }`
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
        // 浅暗背景（透明度用户可调，见 danmaku_alpha 滑块），不把画面压黑；新弹幕在顶部，保留最近
        // N 条，可滚动查看更早弹幕。无弹幕或用户关闭（💬 按钮）时宽度为 0——
        // 保持 grid 子节点数恒定，避免 Empty 触发位置型 reconcile 换位。
        let danmaku_rows: Vec<(String, View)> = self
            .danmaku_items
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
                                .foreground(BILI_PINK()),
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
        let danmaku_empty = danmaku_rows.is_empty();
        let danmaku_list: View = StackPanel::new()
            .spacing(4.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .children((View::keyed_fragment(
                danmaku_rows
                    .into_iter()
                    .map(|(k, v)| KeyedView::new(k, v)),
            ),));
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
                    .background(BILI_PINK())
                    .foreground(WHITE)
                    .content(if self.disconnected {
                        "▶ 重连"
                    } else if is_playing {
                        "⏸ 暂停"
                    } else {
                        "▶ 播放"
                    }),
                kit::text_block("直播").font_size(13.0).foreground(TEXT_SECONDARY),
                kit::text_block("🔊").font_size(14.0).foreground(TEXT_SECONDARY),
                Slider::new()
                    .minimum(0.0)
                    .maximum(100.0)
                    .step_frequency(1.0)
                    .value(volume * 100.0)
                    .width(180.0)
                    .on_value_changed(cx.callback(|v: f64| LiveMsg::Volume(v))),
                // 弹幕面板透明度滑杆（◼ 图标）：0-100%，默认 19% ≈ 原 0x30/255
                kit::text_block("◼").font_size(14.0).foreground(TEXT_SECONDARY),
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
        let send_status_text: View = match &self.send_status {
            Some(Ok(_)) => kit::text_block("已发送")
                .font_size(12.0)
                .foreground(TEXT_SECONDARY)
                .into(),
            Some(Err(e)) => kit::text_block(e.clone())
                .font_size(12.0)
                .foreground(BILI_PINK())
                .into(),
            None => View::empty(),
        };
        let danmaku_input: View = View::keyed_fragment([KeyedView::new(
            format!("live-danmaku-input-{}", self.send_clear_key),
            TextBox::new()
                .placeholder_text(if crate::service::auth::is_logged_in() {
                    "发条弹幕，参与直播互动……"
                } else {
                    "登录后即可发送弹幕……"
                })
                .on_text_changed(ON_LIVE_DANMAKU_INPUT.with(|cb| cb.clone()))
                .height(32.0)
                .font_size(14.0)
                .horizontal_alignment(HorizontalAlignment::Stretch),
        )]);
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

        Grid::new()
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Stretch)
            .children((title_bar, content))
    }
}
