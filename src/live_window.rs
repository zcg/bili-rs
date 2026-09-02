//! 直播播放窗口（独立 WinUI 窗口，专用 UI 线程）
//!
//! 点击直播列表卡片直接弹窗播放（不在主窗口内渲染直播详情页——主窗口内渲染
//! 直播页曾出现 UI 挂起/卡死）。窗口内后台拉取直播间详情（标题/主播/流地址），
//! 成功且有流则自动 open_live 播放；失败/未开播/断流/重连失败显示 overlay。
//!
//! 单直播窗口约束与播放窗口一致（thread_local 句柄，开新窗先关旧窗）。

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use windows_reactor::*;

use crate::model::LiveRoomDetail;
use crate::player::Player;
use crate::service::live::{start_danmaku_stream, LiveDanmakuEvent, LiveDanmakuStream};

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

/// 断流自动重连状态（轮询闭包内维护；真正恢复播放后清零）。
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

// 当前直播窗口句柄（`WindowHandle` 为 `!Send`，须存于 UI 线程 thread_local）
thread_local! {
    static LIVE_WINDOW: RefCell<Option<WindowHandle>> = const { RefCell::new(None) };
}

/// 打开直播窗口（点击直播卡片直接弹窗；room_id 用于后台拉取详情/流地址）
pub fn open_live_window(room_id: u64) {
    eprintln!("[live_window] open_live_window: room_id={room_id}");
    crate::diag(format!("[live_window] open_live_window room_id={room_id}"));
    LIVE_WINDOW.with(|slot| {
        if let Some(h) = slot.borrow().as_ref() {
            eprintln!("[live_window] 单窗口约束：关闭已有直播窗口");
            h.close();
        }
    });
    let saved = crate::cdn::backdrop_name();
    let mut window = ReactorWindow::new()
        .title("Bili-rs 直播")
        .inner_size(1120.0, 720.0);
    match saved.as_str() {
        "mica_alt" => {
            window = window.backdrop(Backdrop::MicaAlt);
        }
        "acrylic" => {
            window = window.backdrop(Backdrop::Acrylic);
        }
        "none" => {}
        _ => {
            window = window.backdrop(Backdrop::Acrylic);
        }
    }
    match window.render(move |cx| live_window(cx, room_id)) {
        Ok(h) => {
            crate::diag("[live_window] render 成功，窗口句柄已保存");
            LIVE_WINDOW.with(|slot| *slot.borrow_mut() = Some(h));
        }
        Err(e) => eprintln!("[live_window] 打开直播窗口失败: {e}"),
    }
}

/// 直播窗口根组件（专用 UI 线程的 reactor 树）
fn live_window(cx: &mut RenderCx, room_id: u64) -> Element {
    // ===================== hooks（固定序列） =====================
    let player = cx.use_ref::<Option<Player>>(None);
    let play_state = cx.use_state(LivePlayState::default());
    // 用户暂停状态（轮询闭包读最新值；use_state 快照会停在 effect 创建时）
    let paused_ref = cx.use_ref(false);
    let poll_timer = cx.use_ref::<Option<DispatcherTimer>>(None);
    // 渲染循环句柄（on_rendering 返回，use_ref 持有防 drop）
    let rendering = cx.use_ref::<Option<Rendering>>(None);
    // resize 去抖 + 离屏执行（与 player_window 同款，防 SizeChanged 内重建交换链
    // 再入 XAML 布局/合成 → Microsoft.ui.xaml.dll 访问违规）
    let pending_size = cx.use_ref(None::<(u32, u32)>);
    let resize_timer = cx.use_ref::<Option<DispatcherTimer>>(None);
    // 断流标记（!is_playing && 非用户暂停 && 已成功 open）
    let disconnected = cx.use_state(false);
    let open_error = cx.use_state(None::<String>);
    // open 请求计数：SwapChainPanel 挂载置 1 / 详情拉到流地址再 +1 / 重连再 +1。
    // 用 use_reducer 递增：on_mounted 先 +1 可能因详情未就绪静默跳过，详情就绪后
    // 第二次 +1 保证 open effect 必然重跑（use_state 相同值去重会吞掉第二次触发）。
    let open_req = cx.use_reducer(0u32);
    // 连接宽限期起点（Player 挂载 / open_live 成功 / 重连时刷新）。宽限期内
    // 轮询不报断流——open 为异步提交，真正 Playing 前 is_playing=false。
    let open_grace = cx.use_ref(None::<std::time::Instant>);
    // 直播间详情（后台拉取）：标题/主播/流地址
    let detail = cx.use_ref(Arc::new(Mutex::new(None::<LiveRoomDetail>)));
    let detail_err = cx.use_ref(Arc::new(Mutex::new(None::<String>)));
    let (detail_mutation, detail_trigger) = cx.use_mutation::<()>();
    let detail_req = cx.use_state(1u32);
    // 标题/主播名（详情拉取成功后更新显示）
    let title = cx.use_state(String::new());
    let up_name = cx.use_state(String::new());
    // 实时弹幕：后台线程维持 WS（自动重连），DispatcherTimer 批量 drain 到
    // 弹幕列表（新弹幕在顶部，保留最近 MAX_DANMAKU_LINES 条）。
    let danmaku_stream = cx.use_ref(None::<Arc<LiveDanmakuStream>>);
    let danmaku_items = cx.use_ref(Arc::new(Mutex::new(Vec::<DanmakuItem>::new())));
    let danmaku_timer = cx.use_ref::<Option<DispatcherTimer>>(None);
    let (danmaku_mutation, danmaku_trigger) = cx.use_mutation::<()>();
    let _ = danmaku_mutation;
    // 弹幕面板可见性（弹幕行 💬 按钮切换；隐藏时宽度 0 但仍收集弹幕，重开即恢复）
    let danmaku_visible = cx.use_state(true);
    // 弹幕面板背景透明度（0-1，控制条滑块调节 + 持久化）
    let danmaku_alpha = cx.use_state(danmaku_alpha());
    // 弹幕发送：请求计数（递增触发后台发送）+ 结果 mutation + 状态提示
    // （Ok"已发送" / Err 失败原因，发送成功同时清空输入框）。
    // 注意显式 `std::result::Result`：windows_reactor::* 的 `Result` 别名只收
    // 1 个泛型参数（错误类型固定），两个泛型的发送结果必须用 std 的。
    let (send_mutation, send_trigger) = cx.use_mutation::<()>();
    let send_req = cx.use_state(0u32);
    let send_status = cx.use_state(None::<std::result::Result<String, String>>);
    // 发送成功清空输入框用的 remount key：递增 → text_box 的 with_key 变化 →
    // reconciler 重建空 TextBox（非受控框无法直接改 value，靠重建）
    let send_clear_key = cx.use_state(0u32);
    // 断流自动重连状态（轮询闭包内维护）
    let reconnect_state = cx.use_ref(AutoReconnectState::default());

    // 进入直播间 → 启动实时弹幕后台线程（断线自动重连；窗口关闭时 stop）
    cx.use_effect_with_cleanup((), {
        let stream_ref = danmaku_stream.clone();
        move || {
            crate::diag(format!("[live_window] 启动实时弹幕流 room_id={room_id}"));
            let stream = start_danmaku_stream(room_id);
            *stream_ref.borrow_mut() = Some(Arc::new(stream));
            Some(move || {
                crate::diag("[live_window] 关闭实时弹幕流");
                if let Some(s) = stream_ref.borrow_mut().take() {
                    s.stop();
                }
            })
        }
    });

    // DispatcherTimer 每 250ms drain 弹幕队列 → 追加到弹幕列表 → fire 触发重渲染
    cx.use_effect((), {
        let stream_ref = danmaku_stream.clone();
        let items = danmaku_items.clone();
        let trig = danmaku_trigger.clone();
        let t_ref = danmaku_timer.clone();
        move || {
            let stream_ref = stream_ref.clone();
            let items = items.clone();
            let trig = trig.clone();
            let t_ref = t_ref.clone();
            if let Ok(t) = DispatcherTimer::new(Duration::from_millis(DANMAKU_POLL_MS), move || {
                let mut changed = false;
                if let Some(s) = stream_ref.borrow().as_ref() {
                    let items_ref = items.borrow();
                    let mut list = items_ref.lock().unwrap();
                    for ev in s.drain() {
                        match ev {
                            LiveDanmakuEvent::Danmaku { uname, text, color } => {
                                list.insert(0, DanmakuItem::Danmaku {
                                    id: NEXT_DANMAKU_ID.fetch_add(1, Ordering::Relaxed),
                                    uname,
                                    text,
                                    color,
                                });
                            }
                            LiveDanmakuEvent::System { text } => {
                                list.insert(0, DanmakuItem::System {
                                    id: NEXT_DANMAKU_ID.fetch_add(1, Ordering::Relaxed),
                                    text,
                                });
                            }
                        }
                        if list.len() > MAX_DANMAKU_LINES {
                            list.truncate(MAX_DANMAKU_LINES);
                        }
                        changed = true;
                    }
                }
                if changed {
                    trig.fire(move || Ok(()));
                }
            }) {
                *t_ref.borrow_mut() = Some(t);
            }
        }
    });

    // 拉取直播间详情（进入窗口 / 重试；detail_req 递增触发）
    cx.use_effect(detail_req.0, {
        let req = detail_req.0;
        // UI 线程 borrow+clone 出 Arc，move 进后台闭包（HookRef 内部 RefCell 非线程安全）
        let detail = detail.borrow().clone();
        let derr = detail_err.borrow().clone();
        let trig = detail_trigger.clone();
        move || {
            crate::diag(format!("[live_window] 拉取详情 detail_req={req}"));
            trig.fire(move || {
                crate::diag(format!("[live_window] live_room_detail 后台开始 room_id={room_id}"));
                match crate::service::live::live_room_detail(room_id) {
                    Ok(d) => {
                        crate::diag(format!(
                            "[live_window] live_room_detail 完成 live_status={}",
                            d.live_status
                        ));
                        *detail.lock().unwrap() = Some(d);
                        *derr.lock().unwrap() = None;
                        Ok(())
                    }
                    Err(e) => {
                        crate::diag(format!("[live_window] live_room_detail 失败: {e}"));
                        *detail.lock().unwrap() = None;
                        *derr.lock().unwrap() = Some(e.clone());
                        Err(e)
                    }
                }
            });
        }
    });

    // 详情拉取完成 → 更新标题/主播名 + 触发 open_live（有流时）
    cx.use_effect(detail_mutation.clone(), {
        // move 闭包按值捕获 detail_mutation 会把它移走，297 行还要借用 →
        // 这里克隆一个快照进闭包，本体保留
        let dm = detail_mutation.clone();
        let detail = detail.clone();
        let set_title = title.1.clone();
        let set_up = up_name.1.clone();
        let set_err = open_error.1.clone();
        let inc_open_req = open_req.1.clone();
        let items = danmaku_items.clone();
        move || {
            if !matches!(dm, MutationState::Success(_)) {
                return;
            }
            let d = detail.borrow().lock().unwrap().clone();
            let Some(d) = d else {
                return;
            };
            set_title.call(d.title.clone());
            set_up.call(d.up_name.clone());
            // 历史弹幕合并：详情拉取成功且弹幕列表尚空时，用历史弹幕初始化
            // （列表为旧→新；实时弹幕从顶部插入，历史垫底）。
            {
                let items_ref = items.borrow();
                let mut list = items_ref.lock().unwrap();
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
            if d.live_status == 1 && d.stream_url.is_some() {
                crate::diag("[live_window] 详情成功且有流，触发 open_live");
                inc_open_req.call(|r| r + 1);
            } else {
                crate::diag("[live_window] 未开播或无流地址");
                set_err.call(Some("主播当前未开播，或直播流地址获取失败".to_string()));
            }
        }
    });

    // 发送弹幕（send_req 递增触发）：后台线程调 live API（需登录 csrf）。
    // 空内容不发送；发送中（Loading）发送按钮已 disabled，不会重复触发。
    cx.use_effect(send_req.0, {
        let req = send_req.0;
        let trig = send_trigger.clone();
        let set_status = send_status.1.clone();
        let rid = room_id;
        move || {
            if req == 0 {
                return;
            }
            let msg = LIVE_DANMAKU_INPUT_PENDING.lock().unwrap().trim().to_string();
            if msg.is_empty() {
                set_status.call(Some(Err("弹幕内容为空".to_string())));
                return;
            }
            crate::diag(format!("[live_window] 发送弹幕 req={req}: {msg}"));
            trig.fire(move || crate::service::live::send_live_danmaku(rid, &msg));
        }
    });
    // 发送结果 → 状态提示 + 成功清空输入框（递增 key 重建空 TextBox）
    cx.use_effect(send_mutation.clone(), {
        let sm = send_mutation.clone();
        let set_status = send_status.1.clone();
        let key = send_clear_key.0;
        let set_key = send_clear_key.1.clone();
        move || match &sm {
            MutationState::Success(_) => {
                crate::diag("[live_window] 弹幕发送成功");
                *LIVE_DANMAKU_INPUT_PENDING.lock().unwrap() = String::new();
                set_key.call(key + 1);
                set_status.call(Some(Ok("已发送".to_string())));
            }
            MutationState::Error(e) => {
                crate::diag(format!("[live_window] 弹幕发送失败: {e}"));
                set_status.call(Some(Err(format!("发送失败：{e}"))));
            }
            _ => {}
        }
    });

    // open effect：详情拉到流地址 / 断流重连 / 失败重试（open_req 变化触发）。
    // Player 尚未创建（on_mounted 前）或流地址未就绪时跳过。
    cx.use_effect(open_req.0, {
        let req = open_req.0;
        let player = player.clone();
        let detail = detail.clone();
        let set_state = play_state.1.clone();
        let set_err = open_error.1.clone();
        let set_disc = disconnected.1.clone();
        let paused_ref = paused_ref.clone();
        let grace = open_grace.clone();
        move || {
            if req == 0 {
                return; // 初始 0：不 open（等详情/挂载触发）
            }
            let url = detail
                .borrow()
                .lock()
                .unwrap()
                .as_ref()
                .and_then(|d| d.stream_url.clone());
            let Some(url) = url else {
                crate::diag("[live_window] open effect：流地址未就绪，静默跳过");
                return;
            };
            let mut guard = player.borrow_mut();
            let Some(p) = guard.as_mut() else {
                crate::diag("[live_window] Player 未创建（SwapChainPanel 未挂载）");
                return;
            };
            crate::diag(format!("[live_window] open effect req={req} 执行 open_live"));
            p.pause_rendering();
            crate::diag("[live_window] open_live 开始（UI 线程同步）");
            match p.open_live(&url) {
                Ok(_) => {
                    p.resume_rendering();
                    p.play();
                    *paused_ref.borrow_mut() = false;
                    // 刷新连接宽限期：open 为异步提交，真正 Playing 前不断流
                    *grace.borrow_mut() = Some(std::time::Instant::now());
                    set_disc.call(false);
                    set_err.call(None);
                    set_state.call(LivePlayState {
                        is_playing: true,
                        volume: p.volume(),
                        paused_by_user: false,
                    });
                    crate::diag("[live_window] 直播已连接（等 bg_open + 首帧）");
                }
                Err(e) => {
                    p.resume_rendering();
                    crate::diag(format!("[live_window] open 失败: {e}"));
                    set_err.call(Some(e));
                }
            }
        }
    });

    // 渲染循环（UI 帧驱动）：每帧调 p.tick() → render_tick → 消费视频/音频帧
    // 并 Present。必须与播放窗口一致——直播窗口缺此循环时音频帧不消费，
    // 堆积 30/30 满 10 秒触发 Erika audio_output_backpressure fatal → 播放器
    // 停止 → UI 误报"直播已断开"。
    cx.use_effect((), {
        let rendering = rendering.clone();
        let player = player.clone();
        move || {
            if let Ok(r) = on_rendering(move || {
                let mut guard = player.borrow_mut();
                if let Some(p) = guard.as_mut() {
                    let _ = p.tick();
                }
            }) {
                rendering.set(Some(r));
            }
        }
    });

    // 500ms 状态轮询：按钮状态同步 + 断流检测 + 断流自动重连。
    // 断流 = 已成功 open 且非播放且非用户暂停（直播流正常时一直播放；
    // Erika 端连接关闭 → 结束态 → is_playing=false）。
    cx.use_effect((), {
        let player = player.clone();
        let set_state = play_state.1.clone();
        let set_disc = disconnected.1.clone();
        let paused_ref = paused_ref.clone();
        let open_grace = open_grace.clone();
        let timer_ref = poll_timer.clone();
        let inc_open_req = open_req.1.clone();
        let rc_state = reconnect_state.clone();
        move || {
            let p2 = player.clone();
            let set2 = set_state.clone();
            let set_disc = set_disc.clone();
            let paused_ref = paused_ref.clone();
            let grace = open_grace.clone();
            let t_ref = timer_ref.clone();
            let inc_open_req = inc_open_req.clone();
            let rc_state = rc_state.clone();
            static LAST_KEY: AtomicU64 = AtomicU64::new(u64::MAX);
            if let Ok(t) = DispatcherTimer::new(Duration::from_millis(500), move || {
                let mut guard = p2.borrow_mut();
                if let Some(p) = guard.as_mut() {
                    let playing = p.is_playing();
                    let user_paused = *paused_ref.borrow();
                    // 宽限期内（Player 挂载 / open_live 成功 / 重连后）不报断流：
                    // open 异步提交，真正 Playing 前 is_playing=false。
                    let within_grace = grace
                        .borrow()
                        .map(|g| g.elapsed() < OPEN_CONNECT_GRACE)
                        .unwrap_or(false);
                    let p_state = p.state();
                    let disc = !playing && !user_paused && !within_grace;

                    // —— 断流自动重连 ——
                    // 直播流偶发中断（网络抖动/服务器断开）很常见：检测到掉线后延迟
                    // AUTO_RECONNECT_DELAY 自动重开一次，避免每次都要手动点"重连"。
                    // 连续失败达上限才放弃转手动；恢复播放（is_playing=true）清零计数。
                    {
                        let mut rc = rc_state.borrow_mut();
                        if disc {
                            if !rc.pending && rc.attempts < AUTO_RECONNECT_MAX {
                                rc.pending = true;
                                rc.fire_at = std::time::Instant::now() + AUTO_RECONNECT_DELAY;
                                crate::diag(format!(
                                    "[live_window] 断流 state={p_state:?} pos={:.2}s → {:.1}s 后自动重连 (attempt {})",
                                    p.position(),
                                    AUTO_RECONNECT_DELAY.as_secs_f64(),
                                    rc.attempts + 1
                                ));
                            } else if rc.pending
                                && rc.attempts < AUTO_RECONNECT_MAX
                                && std::time::Instant::now() >= rc.fire_at
                            {
                                rc.pending = false;
                                rc.attempts += 1;
                                *grace.borrow_mut() = Some(std::time::Instant::now());
                                inc_open_req.call(|r| r + 1);
                                crate::diag(format!(
                                    "[live_window] 自动重连 open_req++ (attempt {})",
                                    rc.attempts
                                ));
                            } else if rc.attempts >= AUTO_RECONNECT_MAX {
                                rc.pending = false;
                            }
                        } else if playing {
                            if rc.attempts > 0 {
                                crate::diag(format!(
                                    "[live_window] 播放恢复，自动重连计数清零（曾尝试 {} 次）",
                                    rc.attempts
                                ));
                            }
                            rc.pending = false;
                            rc.attempts = 0;
                        }
                    }

                    set_disc.call(disc);
                    let key = (playing as u64) << 62
                        | (user_paused as u64) << 61
                        | (within_grace as u64) << 60;
                    if key == LAST_KEY.load(Ordering::Relaxed) {
                        return;
                    }
                    LAST_KEY.store(key, Ordering::Relaxed);
                    crate::diag(format!(
                        "[live_window] 轮询状态翻转 playing={playing} paused={user_paused} grace={within_grace} disc={disc} state={p_state:?} pos={:.2}s",
                        p.position()
                    ));
                    set2.call(LivePlayState {
                        is_playing: playing,
                        volume: p.volume(),
                        paused_by_user: user_paused,
                    });
                }
            }) {
                *t_ref.borrow_mut() = Some(t);
            }
        }
    });

    // 窗口关闭（组件卸载）→ 立即停播 + **take() 释放 Player**
    // （照抄 player_window 1300-1304 的修复：只 stop 不 take 会因
    // timer/on_rendering 闭包仍持 Rc 导致 Erika runtime 滞留不释放）
    cx.use_effect_with_cleanup((), {
        let player = player.clone();
        move || {
            Some(move || {
                crate::diag("[live_window] cleanup 执行：stop + take 播放器");
                let mut guard = player.borrow_mut();
                if let Some(p) = guard.as_mut() {
                    p.stop();
                }
                *guard = None;
            })
        }
    });

    // ===================== 渲染 =====================
    let is_playing = play_state.0.is_playing;
    let volume = play_state.0.volume;
    let detail_loading = matches!(&detail_mutation, MutationState::Loading);
    let detail_err_text = detail_err.borrow().lock().unwrap().clone();

    // 播放/暂停（断流时 → 重连）
    let on_toggle_play = {
        let player = player.clone();
        let set_state = play_state.1.clone();
        let paused_ref = paused_ref.clone();
        let disc = disconnected.0;
        let inc_open_req = open_req.1.clone();
        let grace = open_grace.clone();
        move || {
            let mut guard = player.borrow_mut();
            let Some(p) = guard.as_mut() else {
                return;
            };
            if disc {
                // 断流 → 重新 open（重连）；刷新宽限期等待 bg_open + 首帧
                crate::diag("[live_window] 断流重连");
                *grace.borrow_mut() = Some(std::time::Instant::now());
                inc_open_req.call(|r| r + 1);
            } else if p.is_playing() {
                crate::diag("[live_window] 用户点击暂停");
                p.pause();
                *paused_ref.borrow_mut() = true;
                set_state.call(LivePlayState {
                    is_playing: false,
                    volume: p.volume(),
                    paused_by_user: true,
                });
            } else {
                crate::diag("[live_window] 用户点击播放");
                p.play();
                *paused_ref.borrow_mut() = false;
                set_state.call(LivePlayState {
                    is_playing: true,
                    volume: p.volume(),
                    paused_by_user: false,
                });
            }
        }
    };
    // 音量滑杆 → set_volume
    let on_volume = {
        let player = player.clone();
        move |v: f64| {
            let mut guard = player.borrow_mut();
            if let Some(p) = guard.as_mut() {
                p.set_volume(v / 100.0);
            }
        }
    };
    // 弹幕面板透明度滑杆 → 更新 state（触发重渲染改背景 alpha）+ 持久化
    let on_danmaku_alpha = {
        let set = danmaku_alpha.1.clone();
        move |v: f64| {
            let v = (v / 100.0).clamp(0.0, 1.0);
            set.call(v);
            set_danmaku_alpha(v);
        }
    };
    // 退出直播（关闭窗口）
    let on_exit = move || {
        LIVE_WINDOW.with(|slot| {
            if let Some(h) = slot.borrow().as_ref() {
                h.close();
            }
        });
    };
    // 重试（重新拉详情 + 重新 open）
    let on_retry = {
        let set_err = open_error.1.clone();
        let set_disc = disconnected.1.clone();
        let set_detail_req = detail_req.1.clone();
        let dreq = detail_req.0;
        move || {
            set_err.call(None);
            set_disc.call(false);
            set_detail_req.call(dreq + 1);
        }
    };
    // 断流重连（仅重新 open，不重新拉详情）
    let on_reconnect = {
        let inc_open_req = open_req.1.clone();
        let grace = open_grace.clone();
        let rc_state = reconnect_state.clone();
        move || {
            // 刷新连接宽限期：重连同样要等 bg_open + 首帧
            *grace.borrow_mut() = Some(std::time::Instant::now());
            // 手动重连清零自动重连计数：之后若再断，自动重连仍会接管
            rc_state.borrow_mut().attempts = 0;
            rc_state.borrow_mut().pending = false;
            inc_open_req.call(|r| {
                crate::diag(format!(
                    "[live_window] on_reconnect 触发 open_req {r} → {}",
                    r + 1
                ));
                r + 1
            })
        }
    };
    // 发送弹幕（点击"发送"按钮）：未登录/内容为空先提示；否则递增 send_req 触发
    // 后台发送。发送中（Loading）按钮 disabled，不重复触发。
    let on_send_danmaku = {
        let set_req = send_req.1.clone();
        let set_status = send_status.1.clone();
        let req = send_req.0;
        let sm = send_mutation.clone();
        move || {
            if matches!(sm, MutationState::Loading) {
                return;
            }
            if !crate::service::auth::is_logged_in() {
                set_status.call(Some(Err("未登录：请先在「我的」页扫码/短信登录".to_string())));
                return;
            }
            set_req.call(req + 1);
        }
    };
    // 弹幕面板显示/隐藏（💬 按钮切换；隐藏时宽度 0 但仍在收集，重开即恢复）
    let toggle_danmaku = {
        let set = danmaku_visible.1.clone();
        move || set.call(!danmaku_visible.0)
    };

    // 顶部标题栏：返回 + 主播 + "● 直播中"角标（直播间标题已移到窗口 WinUI
    // 标题栏显示，避免标题出现两次）。
    let header = hstack((
        border(
            text_block("‹")
                .font_size(20.0)
                .foreground(TEXT_PRIMARY)
                .horizontal_alignment(HorizontalAlignment::Center)
                .vertical_alignment(VerticalAlignment::Center),
        )
        .background(CARD_BG)
        .border_brush(CARD_BORDER)
        .border_thickness(Thickness::uniform(1.0))
        .corner_radius(16.0)
        .width(32.0)
        .height(32.0)
        .on_tapped(on_exit),
        vstack((
            text_block(if up_name.0.is_empty() {
                String::new()
            } else {
                format!("UP：{}", up_name.0)
            })
            .font_size(12.0)
            .foreground(TEXT_SECONDARY),
        ))
        .spacing(2.0)
        .horizontal_alignment(HorizontalAlignment::Stretch),
        border(text_block("● 直播中").font_size(12.0).foreground(WHITE))
            .background(BILI_PINK())
            .corner_radius(4.0)
            .padding(6.0),
    ))
    .spacing(12.0)
    .horizontal_alignment(HorizontalAlignment::Stretch);

    // 视频区：SwapChainPanel + 叠加层（固定结构防 mirror bug，见 player_window）
    let surface = swap_chain_panel()
        .on_mounted({
            let player = player.clone();
            let inc_open_req = open_req.1.clone();
            let grace = open_grace.clone();
            move |panel| {
                crate::diag("[live_window] on_mounted：开始创建 Player");
                let mut guard = player.borrow_mut();
                if guard.is_some() {
                    return; // 幂等
                }
                let raw = match panel.panel_native_raw() {
                    Ok(p) => p,
                    Err(e) => {
                        eprintln!("[live] panel_native_raw failed: {e}");
                        return;
                    }
                };
                let mut p = match Player::new() {
                    Ok(p) => p,
                    Err(e) => {
                        eprintln!("[live] Player::new failed: {e}");
                        return;
                    }
                };
                crate::diag("[live_window] on_mounted：Player::new 完成，attach_panel");
                if let Err(e) = p.attach_panel(raw, 960, 540) {
                    eprintln!("[live] attach_panel failed: {e}");
                    return;
                }
                crate::diag("[live_window] on_mounted：attach_panel 完成，触发 open");
                *guard = Some(p);
                // 从 Player 创建起进入连接宽限期（open 前 / 异步 open 期间不断流）
                *grace.borrow_mut() = Some(std::time::Instant::now());
                // Player 就绪 → 递增 open_req（详情拉到流地址后第二次递增实际 open）
                inc_open_req.call(|r| r + 1);
            }
        })
        .on_resize({
            let player = player.clone();
            let pending = pending_size.clone();
            let timer_ref = resize_timer.clone();
            move |w, h| {
                // 记录最新尺寸，实际 swapchain 重建推迟到 0ms 定时器（离开
                // SizeChanged 调用栈），合并拖拽期间的连续 resize，避免与 XAML
                // 布局/合成再入触发 Microsoft.ui.xaml.dll 访问违规。
                *pending.borrow_mut() = Some((w.max(1.0) as u32, h.max(1.0) as u32));
                if timer_ref.borrow().is_none() {
                    if let Ok(t) = DispatcherTimer::new_one_shot(
                        Duration::from_millis(0),
                        {
                            let player = player.clone();
                            let pending = pending.clone();
                            let timer_ref = timer_ref.clone();
                            move || {
                                *timer_ref.borrow_mut() = None;
                                let Some((pw, ph)) = pending.borrow_mut().take() else {
                                    return;
                                };
                                let mut guard = player.borrow_mut();
                                if let Some(p) = guard.as_mut() {
                                    p.resize(pw, ph);
                                }
                            }
                        },
                    ) {
                        *timer_ref.borrow_mut() = Some(t);
                    }
                }
            }
        })
        .on_unmounted({
            let rendering = rendering.clone();
            move |panel| {
                // 面板销毁前打断渲染循环 + 解绑交换链，杜绝面板释放后 present 命中
                // 悬垂 ISwapChainPanelNative → Microsoft.ui.xaml.dll 访问违规。
                crate::diag("[live_window] unmount：停渲染循环 + 解绑交换链");
                if let Some(r) = rendering.borrow_mut().take() {
                    drop(r);
                }
                if let Err(e) = panel.clear_swap_chain() {
                    crate::diag(format!("[live_window] clear_swap_chain 失败: {e}"));
                }
            }
        })
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch);

    let overlay_content: Element = if let Some(err) = &open_error.0 {
        vstack((
            text_block("直播加载失败").font_size(18.0).bold().foreground(WHITE),
            text_block(err).foreground(TEXT_SECONDARY).wrap(),
            button("重试").on_click(on_retry.clone()),
        ))
        .spacing(12.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center)
        .into()
    } else if disconnected.0 {
        // 自动重连尚未放弃（pending 排队中 或 尝试次数未达上限）→ 提示"重连中"
        // 而非弹手动按钮；自动重连耗尽次数后才显示"直播已断开 + 重新连接"。
        let rc = reconnect_state.borrow();
        let auto_reconnecting = rc.pending || rc.attempts < AUTO_RECONNECT_MAX;
        if auto_reconnecting {
            vstack((
                text_block("直播连接中断，正在自动重连…")
                    .font_size(16.0)
                    .bold()
                    .foreground(WHITE),
                ProgressRing::indeterminate().width(28.0).height(28.0),
            ))
            .spacing(14.0)
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .into()
        } else {
            vstack((
                text_block("直播已断开").font_size(18.0).bold().foreground(WHITE),
                text_block("主播可能已下播，或网络连接中断")
                    .font_size(13.0)
                    .foreground(TEXT_SECONDARY),
                button("重新连接").on_click(on_reconnect.clone()),
            ))
            .spacing(12.0)
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .into()
        }
    } else if let Some(err) = &detail_err_text {
        vstack((
            text_block("直播间加载失败").font_size(18.0).bold().foreground(WHITE),
            text_block(err).foreground(TEXT_SECONDARY).wrap(),
            button("重试").on_click(on_retry.clone()),
        ))
        .spacing(12.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center)
        .into()
    } else if detail_loading {
        // 详情加载中：视频区中央加载提示（转圈 + "正在加载直播…"文字）。
        // 用户反馈纯黑无字难看——恢复带文字提示，背景透明透出材质。
        vstack((
            ProgressRing::indeterminate().width(32.0).height(32.0),
            text_block("正在加载直播…").font_size(14.0).foreground(TEXT_SECONDARY),
        ))
        .spacing(12.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center)
        .into()
    } else {
        Element::Empty
    };
    let overlay: Element = border(overlay_content)
        .background(Color {
            // 仅在有文案层（加载中/失败/断开）时压暗视频，正常播放时全透明——
            // 固定 a=0x90 半透明黑会始终盖在画面上把直播压暗。对照
            // player_window 播放 overlay 的 `a: if ... { 160 } else { 0 }`
            // 状态驱动写法：文案层显示时才上背景色。
            a: if open_error.0.is_some()
                || disconnected.0
                || detail_err_text.is_some()
                || detail_loading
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
        .into();

    // 弹幕面板：叠加在视频区底部（grid 第三层，overlay 之下）。
    // 新弹幕在顶部，保留最近 N 条；可滚动查看更早弹幕；半透明黑底。
    // 无弹幕时高度为 0（保持 grid 子节点数恒定，避免 Empty 触发位置型 reconcile 换位）。
    let danmaku_rows: Vec<Element> = danmaku_items
        .borrow()
        .lock()
        .unwrap()
        .iter()
        .map(|it| match it {
            // 昵称列固定（Auto）+ 弹幕文本星号列（STAR 有界宽 → wrap 生效）。
            // 不能用 hstack：hstack 内子项宽度=内容，text_block 无界宽 wrap
            // 不换行、长弹幕直接截断（用户反馈）。
            DanmakuItem::Danmaku { id, uname, text, color } => grid((
                text_block(format!("{uname}："))
                    .font_size(13.0)
                    .bold()
                    .foreground(BILI_PINK()),
                text_block(text)
                    .font_size(13.0)
                    .foreground(danmaku_color(*color))
                    .wrap()
                    .grid_column(1),
            ))
            .columns([GridLength::Auto, GridLength::STAR])
            .column_spacing(6.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .with_key(format!("d{id}"))
            .into(),
            DanmakuItem::System { id, text } => text_block(text)
                .font_size(13.0)
                .foreground(GOLD)
                .wrap()
                .with_key(format!("s{id}"))
                .into(),
        })
        .collect();
    let danmaku_empty = danmaku_rows.is_empty();
    // 弹幕面板：叠加在视频区**右侧**（grid 第二层，overlay 之下），贴近全透明的
    // 浅暗背景（透明度用户可调，见 danmaku_alpha 滑块），不把画面压黑；新弹幕在顶部，保留最近
    // N 条，可滚动查看更早弹幕。无弹幕或用户关闭（💬 按钮）时宽度为 0——
    // 保持 grid 子节点数恒定，避免 Empty 触发位置型 reconcile 换位。
    let danmaku_layer: Element = border(
        scroll_viewer(
            vstack(danmaku_rows)
                .spacing(4.0)
                .horizontal_alignment(HorizontalAlignment::Stretch),
        )
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch),
    )
    .background(Color {
        // 用户可调透明度（0-1 → 0-255）；f64 as u8 截断但 clamp 保证 0-1 安全
        a: (danmaku_alpha.0 * 255.0) as u8,
        r: 0x0B,
        g: 0x0B,
        b: 0x0B,
    })
    .corner_radius(8.0)
    .width(if danmaku_visible.0 && !danmaku_empty {
        DANMAKU_PANEL_WIDTH
    } else {
        0.0
    })
    .padding(Thickness::uniform(8.0))
    .horizontal_alignment(HorizontalAlignment::Right)
    .vertical_alignment(VerticalAlignment::Stretch)
    .into();
    let video_area = grid((surface, danmaku_layer, overlay))
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch);

    // 底部控制条：播放/暂停 + "直播" + 音量
    let control_bar = hstack((
        button(if disconnected.0 {
            "▶ 重连"
        } else if is_playing {
            "⏸ 暂停"
        } else {
            "▶ 播放"
        })
        .background(BILI_PINK())
        .foreground(WHITE)
        .on_click(on_toggle_play),
        text_block("直播").font_size(13.0).foreground(TEXT_SECONDARY),
        text_block("🔊").font_size(14.0).foreground(TEXT_SECONDARY),
        Slider::new(volume * 100.0)
            .range(0.0, 100.0)
            .step(1.0)
            .width(180.0)
            .on_value_changed(on_volume),
        // 弹幕面板透明度滑杆（◼ 图标）：0-100%，默认 19% ≈ 原 0x30/255
        text_block("◼").font_size(14.0).foreground(TEXT_SECONDARY),
        Slider::new(danmaku_alpha.0 * 100.0)
            .range(0.0, 100.0)
            .step(1.0)
            .width(100.0)
            .on_value_changed(on_danmaku_alpha),
    ))
    .spacing(14.0)
    .horizontal_alignment(HorizontalAlignment::Stretch);

    // 弹幕操作行：💬 显示/隐藏 + 非受控输入框 + 发送按钮 + 发送状态提示。
    // 输入框非受控（打字只写全局 cell，不触发重渲染/不打断 IME），点"发送"时
    // 读取；发送成功递增 with_key 重建空框实现清空。
    let send_status_text: Element = match &send_status.0 {
        Some(Ok(_)) => text_block("已发送")
            .font_size(12.0)
            .foreground(TEXT_SECONDARY)
            .into(),
        Some(Err(e)) => text_block(e.clone())
            .font_size(12.0)
            .foreground(BILI_PINK())
            .into(),
        None => Element::Empty,
    };
    let danmaku_input_row = hstack((
        button(if danmaku_visible.0 {
            "💬 弹幕开"
        } else {
            "💬 弹幕关"
        })
        .on_click(toggle_danmaku),
        text_box("")
            .with_key(format!("live-danmaku-input-{}", send_clear_key.0))
            .placeholder_text(if crate::service::auth::is_logged_in() {
                "发条弹幕，参与直播互动……"
            } else {
                "登录后即可发送弹幕……"
            })
            .on_text_changed(ON_LIVE_DANMAKU_INPUT.with(|cb| cb.clone()))
            .height(32.0)
            .font_size(14.0)
            .horizontal_alignment(HorizontalAlignment::Stretch),
        button("发送")
            .enabled(!matches!(send_mutation, MutationState::Loading))
            .on_click(on_send_danmaku),
        send_status_text,
    ))
    .spacing(10.0)
    .horizontal_alignment(HorizontalAlignment::Stretch);

    // 窗口 WinUI 标题栏（host 自动 SetExtendsContentIntoTitleBar + SetTitleBar，
    // 替换 Windows 原生标题栏）：左上角显示直播标题，超长感叹号省略。
    // 标题栏是**叠加层**（Top 对齐、不占布局行）——参与 grid 行布局会破坏
    // video_area 的 STAR 行高度（见 TITLEBAR_H 注释）；内容区 padding-top 留位。
    grid((
        TitleBar::new(if title.0.is_empty() {
            "直播间".to_string()
        } else {
            title_bar_text(&title.0)
        })
        .vertical_alignment(VerticalAlignment::Top)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .height(TITLEBAR_H),
        grid((
            header.grid_row(0),
            video_area.grid_row(1),
            control_bar.grid_row(2),
            danmaku_input_row.grid_row(3),
        ))
        .rows([
            GridLength::Auto,
            GridLength::STAR,
            GridLength::Auto,
            GridLength::Auto,
        ])
        .row_spacing(12.0)
        .padding(Thickness {
            top: TITLEBAR_H + 16.0,
            ..Thickness::uniform(16.0)
        }),
    ))
    .horizontal_alignment(HorizontalAlignment::Stretch)
    .vertical_alignment(VerticalAlignment::Stretch)
    .into()
}
