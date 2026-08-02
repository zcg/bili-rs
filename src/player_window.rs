//! 独立播放窗口（专用 UI 线程）
//!
//! 主窗口点卡片 → `run_thread_window_render` 在独立线程开播放窗口。
//! 播放器渲染（Erika present）与控制 UI 全部独占该线程，主窗口的
//! 拖拽/滚动/输入不再被播放渲染拖累（卡顿根治）。

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows_reactor::*;

use crate::model::{CommentItem, RelatedItem, VideoDetailModel, fmt_count, fmt_duration};
use crate::player::{NetworkDiag, Player};
use crate::service;

const BILI_PINK: Color = Color {
    a: 255,
    r: 0xFB,
    g: 0x72,
    b: 0x99,
};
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

// 当前播放窗口句柄（`WindowHandle` 为 `!Send`，须存于 UI 线程的 thread_local）。
// 单播放窗口约束：窗口按引用存这里，打开新窗口前先关掉旧的——避免多个
// `Player`/`PresenterRuntime` 并存抢占同一 UI 线程（卡顿 + reconciler mirror panic）。
thread_local! {
    static PLAYER_WINDOW: RefCell<Option<WindowHandle>> = const { RefCell::new(None) };
}

/// 打开播放窗口（WinUI 3 窗口创建于当前 UI 线程）。
/// 若已有播放窗口，先关闭（异步：旧窗口 Closed 事件随后卸载其组件树、stop 播放器）。
pub fn open_player_window(bvid: String) {
    PLAYER_WINDOW.with(|slot| {
        if let Some(h) = slot.borrow().as_ref() {
            eprintln!("[player_window] 单窗口约束：关闭已有播放窗口");
            h.close();
        }
    });
    // 跟随主窗口背景材质：播放窗口是独立 ReactorWindow，默认无 backdrop
    // （纯黑背景）。读取设置页持久化的选择（Mica/Acrylic 等），与主窗口一致。
    // 与 main.rs 的映射保持一致：none 不设置，其余未知值兜底 Mica。
    let saved = crate::cdn::backdrop_name();
    let mut window = ReactorWindow::new()
        .title("Bili-rs 播放")
        .inner_size(1120.0, 820.0);
    match saved.as_str() {
        "mica_alt" => {
            window = window.backdrop(Backdrop::MicaAlt);
        }
        "acrylic" => {
            window = window.backdrop(Backdrop::Acrylic);
        }
        "none" => {
            // 无背景材质
        }
        _ => {
            window = window.backdrop(Backdrop::Mica);
        }
    }
    match window.render(move |cx| player_window(cx, bvid.clone())) {
        Ok(h) => {
            PLAYER_WINDOW.with(|slot| *slot.borrow_mut() = Some(h));
        }
        Err(e) => eprintln!("[player_window] 打开播放窗口失败: {e}"),
    }
}

/// 操作栏账号动作（点赞/投币/分享）：真实接口，mutation 反馈到按钮
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlayAction {
    Like,
    Coin,
    Share,
}

/// 播放窗口根组件（专用线程的 reactor 树）
fn player_window(cx: &mut RenderCx, initial_bvid: String) -> Element {
    // ===================== hooks（固定序列） =====================
    let bvid = cx.use_state(initial_bvid);
    let player = cx.use_ref::<Option<Player>>(None);

    let detail = cx.use_ref(Arc::new(Mutex::new(None::<VideoDetailModel>)));
    let detail_error = cx.use_state(false);
    let (detail_mutation, detail_trigger) = cx.use_mutation::<()>();
    let play_state = cx.use_state(PlayState::default());
    let play_timer = cx.use_ref::<Option<DispatcherTimer>>(None);
    let one_shot_timers = cx.use_ref::<Vec<DispatcherTimer>>(Vec::new());
    // 画质切换请求（非 0 执行）
    let switch_qn = cx.use_state(0u64);
    // 分P 切换请求（cid，0 表示无）
    let switch_page = cx.use_state(0u64);
    // 播放 URL 预探测结果（后台 HEAD，写入 Arc；完成信号用 probe_mutation
    // 的 Success 状态触发 open effect 重跑——后台线程不能碰 SetState）
    let url_probe = cx.use_ref(Arc::new(Mutex::new(None::<(String, bool)>)));
    let (probe_mutation, probe_trigger) = cx.use_mutation::<()>();
    let play_requested = cx.use_state(0u32);
    // 弹幕时间线（后台拉取，加载完成后喂给 Erika）
    let danmaku = cx.use_ref(Arc::new(Mutex::new(None::<erika::danmaku::DanmakuTimeline>)));
    let (danmaku_mutation, danmaku_trigger) = cx.use_mutation::<()>();
    // 全屏状态
    let fullscreen = cx.use_state(false);
    // 播放结束（显示相关推荐横幅）
    let ended = cx.use_state(false);
    // FPS 面板文本（每秒刷新）
    let fps_text = cx.use_state("UI -- fps".to_string());
    // 流诊断浮窗：开关 + 网络/解码快照（随 fps_timer 1s 采集，浮窗实时刷新）
    let diag_open = cx.use_state(false);
    let diag_net = cx.use_state(NetworkDiag::default());
    let diag_stats = cx.use_state(erika::presenter::PresenterStats::default());
    // 恢复播放进度（秒；open 完成后 seek）
    let resume_pos = cx.use_ref(0.0f64);
    // 当前媒体已 open 过（true → 点播放直接 play，不从新 open 从头播）。
    // 用 use_ref：播放状态轮询（500ms）需读最新值——use_state 捕获快照会导致
    // 轮询闭包里的值永远停在 effect 创建时（buffering 判定失灵）。
    let opened_once = cx.use_ref(false);
    // 控制栏自动隐藏（播放中鼠标静止 2.5s 渐隐；移动/进入控制栏恢复）
    let controls_visible = cx.use_state(true);
    let controls_hide_timer = cx.use_ref::<Option<DispatcherTimer>>(None);

    // ===================== 评论区（M4 楼中楼） =====================
    // 主评论：列表 + 当前页 + 总条数 + 错误标记；二级回复：展开的根 rpid
    // + 各根已加载回复缓存（点展开懒加载，重复点击不重复拉）。
    let comments = cx.use_ref(Arc::new(Mutex::new(Vec::<CommentItem>::new())));
    let comment_page = cx.use_state(1u32);
    let comment_total = cx.use_ref(Arc::new(Mutex::new(0u64)));
    // 加载失败标记（后台线程写入，须 Arc<Mutex> 而非 SetState）
    let comment_error = cx.use_ref(Arc::new(Mutex::new(false)));
    let (comment_mutation, comment_trigger) = cx.use_mutation::<()>();
    let expanded_root = cx.use_state(0i64);
    let replies_map =
        cx.use_ref(Arc::new(Mutex::new(HashMap::<i64, Vec<CommentItem>>::new())));
    // 右侧 tab：0=相关视频，1=评论
    let active_tab = cx.use_state(0u32);

    // 稍后再看：点击计数触发 effect 拉取（mutation 状态反馈到按钮文字）
    let toview_req = cx.use_state(0u32);
    let (toview_mutation, toview_trigger) = cx.use_mutation::<()>();
    cx.use_effect(toview_req.0, {
        let bvid = bvid.0.clone();
        let trig = toview_trigger.clone();
        move || {
            if toview_req.0 == 0 {
                return;
            }
            let b = bvid.clone();
            let t = trig.clone();
            t.fire(move || {
                crate::service::fav::add_toview(&b)?;
                Ok(())
            });
        }
    });

    // 操作栏账号动作（点赞/投币/分享）：请求计数触发 effect 调真实接口。
    // mutation 携带动作类型（Success(act)/Loading 按动作区分按钮反馈）。
    let action_req = cx.use_state(None::<(PlayAction, u32)>);
    let (action_mutation, action_trigger) = cx.use_mutation::<PlayAction>();
    cx.use_effect(action_req.0.clone(), {
        let detail = detail.borrow().clone();
        let trig = action_trigger.clone();
        move || {
            let Some((act, _)) = action_req.0.clone() else {
                return;
            };
            let Some(d) = detail.lock().unwrap().clone() else {
                return;
            };
            let bvid = d.bvid;
            let t = trig.clone();
            t.fire(move || {
                match act {
                    PlayAction::Like => crate::service::video::like_video(&bvid, true)?,
                    PlayAction::Coin => crate::service::video::coin_video(&bvid)?,
                    PlayAction::Share => crate::service::video::share_video(&bvid)?,
                };
                Ok(act)
            });
        }
    });

    // ===================== 关注 UP 主（账号联动） =====================
    // 进入页面/换视频（detail_mutation 变 Success）→ 查当前 UP 关注状态；
    // 点击关注按钮 → 真实 modify_relation，成功后本地反转 followed。
    let followed = cx.use_state(false);
    // 关注状态查询结果槽（后台线程写入 → UI 线程 effect 读，避免 SetState 跨线程）
    let follow_sync = cx.use_ref(Arc::new(Mutex::new(None::<bool>)));
    let (follow_query_mutation, follow_query_trigger) = cx.use_mutation::<()>();
    let follow_action_req = cx.use_state(0u32);
    let (follow_mutation, follow_trigger) = cx.use_mutation::<()>();
    // 依赖 detail_mutation：detail 重新加载成功（换视频）时查询新 UP 关注状态
    let dm = detail_mutation.clone();
    cx.use_effect(dm.clone(), {
        let detail = detail.borrow().clone();
        let sync = follow_sync.borrow().clone();
        let trig = follow_query_trigger.clone();
        move || {
            if !matches!(&dm, MutationState::Success(_)) {
                return;
            }
            let Some(d) = detail.lock().unwrap().clone() else {
                return;
            };
            let fid = d.up_mid;
            if fid == 0 {
                return;
            }
            let s = sync.clone();
            let t = trig.clone();
            t.fire(move || match crate::service::video::up_followed(fid) {
                Ok(v) => {
                    *s.lock().unwrap() = Some(v);
                    Ok(())
                }
                Err(e) => {
                    eprintln!("[follow] 关注状态查询失败: {e}");
                    Err(e)
                }
            });
        }
    });
    // UI 线程：查询成功 → 把结果同步到 followed
    cx.use_effect(follow_query_mutation.clone(), {
        let sync = follow_sync.borrow().clone();
        let fol = followed.1.clone();
        let fq = follow_query_mutation.clone();
        move || {
            if matches!(&fq, MutationState::Success(_)) {
                if let Some(v) = sync.lock().unwrap().take() {
                    fol.call(v);
                }
            }
        }
    });
    // 关注/取关操作：请求计数触发；成功后 UI 线程反转 followed（服务器已生效）
    cx.use_effect(follow_action_req.0, {
        let detail = detail.borrow().clone();
        let fol_val = followed.0;
        let trig = follow_trigger.clone();
        move || {
            if follow_action_req.0 == 0 {
                return;
            }
            let Some(d) = detail.lock().unwrap().clone() else {
                return;
            };
            let fid = d.up_mid;
            if fid == 0 {
                return;
            }
            let target = !fol_val;
            let t = trig.clone();
            t.fire(move || {
                crate::service::video::follow_up(fid, target)?;
                Ok(())
            });
        }
    });
    // UI 线程：操作成功 → 本地反转
    cx.use_effect(follow_mutation.clone(), {
        let fol = followed.1.clone();
        let fol_val = followed.0;
        let fm = follow_mutation.clone();
        move || {
            if matches!(&fm, MutationState::Success(_)) {
                fol.call(!fol_val);
            }
        }
    });

    // ===================== 弹幕发送（控制栏输入条；账号联动） =====================
    // 输入受控但值存 use_ref：on_text_changed 写 ref（同步、不触发重渲染），渲染读
    // ref 传 value。reconciler 对相同 Text 不 set → 不丢用户输入、不循环。
    // 发送按钮把 msg 写入 pending_danmaku 并递增 req，effect 读取发送（避免清空
    // 输入与 effect 读值之间的竞态）。
    let danmaku_input = cx.use_ref(Arc::new(Mutex::new(String::new())));
    let pending_danmaku = cx.use_ref(Arc::new(Mutex::new(None::<String>)));
    let danmaku_send_req = cx.use_state(0u32);
    let (danmaku_send_mutation, danmaku_send_trigger) = cx.use_mutation::<()>();
    cx.use_effect(danmaku_send_req.0, {
        let detail = detail.borrow().clone();
        let pending = pending_danmaku.borrow().clone();
        let input = danmaku_input.borrow().clone();
        let trig = danmaku_send_trigger.clone();
        move || {
            if danmaku_send_req.0 == 0 {
                return;
            }
            let Some(msg) = pending.lock().unwrap().take() else {
                return;
            };
            let Some(d) = detail.lock().unwrap().clone() else {
                return;
            };
            let bvid = d.bvid;
            let cid = d.cid;
            // 弹幕时间点 = 当前播放位置（req 变化时 effect 重建捕获最新快照）
            let progress_ms = (play_state.0.position.max(0.0) * 1000.0) as u32;
            let t = trig.clone();
            let input2 = input.clone();
            t.fire(move || {
                crate::service::video::send_danmaku(&bvid, cid, &msg, progress_ms)?;
                // 发送成功 → 清空输入框（mutation Success 重渲染时读到空 → set 空）
                *input2.lock().unwrap() = String::new();
                Ok(())
            });
        }
    });

    // ===================== 评论 / 回复发送（评论区；账号联动） =====================
    // comment_input 顶部一级评论；reply_input 楼中楼回复。reply_target 记录当前
    // 展开回复框的 (root 一级 rpid, parent 二级 rpid, 被回复用户名)；None=收起。
    let comment_input = cx.use_ref(Arc::new(Mutex::new(String::new())));
    let reply_input = cx.use_ref(Arc::new(Mutex::new(String::new())));
    let reply_target = cx.use_state(None::<(i64, i64, String)>);
    // 待发送评论：(内容, root, parent, 被回复用户名)
    let pending_comment = cx.use_ref(Arc::new(Mutex::new(None::<(String, i64, i64, String)>)));
    let comment_send_req = cx.use_state(0u32);
    let (comment_send_mutation, comment_send_trigger) = cx.use_mutation::<()>();
    cx.use_effect(comment_send_req.0, {
        let detail = detail.borrow().clone();
        let pending = pending_comment.borrow().clone();
        let trig = comment_send_trigger.clone();
        move || {
            if comment_send_req.0 == 0 {
                return;
            }
            let Some((msg, root, parent, _name)) = pending.lock().unwrap().take() else {
                return;
            };
            let Some(d) = detail.lock().unwrap().clone() else {
                return;
            };
            let aid = d.aid;
            let t = trig.clone();
            t.fire(move || {
                crate::service::comment::add(aid, &msg, root, parent)?;
                Ok(())
            });
        }
    });
    // 评论发送成功 → 重载当前页（新评论/回复上屏）
    cx.use_effect(comment_send_mutation.clone(), {
        let detail = detail.borrow().clone();
        let comments = comments.borrow().clone();
        let total = comment_total.borrow().clone();
        let trig = comment_trigger.clone();
        let state = comment_send_mutation.clone(); // 闭包内 clone 快照，不 move 原值
        move || {
            if !matches!(state, MutationState::Success(_)) {
                return;
            }
            let Some(d) = detail.lock().unwrap().clone() else {
                return;
            };
            let aid = d.aid;
            let page = comment_page.0;
            let comments2 = comments.clone();
            let total2 = total.clone();
            let t = trig.clone();
            t.fire(move || match service::comment::list(aid, page) {
                Ok((items, count)) => {
                    *comments2.lock().unwrap() = items;
                    *total2.lock().unwrap() = count;
                    Ok(())
                }
                Err(e) => {
                    eprintln!("[comment] 发送后刷新失败: {e}");
                    Err(e)
                }
            });
        }
    });

    // ===================== 收藏到收藏夹（账号联动） =====================
    // 点击"⭐ 收藏"→ 面板展开（首次自动加载收藏夹）→ 点收藏夹加入。
    let fav_open = cx.use_state(false);
    let fav_folders = cx.use_ref(Arc::new(Mutex::new(Vec::<crate::model::FavFolderModel>::new())));
    let fav_load_req = cx.use_state(0u32);
    let (fav_mutation, fav_trigger) = cx.use_mutation::<()>();
    // 待加入收藏夹：(aid, media_id)
    let fav_add_req = cx.use_state(None::<(u64, u64)>);
    let (fav_add_mutation, fav_add_trigger) = cx.use_mutation::<()>();
    // 打开面板/手动刷新 → 拉取当前用户收藏夹
    cx.use_effect(fav_load_req.0, {
        let folders = fav_folders.borrow().clone();
        let trig = fav_trigger.clone();
        move || {
            if fav_load_req.0 == 0 {
                return;
            }
            let folders2 = folders.clone();
            let t = trig.clone();
            t.fire(move || {
                // nav() 需要登录 cookie；未登录直接提示，不阻塞 UI 线程
                let Ok(Some(user)) = crate::service::auth::nav() else {
                    return Err("未登录".to_string());
                };
                match crate::service::fav::fav_folders(user.mid) {
                    Ok(list) => {
                        *folders2.lock().unwrap() = list;
                        Ok(())
                    }
                    Err(e) => {
                        eprintln!("[fav] 收藏夹加载失败: {e}");
                        Err(e)
                    }
                }
            });
        }
    });
    // 加入收藏夹（真实接口）
    cx.use_effect(fav_add_req.0.clone(), {
        let trig = fav_add_trigger.clone();
        move || {
            let Some((aid, media_id)) = fav_add_req.0 else {
                return;
            };
            let t = trig.clone();
            t.fire(move || {
                crate::service::video::favorite_video(aid, media_id)?;
                Ok(())
            });
        }
    });

    // ===================== 渲染循环（UI 帧驱动） =====================
    let rendering = cx.use_ref::<Option<Rendering>>(None);
    cx.use_effect((), {
        let rendering = rendering.clone();
        let player = player.clone();
        move || {
            if let Ok(r) = on_rendering(move || {
                // UI 帧计数（FPS 面板）+ 帧间隔统计（诊断一顿一顿）
                UI_FRAMES.fetch_add(1, Ordering::Relaxed);
                let now_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                let last = LAST_FRAME_AT.swap(now_ms, Ordering::Relaxed);
                if last != 0 {
                    FRAME_INTERVAL_SUM.fetch_add(now_ms.saturating_sub(last), Ordering::Relaxed);
                    FRAME_INTERVAL_COUNT.fetch_add(1, Ordering::Relaxed);
                }
                let mut guard = player.borrow_mut();
                if let Some(p) = guard.as_mut()
                    && let Some(d) = p.tick()
                {
                    TICK_US.store(d.as_micros() as u64, Ordering::Relaxed);
                }
            }) {
                rendering.set(Some(r));
            }
        }
    });

    // 每秒刷新 FPS 面板
    // 注意：timer 必须由 use_ref 持有（drop 即停止）——绝不能 mem::forget 泄漏：
    // 闭包捕获了 player 的 HookRef clone，泄漏会让 Player 在窗口关闭后永不 drop
    // （解码/音频继续跑 = 关了还在播）。
    let fps_timer = cx.use_ref::<Option<DispatcherTimer>>(None);
    cx.use_effect((), {
        let fps_timer = fps_timer.clone();
        let set_fps = fps_text.1.clone();
        let set_net = diag_net.1.clone();
        let set_stats = diag_stats.1.clone();
        let player = player.clone();
        move || {
            if let Ok(t) = DispatcherTimer::new(Duration::from_secs(1), move || {
                static LAST_FRAMES: AtomicU64 = AtomicU64::new(0);
                static LAST_RENDERED: AtomicU64 = AtomicU64::new(0);
                let frames = UI_FRAMES.load(Ordering::Relaxed);
                let ui_fps = frames.saturating_sub(LAST_FRAMES.swap(frames, Ordering::Relaxed));
                let tick_ms = TICK_US.load(Ordering::Relaxed) as f64 / 1000.0;
                // 播放渲染帧率：rendered_video_frames 微分
                let mut video_fps = 0.0f64;
                let mut stats = erika::presenter::PresenterStats::default();
                if let Some(p) = player.borrow().as_ref() {
                    stats = p.stats();
                    video_fps = stats
                        .rendered_video_frames
                        .saturating_sub(LAST_RENDERED.swap(
                            stats.rendered_video_frames,
                            Ordering::Relaxed,
                        )) as f64;
                    // 流诊断浮窗数据：网络/缓冲快照（含下载速度差分）
                    set_net.call(p.network_diag());
                }
                set_stats.call(stats);
                set_fps.call(format!("UI {ui_fps} fps · tick {tick_ms:.1}ms · 视频 {video_fps:.0} fps"));
                // 诊断：UI 帧间隔（Rendering 事件实际频率）
                let count = FRAME_INTERVAL_COUNT.swap(0, Ordering::Relaxed);
                if count > 0 {
                    let sum = FRAME_INTERVAL_SUM.swap(0, Ordering::Relaxed);
                    let avg = sum as f64 / count as f64;
                    if avg > 1.0 {
                        eprintln!(
                            "[perf] UI 帧间隔均值 {avg:.1}ms（≈{:.0}fps，样本 {count}）",
                            1000.0 / avg
                        );
                    }
                }
            }) {
                *fps_timer.borrow_mut() = Some(t);
            }
        }
    });

    // ===================== 数据加载 =====================
    // 详情加载（bvid 变化时重载）。
    // fire 闭包在后台线程执行，只允许捕获 Send 数据（Arc<Mutex>），
    // UI 状态重置放到下面的"bvid 变化"effect（UI 线程）。
    cx.use_effect(bvid.0.clone(), {
        let detail = detail.borrow().clone();
        let trigger = detail_trigger.clone();
        let bvid = bvid.0.clone();
        move || {
            let bvid2 = bvid.clone();
            let trig = trigger.clone();
            let detail2 = detail.clone();
            trig.fire(move || match service::video::video_detail(&bvid2) {
                Ok(d) => {
                    *detail2.lock().unwrap() = Some(d);
                    Ok(())
                }
                Err(e) => Err(e),
            });
        }
    });

    // bvid 变化 → 重置播放相关 UI 状态（UI 线程；先于 detail_mutation 完成）
    cx.use_effect(bvid.0.clone(), {
        let set_play = play_requested.1.clone();
        let set_page = switch_page.1.clone();
        let set_ended = ended.1.clone();
        let set_error = detail_error.1.clone();
        let opened_ref = opened_once.clone();
        let probe = url_probe.borrow().clone();
        let player = player.clone();
        let comments = comments.borrow().clone();
        let comment_total = comment_total.borrow().clone();
        let set_comment_page = comment_page.1.clone();
        let comment_error = comment_error.borrow().clone();
        let set_expanded = expanded_root.1.clone();
        let replies_map = replies_map.borrow().clone();
        move || {
            set_play.call(0);
            set_page.call(0);
            set_ended.call(false);
            set_error.call(false);
            *opened_ref.borrow_mut() = false;
            *probe.lock().unwrap() = None;
            // 重置评论区（新视频）
            *comments.lock().unwrap() = Vec::new();
            *comment_total.lock().unwrap() = 0;
            set_comment_page.call(1);
            *comment_error.lock().unwrap() = false;
            set_expanded.call(0);
            *replies_map.lock().unwrap() = HashMap::new();
            // 停止旧媒体
            let mut guard = player.borrow_mut();
            if let Some(p) = guard.as_mut() {
                p.stop();
            }
        }
    });

    // 弹幕拉取（详情加载完成且 cid 变化时重拉；后台线程只更新数据）
    cx.use_effect((detail_mutation.clone(), bvid.0.clone(), switch_page.0), {
        let detail = detail.borrow().clone();
        let trigger = danmaku_trigger.clone();
        let danmaku = danmaku.borrow().clone();
        move || {
            let d = detail.lock().unwrap().clone();
            let Some(d) = d else { return };
            let cid = d.current_cid;
            let dm2 = danmaku.clone();
            let trig = trigger.clone();
            trig.fire(move || match service::video::danmaku_timeline(cid) {
                Ok(timeline) => {
                    *dm2.lock().unwrap() = Some(timeline);
                    Ok(())
                }
                Err(e) => Err(e),
            });
        }
    });

    // 弹幕加载完成 → 喂给 Erika（UI 线程）
    cx.use_effect((danmaku_mutation.clone(), bvid.0.clone()), {
        let danmaku = danmaku.borrow().clone();
        let player = player.clone();
        let set_state = play_state.1.clone();
        move || {
            if !matches!(danmaku_mutation, MutationState::Success(_)) {
                return;
            }
            let timeline = danmaku.lock().unwrap().clone();
            let Some(timeline) = timeline else { return };
            let mut guard = player.borrow_mut();
            if let Some(p) = guard.as_mut() {
                p.set_danmaku_timeline(timeline);
            }
            set_state.call(PlayState {
                danmaku_on: true,
                ..Default::default()
            });
        }
    });

    // ===== 评论区（M4 楼中楼） =====
    // 主评论列表：cid 就绪 + 翻页时拉取。fire 完成（mutation 变化）触发 UI 重渲染。
    cx.use_effect(
        (
            detail_mutation.clone(),
            bvid.0.clone(),
            switch_page.0,
            comment_page.0,
        ),
        {
            let detail = detail.borrow().clone();
            let comments = comments.borrow().clone();
            let total = comment_total.borrow().clone();
            let trigger = comment_trigger.clone();
            let set_error = comment_error.borrow().clone();
            move || {
                let d = detail.lock().unwrap().clone();
                let Some(d) = d else { return };
                // 评论区按视频整体划分：oid 用 aid，不用分 P 的 cid
                let aid = d.aid;
                let page = comment_page.0;
                let comments2 = comments.clone();
                let total2 = total.clone();
                let trig = trigger.clone();
                let err2 = set_error.clone();
                trig.fire(move || match service::comment::list(aid, page) {
                    Ok((items, t)) => {
                        *comments2.lock().unwrap() = items;
                        *total2.lock().unwrap() = t;
                        Ok(())
                    }
                    Err(e) => {
                        eprintln!("[comment] list aid={aid} page={page} 失败: {e}");
                        *err2.lock().unwrap() = true;
                        Err(e)
                    }
                });
            }
        },
    );

    // 二级回复：展开某根评论时懒加载（缓存命中不重复拉）。
    // fire 复用 comment_trigger（mutation 变化统一驱动 UI 重渲染）。
    cx.use_effect(expanded_root.0, {
        let detail = detail.borrow().clone();
        let replies_map = replies_map.borrow().clone();
        let trigger = comment_trigger.clone();
        move || {
            let root = expanded_root.0;
            if root == 0 {
                return;
            }
            if replies_map.lock().unwrap().contains_key(&root) {
                return; // 已展开过，命中缓存
            }
            let d = detail.lock().unwrap().clone();
            let Some(d) = d else { return };
            // 二级回复同主评论：oid 用 aid
            let aid = d.aid;
            let map2 = replies_map.clone();
            let trig = trigger.clone();
            trig.fire(move || match service::comment::replies(aid, root) {
                Ok(items) => {
                    map2.lock().unwrap().insert(root, items);
                    Ok(())
                }
                Err(e) => {
                    eprintln!("[comment] replies aid={aid} root={root} 失败: {e}");
                    Err(e)
                }
            });
        }
    });

    // 详情加载完成 → 恢复上次播放进度（若保存过且未接近片尾）
    cx.use_effect((detail_mutation.clone(), bvid.0.clone()), {
        let detail = detail.borrow().clone();
        let resume = resume_pos.clone();
        let detail_mutation = detail_mutation.clone();
        move || {
            if !matches!(detail_mutation, MutationState::Success(_)) {
                return;
            }
            let d = detail.lock().unwrap().clone();
            let Some(d) = d else { return };
            let saved = load_progress(&d.bvid);
            let dur = d
                .pages
                .first()
                .map(|p| p.duration_secs as f64)
                .unwrap_or(f64::MAX);
            if saved > 10.0 && saved < dur - 30.0 {
                *resume.borrow_mut() = saved;
            }
        }
    });

    // 窗口关闭（组件卸载）→ 立即停播 + 保存进度
    cx.use_effect_with_cleanup((), {
        let player = player.clone();
        let detail = detail.borrow().clone();
        move || {
            Some(move || {
                eprintln!("[player-window] cleanup 执行：保存进度 + stop");
                let saved_pos = {
                    let guard = player.borrow();
                    guard.as_ref().map(|p| p.position()).unwrap_or(0.0)
                };
                let bvid = detail.lock().unwrap().clone().map(|d| d.bvid);
                if let Some(bvid) = bvid
                    && saved_pos > 10.0
                {
                    save_progress(&bvid, saved_pos);
                }
                // 立即停止播放（关闭窗口后不得继续出声/解码）
                let mut guard = player.borrow_mut();
                if let Some(p) = guard.as_mut() {
                    p.stop();
                }
            })
        }
    });

    // 详情加载完成 → 后台预探测播放地址。
    // 探测结果写 Arc；fire 完成 → probe_mutation = Success → open effect 重跑
    cx.use_effect((detail_mutation.clone(), bvid.0.clone()), {
        let detail = detail.borrow().clone();
        let probe = url_probe.borrow().clone();
        let trigger = probe_trigger.clone();
        move || {
            let d = detail.lock().unwrap().clone();
            let Some(d) = d else { return };
            // 预探测：DASH 视频流优先（音频同域，一并信任），MP4 兜底
            let Some(url) = d
                .dash_video_url
                .clone()
                .or_else(|| d.play_url.clone())
            else {
                return;
            };
            let probe2 = probe.clone();
            let trig = trigger.clone();
            trig.fire(move || {
                let ok = service::video::probe_url(&url).is_ok();
                *probe2.lock().unwrap() = Some((url, ok));
                Ok(())
            });
        }
    });

    // 点击播放 → open（probe 门禁 + 延迟 play）
    // deps 含 probe_mutation：探测完成（fire 结束）→ 此 effect 重跑，放行 open
    cx.use_effect(
        (
            detail_mutation.clone(),
            bvid.0.clone(),
            play_requested.0,
            probe_mutation.clone(),
        ),
        {
            let detail = detail.borrow().clone();
            let player = player.clone();
            let detail_mutation = detail_mutation.clone();
            let set_state = play_state.1.clone();
            let set_ended = ended.1.clone();
            let probe = url_probe.borrow().clone();
            let opened_ref = opened_once.clone();
            let resume = resume_pos.clone();
            let probe_mutation = probe_mutation.clone();
            move || {
                // 诊断：effect 调用次数 + 关键状态（定位"进入即自动播放/反复重开"；定位后移除）
                static OPEN_EFFECT_RUN: AtomicU64 = AtomicU64::new(0);
                let run = OPEN_EFFECT_RUN.fetch_add(1, Ordering::Relaxed);
                eprintln!(
                    "[play-diag] effect #{run} play_requested={} detail_ok={} probe_ok={} opened_ref={}",
                    play_requested.0,
                    matches!(detail_mutation, MutationState::Success(_)),
                    matches!(probe_mutation, MutationState::Success(_)),
                    *opened_ref.borrow(),
                );
                if !matches!(detail_mutation, MutationState::Success(_)) {
                    return;
                }
                // 进入窗口即 open（不等点播放）：detail + probe 就绪就拉流缓存。
                // probe 仍在探测（Idle/Loading）时等待其完成——成功或失败都放行
                // （失败走原始地址兜底）。play_requested 仅作为额外重跑信号。
                if matches!(
                    probe_mutation,
                    MutationState::Idle | MutationState::Loading
                ) {
                    return;
                }
                let d = detail.lock().unwrap().clone();
                let Some(d) = d else { return };
                // 目标流：DASH 双流优先，MP4 直链兜底
                let dash_video = d.dash_video_url.clone();
                let dash_audio = d.dash_audio_url.clone();
                let mp4 = d.play_url.clone();
                let raw_mp4 = d.raw_play_url.clone();
                let use_dash = dash_video.is_some() && dash_audio.is_some();
                let primary = if use_dash {
                    dash_video.clone().expect("dash video")
                } else {
                    match mp4.clone() {
                        Some(url) => url,
                        None => {
                            eprintln!("[play] 无播放地址");
                            return;
                        }
                    }
                };
                let opened_url = {
                    let guard = player.borrow();
                    guard.as_ref().and_then(|p| p.opened_url().map(String::from))
                };
                let open_key = if use_dash {
                    format!("{primary}#{}", dash_audio.clone().expect("dash audio"))
                } else {
                    primary.clone()
                };
                if opened_url.as_deref() == Some(open_key.as_str()) {
                    // 已 open 同一地址。**只在用户点过播放时才 play**——effect 可能
                    // 因无关重渲染/循环而重跑，进入窗口的 preload 不该被误触发成播放。
                    if play_requested.0 == 0 {
                        return;
                    }
                    eprintln!("[play] URL 相同 → 直接 play");
                    let mut guard = player.borrow_mut();
                    if let Some(p) = guard.as_mut() {
                        // 恢复上次进度（preload 阶段不 seek，改在真正播放时恢复）
                        let saved = *resume.borrow();
                        if saved > 1.0 {
                            *resume.borrow_mut() = 0.0;
                            p.seek(saved);
                        }
                        p.play();
                    }
                    return;
                }
                let opened = *opened_ref.borrow();
                let opened_len = opened_url.as_deref().map(|s| s.len()).unwrap_or(0);
                let same = opened_url.as_deref() == Some(open_key.as_str());
                eprintln!(
                    "[play] 重新 open（opened={opened} same={same} opened_len={opened_len} url60={}",
                    &open_key[..60.min(open_key.len())],
                );
                // 已打开过（暂停后再播放）：直接 play，从暂停时刻继续。
                // 同样只在用户点过播放时 play（见上方"URL 相同"注释）。
                if opened {
                    if play_requested.0 == 0 {
                        return;
                    }
                    eprintln!("[play] opened_once=true → 直接 play（从暂停处继续）");
                    let mut guard = player.borrow_mut();
                    if let Some(p) = guard.as_mut() {
                        // 恢复上次进度（preload 阶段不 seek，改在真正播放时恢复）
                        let saved = *resume.borrow();
                        if saved > 1.0 {
                            *resume.borrow_mut() = 0.0;
                            p.seek(saved);
                        }
                        p.play();
                    }
                    return;
                }
                // 未 open 过：点击播放 → 立即进入"缓冲中"（覆盖封面，反馈拉流/探测进度，
                // 避免黑屏/封面残留等待无反馈）。open 完成（100ms timer）后清除。
                {
                    set_state.call(PlayState {
                        buffering: true,
                        ..Default::default()
                    });
                }
                let probe_data = probe.lock().unwrap().clone();
                if !probe_data.as_ref().is_some_and(|(u, _)| u == &primary) {
                    eprintln!("[play] 等待探测完成");
                    return;
                }
                // 目标地址选择：DASH 探测通过 → 双流播放；探测失败 → 回退 MP4。
                // MP4 探测失败 → 回退原始地址（mirror 域名 HEAD 不通大概率 GET 也不通）。
                let probe_ok = probe_data.as_ref().is_some_and(|(_, ok)| *ok);
                let (video_target, audio_target): (String, Option<String>) = if use_dash {
                    if probe_ok {
                        (primary, Some(dash_audio.expect("dash audio")))
                    } else {
                        eprintln!("[play] DASH 探测失败 → 回退 MP4");
                        match mp4.clone() {
                            Some(m) => (m, None),
                            None => {
                                eprintln!("[play] 无 MP4 兜底");
                                return;
                            }
                        }
                    }
                } else if probe_ok {
                    (primary, None)
                } else {
                    eprintln!("[play] 探测失败 → 回退原始地址");
                    (raw_mp4.clone().unwrap_or_else(|| primary.clone()), None)
                };
                set_ended.call(false);
                let mut guard = player.borrow_mut();
                if let Some(p) = guard.as_mut() {
                    p.pause_rendering();
                    // 诊断日志：host 类型（mirror 域名 vs 官方 mcdn/upos）
                    let host_kind = if video_target.contains("mirror") {
                        "mirror"
                    } else if video_target.contains("mcdn") || video_target.contains("mountaintoys")
                    {
                        "mcdn"
                    } else {
                        "upos"
                    };
                    let mode = if audio_target.is_some() { "DASH" } else { "MP4" };
                    eprintln!("[play] open target host={host_kind} mode={mode}");
                    let open_result = match &audio_target {
                        Some(audio) => p.open_dash(&video_target, audio),
                        None => p.open(&video_target),
                    };
                    match open_result {
                        Ok(_) => {}
                        Err(e) => {
                            eprintln!("open failed: {e}");
                            // DASH open 失败（双流任一不通）→ 回退 MP4
                            if audio_target.is_some() {
                                if let Some(m) = mp4.clone()
                                    && m != video_target
                                {
                                    eprintln!("[play] DASH 失败 → 回退 MP4");
                                    if let Err(e2) = p.open(&m) {
                                        eprintln!("MP4 open failed: {e2}");
                                        p.resume_rendering();
                                        return;
                                    }
                                } else {
                                    p.resume_rendering();
                                    return;
                                }
                            } else if let Some(raw) = raw_mp4.clone()
                                && raw != video_target
                            {
                                eprintln!("[play] CDN 地址失败 → 回退原始地址");
                                if let Err(e2) = p.open(&raw) {
                                    eprintln!("raw open failed: {e2}");
                                    p.resume_rendering();
                                    return;
                                }
                            } else {
                                p.resume_rendering();
                                return;
                            }
                        }
                    }
                    let p2 = player.clone();
                    let set2 = set_state.clone();
                    let resume = resume_pos.clone();
                    let opened2 = opened_ref.clone();
                    if let Ok(timer) = DispatcherTimer::new_one_shot(
                        Duration::from_millis(100),
                        move || {
                            eprintln!(
                                "[play] timer 触发（play_requested={} 捕获值）",
                                play_requested.0
                            );
                            *opened2.borrow_mut() = true;
                            let mut g = p2.borrow_mut();
                            if let Some(pp) = g.as_mut() {
                                pp.resume_rendering();
                                // 恢复上次进度（若有；用完清零）
                                let saved = *resume.borrow();
                                if saved > 1.0 {
                                    *resume.borrow_mut() = 0.0;
                                    pp.seek(saved);
                                }
                                if play_requested.0 > 0 {
                                    eprintln!("[play] timer → play()");
                                    pp.play();
                                    set2.call(PlayState {
                                        is_playing: true,
                                        buffering: false, // open 完成 → 清除"缓冲中"
                                        ..Default::default()
                                    });
                                } else {
                                    // 进入窗口未点播放 → 预载第一段缓存（不播放），
                                    // 用户点播放时命中缓存秒开。is_playing 保持 false：
                                    // 未播放状态（否则按钮误显示"暂停"，观感像自动播放）。
                                    eprintln!("[play] timer → preload()");
                                    pp.preload(Duration::from_secs(60));
                                    set2.call(PlayState {
                                        is_playing: false,
                                        buffering: false, // open 完成 → 清除"缓冲中"
                                        ..Default::default()
                                    });
                                }
                            }
                        },
                    ) {
                        one_shot_timers.borrow_mut().push(timer);
                    }
                } else {
                    eprintln!("[play] Player 未创建（SwapChainPanel 未挂载）");
                }
            }
        },
    );

    // 画质切换：拉新 qn 地址 → 更新 detail → open effect 重开
    cx.use_effect((switch_qn.0, detail_mutation.clone()), {
        let detail = detail.borrow().clone();
        let trigger = detail_trigger.clone();
        let bvid = bvid.0.clone();
        let switch_page = switch_page.0;
        let opened_ref = opened_once.clone();
        move || {
            let qn = switch_qn.0;
            if qn == 0 {
                return;
            }
            *opened_ref.borrow_mut() = false; // 新地址 → 重新 open
            let d = detail.lock().unwrap().clone();
            let Some(d) = d else { return };
            if d.current_qn == qn {
                return;
            }
            let detail2 = detail.clone();
            let trig = trigger.clone();
            let bvid2 = bvid.clone();
            let cid = switch_page;
            let cid = if cid != 0 { cid } else { d.cid };
            trig.fire(move || {
                match service::video::play_stream_for_qn(&bvid2, cid, qn) {
                    Ok(stream) => {
                        let mut guard = detail2.lock().unwrap();
                        if let Some(model) = guard.as_mut() {
                            model.dash_video_url = stream.dash_video;
                            model.dash_audio_url = stream.dash_audio;
                            model.play_url = stream.mp4;
                            model.raw_play_url = stream.raw_mp4;
                            model.current_qn = stream.actual_qn;
                        }
                        drop(guard);
                        Ok(())
                    }
                    Err(e) => Err(e),
                }
            });
        }
    });

    // 分P 切换：拉新 cid 地址 → 更新 detail + 重新探测 + 重开
    cx.use_effect((switch_page.0, detail_mutation.clone()), {
        let detail = detail.borrow().clone();
        let trigger = detail_trigger.clone();
        let probe = url_probe.borrow().clone();
        let bvid = bvid.0.clone();
        let switch_page = switch_page.0;
        let opened_ref = opened_once.clone();
        move || {
            let cid = switch_page;
            if cid == 0 {
                return;
            }
            *opened_ref.borrow_mut() = false; // 新媒体 → 重新 open
            let d = detail.lock().unwrap().clone();
            let Some(d) = d else { return };
            if d.current_cid == cid {
                return; // 已切换
            }
            let detail2 = detail.clone();
            let trig = trigger.clone();
            let probe2 = probe.clone();
            let bvid2 = bvid.clone();
            trig.fire(move || {
                // 分P 切换沿用当前画质（详情页默认即该视频最高可用档）
                let qn = detail2
                    .lock()
                    .unwrap()
                    .as_ref()
                    .map(|m| m.current_qn)
                    .unwrap_or(120)
                    .max(16);
                match service::video::play_stream_for_qn(&bvid2, cid, qn) {
                    Ok(stream) => {
                        let mut guard = detail2.lock().unwrap();
                        if let Some(model) = guard.as_mut() {
                            model.dash_video_url = stream.dash_video;
                            model.dash_audio_url = stream.dash_audio;
                            model.play_url = stream.mp4;
                            model.raw_play_url = stream.raw_mp4;
                            model.current_qn = stream.actual_qn;
                            model.current_cid = cid;
                        }
                        drop(guard);
                        *probe2.lock().unwrap() = None; // 重新探测
                        Ok(())
                    }
                    Err(e) => Err(e),
                }
            });
        }
    });

    // 播放状态轮询（500ms）；检测播放结束
    cx.use_effect(bvid.0.clone(), {
        let player = player.clone();
        let set_state = play_state.1.clone();
        let timer_ref = play_timer.clone();
        let set_ended = ended.1.clone();
        let get_ended = ended.0;
        let opened_ref = opened_once.clone();
        move || {
            let p2 = player.clone();
            let set2 = set_state.clone();
            let t_ref = timer_ref.clone();
            let set_end = set_ended.clone();
            let was_ended = get_ended;
            let opened_ref = opened_ref.clone();
            static LAST_KEY: AtomicU64 = AtomicU64::new(u64::MAX);
            static ENDED_ONCE: AtomicBool = AtomicBool::new(false);
            if let Ok(t) = DispatcherTimer::new(Duration::from_millis(500), move || {
                let mut guard = p2.borrow_mut();
                if let Some(p) = guard.as_mut() {
                    let pos = p.position();
                    let playing = p.is_playing();
                    let dur = p.duration().unwrap_or(0.0);
                    // 播放结束：进度到末尾且停止
                    if !playing && dur > 0.0 && pos >= dur - 0.8 && pos > 1.0 {
                        if !ENDED_ONCE.swap(true, Ordering::Relaxed) {
                            set_end.call(true);
                        }
                    } else if playing {
                        ENDED_ONCE.store(false, Ordering::Relaxed);
                    }
                    // 进度条拖拽检测：LAST_VALUE_AT 只在**用户真实拖拽**时刷新（程序
                    // 刷新的 ValueChanged 已按时间戳过滤）。用户拖拽中每次值变化
                    // 刷新 → age <1200 → 显示值保持拖拽值。松手后无新值变化 → age 增长
                    // → 判定"拖拽停止"，若目标偏离播放位置 > 0.8s 才 seek（避免偶发
                    // 误判触发 seek 风暴）。
                    let now_ms = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_millis() as u64)
                        .unwrap_or(0);
                    let value_age = now_ms.saturating_sub(LAST_VALUE_AT.load(Ordering::Relaxed));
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
                            eprintln!("[seek] 拖拽停止 → seek {target:.1}s (pos={pos:.1})");
                            // 记录 seek 目标供 shown_pos 进度条锁定（seek 期间
                            // position 仍是旧值，覆盖会导致进度条跳回）
                            LAST_SEEK_AT.store(now_ms, Ordering::Relaxed);
                            LAST_SEEK_TARGET.store(target_ms, Ordering::Relaxed);
                            p.seek(target);
                        }
                    }
                    let key = (playing as u64) << 63 | (shown_pos as u64);
                    if key == LAST_KEY.load(Ordering::Relaxed) {
                        return;
                    }
                    LAST_KEY.store(key, Ordering::Relaxed);
                    let cur = PlayState {
                        is_playing: playing,
                        position: shown_pos,
                        duration: dur,
                        volume: p.volume(),
                        danmaku_on: true,
                        // 缓冲中：open/拉流未就绪（时长未知且未播放）。
                        // 读最新 opened 值（use_ref）——若用 use_state 快照会永远停在
                        // effect 创建时的 false，导致"缓冲中"从不显示
                        buffering: !playing && dur <= 0.0 && *opened_ref.borrow(),
                        ..Default::default()
                    };
                    // 程序更新 Slider：记录时间戳。reconciler 在下一 UI 帧异步应用
                    // Slider.Value，on_value_changed 那时才触发——布尔标志会提前复位，
                    // 必须用时间戳让回调识别程序刷新（循环播放根因）。
                    LAST_PROG_UPDATE_AT.store(now_ms, Ordering::Relaxed);
                    set2.call(cur);
                }
                let _ = was_ended;
            }) {
                *t_ref.borrow_mut() = Some(t);
            }
        }
    });

    // ===================== 渲染 =====================
    // 加载中 / 失败
    if detail.borrow().lock().unwrap().is_none() {
        let children: Vec<Element> = [
            Some(ProgressRing::indeterminate().width(48.0).height(48.0).into()),
            Some(
                text_block(if detail_error.0 { "加载失败" } else { "正在加载视频…" })
                    .foreground(TEXT_SECONDARY)
                    .into(),
            ),
        ]
        .into_iter()
        .flatten()
        .collect();
        return vstack(children)
            .spacing(12.0)
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .into();
    }

    let detail_data = detail
        .borrow()
        .lock()
        .unwrap()
        .clone()
        .expect("checked");

    let set_bvid = bvid.1.clone();
    let set_play = play_state.1.clone();

    // 评论区渲染数据快照（comment_mutation 状态变化驱动重渲染）
    let comment_items = comments.borrow().lock().unwrap().clone();
    let comment_total_val = *comment_total.borrow().lock().unwrap();
    let comment_replies = replies_map.borrow().lock().unwrap().clone();
    let comment_loading = matches!(&comment_mutation, MutationState::Loading);

    // 流诊断小浮窗（叠在视频区左上角）：实时流状态摘要，点击展开大浮窗。
    let net = diag_net.0;
    let total_mb = net
        .content_length
        .map(|b| b as f64 / 1_048_576.0)
        .unwrap_or(0.0);
    let cache_mb = (net.cache_end.saturating_sub(net.cache_start)) as f64 / 1_048_576.0;
    let speed_mb = net.download_speed_bps / 1_048_576.0;
    let has_media = total_mb > 0.0;
    let status = if play_state.0.buffering {
        "● 缓冲"
    } else if play_state.0.is_playing {
        "● 播放"
    } else {
        "○ 暂停"
    };
    let diag_summary = if has_media {
        format!(
            "{status} · 缓存 {cache_mb:.1}/{total_mb:.0}MB · {speed_mb:.1}MB/s · {n}段",
            n = net.prefetch_in_flight
        )
    } else {
        format!("{status} · 未播放")
    };
    let set_diag = diag_open.1.clone();
    let diag_btn: Element = button(diag_summary)
        .subtle()
        .on_click(move || set_diag.call(!diag_open.0))
        .padding(8.0)
        .into();

    // 布局：标题整行 + 左列（播放器/简介）+ 右列（相关视频/评论 tab 切换）。
    // 左列是 grid：播放器 Star 行（占满剩余高度）+ 简介 Auto 行（固定在下）。
    //   不能用 vstack——StackPanel 主轴不拉伸子元素，播放后 surface 的 desired
    //   高度塌缩为 0（SwapChainPanel 无内容），视频区会消失、控制栏上移。
    // 右列 320 宽固定，tab 内容（相关视频/评论）填满右列剩余高度。
    let body = grid((
        text_block(&detail_data.title)
            .font_size(20.0)
            .bold()
            .wrap()
            .grid_row(0)
            .grid_column_span(2),
        grid((
            player_area(
                cx,
                player.clone(),
                (play_state.0.clone(), set_play.clone()),
                &detail_data,
                danmaku.clone(),
                {
                    // 播放请求计数 +1 → open effect 触发（不能只更新按钮状态）
                    let set_req = play_requested.1.clone();
                    move || set_req.call(play_requested.0 + 1)
                },
                {
                    let set_qn = switch_qn.1.clone();
                    move |qn: u64| set_qn.call(qn)
                },
                {
                    let set_page = switch_page.1.clone();
                    move |cid: u64| set_page.call(cid)
                },
                (fullscreen.0, fullscreen.1.clone()),
                (ended.0, ended.1.clone()),
                {
                    // 切换视频（结束横幅 / 相关视频）：重置详情重新加载
                    let set_bvid = set_bvid.clone();
                    move |new_bvid: String| set_bvid.call(new_bvid)
                },
                (controls_visible.0, controls_visible.1.clone(), controls_hide_timer.clone()),
                diag_btn,
                // 弹幕发送：请求计数触发 effect → 读取 pending 调真实接口
                &danmaku_send_mutation,
                {
                    let set_req = danmaku_send_req.1.clone();
                    let req = danmaku_send_req.0;
                    let pending = pending_danmaku.borrow().clone();
                    let input = danmaku_input.borrow().clone();
                    move || {
                        let msg = input.lock().unwrap().clone();
                        if msg.trim().is_empty() {
                            return;
                        }
                        *pending.lock().unwrap() = Some(msg);
                        set_req.call(req + 1);
                    }
                },
                {
                    let input = danmaku_input.borrow().clone();
                    move |s: String| *input.lock().unwrap() = s
                },
            )
            .grid_row(0),
            info_section(
                cx,
                &detail_data,
                &toview_mutation,
                {
                    let set_req = toview_req.1.clone();
                    move || set_req.call(toview_req.0 + 1)
                },
                &action_req.0,
                &action_mutation,
                {
                    let set_req = action_req.1.clone();
                    move |act: PlayAction| {
                        set_req.call(Some((act, action_req.0.map(|(_, n)| n + 1).unwrap_or(0))));
                    }
                },
                // 收藏到收藏夹（账号联动）
                fav_open.0,
                &fav_folders.borrow().lock().unwrap(),
                &fav_mutation,
                &fav_add_mutation,
                {
                    let set_open = fav_open.1.clone();
                    let set_req = fav_load_req.1.clone();
                    let req = fav_load_req.0;
                    move || {
                        set_open.call(!fav_open.0);
                        set_req.call(req + 1);
                    }
                },
                {
                    let set_req = fav_add_req.1.clone();
                    let aid = detail_data.aid;
                    move |media_id: u64| set_req.call(Some((aid, media_id)))
                },
                {
                    let set_req = fav_load_req.1.clone();
                    let req = fav_load_req.0;
                    move || set_req.call(req + 1)
                },
                // 关注 UP 主（账号联动）
                followed.0,
                &follow_mutation,
                {
                    let set_req = follow_action_req.1.clone();
                    let req = follow_action_req.0;
                    move || set_req.call(req + 1)
                },
            )
            .grid_row(1),
        ))
        .rows([GridLength::STAR, GridLength::Auto])
        .row_spacing(12.0)
        .grid_row(1)
        .grid_column(0),
        side_panel(
            active_tab.0,
            {
                let set_tab = active_tab.1.clone();
                move |t: u32| set_tab.call(t)
            },
            &detail_data.related,
            {
                let set_bvid = set_bvid.clone();
                move |new_bvid: String| set_bvid.call(new_bvid)
            },
            &comment_items,
            comment_total_val,
            *comment_error.borrow().lock().unwrap(),
            comment_page.0,
            comment_loading,
            {
                let set_page = comment_page.1.clone();
                move |p: u32| set_page.call(p)
            },
            expanded_root.0,
            &comment_replies,
            {
                let set_expanded = expanded_root.1.clone();
                move |root: i64| {
                    let next = if expanded_root.0 == root { 0 } else { root };
                    set_expanded.call(next);
                }
            },
            // 发表一级评论（账号联动）：输入受控值 / 发送状态 / 输入回调 / 发送回调
            comment_input.borrow().lock().unwrap().clone(),
            &comment_send_mutation,
            {
                let input = comment_input.borrow().clone();
                move |s: String| *input.lock().unwrap() = s
            },
            {
                let input = comment_input.borrow().clone();
                let pending = pending_comment.borrow().clone();
                let set_req = comment_send_req.1.clone();
                let req = comment_send_req.0;
                let set_target = reply_target.1.clone();
                move || {
                    let msg = input.lock().unwrap().clone();
                    if msg.trim().is_empty() {
                        return;
                    }
                    *pending.lock().unwrap() = Some((msg, 0, 0, String::new()));
                    set_req.call(req + 1);
                    set_target.call(None); // 收起楼中楼回复框
                }
            },
            // 楼中楼"回复"：目标 / 输入受控值 / 输入回调 / 点回复展开 / 发送 / 取消
            reply_target.0.clone(),
            reply_input.borrow().lock().unwrap().clone(),
            {
                let input = reply_input.borrow().clone();
                move |s: String| *input.lock().unwrap() = s
            },
            {
                let set_target = reply_target.1.clone();
                let input = reply_input.borrow().clone();
                move |(root, parent, name): (i64, i64, String)| {
                    *input.lock().unwrap() = String::new();
                    set_target.call(Some((root, parent, name)));
                }
            },
            {
                let input = reply_input.borrow().clone();
                let pending = pending_comment.borrow().clone();
                let set_req = comment_send_req.1.clone();
                let req = comment_send_req.0;
                let set_target = reply_target.1.clone();
                let target = reply_target.0.clone();
                move || {
                    let msg = input.lock().unwrap().clone();
                    if msg.trim().is_empty() {
                        return;
                    }
                    let Some((root, parent, name)) = target.clone() else {
                        return;
                    };
                    *pending.lock().unwrap() = Some((msg, root, parent, name));
                    set_req.call(req + 1);
                    set_target.call(None);
                }
            },
            {
                let set_target = reply_target.1.clone();
                move || set_target.call(None)
            },
        )
        .grid_row(1)
        .grid_column(1),
    ))
    .columns([GridLength::STAR, GridLength::Pixel(320.0)])
    .column_spacing(16.0)
    .rows([GridLength::Auto, GridLength::STAR])
    .row_spacing(12.0)
    .padding(16.0);

    // FPS 面板（右上角叠加，与诊断小浮窗一起挂在窗口右上角）
    let body_element: Element = body.into();
    let fps_overlay: Element = border(
        text_block(&fps_text.0)
            .font_size(11.0)
            .foreground(Color {
                a: 230,
                r: 0xFF,
                g: 0xFF,
                b: 0xFF,
            }),
    )
    .background(Color {
        a: 140,
        r: 0x10,
        g: 0x10,
        b: 0x14,
    })
    .corner_radius(4.0)
    .padding(6.0)
    .horizontal_alignment(HorizontalAlignment::Right)
    .vertical_alignment(VerticalAlignment::Top)
    .into();

    // FPS 面板（右上角叠加；诊断小浮窗已移入视频区左上角）
    let corner: Element = fps_overlay
        .horizontal_alignment(HorizontalAlignment::Right)
        .vertical_alignment(VerticalAlignment::Top)
        .margin(8.0);

    // 流诊断大浮窗（点击小浮窗展开）：覆盖播放区中央，显示完整流状态。
    // 外层固定 border（内容 Empty ↔ 面板），避免 overlay 结构切换触发 mirror bug。
    let diag_overlay: Element = border(if diag_open.0 {
        let close = diag_open.1.clone();
        diagnostic_panel(
            &play_state.0,
            &detail_data,
            net,
            diag_stats.0,
            move || close.call(false),
        )
    } else {
        Element::Empty
    })
    .background(Color {
        a: 0,
        r: 0x10,
        g: 0x12,
        b: 0x16,
    })
    .horizontal_alignment(HorizontalAlignment::Center)
    .vertical_alignment(VerticalAlignment::Center)
    .into();
    grid((body_element, corner, diag_overlay))
        // ===== 键盘快捷键（挂播放窗口根元素，窗口聚焦即全局生效）=====
        // 状态经 500ms 播放轮询自动同步到 UI，回调只操作 Player。
        // 空格：播放/暂停（未 open 过则走 open 流程）
        .keyboard_accelerator(KeyboardAccelerator::new(
            VirtualKey::Space,
            VirtualKeyModifiers::None,
            {
                let player = player.clone();
                let opened_ref = opened_once.clone();
                let set_req = play_requested.1.clone();
                let req_val = play_requested.0;
                move || {
                    let mut guard = player.borrow_mut();
                    if let Some(p) = guard.as_mut() {
                        if p.is_playing() {
                            p.pause();
                        } else if *opened_ref.borrow() {
                            p.play();
                        } else {
                            set_req.call(req_val + 1);
                        }
                    }
                }
            },
        ))
        // ← / →：±5s
        .keyboard_accelerator(KeyboardAccelerator::new(
            VirtualKey::Left,
            VirtualKeyModifiers::None,
            {
                let player = player.clone();
                move || {
                    let mut guard = player.borrow_mut();
                    if let Some(p) = guard.as_mut() {
                        p.seek((p.position() - 5.0).max(0.0));
                    }
                }
            },
        ))
        .keyboard_accelerator(KeyboardAccelerator::new(
            VirtualKey::Right,
            VirtualKeyModifiers::None,
            {
                let player = player.clone();
                move || {
                    let mut guard = player.borrow_mut();
                    if let Some(p) = guard.as_mut() {
                        p.seek(p.position() + 5.0);
                    }
                }
            },
        ))
        // ↑ / ↓：音量
        .keyboard_accelerator(KeyboardAccelerator::new(
            VirtualKey::Up,
            VirtualKeyModifiers::None,
            {
                let player = player.clone();
                move || {
                    let mut guard = player.borrow_mut();
                    if let Some(p) = guard.as_mut() {
                        p.set_volume((p.volume() + 0.1).min(1.0));
                    }
                }
            },
        ))
        .keyboard_accelerator(KeyboardAccelerator::new(
            VirtualKey::Down,
            VirtualKeyModifiers::None,
            {
                let player = player.clone();
                move || {
                    let mut guard = player.borrow_mut();
                    if let Some(p) = guard.as_mut() {
                        p.set_volume((p.volume() - 0.1).max(0.0));
                    }
                }
            },
        ))
        // M：静音（再按恢复）
        .keyboard_accelerator(KeyboardAccelerator::new(
            VirtualKey::M,
            VirtualKeyModifiers::None,
            {
                let player = player.clone();
                move || {
                    let mut guard = player.borrow_mut();
                    if let Some(p) = guard.as_mut() {
                        p.set_volume(if p.volume() > 0.01 { 0.0 } else { 1.0 });
                    }
                }
            },
        ))
        // F：全屏切换（FULLSCREEN_ON 镜像与按钮同步）
        .keyboard_accelerator(KeyboardAccelerator::new(
            VirtualKey::F,
            VirtualKeyModifiers::None,
            {
                let set_fs = fullscreen.1.clone();
                move || {
                    let next = !FULLSCREEN_ON.swap(true, Ordering::Relaxed);
                    set_presenter(if next {
                        PresenterKind::FullScreen
                    } else {
                        PresenterKind::Default
                    });
                    set_fs.call(next);
                }
            },
        ))
        .into()
}

/// 流诊断面板行：左标签 + 右值
fn diag_row(label: &str, value: String) -> Element {
    hstack((
        text_block(label)
            .font_size(12.0)
            .foreground(TEXT_SECONDARY)
            .width(96.0),
        text_block(value)
            .font_size(12.0)
            .foreground(Color {
                a: 255,
                r: 0xE6,
                g: 0xE8,
                b: 0xED,
            })
            .wrap(),
    ))
    .spacing(8.0)
    .into()
}

/// 流诊断大浮窗面板：实时显示播放/网络/解码状态（网页播放器调试面板的本地版）。
/// 数据来自 500ms play_state 轮询 + 1s 网络/解码快照（`diag_net`/`diag_stats`）。
#[allow(clippy::too_many_arguments)]
fn diagnostic_panel(
    play: &PlayState,
    detail: &VideoDetailModel,
    net: NetworkDiag,
    stats: erika::presenter::PresenterStats,
    on_close: impl Fn() + 'static,
) -> Element {
    let pos = play.position;
    let dur = play.duration;
    let pos_pct = if dur > 0.0 {
        (pos / dur * 100.0).min(100.0)
    } else {
        0.0
    };
    let total_bytes = net.content_length.unwrap_or(0);
    let total_mb = total_bytes as f64 / 1_048_576.0;
    let cache_mb = (net.cache_end.saturating_sub(net.cache_start)) as f64 / 1_048_576.0;
    let cache_pct = if total_bytes > 0 {
        (net.cache_end as f64 / total_bytes as f64 * 100.0).min(100.0)
    } else {
        0.0
    };
    let speed_mb = net.download_speed_bps / 1_048_576.0;
    let downloaded_mb = net.downloaded_bytes as f64 / 1_048_576.0;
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
    // 流类型：DASH 双流（video+audio m4s）优先，MP4 单文件兜底
    let stream_type = if detail.dash_video_url.is_some() && detail.dash_audio_url.is_some() {
        "DASH 双流"
    } else if detail.play_url.is_some() {
        "MP4 单流"
    } else {
        "无播放地址"
    };
    let video_host = detail
        .dash_video_url
        .as_deref()
        .or(detail.play_url.as_deref())
        .and_then(|u| url::Url::parse(u).ok())
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_else(|| "-".to_string());
    let audio_host = detail
        .dash_audio_url
        .as_deref()
        .and_then(|u| url::Url::parse(u).ok())
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_else(|| "-".to_string());
    let white = Color {
        a: 255,
        r: 0xFF,
        g: 0xFF,
        b: 0xFF,
    };

    let body: Element = vstack(vec![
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
        diag_row("流类型", stream_type.to_string()),
        diag_row("视频源", video_host),
        diag_row("音频源", audio_host),
        diag_row("倍速", format!("×{:.2}", play.rate)),
        diag_row("文件大小", format!("{total_mb:.1} MB")),
        diag_row(
            "已缓冲",
            format!("{cache_mb:.1} MB（缓存到 {cache_pct:.0}%）"),
        ),
        ProgressBar::new(cache_pct).height(4.0).into(),
        diag_row("下载速度", format!("{speed_mb:.2} MB/s")),
        diag_row("预取 in-flight", format!("{} 段", net.prefetch_in_flight)),
        diag_row("累计下载", format!("{downloaded_mb:.1} MB")),
        diag_row("解码帧", stats.decoded_video_frames.to_string()),
        diag_row("渲染帧", stats.rendered_video_frames.to_string()),
        diag_row("背压丢弃", stats.video_frame_backpressure_drops.to_string()),
        diag_row("渲染失败", stats.render_failures.to_string()),
        diag_row("音频欠载", stats.audio_failures.to_string()),
    ])
    .spacing(8.0)
    .into();

    let header = grid((
        text_block("流诊断")
            .font_size(15.0)
            .bold()
            .foreground(white)
            .grid_column(0)
            .horizontal_alignment(HorizontalAlignment::Left),
        button("✕ 关闭")
            .subtle()
            .on_click(on_close)
            .grid_column(1)
            .horizontal_alignment(HorizontalAlignment::Right),
    ))
    .columns([GridLength::Star(1.0), GridLength::Auto]);

    border(vstack((header, body)).spacing(10.0))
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
        .padding(16.0)
        .width(400.0)
        .into()
}

/// 播放器区：SwapChainPanel + 控制栏 + 分P 选集 + 结束横幅
#[allow(clippy::too_many_arguments)]
fn player_area(
    cx: &mut RenderCx,
    player: HookRef<Option<Player>>,
    play: (PlayState, SetState<PlayState>),
    detail: &VideoDetailModel,
    danmaku: HookRef<Arc<Mutex<Option<erika::danmaku::DanmakuTimeline>>>>,
    on_play_requested: impl Fn() + Clone + 'static,
    on_qn_change: impl Fn(u64) + Clone + 'static,
    on_page_change: impl Fn(u64) + Clone + 'static,
    fullscreen: (bool, SetState<bool>),
    ended: (bool, SetState<bool>),
    on_switch_video: impl Fn(String) + Clone + 'static,
    controls: (bool, SetState<bool>, HookRef<Option<DispatcherTimer>>),
    diag_float: Element,
    // 弹幕发送（控制栏输入条）：状态 / 发送回调 / 输入回调
    danmaku_send_state: &MutationState<()>,
    on_send_danmaku: impl Fn() + Clone + 'static,
    on_danmaku_typed: impl Fn(String) + Clone + 'static,
) -> Element {
    let _ = cx;
    let (play_state, set_play) = play;
    let (is_fullscreen, set_fullscreen) = fullscreen;
    let (is_ended, set_ended) = ended;
    let (controls_visible, set_controls_visible, controls_hide_timer) = controls;
    let is_playing = play_state.is_playing;

    let surface = swap_chain_panel()
        .on_mounted({
            let player = player.clone();
            let danmaku = danmaku.clone();
            move |panel| {
                let mut guard = player.borrow_mut();
                if guard.is_some() {
                    return; // 幂等
                }
                let raw = match panel.panel_native_raw() {
                    Ok(p) => p,
                    Err(e) => {
                        eprintln!("panel_native_raw failed: {e}");
                        return;
                    }
                };
                let mut p = match Player::new() {
                    Ok(p) => p,
                    Err(e) => {
                        eprintln!("Player::new failed: {e}");
                        return;
                    }
                };
                if let Err(e) = p.attach_panel(raw, 960, 540) {
                    eprintln!("attach_panel failed: {e}");
                    return;
                }
                // 补喂弹幕：弹幕可能在 Player 创建前就已加载完成，喂入 effect
                // 那时因 player 尚未就绪而跳过——这里补上，避免播放中 danmaku_items=0
                if let Some(timeline) = danmaku.borrow().lock().unwrap().as_ref().cloned() {
                    p.set_danmaku_timeline(timeline);
                }
                *guard = Some(p);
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
        // 鼠标在画面上移动 → 显示控制栏 + 重置 2.5s 隐藏计时
        .on_pointer_moved({
            let set_visible = set_controls_visible.clone();
            let timer_ref = controls_hide_timer.clone();
            move |_info| {
                set_visible.call(true);
                if let Ok(t) = DispatcherTimer::new_one_shot(Duration::from_millis(2500), {
                    let set_visible = set_visible.clone();
                    move || set_visible.call(false)
                }) {
                    *timer_ref.borrow_mut() = Some(t);
                }
            }
        })
        // 不固定 960x540：播放器区是 Star 列自适应，固定尺寸在窗口缩放/
        // 最大化时会被窗口切割（部分画面溢出不可见）。改为填充播放器区域，
        // on_resize 收到实际尺寸 → Player::resize 同步缩放画面。
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch);
    // swap_chain_panel 位置恒定（grid 结构不变）；封面/横幅/缓冲提示作为叠加层。
    // 注意：overlay 必须是**固定结构**（外层 border 始终存在，内容动态）——
    // overlay 元素类型在 Empty/Image/border 间切换会触发 reactor 的
    // mirror 跟踪 bug（render fault：positional reconcile out of mirror bounds，
    // 破坏组件树 → cleanup 失效 → 关闭窗口仍在播）。
    let overlay_content: Element = if is_ended {
        ended_overlay(detail, set_ended.clone(), {
            let set_ended = set_ended.clone();
            let on_switch = on_switch_video.clone();
            move |bvid: String| {
                // 点击推荐卡片 → 复位结束态 + 切换视频
                set_ended.call(false);
                on_switch(bvid);
            }
        })
    } else if play_state.buffering {
        // 缓冲中提示（open/拉流未就绪）
        vstack((
            ProgressRing::indeterminate().width(28.0).height(28.0),
            text_block("缓冲中…").font_size(13.0).foreground(Color {
                a: 255,
                r: 0xFF,
                g: 0xFF,
                b: 0xFF,
            }),
        ))
        .spacing(8.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center)
        .into()
    } else if !is_playing {
        Image::new_with_uri(&detail.cover)
            .stretch(Stretch::UniformToFill)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Stretch)
            .into()
    } else {
        Element::Empty
    };
    let overlay: Element = border(overlay_content)
        .background(Color {
            a: if is_ended || play_state.buffering { 160 } else { 0 },
            r: 0x10,
            g: 0x10,
            b: 0x14,
        })
        .corner_radius(8.0)
        .padding(if is_ended || play_state.buffering { 20.0 } else { 0.0 })
        // 不固定 960x540：播放器区是 Star 列自适应，固定尺寸会溢出被裁。
        // 改为填充播放器区，内容（结束横幅/缓冲提示/封面）在区内居中。
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .into();
    // 视频区左上角叠加诊断小浮窗（用户要求：统计浮窗放视频区左上角）。
    // 固定结构（surface/overlay/diag_float 三层始终存在），不触发 mirror bug。
    let surface_element: Element = grid((
        surface,
        overlay,
        diag_float
            .horizontal_alignment(HorizontalAlignment::Left)
            .vertical_alignment(VerticalAlignment::Top)
            .margin(8.0),
    ))
    .into();

    let page_select = page_selector(cx, detail, on_page_change);
    // 控制栏 + 弹幕输入条（自动隐藏：鼠标静止 2.5s 渐隐，进入控制栏/移动恢复）
    let control_bar_element: Element = border(
        vstack((
            control_bar(
                &play_state,
                set_play.clone(),
                player.clone(),
                detail,
                on_play_requested,
                on_qn_change,
                is_fullscreen,
                set_fullscreen,
            ),
            danmaku_input_bar(
                danmaku_send_state,
                on_send_danmaku,
                on_danmaku_typed,
            ),
        ))
        .spacing(8.0),
    )
    .opacity(if controls_visible || is_ended { 1.0 } else { 0.0 })
    .with_opacity_transition(Duration::from_millis(200))
    .on_pointer_moved({
        let set_visible = set_controls_visible.clone();
        let timer_ref = controls_hide_timer.clone();
        move |_info| {
            set_visible.call(true);
            if let Ok(t) = DispatcherTimer::new_one_shot(Duration::from_millis(2500), {
                let set_visible = set_visible.clone();
                move || set_visible.call(false)
            }) {
                *timer_ref.borrow_mut() = Some(t);
            }
        }
    })
    .into();

    // grid rows [Star, Auto, Auto]：视频区 Star 行填满剩余高度。
    // 不能用 vstack（StackPanel 主轴不拉伸子元素）——surface 的 desired
    // 高度为 0（SwapChainPanel 无内容），播放后 overlay 变 Empty 时视频区
    // 会塌缩到 0（控制栏上移、画面消失）。
    grid((
        surface_element.grid_row(0),
        page_select.grid_row(1),
        control_bar_element.grid_row(2),
    ))
    .rows([GridLength::STAR, GridLength::Auto, GridLength::Auto])
    .row_spacing(8.0)
    .into()
}

/// 播放结束推荐横幅（叠加在播放器区）
fn ended_overlay(
    detail: &VideoDetailModel,
    _set_ended: SetState<bool>,
    on_switch: impl Fn(String) + Clone + 'static,
) -> Element {
    let cards: Vec<Element> = detail
        .related
        .iter()
        .take(5)
        .map({
            let on_switch = on_switch.clone();
            move |item: &RelatedItem| {
                let bvid = item.bvid.clone();
                let on_switch = on_switch.clone();
                border(
                    hstack((
                        Image::new_with_uri(&item.cover)
                            .stretch(Stretch::UniformToFill)
                            .width(120.0)
                            .height(67.0),
                        vstack((
                            text_block(&item.title).font_size(12.0).wrap().width(180.0),
                            caption(format!(
                                "{} · {}播放",
                                fmt_duration(item.duration_secs),
                                fmt_count(item.view)
                            ))
                            .foreground(TEXT_SECONDARY)
                            .font_size(10.0),
                        ))
                        .spacing(2.0),
                    ))
                    .spacing(6.0),
                )
                .corner_radius(6.0)
                .padding(6.0)
                .background(Color {
                    a: 230,
                    r: 0x14,
                    g: 0x14,
                    b: 0x18,
                })
                .on_tapped(move || on_switch(bvid.clone()))
                .into()
            }
        })
        .collect();

    border(
        vstack((
            text_block("播放结束，看看这些").font_size(14.0).bold().foreground(Color {
                a: 255,
                r: 0xFF,
                g: 0xFF,
                b: 0xFF,
            }),
            scroll_viewer(hstack(cards).spacing(8.0)).height(90.0),
        ))
        .spacing(8.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center),
    )
    .corner_radius(8.0)
    .padding(12.0)
    .background(Color {
        a: 200,
        r: 0x10,
        g: 0x10,
        b: 0x14,
    })
    // 不固定 960x540：播放器区是 Star 列自适应宽度，固定尺寸会溢出
    // 到区域外（横幅偏左上 + 文字被裁剪）。改为填充播放器区 + 内容居中。
    .horizontal_alignment(HorizontalAlignment::Stretch)
    .vertical_alignment(VerticalAlignment::Stretch)
    .into()
}

/// 分P 选集（横向按钮列表；单 P 时显示空条——结构恒定）
fn page_selector(
    _cx: &mut RenderCx,
    detail: &VideoDetailModel,
    on_page_change: impl Fn(u64) + Clone + 'static,
) -> Element {
    if detail.pages.len() <= 1 {
        return scroll_viewer(hstack(Vec::<Element>::new())).height(36.0).into();
    }
    let buttons: Vec<Element> = detail
        .pages
        .iter()
        .map(|p| {
            let cid = p.cid;
            let label = if p.title.is_empty() {
                format!("P{}", p.index)
            } else {
                format!("P{} {}", p.index, p.title)
            };
            let selected = detail.current_cid == cid;
            let mut b = button(label);
            if selected {
                b = b.background(BILI_PINK).foreground(Color {
                    a: 255,
                    r: 0xFF,
                    g: 0xFF,
                    b: 0xFF,
                });
            }
            b.on_click({
                let on_page_change = on_page_change.clone();
                move || on_page_change(cid)
            })
            .into()
        })
        .collect();
    scroll_viewer(hstack(buttons).spacing(6.0)).height(36.0).into()
}

/// 控制栏：播放/暂停、进度、音量、倍速、弹幕开关、画质、全屏
#[allow(clippy::too_many_arguments)]
fn control_bar(
    play: &PlayState,
    set_play: SetState<PlayState>,
    player: HookRef<Option<Player>>,
    detail: &VideoDetailModel,
    on_play_requested: impl Fn() + Clone + 'static,
    on_qn_change: impl Fn(u64) + Clone + 'static,
    is_fullscreen: bool,
    set_fullscreen: SetState<bool>,
) -> Element {
    let is_playing = play.is_playing;
    let rate = play.rate;
    let volume = play.volume;
    let danmaku_on = play.danmaku_on;
    let position = play.position;
    let duration = play.duration;
    // 按钮 set_play 基于此快照改字段，保留 position/duration——
    // 否则用 PlayState::default() 重建会把进度条/时间归零（整页刷新观感）。
    let play_snapshot = play.clone();

    let pos_text = format!(
        "{} / {}",
        fmt_duration(position as u64),
        fmt_duration(duration as u64)
    );

    hstack((
        // 播放/暂停
        button(if is_playing { "⏸ 暂停" } else { "▶ 播放" })
            .background(BILI_PINK)
            .foreground(Color {
                a: 255,
                r: 0xFF,
                g: 0xFF,
                b: 0xFF,
            })
            .on_click({
                let player = player.clone();
                let set = set_play.clone();
                let on_play_requested = on_play_requested.clone();
                let base = play_snapshot.clone();
                move || {
                    if is_playing {
                        let mut guard = player.borrow_mut();
                        if let Some(p) = guard.as_mut() {
                            p.pause();
                        }
                    } else {
                        on_play_requested();
                    }
                    let mut cur = base.clone();
                    cur.is_playing = !is_playing;
                    set.call(cur);
                }
            }),
        // 进度条（拖拽 seek）：
        // - 值变化（on_value_changed）→ 只记录显示位置与变化时间戳，**不在此 seek**。
        //   注意 WinUI 程序设置 Slider.Value 也触发 ValueChanged（轮询 set position
        //   会走到这里）。on_value_changed 按"距最近程序更新时间 <250ms"识别程序刷新
        //   并忽略（用户拖拽才记录）——否则程序刷新持续刷新 LAST_VALUE_AT，拖拽判定
        //   恒为真，松手后自动 seek 回卡住的显示值 → 画面反复拉回同一位置（"循环播放"）。
        // - 松手检测在播放轮询里：值变化停顿 600ms 且目标偏离播放位置 > 0.8s → seek。
        //   （on_pointer_released 会被 WinUI Slider 内部标记为已处理而不触发，不可依赖）
        Slider::new(position)
            .range(0.0, duration.max(1.0))
            .step(1.0)
            .width(360.0)
            .on_value_changed({
                move |v| {
                    let now_ms = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_millis() as u64)
                        .unwrap_or(0);
                    // 程序刷新（轮询 set position）→ reconciler 在下一 UI 帧应用属性，
                    // on_value_changed 异步触发。用时间戳判定：距最近程序更新 250ms
                    // 内的值变化视为程序刷新（忽略），之外才是用户真实拖拽。
                    if now_ms.saturating_sub(LAST_PROG_UPDATE_AT.load(Ordering::Relaxed)) < 250 {
                        return;
                    }
                    LAST_SHOWN_POS.store((v * 1000.0) as u64, Ordering::Relaxed);
                    eprintln!("[slider] 用户拖拽 v={v:.2}s");
                    LAST_VALUE_AT.store(now_ms, Ordering::Relaxed);
                    DRAG_ACTIVE.store(true, Ordering::Relaxed);
                }
            }),
        text_block(pos_text).font_size(12.0).foreground(TEXT_SECONDARY),
        // 倍速（B站风格：下拉选档位，显示当前倍速）
        {
            const RATES: [f64; 6] = [0.5, 0.75, 1.0, 1.25, 1.5, 2.0];
            let current_idx = RATES
                .iter()
                .position(|r| (*r - rate).abs() < 0.01)
                .unwrap_or(2) as i32;
            let items: Vec<String> =
                RATES.iter().map(|r| format!("{r:.2}x")).collect();
            ComboBox::new(items)
                .header("倍速")
                .selected_index(current_idx)
                .on_selection_changed({
                    let player = player.clone();
                    let set = set_play.clone();
                    let base = play_snapshot.clone();
                    move |idx: i32| {
                        if idx >= 0 && let Some(r) = RATES.get(idx as usize) {
                            let mut guard = player.borrow_mut();
                            if let Some(p) = guard.as_mut() {
                                p.set_rate(*r);
                            }
                            let mut cur = base.clone();
                            cur.rate = *r;
                            set.call(cur);
                        }
                    }
                })
        },
        // 弹幕开关（接 Erika set_danmaku_enabled）
        toggle_button("弹幕", danmaku_on).on_checked({
            let player = player.clone();
            let set = set_play.clone();
            let base = play_snapshot.clone();
            move |on| {
                let mut guard = player.borrow_mut();
                if let Some(p) = guard.as_mut() {
                    p.set_danmaku_enabled(on);
                }
                let mut cur = base.clone();
                cur.danmaku_on = on;
                set.call(cur);
            }
        }),
        // 音量
        Slider::new(volume)
            .range(0.0, 1.0)
            .step(0.05)
            .width(100.0)
            .on_value_changed({
                let player = player.clone();
                let set = set_play.clone();
                let base = play_snapshot.clone();
                move |v| {
                    let mut guard = player.borrow_mut();
                    if let Some(p) = guard.as_mut() {
                        p.set_volume(v);
                    }
                    let mut cur = base.clone();
                    cur.volume = v;
                    set.call(cur);
                }
            }),
        // 画质
        quality_combo(detail, on_qn_change),
        // 全屏
        button(if is_fullscreen { "⤢ 退出全屏" } else { "⛶ 全屏" }).on_click({
            let set_fs = set_fullscreen.clone();
            move || {
                let next = !is_fullscreen;
                FULLSCREEN_ON.store(next, Ordering::Relaxed);
                set_presenter(if next {
                    PresenterKind::FullScreen
                } else {
                    PresenterKind::Default
                });
                set_fs.call(next);
            }
        }),
    ))
    .spacing(10.0)
    .into()
}

/// 画质下拉
fn quality_combo(
    detail: &VideoDetailModel,
    on_qn_change: impl Fn(u64) + Clone + 'static,
) -> Element {
    if detail.qualities.is_empty() {
        return button("画质 自动").enabled(false).into();
    }
    let items: Vec<String> = detail
        .qualities
        .iter()
        .map(|(_, desc)| desc.clone())
        .collect();
    let snapshot: Vec<(u64, String)> = detail.qualities.clone();
    let current_idx = detail
        .qualities
        .iter()
        .position(|(qn, _)| *qn == detail.current_qn)
        .unwrap_or(0) as i32;

    ComboBox::new(items)
        .header("画质")
        .selected_index(current_idx)
        .on_selection_changed({
            let snapshot = snapshot.clone();
            let on_qn_change = on_qn_change.clone();
            move |idx: i32| {
                if idx >= 0 && let Some((qn, _)) = snapshot.get(idx as usize) {
                    on_qn_change(*qn);
                }
            }
        })
        .into()
}

/// 相关视频列表（右侧 tab 内容；点击切换当前播放）。无标题——tab 头已标明。
fn related_list(items: &[RelatedItem], on_switch: impl Fn(String) + Clone + 'static) -> Element {
    let cards: Vec<Element> = items
        .iter()
        .map(|item| {
            let bvid = item.bvid.clone();
            let on_switch = on_switch.clone();
            border(
                hstack((
                    Image::new_with_uri(&item.cover)
                        .stretch(Stretch::UniformToFill)
                        .width(130.0)
                        .height(73.0),
                    vstack((
                        text_block(&item.title).font_size(13.0).bold().wrap().width(130.0),
                        caption(format!(
                            "{} · {}播放",
                            fmt_duration(item.duration_secs),
                            fmt_count(item.view)
                        ))
                        .foreground(TEXT_SECONDARY)
                        .font_size(11.0),
                    ))
                    .spacing(4.0),
                ))
                .spacing(8.0),
            )
            .corner_radius(8.0)
            .padding(8.0)
            .on_tapped(move || on_switch(bvid.clone()))
            .into()
        })
        .collect();

    border(
        // 卡片多时内部滚动；Stretch 填满右列剩余高度。
        scroll_viewer(vstack(cards).spacing(8.0))
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Stretch),
    )
    .corner_radius(8.0)
    .background(CARD_BG)
    .padding(12.0)
    .horizontal_alignment(HorizontalAlignment::Stretch)
    .vertical_alignment(VerticalAlignment::Stretch)
    .into()
}

/// 信息区：UP主（真实头像 + 关注按钮）、操作栏、简介
#[allow(clippy::too_many_arguments)]
fn info_section(
    _cx: &mut RenderCx,
    detail: &VideoDetailModel,
    toview_state: &MutationState<()>,
    on_add_toview: impl Fn() + Clone + 'static,
    action_req: &Option<(PlayAction, u32)>,
    action_state: &MutationState<PlayAction>,
    on_action: impl Fn(PlayAction) + Clone + 'static,
    // 收藏到收藏夹（账号联动）：面板开关 + 收藏夹列表 + 状态
    fav_open: bool,
    fav_folders: &[crate::model::FavFolderModel],
    fav_load_state: &MutationState<()>,
    fav_add_state: &MutationState<()>,
    on_toggle_fav: impl Fn() + Clone + 'static,
    on_add_fav: impl Fn(u64) + Clone + 'static,
    on_refresh_fav: impl Fn() + Clone + 'static,
    // 关注 UP 主（账号联动）
    followed: bool,
    follow_state: &MutationState<()>,
    on_toggle_follow: impl Fn() + Clone + 'static,
) -> Element {
    // UP主头像：真实 up_face 圆形。Border 圆角会裁剪 Image 子内容（首页封面
    // 圆角已验证），radius=18 即完整圆形。face 缺失时回退灰色占位圆。
    let face: Element = if detail.up_face.is_empty() {
        border(Element::Empty)
            .width(36.0)
            .height(36.0)
            .background(TEXT_SECONDARY)
            .corner_radius(18.0)
            .into()
    } else {
        border(Image::new_with_uri(&detail.up_face).stretch(Stretch::UniformToFill))
            .width(36.0)
            .height(36.0)
            .corner_radius(18.0)
            .into()
    };
    // UP主行：头像 + 名字/统计 靠左，关注按钮靠右（grid 两列，中间 Star 弹性）。
    // 参考 B 站播放页：名字下是简介/统计，右侧是关注。
    let up_row = grid((
        hstack((
            face,
            vstack((
                text_block(&detail.up_name)
                    .font_size(14.0)
                    .bold()
                    .foreground(TEXT_PRIMARY),
                caption(format!(
                    "{}播放 · {}弹幕",
                    fmt_count(detail.view),
                    fmt_count(detail.danmaku)
                ))
                .foreground(TEXT_SECONDARY),
            ))
            .spacing(2.0)
            .horizontal_alignment(HorizontalAlignment::Left),
        ))
        .spacing(8.0)
        .grid_column(0)
        .horizontal_alignment(HorizontalAlignment::Left),
        // 关注/已关注（真实账号接口；操作中/失败反馈到文字）
        {
            let mut btn_el = button(match follow_state {
                MutationState::Loading => "操作中…",
                MutationState::Error(_) => "失败（未登录）",
                _ => {
                    if followed {
                        "已关注"
                    } else {
                        "＋ 关注"
                    }
                }
            });
            if !followed {
                btn_el = btn_el.accent();
            }
            btn_el
                .grid_column(1)
                .horizontal_alignment(HorizontalAlignment::Right)
                .vertical_alignment(VerticalAlignment::Center)
                .on_click({
                    let on = on_toggle_follow.clone();
                    move || on()
                })
        },
    ))
    .columns([GridLength::Auto, GridLength::STAR])
    .horizontal_alignment(HorizontalAlignment::Stretch);

    // 收藏到收藏夹面板（fav_open 时展开在操作栏下方）
    let fav_btn_label = match fav_add_state {
        MutationState::Loading => "收藏中…".to_string(),
        MutationState::Success(_) => "✓ 已收藏".to_string(),
        MutationState::Error(_) => "收藏失败（未登录）".to_string(),
        _ => format!("⭐ {}", fmt_count(detail.favorite)),
    };
    let fav_panel: Element = if !fav_open {
        Element::Empty
    } else {
        let mut rows: Vec<Element> = Vec::new();
        match fav_load_state {
            MutationState::Loading => {
                rows.push(
                    text_block("加载收藏夹中…")
                        .foreground(TEXT_SECONDARY)
                        .font_size(13.0)
                        .into(),
                );
            }
            MutationState::Error(_) => {
                rows.push(
                    text_block("加载失败（未登录或接口异常）")
                        .foreground(TEXT_SECONDARY)
                        .font_size(13.0)
                        .into(),
                );
            }
            _ => {
                if fav_folders.is_empty() {
                    rows.push(
                        text_block("暂无收藏夹")
                            .foreground(TEXT_SECONDARY)
                            .font_size(13.0)
                            .into(),
                    );
                } else {
                    for f in fav_folders {
                        rows.push(
                            button(format!("📂 {}", f.title))
                                .on_click({
                                    let on = on_add_fav.clone();
                                    let mid = f.id;
                                    move || on(mid)
                                })
                                .horizontal_alignment(HorizontalAlignment::Stretch)
                                .into(),
                        );
                    }
                }
            }
        }
        rows.push(
            button("↻ 刷新收藏夹")
                .font_size(12.0)
                .on_click({
                    let on = on_refresh_fav.clone();
                    move || on()
                })
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .into(),
        );
        border(
            vstack(rows)
                .spacing(8.0)
                .padding(12.0)
                .horizontal_alignment(HorizontalAlignment::Stretch),
        )
        .corner_radius(8.0)
        .background(CARD_BG)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .into()
    };

    vstack((
        up_row,
        hstack((
            // 点赞/投币/分享：真实账号接口（未登录时报错提示到按钮文字）
            button(action_btn_label(
                PlayAction::Like,
                action_req,
                action_state,
                format!("👍 {}", fmt_count(detail.like)),
            ))
            .on_click({
                let on = on_action.clone();
                move || on(PlayAction::Like)
            }),
            button(action_btn_label(
                PlayAction::Coin,
                action_req,
                action_state,
                format!("投币 {}", fmt_count(detail.coin)),
            ))
            .on_click({
                let on = on_action.clone();
                move || on(PlayAction::Coin)
            }),
            // 收藏到收藏夹：点击展开面板选收藏夹（真实接口 VideoFavoriteParams）
            button(fav_btn_label).on_click({
                let on = on_toggle_fav.clone();
                move || on()
            }),
            button(action_btn_label(
                PlayAction::Share,
                action_req,
                action_state,
                format!("分享 {}", fmt_count(detail.share)),
            ))
            .on_click({
                let on = on_action.clone();
                move || on(PlayAction::Share)
            }),
            // 稍后再看：真实接口（historytoview add_toview）；mutation 状态反馈
            button(match toview_state {
                MutationState::Loading => "稍后再看…",
                MutationState::Success(_) => "✓ 已加入",
                MutationState::Error(_) => "稍后再看（未登录）",
                _ => "📌 稍后再看",
            })
            .on_click(move || on_add_toview()),
        ))
        .spacing(8.0),
        fav_panel,
        border(
            text_block(if detail.desc.is_empty() {
                "该视频暂无简介"
            } else {
                &detail.desc
            })
            .wrap()
            .foreground(TEXT_PRIMARY)
            .font_size(13.0)
            .horizontal_alignment(HorizontalAlignment::Stretch),
        )
        .corner_radius(8.0)
        .background(CARD_BG)
        .padding(12.0)
        .horizontal_alignment(HorizontalAlignment::Stretch),
    ))
    .spacing(12.0)
    .horizontal_alignment(HorizontalAlignment::Stretch)
    .into()
}

/// 账号操作按钮文字：按 mutation 状态 + 当前请求动作给出反馈。
/// 三个操作共享一个 mutation，用 req 里的动作类型区分当前在操作哪个。
fn action_btn_label(
    action: PlayAction,
    req: &Option<(PlayAction, u32)>,
    state: &MutationState<PlayAction>,
    idle: String,
) -> String {
    let current = req.as_ref().map(|(a, _)| *a) == Some(action);
    match state {
        MutationState::Loading if current => "操作中…".to_string(),
        MutationState::Success(a) if *a == action => "✓ 完成".to_string(),
        MutationState::Error(_) if current => "失败（未登录）".to_string(),
        _ => idle,
    }
}

/// 右侧 tab 面板：相关视频 / 评论 左右切换。tab 头 + 内容容器填满右列高度。
fn side_panel(
    active: u32,
    on_select: impl Fn(u32) + Clone + 'static,
    related: &[RelatedItem],
    on_switch: impl Fn(String) + Clone + 'static,
    comments: &[CommentItem],
    total: u64,
    error: bool,
    page: u32,
    loading: bool,
    on_page: impl Fn(u32) + Clone + 'static,
    expanded: i64,
    replies_map: &HashMap<i64, Vec<CommentItem>>,
    on_toggle: impl Fn(i64) + Clone + 'static,
    // 发表评论 / 回复（账号联动）：见 comment_section
    comment_input: String,
    send_state: &MutationState<()>,
    on_comment_typed: impl Fn(String) + Clone + 'static,
    on_send_comment: impl Fn() + Clone + 'static,
    reply_target: Option<(i64, i64, String)>,
    reply_input: String,
    on_reply_typed: impl Fn(String) + Clone + 'static,
    on_open_reply: impl Fn((i64, i64, String)) + Clone + 'static,
    on_send_reply: impl Fn() + Clone + 'static,
    on_cancel_reply: impl Fn() + Clone + 'static,
) -> Element {
    let content: Element = if active == 0 {
        related_list(related, on_switch)
    } else {
        comment_section(
            comments,
            total,
            error,
            page,
            loading,
            on_page,
            expanded,
            replies_map,
            on_toggle,
            comment_input,
            send_state,
            on_comment_typed,
            on_send_comment,
            reply_target,
            reply_input,
            on_reply_typed,
            on_open_reply,
            on_send_reply,
            on_cancel_reply,
        )
    };
    // tab 头 Auto 行 + 内容 Star 行：内容填满右列剩余高度。
    // 不能用 vstack——StackPanel 主轴不拉伸，tab 内容高度会塌缩/溢出。
    grid((
        hstack((
            tab_button("相关视频", active == 0, 0, on_select.clone()),
            tab_button("评论", active == 1, 1, on_select.clone()),
        ))
        .spacing(8.0)
        .grid_row(0),
        content.grid_row(1),
    ))
    .rows([GridLength::Auto, GridLength::STAR])
    .row_spacing(8.0)
    .into()
}

/// tab 切换按钮：当前选中项用 accent 高亮。
fn tab_button(
    label: &str,
    selected: bool,
    idx: u32,
    on_select: impl Fn(u32) + Clone + 'static,
) -> Element {
    let mut b = button(label).subtle();
    if selected {
        b = b.accent();
    }
    b.on_click(move || on_select(idx)).into()
}

/// 评论区（M4 楼中楼）：一级评论列表 + 二级回复展开 + 分页。
///
/// 纯渲染：数据与回调由播放窗口传入（hooks 固定在 player_window 顶层固定序列）。
/// 列表区固定高度内部滚动——评论多时不撑爆窗口、视频区不被无限挤压。
#[allow(clippy::too_many_arguments)]
fn comment_section(
    comments: &[CommentItem],
    total: u64,
    error: bool,
    page: u32,
    loading: bool,
    on_page: impl Fn(u32) + Clone + 'static,
    expanded: i64,
    replies_map: &HashMap<i64, Vec<CommentItem>>,
    on_toggle_replies: impl Fn(i64) + Clone + 'static,
    // 发表评论 / 回复（账号联动）
    comment_input: String,
    send_state: &MutationState<()>,
    on_comment_typed: impl Fn(String) + Clone + 'static,
    on_send_comment: impl Fn() + Clone + 'static,
    reply_target: Option<(i64, i64, String)>,
    reply_input: String,
    on_reply_typed: impl Fn(String) + Clone + 'static,
    on_open_reply: impl Fn((i64, i64, String)) + Clone + 'static,
    on_send_reply: impl Fn() + Clone + 'static,
    on_cancel_reply: impl Fn() + Clone + 'static,
) -> Element {
    let pages = ((total + 19) / 20).max(1) as u32;
    let title_row = hstack((
        text_block(format!("评论 · {}", fmt_count(total)))
            .font_size(14.0)
            .bold()
            .foreground(TEXT_PRIMARY),
        if loading {
            ProgressRing::indeterminate()
                .width(14.0)
                .height(14.0)
                .into()
        } else {
            Element::Empty
        },
    ))
    .spacing(6.0);

    // 顶部"发表评论"输入条（账号联动；发送中禁点，成功短暂显示 ✓）
    let send_btn_text = match send_state {
        MutationState::Loading => "发送中…".to_string(),
        MutationState::Success(_) => "✓ 已发送".to_string(),
        _ => "发送".to_string(),
    };
    let top_input = hstack((
        text_box(comment_input)
            .placeholder_text("发一条友善的评论…")
            .on_text_changed({
                let on_typed = on_comment_typed.clone();
                move |s: String| on_typed(s)
            })
            .horizontal_alignment(HorizontalAlignment::Stretch),
        button(send_btn_text)
            .on_click({
                let on_send = on_send_comment.clone();
                move || on_send()
            })
            .enabled(!matches!(send_state, MutationState::Loading)),
    ))
    .spacing(8.0)
    .horizontal_alignment(HorizontalAlignment::Stretch);

    // 列表区填满右列剩余高度（tab 内容），内部滚动；加载失败/暂无/有内容
    // 切换时容器高度不变，不挤压左列播放器区。
    let inner: Element = if comments.is_empty() {
        text_block(if error { "评论加载失败" } else { "暂无评论" })
            .font_size(13.0)
            .foreground(TEXT_SECONDARY)
            .into()
    } else {
        vstack(
            comments
                .iter()
                .map(|c| {
                    comment_item(
                        c,
                        expanded,
                        replies_map.get(&c.rpid),
                        on_toggle_replies.clone(),
                        reply_target.clone(),
                        reply_input.clone(),
                        on_reply_typed.clone(),
                        on_open_reply.clone(),
                        on_send_reply.clone(),
                        on_cancel_reply.clone(),
                    )
                })
                .collect::<Vec<Element>>(),
        )
        .spacing(10.0)
        .into()
    };
    let list = scroll_viewer(inner)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch);

    let pager: Element = if pages > 1 {
        hstack((
            button("上一页")
                .subtle()
                .on_click({
                    let on_page = on_page.clone();
                    move || on_page(page.saturating_sub(1).max(1))
                }),
            caption(format!("{page}/{pages}")).foreground(TEXT_SECONDARY),
            button("下一页").subtle().on_click({
                let on_page = on_page.clone();
                move || on_page((page + 1).min(pages))
            }),
        ))
        .spacing(8.0)
        .into()
    } else {
        Element::Empty
    };

    border(
        vstack((title_row, top_input, list, pager)).spacing(8.0),
    )
    .corner_radius(8.0)
    .background(CARD_BG)
    .padding(12.0)
    .horizontal_alignment(HorizontalAlignment::Stretch)
    .vertical_alignment(VerticalAlignment::Stretch)
    .into()
}

/// 单条一级评论（含楼中楼展开区 + "回复"输入框）。
#[allow(clippy::too_many_arguments)]
fn comment_item(
    c: &CommentItem,
    expanded: i64,
    replies: Option<&Vec<CommentItem>>,
    on_toggle: impl Fn(i64) + Clone + 'static,
    reply_target: Option<(i64, i64, String)>,
    reply_input: String,
    on_reply_typed: impl Fn(String) + Clone + 'static,
    on_open_reply: impl Fn((i64, i64, String)) + Clone + 'static,
    on_send_reply: impl Fn() + Clone + 'static,
    on_cancel_reply: impl Fn() + Clone + 'static,
) -> Element {
    let rpid = c.rpid;
    let is_expanded = expanded == rpid;
    // 楼中楼：一级展开二级回复（二级不嵌套，由独立函数渲染）
    let replies_section: Element = if is_expanded {
        match replies {
            Some(list) if !list.is_empty() => vstack(
                list.iter()
                    .map(|r| {
                        comment_reply_item(
                            r,
                            rpid,
                            reply_target.clone(),
                            reply_input.clone(),
                            on_reply_typed.clone(),
                            on_open_reply.clone(),
                            on_send_reply.clone(),
                            on_cancel_reply.clone(),
                        )
                    })
                    .collect::<Vec<Element>>(),
            )
            .spacing(4.0)
            .into(),
            _ => text_block("暂无更多回复")
                .font_size(12.0)
                .foreground(TEXT_SECONDARY)
                .into(),
        }
    } else {
        Element::Empty
    };
    let btn_text = if is_expanded {
        "收起回复".to_string()
    } else if c.reply_count > 0 {
        format!("{} 条回复", fmt_count(c.reply_count.max(0) as u64))
    } else {
        "回复".to_string()
    };
    // 本条评论的回复框（root=rpid, parent=0）
    let reply_is_open = reply_target
        .as_ref()
        .map(|(r, p, _)| *r == rpid && *p == 0)
        .unwrap_or(false);
    let reply_box: Element = if reply_is_open {
        reply_input_box(
            format!("回复 @{}", c.uname),
            reply_input,
            on_reply_typed,
            on_send_reply,
            on_cancel_reply,
        )
    } else {
        Element::Empty
    };
    vstack((
        hstack((
            Image::new_with_uri(&c.avatar)
                .stretch(Stretch::UniformToFill)
                .width(28.0)
                .height(28.0),
            vstack((
                text_block(&c.uname)
                    .font_size(12.0)
                    .bold()
                    .foreground(TEXT_PRIMARY),
                text_block(&c.message)
                    .font_size(12.0)
                    .wrap()
                    .foreground(TEXT_PRIMARY),
                hstack((
                    caption(format!("👍 {}", fmt_count(c.like.max(0) as u64)))
                        .foreground(TEXT_SECONDARY),
                    caption(fmt_comment_time(c.ctime)).foreground(TEXT_SECONDARY),
                    button(btn_text)
                        .subtle()
                        .on_click({
                            let on_toggle = on_toggle.clone();
                            move || on_toggle(rpid)
                        }),
                    button("回复")
                        .subtle()
                        .on_click({
                            let on_open = on_open_reply.clone();
                            let uname = c.uname.clone();
                            // 闭包内 clone 局部副本，避免 move 走 uname 导致 FnOnce
                            move || {
                                let u = uname.clone();
                                on_open((rpid, 0, u))
                            }
                        }),
                ))
                .spacing(8.0),
                replies_section,
                reply_box,
            ))
            .spacing(2.0)
            .horizontal_alignment(HorizontalAlignment::Stretch),
        ))
        .spacing(6.0)
        .horizontal_alignment(HorizontalAlignment::Stretch),
    ))
    .into()
}

/// 单条二级回复（楼中楼缩进展示；不嵌套）。带"回复"按钮 + 回复框。
#[allow(clippy::too_many_arguments)]
fn comment_reply_item(
    r: &CommentItem,
    root: i64,
    reply_target: Option<(i64, i64, String)>,
    reply_input: String,
    on_reply_typed: impl Fn(String) + Clone + 'static,
    on_open_reply: impl Fn((i64, i64, String)) + Clone + 'static,
    on_send_reply: impl Fn() + Clone + 'static,
    on_cancel_reply: impl Fn() + Clone + 'static,
) -> Element {
    let rpid = r.rpid;
    let reply_is_open = reply_target
        .as_ref()
        .map(|(rt, p, _)| *rt == root && *p == rpid)
        .unwrap_or(false);
    let reply_box: Element = if reply_is_open {
        reply_input_box(
            format!("回复 @{}", r.uname),
            reply_input,
            on_reply_typed,
            on_send_reply,
            on_cancel_reply,
        )
    } else {
        Element::Empty
    };
    vstack((
        hstack((
            Image::new_with_uri(&r.avatar)
                .stretch(Stretch::UniformToFill)
                .width(24.0)
                .height(24.0),
            vstack((
                text_block(&r.uname)
                    .font_size(11.0)
                    .bold()
                    .foreground(TEXT_PRIMARY),
                text_block(&r.message)
                    .font_size(11.0)
                    .wrap()
                    .foreground(TEXT_PRIMARY),
                hstack((
                    caption(format!("👍 {}", fmt_count(r.like.max(0) as u64)))
                        .foreground(TEXT_SECONDARY),
                    caption(fmt_comment_time(r.ctime)).foreground(TEXT_SECONDARY),
                    button("回复")
                        .subtle()
                        .on_click({
                            let on_open = on_open_reply.clone();
                            let uname = r.uname.clone();
                            move || {
                                let u = uname.clone();
                                on_open((root, rpid, u))
                            }
                        }),
                ))
                .spacing(8.0),
            ))
            .spacing(1.0)
            .horizontal_alignment(HorizontalAlignment::Stretch),
        ))
        .spacing(6.0)
        .horizontal_alignment(HorizontalAlignment::Stretch),
        reply_box,
    ))
    .margin(Thickness {
        left: 36.0,
        top: 0.0,
        right: 0.0,
        bottom: 0.0,
    })
    .into()
}

/// 楼中楼回复输入框：受控输入 + 发送/取消。
fn reply_input_box(
    placeholder: String,
    value: String,
    on_typed: impl Fn(String) + Clone + 'static,
    on_send: impl Fn() + Clone + 'static,
    on_cancel: impl Fn() + Clone + 'static,
) -> Element {
    hstack((
        text_box(value)
            .placeholder_text(placeholder)
            .on_text_changed({
                let on_typed = on_typed.clone();
                move |s: String| on_typed(s)
            })
            .horizontal_alignment(HorizontalAlignment::Stretch),
        button("发送").on_click(move || on_send()),
        button("取消").subtle().on_click(move || on_cancel()),
    ))
    .spacing(8.0)
    .horizontal_alignment(HorizontalAlignment::Stretch)
    .into()
}

/// 控制栏下方弹幕输入条：输入框 + 发送（发送中禁点，成功显示 ✓）。
fn danmaku_input_bar(
    send_state: &MutationState<()>,
    on_send: impl Fn() + Clone + 'static,
    on_typed: impl Fn(String) + Clone + 'static,
) -> Element {
    let btn_text = match send_state {
        MutationState::Loading => "发送中…".to_string(),
        MutationState::Success(_) => "✓ 已发送".to_string(),
        _ => "发送".to_string(),
    };
    hstack((
        text_box(String::new())
            .placeholder_text("发个友善的弹幕见证当下…")
            .on_text_changed({
                let on_typed = on_typed.clone();
                move |s: String| on_typed(s)
            })
            .horizontal_alignment(HorizontalAlignment::Stretch),
        button(btn_text)
            .on_click(move || on_send())
            .enabled(!matches!(send_state, MutationState::Loading)),
    ))
    .spacing(8.0)
    .horizontal_alignment(HorizontalAlignment::Stretch)
    .into()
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

// ---- 播放进度记忆（%TEMP%\bili-rs\progress.json）----

fn progress_path() -> std::path::PathBuf {
    std::env::temp_dir().join("bili-rs").join("progress.json")
}

/// 保存播放进度（关闭播放窗口时）
fn save_progress(bvid: &str, secs: f64) {
    let path = progress_path();
    let _ = std::fs::create_dir_all(path.parent().unwrap());
    // 简单 KV：每行 "bvid=secs"，避免引入 JSON 依赖
    let mut map: std::collections::HashMap<String, f64> = std::fs::read_to_string(&path)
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
    map.insert(bvid.to_string(), secs.round());
    let out = map
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("\n");
    let _ = std::fs::write(&path, out);
}

/// 读取播放进度
fn load_progress(bvid: &str) -> f64 {
    std::fs::read_to_string(progress_path())
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|line| {
                    let (k, v) = line.split_once('=')?;
                    (k == bvid).then(|| v.trim().parse::<f64>().ok()).flatten()
                })
        })
        .unwrap_or(0.0)
}

// ---- FPS 面板共享计数 ----
static UI_FRAMES: AtomicU64 = AtomicU64::new(0);
static TICK_US: AtomicU64 = AtomicU64::new(0);
/// 全屏状态镜像（按钮与 F 快捷键共用；快捷键闭包无法读渲染 state 快照）
static FULLSCREEN_ON: AtomicBool = AtomicBool::new(false);
// ---- UI 帧间隔统计（诊断一顿一顿）----
static LAST_FRAME_AT: AtomicU64 = AtomicU64::new(0);
static FRAME_INTERVAL_SUM: AtomicU64 = AtomicU64::new(0);
static FRAME_INTERVAL_COUNT: AtomicU64 = AtomicU64::new(0);

// ---- 进度条拖拽状态 ----
/// 轮询显示的位置（ms；拖拽期间保持用户拖拽值）
static LAST_SHOWN_POS: AtomicU64 = AtomicU64::new(0);
/// 最近一次 Slider 值变化时间戳（ms）。任何 ValueChanged 都刷新——含轮询
/// 程序刷新（播放中持续刷新抑制 seek）；用户拖拽停止后不再刷新，轮询据此
/// 检测"松手"再 seek（on_pointer_released 被 Slider 处理，不可依赖）。
static LAST_VALUE_AT: AtomicU64 = AtomicU64::new(0);
/// 拖拽活跃：值变化停顿 600ms 且目标偏离播放位置 > 0.8s 时判定为松手，seek 一次。
static DRAG_ACTIVE: AtomicBool = AtomicBool::new(false);
/// 最近一次程序更新 Slider 的时间戳（ms）。WinUI 程序设置 Slider.Value 也触发
/// ValueChanged，且 reconciler 在下一 UI 帧**异步**应用属性——布尔标志会在
/// set2.call 返回后复位、等 on_value_changed 触发时已失效。改用时间戳：
/// on_value_changed 距最近程序更新 250ms 内的值变化视为程序刷新（忽略），之外
/// 才是用户真实拖拽。若误判，拖拽判定恒为真，松手后自动 seek 回卡住的显示值 →
/// 画面反复拉回同一位置（"循环播放"根因）。
static LAST_PROG_UPDATE_AT: AtomicU64 = AtomicU64::new(0);
/// seek 后进度条位置锁定时长（ms）。seek 命令异步执行、播放器从目标前关键帧
/// 追赶，期间 position 仍是旧值——锁定显示 seek 目标避免"拖拽跳回"；播放器
/// 追上目标或超时后解除（超时兜底：seek 失败/慢网络时不会卡死在目标显示）。
const SEEK_LOCK_MS: u64 = 8000;
/// 最近一次 seek 的时间戳（ms）与目标（ms）。seek 后 shown_pos 据此锁定显示。
static LAST_SEEK_AT: AtomicU64 = AtomicU64::new(0);
static LAST_SEEK_TARGET: AtomicU64 = AtomicU64::new(0);
