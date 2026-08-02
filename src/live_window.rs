//! 直播播放窗口（独立 WinUI 窗口，专用 UI 线程）
//!
//! 与视频播放窗口（player_window.rs）共用 `Player` 封装，但按直播语义简化：
//! - 进入窗口即 open + play（不 probe、不预载、不分P/弹幕/评论/相关推荐）；
//! - 无进度条 / 总时长 / 倍速 / seek（直播流不可 seek、无 duration）；
//! - 断流（Erika 结束态且非用户暂停）→ 显示"直播已断开"，点播放重连。
//!
//! 单直播窗口约束与播放窗口一致（thread_local 句柄，开新窗先关旧窗）。

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use windows_reactor::*;

use crate::player::Player;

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

/// 直播播放器 UI 状态（按钮/音量快照）
#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct LivePlayState {
    is_playing: bool,
    volume: f64,
    /// 用户主动暂停（区分断流：断流时 is_playing=false 但未暂停）
    paused_by_user: bool,
}

// 当前直播窗口句柄（`WindowHandle` 为 `!Send`，须存于 UI 线程 thread_local）
thread_local! {
    static LIVE_WINDOW: RefCell<Option<WindowHandle>> = const { RefCell::new(None) };
}

/// 打开直播窗口所需的静态信息（room_id 仅用于日志，播放走 stream_url）
#[derive(Debug, Clone)]
pub struct LiveWindowArgs {
    pub room_id: u64,
    pub title: String,
    pub up_name: String,
    pub stream_url: String,
}

/// 打开直播窗口（WinUI 3 窗口创建于当前 UI 线程）。
/// 若已有直播窗口，先关闭（异步：旧窗口 Closed 事件随后卸载组件树、stop）。
pub fn open_live_window(args: LiveWindowArgs) {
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
    match window.render(move |cx| live_window(cx, args.clone())) {
        Ok(h) => {
            LIVE_WINDOW.with(|slot| *slot.borrow_mut() = Some(h));
        }
        Err(e) => eprintln!("[live_window] 打开直播窗口失败: {e}"),
    }
}

/// 直播窗口根组件（专用 UI 线程的 reactor 树）
fn live_window(cx: &mut RenderCx, args: LiveWindowArgs) -> Element {
    // ===================== hooks（固定序列） =====================
    let player = cx.use_ref::<Option<Player>>(None);
    let play_state = cx.use_state(LivePlayState::default());
    // 用户暂停状态（轮询闭包读最新值；use_state 快照会停在 effect 创建时）
    let paused_ref = cx.use_ref(false);
    let poll_timer = cx.use_ref::<Option<DispatcherTimer>>(None);
    // 断流标记（!is_playing && 非用户暂停 && 已成功 open）
    let disconnected = cx.use_state(false);
    let open_error = cx.use_state(None::<String>);
    // open 请求计数：SwapChainPanel 挂载后置 1 → open effect 执行；断流重连/重试再 +1
    let open_req = cx.use_state(0u32);

    // open effect：进入窗口 / 断流重连 / 失败重试（open_req 变化触发）。
    // Player 尚未创建（on_mounted 前）时跳过，on_mounted 置 1 后重跑。
    cx.use_effect(open_req.0, {
        let player = player.clone();
        let args = args.clone();
        let set_state = play_state.1.clone();
        let set_err = open_error.1.clone();
        let set_disc = disconnected.1.clone();
        let paused_ref = paused_ref.clone();
        move || {
            let mut guard = player.borrow_mut();
            let Some(p) = guard.as_mut() else {
                eprintln!("[live] Player 未创建（SwapChainPanel 未挂载）");
                return;
            };
            p.pause_rendering();
            match p.open_live(&args.stream_url) {
                Ok(_) => {
                    p.resume_rendering();
                    p.play();
                    *paused_ref.borrow_mut() = false;
                    set_disc.call(false);
                    set_err.call(None);
                    set_state.call(LivePlayState {
                        is_playing: true,
                        volume: p.volume(),
                        paused_by_user: false,
                    });
                    eprintln!("[live] 直播已连接：room={} title={}", args.room_id, args.title);
                }
                Err(e) => {
                    p.resume_rendering();
                    eprintln!("[live] open 失败: {e}");
                    set_err.call(Some(e));
                }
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
        let timer_ref = poll_timer.clone();
        move || {
            let p2 = player.clone();
            let set2 = set_state.clone();
            let set_disc = set_disc.clone();
            let paused_ref = paused_ref.clone();
            let t_ref = timer_ref.clone();
            static LAST_KEY: AtomicU64 = AtomicU64::new(u64::MAX);
            if let Ok(t) = DispatcherTimer::new(Duration::from_millis(500), move || {
                let mut guard = p2.borrow_mut();
                if let Some(p) = guard.as_mut() {
                    let playing = p.is_playing();
                    let user_paused = *paused_ref.borrow();
                    set_disc.call(!playing && !user_paused);
                    let key = (playing as u64) << 63 | (user_paused as u64);
                    if key == LAST_KEY.load(Ordering::Relaxed) {
                        return;
                    }
                    LAST_KEY.store(key, Ordering::Relaxed);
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
                eprintln!("[live_window] cleanup 执行：stop 播放器");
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

    // 播放/暂停（断流时 → 重连）
    let on_toggle_play = {
        let player = player.clone();
        let set_state = play_state.1.clone();
        let paused_ref = paused_ref.clone();
        let disc = disconnected.0;
        let set_open_req = open_req.1.clone();
        let req = open_req.0;
        move || {
            let mut guard = player.borrow_mut();
            let Some(p) = guard.as_mut() else {
                return;
            };
            if disc {
                // 断流 → 重新 open（重连）
                eprintln!("[live] 断流重连");
                set_open_req.call(req + 1);
            } else if p.is_playing() {
                p.pause();
                *paused_ref.borrow_mut() = true;
                set_state.call(LivePlayState {
                    is_playing: false,
                    volume: p.volume(),
                    paused_by_user: true,
                });
            } else {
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
    // 失败/断流 overlay 的重试/重连按钮
    let on_retry = {
        let set_open_req = open_req.1.clone();
        let req = open_req.0;
        move || set_open_req.call(req + 1)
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
            text_block(&args.title)
                .font_size(17.0)
                .bold()
                .foreground(TEXT_PRIMARY)
                .wrap(),
            text_block(format!("UP：{}", args.up_name))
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
            let set_open_req = open_req.1.clone();
            move |panel| {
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
                if let Err(e) = p.attach_panel(raw, 960, 540) {
                    eprintln!("[live] attach_panel failed: {e}");
                    return;
                }
                *guard = Some(p);
                // Player 就绪 → 触发 open effect（进入直播即播放）
                set_open_req.call(1);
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
            button("重新连接").on_click(on_retry.clone()),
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
            a: 0x90,
            r: 0x0B,
            g: 0x0B,
            b: 0x0B,
        })
        .corner_radius(0.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .into();
    let video_area: Element = grid((surface, overlay))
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

    vstack((header, video_area, control_bar))
        .spacing(12.0)
        .padding(16.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .into()
}
