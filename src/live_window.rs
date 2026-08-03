//! 直播播放窗口（独立 WinUI 窗口，专用 UI 线程）
//!
//! 点击直播列表卡片直接弹窗播放（不在主窗口内渲染直播详情页——主窗口内渲染
//! 直播页曾出现 UI 挂起/卡死）。窗口内后台拉取直播间详情（标题/主播/流地址），
//! 成功且有流则自动 open_live 播放；失败/未开播/断流/重连失败显示 overlay。
//!
//! 单直播窗口约束与播放窗口一致（thread_local 句柄，开新窗先关旧窗）。

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows_reactor::*;

use crate::model::LiveRoomDetail;
use crate::player::Player;
use crate::service::live::{start_danmaku_stream, LiveDanmakuEvent, LiveDanmakuStream};

/// B站品牌粉
const BILI_PINK: Color = Color {
    a: 255,
    r: 0xFB,
    g: 0x72,
    b: 0x99,
};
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

/// open_live 后等待真正播放的宽限期：Erika 的 `open` 是异步提交（返回 OK 只是
/// 排队后台 open），bg_open HTTP 连接 + FLV demux + 首帧解码需 1~2s 才真正进入
/// Playing。此期间轮询 `is_playing()=false` 会把正在连接的直播误报为断流。
/// 10s 足够覆盖慢网络；超出仍未播放才视为断流（连接失败/主播下播）。
const OPEN_CONNECT_GRACE: Duration = Duration::from_secs(10);

/// 直播播放器 UI 状态（按钮/音量快照）
#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct LivePlayState {
    is_playing: bool,
    volume: f64,
    /// 用户主动暂停（区分断流：断流时 is_playing=false 但未暂停）
    paused_by_user: bool,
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

/// 弹幕面板保留的最大条数（超出丢弃最早弹幕）
const MAX_DANMAKU_LINES: usize = 120;
/// 弹幕面板高度（视频区底部半透明条）
const DANMAKU_PANEL_HEIGHT: f64 = 220.0;
/// 弹幕 drain 定时器间隔
const DANMAKU_POLL_MS: u64 = 250;
/// 系统消息金色
const GOLD: Color = Color {
    a: 255,
    r: 0xFF,
    g: 0xC7,
    b: 0x53,
};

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
            window = window.backdrop(Backdrop::Mica);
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

    // 500ms 状态轮询：按钮状态同步 + 断流检测。
    // 断流 = 已成功 open 且非播放且非用户暂停（直播流正常时一直播放；
    // Erika 端连接关闭 → 结束态 → is_playing=false）。
    cx.use_effect((), {
        let player = player.clone();
        let set_state = play_state.1.clone();
        let set_disc = disconnected.1.clone();
        let paused_ref = paused_ref.clone();
        let open_grace = open_grace.clone();
        let timer_ref = poll_timer.clone();
        move || {
            let p2 = player.clone();
            let set2 = set_state.clone();
            let set_disc = set_disc.clone();
            let paused_ref = paused_ref.clone();
            let grace = open_grace.clone();
            let t_ref = timer_ref.clone();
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
                    let disc = !playing && !user_paused && !within_grace;
                    set_disc.call(disc);
                    let key = (playing as u64) << 62
                        | (user_paused as u64) << 61
                        | (within_grace as u64) << 60;
                    if key == LAST_KEY.load(Ordering::Relaxed) {
                        return;
                    }
                    LAST_KEY.store(key, Ordering::Relaxed);
                    crate::diag(format!(
                        "[live_window] 轮询状态翻转 playing={playing} paused={user_paused} grace={within_grace} disc={disc} pos={:.2}s",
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

    // 窗口关闭（组件卸载）→ 立即停播
    cx.use_effect_with_cleanup((), {
        let player = player.clone();
        move || {
            Some(move || {
                crate::diag("[live_window] cleanup 执行：stop 播放器");
                let mut guard = player.borrow_mut();
                if let Some(p) = guard.as_mut() {
                    p.stop();
                }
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
        move || {
            // 刷新连接宽限期：重连同样要等 bg_open + 首帧
            *grace.borrow_mut() = Some(std::time::Instant::now());
            inc_open_req.call(|r| {
                crate::diag(format!(
                    "[live_window] on_reconnect 触发 open_req {r} → {}",
                    r + 1
                ));
                r + 1
            })
        }
    };

    // 顶部标题栏：返回 + 标题 + 主播 + "● 直播中"角标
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
        .on_tapped(on_exit.clone()),
        vstack((
            text_block(if title.0.is_empty() {
                "直播间"
            } else {
                &title.0
            })
            .font_size(17.0)
            .bold()
            .foreground(TEXT_PRIMARY)
            .wrap(),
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
            .background(BILI_PINK)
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
            move |w, h| {
                let mut guard = player.borrow_mut();
                if let Some(p) = guard.as_mut() {
                    p.resize(w as u32, h as u32);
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
        vstack((
            text_block("正在加载直播…").font_size(16.0).foreground(WHITE),
            ProgressRing::indeterminate().width(36.0).height(36.0),
        ))
        .spacing(16.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center)
        .into()
    } else {
        Element::Empty
    };
    let overlay: Element = border(overlay_content)
        .background(Color {
            a: 0x90,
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
            DanmakuItem::Danmaku { id, uname, text, color } => hstack((
                text_block(format!("{uname}："))
                    .font_size(13.0)
                    .bold()
                    .foreground(BILI_PINK),
                text_block(text)
                    .font_size(13.0)
                    .foreground(danmaku_color(*color))
                    .wrap(),
            ))
            .spacing(6.0)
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
        a: 0xC0,
        r: 0x0B,
        g: 0x0B,
        b: 0x0B,
    })
    .corner_radius(8.0)
    .height(if danmaku_empty {
        0.0
    } else {
        DANMAKU_PANEL_HEIGHT
    })
    .horizontal_alignment(HorizontalAlignment::Stretch)
    .vertical_alignment(VerticalAlignment::Bottom)
    .into();
    let video_area: Element = grid((surface, danmaku_layer, overlay))
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .into();

    // 底部控制条：播放/暂停 + "直播" + 音量
    let control_bar = hstack((
        button(if disconnected.0 {
            "▶ 重连"
        } else if is_playing {
            "⏸ 暂停"
        } else {
            "▶ 播放"
        })
        .background(BILI_PINK)
        .foreground(WHITE)
        .on_click(on_toggle_play),
        text_block("直播").font_size(13.0).foreground(TEXT_SECONDARY),
        text_block("🔊").font_size(14.0).foreground(TEXT_SECONDARY),
        Slider::new(volume * 100.0)
            .range(0.0, 100.0)
            .step(1.0)
            .width(180.0)
            .on_value_changed(on_volume),
    ))
    .spacing(14.0)
    .horizontal_alignment(HorizontalAlignment::Stretch);

    // grid rows [Auto, Star, Auto]：视频区 Star 行填满剩余高度。不能用 vstack
    // （StackPanel 主轴不拉伸子元素）——SwapChainPanel desired 高为 0，overlay
    // 变 Empty 时视频区会塌缩到 0/1px（画面消失），与 player_window 同坑。
    grid((
        header.grid_row(0),
        video_area.grid_row(1),
        control_bar.grid_row(2),
    ))
    .rows([GridLength::Auto, GridLength::STAR, GridLength::Auto])
    .row_spacing(12.0)
    .padding(16.0)
    .horizontal_alignment(HorizontalAlignment::Stretch)
    .vertical_alignment(VerticalAlignment::Stretch)
    .into()
}
