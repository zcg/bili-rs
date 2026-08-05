//! 独立播放窗口（专用 UI 线程）
//!
//! 主窗口点卡片 → `run_thread_window_render` 在独立线程开播放窗口。
//! 播放器渲染（Erika present）与控制 UI 全部独占该线程，主窗口的
//! 拖拽/滚动/输入不再被播放渲染拖累（卡顿根治）。

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows_reactor::*;

use crate::model::{
    CommentItem, PageModel, RelatedItem, SubtitleTrackModel, VideoDetailModel, fmt_count,
    fmt_duration, fmt_duration_ms,
};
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

// 当前播放窗口句柄（`WindowHandle` 为 `!Send`，须存于 UI 线程的 thread_local）。
// 单播放窗口约束：窗口按引用存这里，打开新窗口前先关掉旧的——避免多个
// `Player`/`PresenterRuntime` 并存抢占同一 UI 线程（卡顿 + reconciler mirror panic）。
thread_local! {
    static PLAYER_WINDOW: RefCell<Option<WindowHandle>> = const { RefCell::new(None) };
}

/// 打开播放窗口（WinUI 3 窗口创建于当前 UI 线程）。
/// 若已有播放窗口，先关闭（异步：旧窗口 Closed 事件随后卸载其组件树、stop 播放器）。
pub fn open_player_window(bvid: String) {
    crate::diag(format!("[pw] open begin bvid={bvid}"));
    PLAYER_WINDOW.with(|slot| {
        if let Some(h) = slot.borrow().as_ref() {
            eprintln!("[player_window] 单窗口约束：关闭已有播放窗口");
            h.close();
        }
    });
    crate::diag("[pw] window build");
    // 跟随主窗口背景材质：播放窗口是独立 ReactorWindow，默认无 backdrop
    // （纯黑背景）。读取设置页持久化的选择（Mica/Acrylic 等），与主窗口一致。
    // 与 main.rs 的映射保持一致：none 不设置，其余未知值兜底 Acrylic。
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
            window = window.backdrop(Backdrop::Acrylic);
        }
    }
    crate::diag("[pw] before render");
    match window.render(move |cx| player_window(cx, bvid.clone())) {
        Ok(h) => {
            crate::diag("[pw] render Ok");
            PLAYER_WINDOW.with(|slot| *slot.borrow_mut() = Some(h));
        }
        Err(e) => {
            crate::diag(format!("[pw] render Err: {e}"));
            eprintln!("[player_window] 打开播放窗口失败: {e}")
        }
    }
    crate::diag("[pw] open end");
}

/// 操作栏账号动作（点赞/投币/分享）：真实接口，mutation 反馈到按钮
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlayAction {
    Like,
    Coin,
}

/// 分享面板操作项（本地操作，无需登录；参考 PiliPlus actionShareVideo）
#[derive(Clone, Copy)]
enum ShareAction {
    CopyLink,
    CopyPrecise,
    CopyText,
    OpenBrowser,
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
    // 弹幕开关真实源（use_ref）：播放轮询 effect 每 500ms 用快照重建
    // play_state，若硬编码 danmaku_on: true 会覆盖用户 toggle（"弹幕消失
    // 一下又重新出现"）。toggle 写这里，轮询/喂入 effect 从这里读。
    let danmaku_enabled = cx.use_ref(true);
    // 倍速真实源（use_ref）：与弹幕开关同理——轮询每 500ms 用
    // PlayState::default() 重建会覆盖 rate（回 1.0，按钮跳回"1.00x"）。
    // 倍速选择写这里，轮询重建/同步从这里读。
    let rate_ref = cx.use_ref(1.0f64);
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
    // 播放请求计数（渲染信号）：use_reducer 函数式递增——effect 依赖其值变化
    // 重跑 open/play。**不能**用 use_state 存"当前值 + 1"的闭包：闭包捕获的是
    // 构建时的快照，多次点击会重复设成同一值 → effect 不重跑 → 点播放无响应。
    // 实时值另存 AtomicU32：open 完成的 100ms timer 读它判断"用户点过播放才 play"，
    // 否则旧 timer 读到构建时的 0，把用户刚点的播放误判成 preload（不播放）。
    let play_requested = cx.use_reducer(0u32);
    let play_req_atomic = cx.use_ref(Arc::new(AtomicU32::new(0)));
    // open effect 已处理的播放请求数：effect 会因探测完成等无关原因重跑（同一
    // play_requested.0）——据此区分"用户新点播放"（清结束态）与无关重跑
    // （不清，防止结束横幅未点播就被弹掉）。
    let last_handled_play_req = cx.use_ref(Arc::new(AtomicU32::new(0)));
    // self-heal 换源后待补发 preload 的标记：未点播放时 open 失败换源成功
    // （重新 open 会清 Erika 的 pending_preload，core.rs bg_open_ok 置 None），
    // 由 poll 检测到 Ready 后主动补发 preload，保证预载不因换源中断。
    let preload_pending = cx.use_ref(Arc::new(AtomicBool::new(false)));
    // self-heal 换源续播：播放中 fatal（state=Error）换源重开后，poll 检测到
    // Ready 时补发 play + seek 回换源前位置（避免"进度归零 + 需重新点播放"）。
    // 不能在换源时立即 play()：此刻 Erika state 还是 Error，play() 被拒
    // （Error→Playing 非法转换，不排队），等 Ready 后由 poll 补发。
    let resume_after_heal = cx.use_ref(Arc::new(AtomicBool::new(false)));
    let heal_resume_pos_ms = cx.use_ref(Arc::new(AtomicU64::new(0)));
    // open 失败自愈：候选源队列（DASH 双流 / MP4 / raw MP4）+ 重试游标。
    // open 是异步的，失败后 Erika state=Error；播放轮询检测到 → 按序换源重开，
    // 而不是永远黑屏/显示"播放中"。open effect 每次 open 前重建候选列表并清零游标。
    let retry_sources = cx.use_ref(Arc::new(Mutex::new(Vec::<(String, Option<String>)>::new())));
    let retry_index = cx.use_ref(Arc::new(AtomicUsize::new(0)));
    // 弹幕时间线（后台拉取，加载完成后喂给 Erika）
    let danmaku = cx.use_ref(Arc::new(Mutex::new(None::<erika::danmaku::DanmakuTimeline>)));
    let (danmaku_mutation, danmaku_trigger) = cx.use_mutation::<()>();
    // 全屏状态
    let fullscreen = cx.use_state(false);
    // 播放结束（显示相关推荐横幅）
    let ended = cx.use_state(false);
    // 视频是否已开始播放过（任一时刻 playing=true）：暂停时 overlay 需保留
    // 视频最后一帧（Empty 覆盖层）而不是显示封面——封面只在**从未播放**时显示。
    // ever_played_ref（AtomicBool）供轮询闭包判定"首次进入播放态"只触发一次。
    let ever_played = cx.use_state(false);
    let ever_played_ref = cx.use_ref(Arc::new(AtomicBool::new(false)));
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
    // 画质/分P 切换前的播放状态（Some(是否在播放)）：重开完成时按它决定
    // play/保持暂停，配合 resume_pos seek 回原位置（PiliPlus updatePlayer
    // 同款：记住 playedTime → playerInit(seek)）。None=非切换（常规路径）。
    // 用一次即清——进入窗口首次 open 与自愈换源重开都不该被它干扰。
    let switch_playing = cx.use_ref(None::<bool>);
    // 控制栏显隐（PiliPlus 桌面端逻辑）：
    // - 初始隐藏；鼠标进入/在视频区或控制条上移动 → 显示 + 刷新交互时间戳；
    // - 静止 3s 无交互（且不在拖进度条）→ 自动隐藏（鼠标停下控制条就消失，
    //   不遮挡画面；鼠标再动又出现）；
    // - 鼠标移出视频区/控制条 → 短暂延迟确认后立即隐藏；
    // - 拖进度条中不自动隐藏（对应 PiliPlus isSeeking 保护）。
    // 实现：CONTROLS_LAST_ACTIVE_AT 时间戳由 pointer_moved 刷新，3s 周期 timer
    // 据此判定"静止"；退出用 200ms one-shot 延迟确认（跨界视频区↔控制条不闪）。
    let controls_visible = cx.use_state(false);
    let controls_hide_timer = cx.use_ref::<Option<DispatcherTimer>>(None);
    let controls_exit_delay = cx.use_ref::<Option<DispatcherTimer>>(None);

    // ===================== 字幕（PiliPlus 式：轨道列表 + AI 标记） =====================
    // 轨道列表（后台拉取写入；渲染读）。视频无字幕时为空 Vec。
    let subtitle_tracks = cx.use_ref(Arc::new(Mutex::new(Vec::<SubtitleTrackModel>::new())));
    // 当前选中索引（0=关闭字幕，1..= 轨道列表第 idx-1 项）
    let subtitle_idx = cx.use_ref(0usize);
    // 后台下载完成待应用（track_id, vtt_path）：UI 轮询检测后调 add_external_subtitle。
    // HookRef 是 Rc<RefCell> 非 Send，后台线程只能写 Arc<Mutex>，UI 线程消费。
    let pending_subtitle = cx.use_ref(Arc::new(Mutex::new(None::<(u64, String)>)));

    // ===================== 字幕样式（字号/颜色/描边/粗体/阴影/位置） =====================
    // 持久化到 %TEMP%\bili-rs\subtitle_style.json；调节实时应用 + 保存。
    let subtitle_style = cx.use_state(crate::subtitle_settings::load());
    let style_open = cx.use_state(false);
    // 字幕面板内"自定义颜色"子视图开关（点开 WinUI ColorPicker 任意选色）
    let color_picker_open = cx.use_state(false);

    // ===================== 弹幕样式（字号/透明度/描边/阴影） =====================
    // 持久化到 %TEMP%\bili-rs\danmaku_style.json；调节实时应用 + 保存。
    // use_state 供面板渲染；use_ref 实时值供 500ms 轮询重设兜底（自愈重建后
    // presenter 用默认 config，轮询读最新用户样式重设）。
    let danmaku_style = cx.use_state(crate::danmaku_settings::load());
    let danmaku_style_ref = cx.use_ref(crate::danmaku_settings::load());
    let danmaku_style_open = cx.use_state(false);

    // ===================== 评论区（M4 楼中楼） =====================
    // 主评论：列表 + 当前页 + 总条数 + 错误标记；二级回复：展开的根 rpid
    // + 各根已加载回复缓存（点展开懒加载，重复点击不重复拉）。
    let comments = cx.use_ref(Arc::new(Mutex::new(Vec::<CommentItem>::new())));
    let comment_page = cx.use_state(1u32);
    let comment_total = cx.use_ref(Arc::new(Mutex::new(0u64)));
    // 加载失败标记（后台线程写入，须 Arc<Mutex> 而非 SetState）
    let comment_error = cx.use_ref(Arc::new(Mutex::new(None::<String>)));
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

    // ===================== 互动状态（点赞/投币/收藏） =====================
    // 参考 PiliPlus：`videoRelation` 一次查 like/coin/favorite → 驱动按钮灰/亮
    // 显示与取消点赞。进页面/换视频（detail_mutation Success）后台查询，
    // 结果经 rel_sync 槽 + rel_mutation 信号同步到 UI 线程（与 follow 同模式）。
    let has_like = cx.use_state(false);
    let has_coin = cx.use_state(false);
    let has_fav = cx.use_state(false);
    let rel_sync =
        cx.use_ref(Arc::new(Mutex::new(None::<bpi_rs::video::VideoRelationStatus>)));
    let (rel_mutation, rel_trigger) = cx.use_mutation::<()>();
    // 分享面板开关 + 操作结果反馈文字（本地操作成功/失败提示）
    let share_open = cx.use_state(false);
    let share_feedback = cx.use_state(None::<String>);

    // 操作栏账号动作（点赞/投币）：请求计数触发 effect 调真实接口。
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
            let like_val = has_like.0;
            let t = trig.clone();
            t.fire(move || {
                let result = match act {
                    PlayAction::Like => {
                        // 点赞 toggle：已赞 → 取消赞，未赞 → 点赞（参考 PiliPlus actionLikeVideo）
                        crate::service::video::like_video(&bvid, !like_val)
                    }
                    PlayAction::Coin => crate::service::video::coin_video(&bvid),
                };
                result.map_err(|e| {
                    crate::diag(format!("[action] {:?} 失败: {e}", act));
                    e
                })?;
                Ok(act)
            });
        }
    });

    // ===================== 互动状态查询（点赞/投币/收藏） =====================
    // 进页面/换视频（detail_mutation Success）→ 后台查 relation 状态，
    // 结果经 rel_sync 槽 + rel_mutation 信号回 UI 线程（与 follow 同模式）。
    let dm = detail_mutation.clone();
    cx.use_effect(dm.clone(), {
        let detail = detail.borrow().clone();
        let sync = rel_sync.borrow().clone();
        let trig = rel_trigger.clone();
        move || {
            if !matches!(&dm, MutationState::Success(_)) {
                return;
            }
            let Some(d) = detail.lock().unwrap().clone() else {
                return;
            };
            let bvid = d.bvid;
            if bvid.is_empty() {
                return;
            }
            let s = sync.clone();
            let t = trig.clone();
            t.fire(move || match crate::service::video::video_relation(&bvid) {
                Ok(v) => {
                    *s.lock().unwrap() = Some(v);
                    Ok(())
                }
                Err(e) => {
                    eprintln!("[relation] 互动状态查询失败: {e}");
                    Err(e)
                }
            });
        }
    });
    // UI 线程：查询成功 → 同步 like/coin/fav 到按钮状态
    cx.use_effect(rel_mutation.clone(), {
        let sync = rel_sync.borrow().clone();
        let lk = has_like.1.clone();
        let ck = has_coin.1.clone();
        let fk = has_fav.1.clone();
        let rm = rel_mutation.clone();
        move || {
            if matches!(&rm, MutationState::Success(_)) {
                if let Some(v) = sync.lock().unwrap().take() {
                    lk.call(v.like);
                    ck.call(v.coin > 0);
                    fk.call(v.favorite);
                }
            }
        }
    });
    // UI 线程：点赞/投币成功 → 本地更新状态与计数（服务器已生效，参考 PiliPlus）
    cx.use_effect(action_mutation.clone(), {
        let detail = detail.borrow().clone();
        let lk = has_like.1.clone();
        let like_val = has_like.0;
        let ck = has_coin.1.clone();
        let am = action_mutation.clone();
        move || match &am {
            MutationState::Success(PlayAction::Like) => {
                let new_like = !like_val;
                lk.call(new_like);
                if let Some(d) = detail.lock().unwrap().as_mut() {
                    d.like = (d.like as i64 + if new_like { 1 } else { -1 }).max(0) as u64;
                }
            }
            MutationState::Success(PlayAction::Coin) => {
                ck.call(true);
                if let Some(d) = detail.lock().unwrap().as_mut() {
                    d.coin = d.coin.saturating_add(1);
                }
            }
            _ => {}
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
    // 发弹幕弹窗开关（点击"发弹幕"按钮弹出输入框）
    let danmaku_input_open = cx.use_state(false);
    // 最近一次发起发送的 (内容, 进度ms)：UI 线程记录，发送成功 effect 据此
    // 注入播放器回显自发言弹幕（mutate 闭包跑后台线程不能碰 Player/HookRef）。
    let last_self_sent = cx.use_ref(Arc::new(Mutex::new(None::<(String, u32)>)));
    cx.use_effect(danmaku_send_req.0, {
        let detail = detail.borrow().clone();
        let pending = pending_danmaku.borrow().clone();
        let input = danmaku_input.borrow().clone();
        let trig = danmaku_send_trigger.clone();
        let last = last_self_sent.borrow().clone();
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
            // 记录本次发送内容（供成功后 effect 注入播放器回显）
            *last.lock().unwrap() = Some((msg.clone(), progress_ms));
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
    // 发送成功 → 注入播放器回显自发言弹幕（带背景框）+ 收起弹幕输入弹窗。
    // mutate 闭包在后台线程跑（不能碰 Player/HookRef），成功结果经 mutation
    // 状态回到 UI 线程此 effect 处理。
    cx.use_effect(danmaku_send_mutation.clone(), {
        let state = danmaku_send_mutation.clone();
        let player = player.clone();
        let last = last_self_sent.borrow().clone();
        let set_open = danmaku_input_open.1.clone();
        move || {
            if let MutationState::Success(_) = state {
                if let Some((msg, progress_ms)) = last.lock().unwrap().take() {
                    let mut guard = player.borrow_mut();
                    if let Some(p) = guard.as_mut() {
                        p.inject_self_danmaku(&msg, 0xFFFFFF, progress_ms as f64 / 1000.0);
                    }
                    set_open.call(false);
                }
            }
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
    // 加入收藏夹成功 → 本地更新 has_fav + 计数（PiliPlus：收藏成功后星标实心、
    // 计数+1，由 has_fav 驱动按钮高亮，而非把按钮换成"已收藏"文字）
    cx.use_effect(fav_add_mutation.clone(), {
        let detail = detail.borrow().clone();
        let fk = has_fav.1.clone();
        let fam = fav_add_mutation.clone();
        move || {
            if matches!(&fam, MutationState::Success(_)) {
                fk.call(true);
                if let Some(d) = detail.lock().unwrap().as_mut() {
                    d.favorite = d.favorite.saturating_add(1);
                }
            }
        }
    });

    // ===================== 渲染循环（UI 帧驱动） =====================
    let rendering = cx.use_ref::<Option<Rendering>>(None);
    cx.use_effect((), {
        let rendering = rendering.clone();
        let player = player.clone();
        move || {
            if let Ok(r) = on_rendering(move || {
                // UI 帧计数（FPS 面板微分用）
                UI_FRAMES.fetch_add(1, Ordering::Relaxed);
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
        let req_atomic = play_req_atomic.borrow().clone();
        let preload_pending = preload_pending.borrow().clone();
        let resume_after_heal = resume_after_heal.borrow().clone();
        let heal_resume_pos_ms = heal_resume_pos_ms.borrow().clone();
        let set_page = switch_page.1.clone();
        let set_ended = ended.1.clone();
        let set_error = detail_error.1.clone();
        let opened_ref = opened_once.clone();
        let set_ever = ever_played.1.clone();
        let ever_ref = ever_played_ref.borrow().clone();
        let last_req = last_handled_play_req.borrow().clone();
        let probe = url_probe.borrow().clone();
        let player = player.clone();
        let comments = comments.borrow().clone();
        let comment_total = comment_total.borrow().clone();
        let set_comment_page = comment_page.1.clone();
        let comment_error = comment_error.borrow().clone();
        let set_expanded = expanded_root.1.clone();
        let replies_map = replies_map.borrow().clone();
        move || {
            req_atomic.store(0, Ordering::Relaxed);
            preload_pending.store(false, Ordering::Relaxed);
            resume_after_heal.store(false, Ordering::Relaxed);
            heal_resume_pos_ms.store(0, Ordering::Relaxed);
            set_play.call(|_| 0);
            set_page.call(0);
            set_ended.call(false);
            set_ever.call(false);
            ever_ref.store(false, Ordering::Relaxed);
            last_req.store(0, Ordering::Relaxed);
            set_error.call(false);
            *opened_ref.borrow_mut() = false;
            *probe.lock().unwrap() = None;
            // 重置评论区（新视频）
            *comments.lock().unwrap() = Vec::new();
            *comment_total.lock().unwrap() = 0;
            set_comment_page.call(1);
            *comment_error.lock().unwrap() = None;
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
        let danmaku_enabled = danmaku_enabled.clone();
        move || {
            if !matches!(danmaku_mutation, MutationState::Success(_)) {
                return;
            }
            let timeline = danmaku.lock().unwrap().clone();
            let Some(timeline) = timeline else { return };
            let mut guard = player.borrow_mut();
            if let Some(p) = guard.as_mut() {
                p.set_danmaku_timeline(timeline);
                // 喂入 timeline 可能重置 Player 的 enabled 标志——重新同步用户偏好
                p.set_danmaku_enabled(*danmaku_enabled.borrow());
            }
            // 直接传值（SetState 不支持函数式更新）；弹幕加载通常在播放
            // 开始前完成，进度本就为 0，Default 重建无实际影响。
            // danmaku_on 尊重 toggle（从 use_ref 读）
            set_state.call(PlayState {
                danmaku_on: *danmaku_enabled.borrow(),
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
                // 请求所属视频的 bvid：fire 后台执行，返回时若已切到别的视频则
                // 丢弃结果——否则旧视频请求失败会把新视频误报"评论加载失败"。
                let bvid_owner = d.bvid.clone();
                trig.fire(move || match service::comment::list(aid, page) {
                    Ok((items, t)) => {
                        let cur = detail.lock().unwrap().clone();
                        if cur.as_ref().map(|c| &c.bvid) != Some(&bvid_owner) {
                            return Ok(()); // 已切走，丢弃旧视频结果
                        }
                        *comments2.lock().unwrap() = items;
                        *total2.lock().unwrap() = t;
                        // 成功必须清 error：否则上次失败（如翻页失败/切视频时旧
                        // 请求报错）会把这次的正常评论误显示成"评论加载失败"。
                        *err2.lock().unwrap() = None;
                        Ok(())
                    }
                    Err(e) => {
                        eprintln!("[comment] list aid={aid} page={page} 失败: {e}");
                        // 存具体错误（UI 显示原因；并让重渲染用错误覆盖"暂无"）
                        *err2.lock().unwrap() = Some(e.clone());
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

    // 详情/分P 加载完成 → 后台拉取字幕轨道列表（PiliPlus 式：登录播放信息
    // 接口 / 未登录 dmView）。列表写 use_ref；控制栏 500ms 轮询重建时自动读到
    // （无需额外 mutation 信号）。
    cx.use_effect((detail_mutation.clone(), bvid.0.clone(), switch_page.0), {
        let detail = detail.borrow().clone();
        // idx 保留 HookRef（borrow_mut 写选中态）；tracks 解出 Arc（后台线程 move）
        let tracks = subtitle_tracks.borrow().clone();
        let idx = subtitle_idx.clone();
        move || {
            let d = detail.lock().unwrap().clone();
            let Some(d) = d else { return };
            // 新视频/分P：清空上次轨道与选中态（避免残留旧视频字幕项）
            *idx.borrow_mut() = 0;
            *tracks.lock().unwrap() = Vec::new();
            let bvid = d.bvid.clone();
            let cid = d.current_cid;
            let t2 = tracks.clone();
            std::thread::spawn(move || match service::video::subtitle_tracks(&bvid, cid) {
                Ok(list) => {
                    crate::diag(format!("[subtitle] 轨道 {} 条", list.len()));
                    *t2.lock().unwrap() = list;
                }
                Err(e) => crate::diag(format!("[subtitle] 拉取失败: {e}")),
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
            // shadow 原始变量：外层 move || 闭包捕获这份 clone，内层 timer 再克隆它，
            // 避免把 `resume_pos`/`switch_playing` 原始绑定 move 走（画质/分P effect 还要用）。
            let switch_playing = switch_playing.clone();
            let probe_mutation = probe_mutation.clone();
            // open 完成的 100ms timer 需读"用户是否点过播放"的实时值（不能用 state
            // 快照：用户点播放发生在 timer 建立后时，快照仍为 0 → 误走 preload）。
            let req_atomic = play_req_atomic.borrow().clone();
            let last_req = last_handled_play_req.borrow().clone();
            let retry_sources = retry_sources.borrow().clone();
            let retry_index = retry_index.borrow().clone();
            move || {
                crate::diag(format!(
                    "[open-effect] 触发 probe={} play_req={} detail={}",
                    if matches!(probe_mutation, MutationState::Success(_)) {
                        "Success"
                    } else if matches!(probe_mutation, MutationState::Loading) {
                        "Loading"
                    } else if matches!(probe_mutation, MutationState::Error(_)) {
                        "Error"
                    } else {
                        "Idle"
                    },
                    play_requested.0,
                    if matches!(detail_mutation, MutationState::Success(_)) {
                        "Success"
                    } else {
                        "not-ready"
                    }
                ));
                if !matches!(detail_mutation, MutationState::Success(_)) {
                    return;
                }
                // 用户**新点击**播放（请求计数递增）→ 退出结束态：结束横幅/推荐
                // 网格消失，恢复常规播放界面。effect 也会因探测完成等无关原因重跑
                //（play_requested.0 未变）——只在计数确实递增时清，防止结束横幅
                // 未点播就被弹掉。修 bug：播放结束后点播放，之前走 resume 分支
                // 不清 is_ended → 推荐网格一直盖着（点不掉、视频在底下重播）。
                {
                    let req_now = play_requested.0;
                    if req_now > last_req.load(Ordering::Relaxed) {
                        last_req.store(req_now, Ordering::Relaxed);
                        set_ended.call(false);
                    }
                }
                // 进入窗口即 open（**不等 probe 完成**）：detail 就绪就拉流缓存。
                // probe 是后台 HEAD（无 cookie，B 站 CDN 常拒 404/405），只作 mirror
                // 参考，不值得用它卡住预载窗口（detail→probe 完成常耗 0.3-0.7s）。
                // 源不可播时由 poll 自愈按序换源兜底（含未点播放的预载阶段）。
                crate::diag("[open-effect] 放行 → open");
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
                            crate::diag(format!(
                                "[play] 无播放地址 bvid={} detail.play_error={:?}",
                                d.bvid,
                                d.play_error
                            ));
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
                // 已打开过（暂停后再播放）：直接 play，从暂停时刻继续。
                // 同样只在用户点过播放时 play（见上方"URL 相同"注释）。
                if opened {
                    if play_requested.0 == 0 {
                        return;
                    }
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
                // probe 结果：探测完成且 URL 匹配才用其判定（未完成/不匹配按 detail
                // 地址直开——进入窗口预载优先，不等探测）。DASH 分支**不用** probe_ok：
                // probe HEAD 无 cookie 被拒 ≠ GET 拒（B 站 CDN 行为），DASH 真失败由
                // poll 自愈换源兜底；probe_ok 只用于 MP4 分支的 mirror 地址选择。
                let probe_ok = probe_data.as_ref().is_some_and(|(u, ok)| u == &primary && *ok);
                let (video_target, audio_target): (String, Option<String>) = if use_dash {
                    // probe 失败不弃 DASH：probe 是 HEAD 探测（**无 cookie**），B 站
                    // CDN 常拒无 buvid 的 HEAD（404/405）但 Erika 的 GET（带完整防盗链
                    // 头）可播——探测失败就弃 DASH 会误把可播视频打成"MP4 直链 404"。
                    // 有 DASH 双流就优先试；mirror 真不通时 DASH open 失败走下方回退。
                    (primary, Some(dash_audio.clone().expect("dash audio")))
                } else if probe_ok {
                    (primary, None)
                } else {
                    eprintln!("[play] 探测失败 → 回退原始地址");
                    (raw_mp4.clone().unwrap_or_else(|| primary.clone()), None)
                };
                // 构建自愈候选源：poll 检测 open 失败（state=Error）时按序换源重开。
                // open 是异步的，同步回退链（下方 Err 分支）只覆盖提交期错误；
                // bg_open 失败（如 URL 404）只能靠 poll 感知 state=Error 后重试这里。
                {
                    let mut sources = retry_sources.lock().unwrap();
                    sources.clear();
                    // 第一候选：当前选择的源（DASH 双流或 MP4 直链）；后续 MP4/raw 兜底
                    sources.push((video_target.clone(), audio_target.clone()));
                    if let Some(m) = mp4.clone() {
                        if m != video_target {
                            sources.push((m, None));
                        }
                    }
                    if let Some(r) = raw_mp4.clone() {
                        let m4 = mp4.as_deref().unwrap_or("");
                        if r != m4 && r != video_target {
                            sources.push((r, None));
                        }
                    }
                    retry_index.store(0, Ordering::Relaxed);
                }
                set_ended.call(false);
                let mut guard = player.borrow_mut();
                if let Some(p) = guard.as_mut() {
                    p.pause_rendering();
                    let open_result = match &audio_target {
                        Some(audio) => p.open_dash(&video_target, audio),
                        None => p.open(&video_target),
                    };
                    match open_result {
                        Ok(_) => crate::diag("[open] open OK"),
                        Err(e) => {
                            crate::diag(format!("[open] open 失败: {e}"));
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
                    // 引用外层闭包已捕获的 resume / switch_playing（clone 共享底层值）
                    let resume = resume.clone();
                    let opened2 = opened_ref.clone();
                    let switch_ref = switch_playing.clone();
                    if let Ok(timer) = DispatcherTimer::new_one_shot(
                        Duration::from_millis(100),
                        move || {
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
                                // 画质/分P 切换场景：切前播放状态记录在 switch_ref。
                                // 重开完成后按它 play / 保持暂停——切换不递增 req，
                                // 走 req_atomic 会误判成 preload，导致"切完不播"。用一次即清。
                                let switch_now = std::mem::take(&mut *switch_ref.borrow_mut());
                                // 用户点过播放（实时计数 >0）才真正 play；否则 preload。
                                // 读 AtomicU32 而非 state 快照——见 effect 捕获处注释。
                                let req_now = req_atomic.load(Ordering::Relaxed);
                                crate::diag(format!("[timer100] open 完成，req_atomic={req_now} switch={switch_now:?}，走 {} 分支", if switch_now.is_some() { if switch_now == Some(true) { "switch-play" } else { "switch-pause" } } else if req_now > 0 { "play" } else { "preload" }));
                                // open 是异步的（后台拉流）：立即返回 Ok 不代表成功。
                                // 若 bg_open 已失败（状态回填 Error）→ 不能盲目显示"播放中"，
                                // 交播放轮询自愈换源重试（open from Error 合法）。
                                if pp.state() == erika::core::PlayerState::Error {
                                    crate::diag("[timer100] open 已失败（state=Error），等自愈换源重试");
                                    set2.call(PlayState {
                                        is_playing: false,
                                        buffering: false,
                                        ..Default::default()
                                    });
                                } else if switch_now == Some(true) {
                                    // 切画质/分P 前在播放 → 恢复播放（seek 已在上方恢复）
                                    pp.play();
                                    set2.call(PlayState {
                                        is_playing: true,
                                        buffering: false, // open 完成 → 清除"缓冲中"
                                        ..Default::default()
                                    });
                                } else if switch_now == Some(false) {
                                    // 切画质/分P 前暂停 → 保持暂停（不 preload，避免顶掉暂停态）
                                    set2.call(PlayState {
                                        is_playing: false,
                                        buffering: false,
                                        ..Default::default()
                                    });
                                } else if req_now > 0 {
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
        let resume = resume_pos.clone();
        let switch_ref = switch_playing.clone();
        // 播放位置/状态快照（effect 因 switch_qn 变化重建，捕获的是最近一次
        // 500ms 轮询的 PlayState——seek 误差 ≤ 半秒，可接受）
        let play_now = play_state.0.clone();
        move || {
            let qn = switch_qn.0;
            if qn == 0 {
                return;
            }
            let d = detail.lock().unwrap().clone();
            let Some(d) = d else { return };
            if d.current_qn == qn {
                return;
            }
            // 记录切换前播放位置 + 播放状态：重开后 seek 回原位置、保持播放/暂停
            //（否则重开从头播 + 画面跳回开头，就是用户看到的"切画质鬼畜"）。
            *resume.borrow_mut() = if play_now.position > 1.0 {
                play_now.position
            } else {
                0.0
            };
            *switch_ref.borrow_mut() = Some(play_now.is_playing);
            *opened_ref.borrow_mut() = false; // 新地址 → 重新 open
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
        let resume = resume_pos.clone();
        let switch_ref = switch_playing.clone();
        let play_now = play_state.0.clone();
        move || {
            let cid = switch_page;
            if cid == 0 {
                return;
            }
            let d = detail.lock().unwrap().clone();
            let Some(d) = d else { return };
            if d.current_cid == cid {
                return; // 已切换
            }
            // 记录切换前播放位置 + 播放状态（同画质切换）
            *resume.borrow_mut() = if play_now.position > 1.0 {
                play_now.position
            } else {
                0.0
            };
            *switch_ref.borrow_mut() = Some(play_now.is_playing);
            *opened_ref.borrow_mut() = false; // 新媒体 → 重新 open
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
        let retry_sources = retry_sources.borrow().clone();
        let retry_index = retry_index.borrow().clone();
        let req_atomic = play_req_atomic.borrow().clone();
        let set_ever = ever_played.1.clone();
        let ever_ref = ever_played_ref.borrow().clone();
        let preload_pending = preload_pending.borrow().clone();
        let resume_after_heal = resume_after_heal.borrow().clone();
        let heal_resume_pos_ms = heal_resume_pos_ms.borrow().clone();
        let danmaku_enabled = danmaku_enabled.clone();
        let rate_ref = rate_ref.clone();
        let pending_subtitle = pending_subtitle.borrow().clone();
        // 已保存字幕样式（effect 快照；bvid 变化重建时取最新持久化值）：
        // 应用到字幕轨后重设——Erika 新 presenter 用的是其默认样式，不含
        // 用户保存的字号/颜色等。
        let saved_style = subtitle_style.0.clone();
        // 弹幕样式实时 ref（HookRef 非 Send，effect 闭包 move 捕获——timer 在
        // UI 线程跑，与 rate_ref 同机制）：轮询每次重设，自愈重建后恢复。
        let danmaku_style_ref = danmaku_style_ref.clone();
        move || {
            let p2 = player.clone();
            let set2 = set_state.clone();
            let t_ref = timer_ref.clone();
            let set_end = set_ended.clone();
            let was_ended = get_ended;
            let opened_ref = opened_ref.clone();
            let retry_sources = retry_sources.clone();
            let retry_index = retry_index.clone();
            let req_atomic = req_atomic.clone();
            let preload_pending = preload_pending.clone();
            let resume_after_heal = resume_after_heal.clone();
            let heal_resume_pos_ms = heal_resume_pos_ms.clone();
            let danmaku_enabled = danmaku_enabled.clone();
            let rate_ref = rate_ref.clone();
            let pending_subtitle = pending_subtitle.clone();
            let saved_style = saved_style.clone();
            let danmaku_style_ref = danmaku_style_ref.clone();
            static LAST_KEY: AtomicU64 = AtomicU64::new(u64::MAX);
            static ENDED_ONCE: AtomicBool = AtomicBool::new(false);
            if let Ok(t) = DispatcherTimer::new(Duration::from_millis(500), move || {
                let mut guard = p2.borrow_mut();
                if let Some(p) = guard.as_mut() {
                    // 字幕待应用（后台下载完成 → UI 线程加载外部字幕轨。HookRef
                    // 非 Send 不能跨线程，下载线程只写 pending，这里消费）
                    if let Some((track_id, vtt_path)) =
                        pending_subtitle.lock().unwrap().take()
                    {
                        crate::diag(format!("[subtitle] 应用轨 #{track_id}"));
                        match p.set_subtitle_vtt(&vtt_path) {
                            Ok(id) => {
                                crate::diag(format!("[subtitle] Erika 轨道 id={id}"));
                                // 应用已保存字幕样式（新 presenter/新轨走默认样式，
                                // 重设用户保存的字号/颜色/描边/位置等）。
                                p.apply_subtitle_style(&saved_style);
                            }
                            Err(e) => crate::diag(format!("[subtitle] 添加失败: {e}")),
                        }
                    }
                    // 倍速双保险：播放器端若被换源/重建意外重置回 1.0，
                    // 仅在偏差时重设（set_playback_rate 幂等，重锚时钟数学等价）。
                    let want_rate = *rate_ref.borrow();
                    if (p.rate() - want_rate).abs() > 0.01 {
                        p.set_rate(want_rate);
                    }
                    // 弹幕样式兜底：Erika presenter 重建（自愈）/新 open 会用默认
                    // config。set_danmaku_config 增量应用——相同配置 Unchanged
                    // 零开销（不重建），仅用户样式与实际不一致时才触发 PaintOnly/
                    // Layout 生效。每次轮询重设读 ref 实时值，不被调节覆盖。
                    p.apply_danmaku_style(&danmaku_style_ref.borrow());
                    // 自愈：用户点过播放 + open 失败（state=Error）→ 按序换源重开。
                    // open 是异步的（后台拉流），bg_open 失败（URL 404/网络）后 Erika
                    // state=Error、play() 被拒（Error→Playing 非法转换）。重新 open
                    // （Error→Opening 合法）→ play 在 Opening 排队 → open 完成自动播放。
                    // 不盲目显示"播放中"：换源中反馈"缓冲中"，全部失败显示"未播放"。
                    let wants_play = req_atomic.load(Ordering::Relaxed) > 0;
                    let p_state = p.state();
                    if p_state == erika::core::PlayerState::Error {
                        // 自愈：open 失败（state=Error）→ 按序换源重开。**未点播放也换**
                        // ——进入窗口的预载同样依赖可用源：若 DASH 首选失败而不换源，
                        // 预载永远无效（缓存空），用户点播放只能现下现播（黑屏缓冲）。
                        let idx = retry_index.fetch_add(1, Ordering::Relaxed);
                        let sources = retry_sources.lock().unwrap();
                        if let Some((v, a)) = sources.get(idx).cloned() {
                            crate::diag(format!(
                                "[self-heal] open 失败（state=Error），换源重试 #{idx}（{}）",
                                if wants_play { "点播" } else { "预载" }
                            ));
                            p.resume_rendering();
                            let r = match &a {
                                Some(audio) => p.open_dash(&v, audio),
                                None => p.open(&v),
                            };
                            if r.is_err() {
                                crate::diag(format!("[self-heal] 重试 open 提交失败: {r:?}"));
                            }
                            if wants_play {
                                // 记录换源前位置 → 换源 Ready 后由 poll seek 回续播
                                // （避免"进度归零 + 重新点播放"）。**不能立即 play()**：
                                // 此刻 Erika state 还是 Error，play() 被拒（Error→Playing
                                // 非法转换，不排队 pending_play）；等 Ready 后 poll 补发。
                                let cur = p.position();
                                if cur > 1.0 {
                                    heal_resume_pos_ms.store((cur * 1000.0) as u64, Ordering::Relaxed);
                                } else {
                                    heal_resume_pos_ms.store(0, Ordering::Relaxed);
                                }
                                resume_after_heal.store(true, Ordering::Relaxed);
                                set2.call(PlayState {
                                    is_playing: false,
                                    buffering: true, // 换源重试中，反馈"缓冲中"而非黑屏
                                    ..Default::default()
                                });
                            } else {
                                // 预载：换源后等 Ready 补发 preload。重新 open 会清
                                // Erika 的 pending_preload（bg_open_ok 置 None），
                                // 不能依赖排队自动执行 → 置标记由下方分支补发。
                                preload_pending.store(true, Ordering::Relaxed);
                                set2.call(PlayState {
                                    is_playing: false,
                                    buffering: false,
                                    ..Default::default()
                                });
                            }
                        } else {
                            crate::diag("[self-heal] 所有候选源均已失败，停止重试");
                            preload_pending.store(false, Ordering::Relaxed);
                            resume_after_heal.store(false, Ordering::Relaxed);
                            heal_resume_pos_ms.store(0, Ordering::Relaxed);
                            set2.call(PlayState {
                                is_playing: false,
                                buffering: false,
                                ..Default::default()
                            });
                        }
                    } else if preload_pending.load(Ordering::Relaxed)
                        && !wants_play
                        && p_state == erika::core::PlayerState::Ready
                        && !p.is_playing()
                    {
                        // self-heal 换源后 Ready → 补发 preload（下载第一段缓存，
                        // 点播放命中缓存秒开；若 preload 中被用户 play 取消则由
                        // Erika 处理，源缓存保留、demux 复位到 0 继续秒开）。
                        preload_pending.store(false, Ordering::Relaxed);
                        p.preload(Duration::from_secs(60));
                        crate::diag("[self-heal] 换源后 Ready → 补发 preload");
                    } else if resume_after_heal.load(Ordering::Relaxed)
                        && wants_play
                        && p_state == erika::core::PlayerState::Ready
                        && !p.is_playing()
                    {
                        // 换源续播：新源 Ready → play + seek 回换源前位置。
                        // 不加此分支用户只能看到 Ready 停住（"需重新点播放"），
                        // 且从 0 重播（进度归零）。**先 play 再 seek**：seek 在 Ready
                        // 态发命令（resume_after_seek=false），play 后 state→Playing，
                        // seek 的 resume_after_seek=true 自动恢复播放。seek 只对 >1s
                        // 位置生效（首帧附近不 seek，避免无谓重新拉流）。
                        resume_after_heal.store(false, Ordering::Relaxed);
                        let pos_ms = heal_resume_pos_ms.load(Ordering::Relaxed);
                        p.play();
                        if pos_ms > 1000 {
                            p.seek(pos_ms as f64 / 1000.0);
                        }
                        crate::diag(format!(
                            "[self-heal] 换源 Ready → 续播 @{:.1}s",
                            pos_ms as f64 / 1000.0
                        ));
                        set2.call(PlayState {
                            is_playing: true,
                            buffering: false,
                            ..Default::default()
                        });
                    }
                    let pos = p.position();
                    let playing = p.is_playing();
                    let dur = p.duration().unwrap_or(0.0);
                    // 卡住诊断：playing 只反映 is_playing（state==Playing）。卡住时
                    // pos 冻结但 state 可能仍是 Playing（worker 阻塞）或已变
                    // Paused/Seeking——打完整 state 区分两种"卡住"。
                    crate::diag(format!(
                        "[poll] pos={pos:.2} dur={dur:.2} playing={playing} state={:?}",
                        p.state()
                    ));
                    // 首次进入播放态 → 标记"已播放过"（暂停时 overlay 保留最后一帧、
                    // 不再回封面）。ever_ref 防重复 SetState（只触发一次重渲染）。
                    if playing && !ever_ref.load(Ordering::Relaxed) {
                        ever_ref.store(true, Ordering::Relaxed);
                        set_ever.call(true);
                    }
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
                    // 网络诊断节流 2s（每 500ms poll 打会刷屏）。卡住时若
                    // speed≈0 且 cache 窗口不再增长 → source 供给饿死（网络卡死/
                    // 连接挂起）；若 speed 正常但 pos 冻结 → 解码/渲染/时钟问题。
                    static LAST_NET_DIAG_AT: AtomicU64 = AtomicU64::new(0);
                    if now_ms.saturating_sub(LAST_NET_DIAG_AT.load(Ordering::Relaxed)) > 2_000 {
                        LAST_NET_DIAG_AT.store(now_ms, Ordering::Relaxed);
                        let nd = p.network_diag();
                        crate::diag(format!(
                            "[net] speed={:.0}KB/s cache={:.1}/{:.1}MB prefetch={} dl={}B",
                            nd.download_speed_bps / 1024.0,
                            nd.cache_end.saturating_sub(nd.cache_start) as f64 / 1_048_576.0,
                            nd.content_length.unwrap_or(0) as f64 / 1_048_576.0,
                            nd.prefetch_in_flight,
                            nd.downloaded_bytes,
                        ));
                    }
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
                        // 倍速从 use_ref 读（默认 PlayState::default() 会把
                        // rate 重置回 1.0，按钮跳回"1.00x"）
                        rate: *rate_ref.borrow(),
                        // 弹幕开关尊重用户 toggle（从 use_ref 读，而非硬编码 true）
                        danmaku_on: *danmaku_enabled.borrow(),
                        // 缓冲中：open/拉流未就绪（时长未知且未播放）。
                        // 读最新 opened 值（use_ref）——若用 use_state 快照会永远停在
                        // effect 创建时的 false，导致"缓冲中"从不显示
                        buffering: !playing && dur <= 0.0 && *opened_ref.borrow(),
                        ..Default::default()
                    };
                    // 程序更新 Slider：记录时间戳与目标值。reconciler 在下一 UI 帧
                    // 异步应用 Slider.Value，on_value_changed 那时才触发——布尔标志会
                    // 提前复位，必须用时间戳让回调识别程序刷新（循环播放根因）。
                    // 同时存目标值：全屏渲染卡顿导致应用延迟 >250ms 时时间戳判定
                    // 失效，on_value_changed 用值匹配兜底识别程序刷新。
                    LAST_PROG_UPDATE_AT.store(now_ms, Ordering::Relaxed);
                    LAST_PROG_VALUE.store((shown_pos * 1000.0) as u64, Ordering::Relaxed);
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
        // 加载中/失败同样带 WinUI 标题栏：TitleBar 从有到无时 host 不会恢复
        // 系统标题栏（post_render 只在 find_titlebar 命中时 extend），
        // 标题栏常驻避免"系统栏→WinUI 栏"闪烁。
        // 标题栏是**叠加层**（Top 对齐、不占布局行）：参与 grid 行布局会破坏
        // STAR 行高度（见 TITLEBAR_H 注释）。
        return grid((
            TitleBar::new("Bili-rs 播放")
                .vertical_alignment(VerticalAlignment::Top)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .height(TITLEBAR_H),
            vstack(children)
                .spacing(12.0)
                .horizontal_alignment(HorizontalAlignment::Center)
                .vertical_alignment(VerticalAlignment::Center),
        ))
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

    // 布局：左列（播放器/简介）+ 右列（相关视频/评论 tab 切换）。
    // 左列是 grid：播放器 Star 行（占满剩余高度）+ 简介 Auto 行（固定在下）。
    //   不能用 vstack——StackPanel 主轴不拉伸子元素，播放后 surface 的 desired
    //   高度塌缩为 0（SwapChainPanel 无内容），视频区会消失、控制栏上移。
    // 右列 320 宽固定，tab 内容（相关视频/评论）填满右列剩余高度。
    // 全屏：保持元素树结构不变（SwapChainPanel 不能重建——on_mounted 幂等，
    // 新面板无画面会黑屏），只把简介/侧栏的行列尺寸缩到 0，视频占满。
    // 外层 body 是单行 grid（无 rows）；顶部预留标题栏高度走 padding-top
    //（标题栏是叠加层、不参与布局，见 TITLEBAR_H 注释）。
    let (outer_cols, inner_rows) = if fullscreen.0 {
        (
            [GridLength::STAR, GridLength::Pixel(0.0)],
            [GridLength::STAR, GridLength::Pixel(0.0)],
        )
    } else {
        (
            [GridLength::STAR, GridLength::Pixel(320.0)],
            // 信息区固定高度（INFO_AREA_H）：收藏/分享浮窗作为溢出层显示在
            // 上方视频区，不撑大此行 → 打开浮窗时播放器 STAR 行稳定。
            [GridLength::STAR, GridLength::Pixel(INFO_AREA_H)],
        )
    };
    // info_section 返回 (操作栏, 浮窗层)。浮窗层放左列 grid 顶层（grid_row_span 2），
    // 覆盖视频+操作栏：遮罩点击关闭、浮窗锚定按钮上方（可用空间是整个左列）。
    let (action_bar, popup_layer) = info_section(
        cx,
        // 渲染时实时读登录态（内存缓存，零 IO）：登录/退出后播放窗口
        // 在下一次重渲染（500ms 播放轮询等）自动刷新按钮可用性。
        crate::service::auth::is_logged_in(),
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
        // 互动状态（点赞/投币/收藏按钮灰亮 + 取消点赞）
        has_like.0,
        has_coin.0,
        has_fav.0,
        // 分享面板（本地操作：复制链接/精确分享/浏览器打开）
        share_open.0,
        share_feedback.0.clone(),
        {
            let set_open = share_open.1.clone();
            let set_fav = fav_open.1.clone();
            move || {
                set_open.call(!share_open.0);
                set_fav.call(false);
            }
        },
        {
            let set_fb = share_feedback.1.clone();
            let detail = detail.borrow().clone();
            let pos = play_state.0.position;
            move |act: ShareAction| {
                let fb = (|| -> std::result::Result<(), String> {
                    let Some(d) = detail.lock().unwrap().clone() else {
                        return Err("视频信息未就绪".to_string());
                    };
                    let link = format!("https://www.bilibili.com/video/{}", d.bvid);
                    match act {
                        ShareAction::CopyLink => copy_to_clipboard(&link),
                        // 精确分享：带当前播放时间（PiliPlus 同款 ?t= 秒）
                        ShareAction::CopyPrecise => {
                            copy_to_clipboard(&format!("{}?t={}", link, pos.max(0.0) as u64))
                        }
                        ShareAction::CopyText => copy_to_clipboard(&format!(
                            "{} UP主: {} - {}",
                            d.title, d.up_name, link
                        )),
                        ShareAction::OpenBrowser => open_browser(&link),
                    }
                })();
                set_fb.call(Some(match fb {
                    Ok(()) => match act {
                        ShareAction::OpenBrowser => "已在默认浏览器打开".to_string(),
                        _ => "已复制到剪贴板".to_string(),
                    },
                    Err(e) => format!("操作失败: {e}"),
                }));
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
            let set_share = share_open.1.clone();
            let req = fav_load_req.0;
            move || {
                set_open.call(!fav_open.0);
                set_share.call(false);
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
        // 浮窗遮罩点击关闭（同时关收藏与分享）
        {
            let set_share = share_open.1.clone();
            let set_fav = fav_open.1.clone();
            move || {
                set_share.call(false);
                set_fav.call(false);
            }
        },
        // 关注 UP 主（账号联动）
        followed.0,
        &follow_mutation,
        {
            let set_req = follow_action_req.1.clone();
            let req = follow_action_req.0;
            move || set_req.call(req + 1)
        },
    );
    // 字幕样式调节 → 实时应用播放器 + 持久化 + 更新渲染状态（面板 on_change 用）
    let apply_subtitle_style = {
        let player = player.clone();
        let set_style = subtitle_style.1.clone();
        move |style: crate::subtitle_settings::SubtitleStyle| {
            let mut guard = player.borrow_mut();
            if let Some(p) = guard.as_mut() {
                p.apply_subtitle_style(&style);
            }
            crate::subtitle_settings::save(&style);
            set_style.call(style);
        }
    };
    // 弹幕样式调节 → 写实时 ref + 应用播放器 + 持久化 + 更新渲染状态
    let apply_danmaku_style = {
        let player = player.clone();
        let set_style = danmaku_style.1.clone();
        let style_ref = danmaku_style_ref.clone();
        move |style: crate::danmaku_settings::DanmakuStyle| {
            *style_ref.borrow_mut() = style.clone();
            let mut guard = player.borrow_mut();
            if let Some(p) = guard.as_mut() {
                p.apply_danmaku_style(&style);
            }
            crate::danmaku_settings::save(&style);
            set_style.call(style);
        }
    };
    // 窗口 WinUI 标题栏：**不在 body 里**（参与布局会破坏 STAR 行高度），
    // 作为独立叠加层放在 root 顶部（见下方 root grid + TITLEBAR_H 注释）。
    // host 检测到 TitleBar widget 自动 SetExtendsContentIntoTitleBar + SetTitleBar，
    // 替换 Windows 原生标题栏；左上角显示视频标题，超长用感叹号省略。
    let body = grid((
        grid((
            player_area(
                cx,
                player.clone(),
                (play_state.0.clone(), set_play.clone()),
                danmaku_enabled.clone(),
                rate_ref.clone(),
                &detail_data,
                danmaku.clone(),
                {
                    // 播放请求计数 +1 → open effect 触发（不能只更新按钮状态）。
                    // Updater 函数式递增：不捕获快照，多次点击必递增（旧写法捕获
                    // play_requested.0 快照，重复点击会设成同一值 → effect 不重跑 →
                    // 点播放无响应）。AtomicU32 实时计数供 open 完成 timer 判断。
                    let set_req = play_requested.1.clone();
                    let req_atomic = play_req_atomic.borrow().clone();
                    move || {
                        req_atomic.fetch_add(1, Ordering::Relaxed);
                        set_req.call(|n| n + 1);
                    }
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
                (ever_played.0, ever_played.1.clone()),
                {
                    // 切换视频（结束横幅 / 相关视频）：重置详情重新加载
                    let set_bvid = set_bvid.clone();
                    move |new_bvid: String| set_bvid.call(new_bvid)
                },
                (controls_visible.0, controls_visible.1.clone(), controls_hide_timer.clone(), controls_exit_delay.clone()),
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
                (danmaku_input_open.0, danmaku_input_open.1.clone()),
                subtitle_tracks.clone(),
                subtitle_idx.clone(),
                {
                    // 字幕选择：0=关闭；≥1 → 后台下载正文转 VTT 写临时文件，
                    // 存 pending，UI 轮询加载（HookRef 非 Send，跨线程只能走 Arc<Mutex>）
                    let player = player.clone();
                    // idx 保留 HookRef（borrow_mut 写选中态）；tracks/pending 解出
                    // Arc（后台线程 move，HookRef 是 Rc<RefCell> 非 Send）
                    let tracks = subtitle_tracks.borrow().clone();
                    let idx = subtitle_idx.clone();
                    let pending = pending_subtitle.borrow().clone();
                    move |sel: usize| {
                        *idx.borrow_mut() = sel;
                        if sel == 0 {
                            let mut guard = player.borrow_mut();
                            if let Some(p) = guard.as_mut() {
                                p.disable_subtitle();
                            }
                            return;
                        }
                        let track = tracks.lock().unwrap().get(sel - 1).cloned();
                        let Some(track) = track else { return };
                        let pending2 = pending.clone();
                        std::thread::spawn(move || {
                            match service::video::subtitle_vtt(&track.url) {
                                Ok(vtt) => {
                                    let path = std::env::temp_dir()
                                        .join(format!("bili-rs-sub-{}.vtt", track.id));
                                    if let Err(e) = std::fs::write(&path, vtt) {
                                        crate::diag(format!("[subtitle] 写临时文件失败: {e}"));
                                        return;
                                    }
                                    *pending2.lock().unwrap() =
                                        Some((track.id, path.display().to_string()));
                                    crate::diag(format!(
                                        "[subtitle] 已下载待应用: {}",
                                        path.display()
                                    ));
                                }
                                Err(e) => crate::diag(format!("[subtitle] 下载失败: {e}")),
                            }
                        });
                    }
                },
                // 字幕样式：当前值（面板显示）/ 调节回调（应用+保存）/ 面板开关
                subtitle_style.0.clone(),
                apply_subtitle_style,
                (style_open.0, style_open.1.clone()),
                // 弹幕样式：当前值 / 调节回调（应用+保存）/ 面板开关
                danmaku_style.0.clone(),
                apply_danmaku_style,
                (danmaku_style_open.0, danmaku_style_open.1.clone()),
                // 字幕"自定义颜色"子视图开关
                (color_picker_open.0, color_picker_open.1.clone()),
            )
            .grid_row(0),
            action_bar.grid_row(1),
            popup_layer
                .grid_row(0)
                .grid_column(0)
                .grid_row_span(2),
        ))
        .rows(inner_rows)
        .row_spacing(12.0)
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
            comment_error.borrow().lock().unwrap().clone(),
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
            // 播放列表 Tab：分P 列表 + 当前播放 + 切换
            &detail_data.pages,
            detail_data.current_cid,
            {
                // 分P 切换走 switch_page state（effect 拉新 cid 重开）
                let set_page = switch_page.1.clone();
                move |cid: u64| set_page.call(cid)
            },
        )
        .grid_column(1),
    ))
    .columns(outer_cols)
    .column_spacing(16.0)
    .row_spacing(12.0)
    // 全屏去边距；非全屏顶部多留 TITLEBAR_H 给叠加标题栏（内容不被它盖住）
    .padding(Thickness {
        top: if fullscreen.0 { 0.0 } else { TITLEBAR_H + 16.0 },
        ..Thickness::uniform(if fullscreen.0 { 0.0 } else { 16.0 })
    });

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
        // 避开叠加标题栏（extends content 后内容到窗口顶，原 margin 8 会与
        // 最小化/最大化按钮重叠）；全屏无标题栏恢复 8
        .margin(Thickness {
            top: if fullscreen.0 { 8.0 } else { TITLEBAR_H + 8.0 },
            ..Thickness::uniform(8.0)
        });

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
    grid((
        body_element,
        // WinUI 标题栏叠加层：Top 对齐 + 固定高度，**不占布局行**（TitleBar 参与
        // grid 行布局会让 STAR 行退化为内容高度，见 TITLEBAR_H 注释）。全屏隐藏。
        TitleBar::new(title_bar_text(&detail_data.title))
            .vertical_alignment(VerticalAlignment::Top)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .height(if fullscreen.0 { 0.0 } else { TITLEBAR_H }),
        corner,
        diag_overlay,
    ))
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
                let req_atomic = play_req_atomic.borrow().clone();
                move || {
                    let mut guard = player.borrow_mut();
                    if let Some(p) = guard.as_mut() {
                        if p.is_playing() {
                            p.pause();
                        } else if *opened_ref.borrow() {
                            p.play();
                        } else {
                            req_atomic.fetch_add(1, Ordering::Relaxed);
                            set_req.call(|n| n + 1);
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
        // F：全屏切换 / ESC：退出全屏（镜像与按钮同步）
        .keyboard_accelerator(KeyboardAccelerator::new(
            VirtualKey::F,
            VirtualKeyModifiers::None,
            {
                let set_fs = fullscreen.1.clone();
                move || toggle_fullscreen(set_fs.clone())
            },
        ))
        // ESC：退出全屏（PiliPlus 式：全屏时按 Esc 返回窗口模式）
        .keyboard_accelerator(KeyboardAccelerator::new(
            VirtualKey::Escape,
            VirtualKeyModifiers::None,
            {
                let set_fs = fullscreen.1.clone();
                move || exit_fullscreen(set_fs.clone())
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
    // 流类型：DASH 双流（video+audio m4s）优先，MP4 单文件兜底；
    // 全无时显示具体失败原因（网络/风控/权限/登录），诊断面板可直接定位
    let stream_type = if detail.dash_video_url.is_some() && detail.dash_audio_url.is_some() {
        "DASH 双流".to_string()
    } else if detail.play_url.is_some() {
        "MP4 单流".to_string()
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
    danmaku_enabled: HookRef<bool>,
    rate_ref: HookRef<f64>,
    detail: &VideoDetailModel,
    danmaku: HookRef<Arc<Mutex<Option<erika::danmaku::DanmakuTimeline>>>>,
    on_play_requested: impl Fn() + Clone + 'static,
    on_qn_change: impl Fn(u64) + Clone + 'static,
    // 分P 切换改走侧栏播放列表 Tab（playlist_panel → switch_page），此参数弃用
    _on_page_change: impl Fn(u64) + Clone + 'static,
    fullscreen: (bool, SetState<bool>),
    ended: (bool, SetState<bool>),
    ever_played: (bool, SetState<bool>),
    on_switch_video: impl Fn(String) + Clone + 'static,
    controls: (bool, SetState<bool>, HookRef<Option<DispatcherTimer>>, HookRef<Option<DispatcherTimer>>),
    diag_float: Element,
    // 弹幕发送（控制栏输入条）：状态 / 发送回调 / 输入回调 / 弹窗开关
    danmaku_send_state: &MutationState<()>,
    on_send_danmaku: impl Fn() + Clone + 'static,
    on_danmaku_typed: impl Fn(String) + Clone + 'static,
    danmaku_input_open: (bool, SetState<bool>),
    // 字幕（控制条菜单）：轨道列表 / 当前选中索引 / 选择回调
    subtitle_tracks: HookRef<Arc<Mutex<Vec<SubtitleTrackModel>>>>,
    subtitle_idx: HookRef<usize>,
    on_subtitle_select: impl Fn(usize) + Clone + 'static,
    // 字幕样式（控制条"⚙ 样式"面板）：当前值 / 调节回调 / 面板开关
    subtitle_style: crate::subtitle_settings::SubtitleStyle,
    on_style_change: impl Fn(crate::subtitle_settings::SubtitleStyle) + Clone + 'static,
    style_open: (bool, SetState<bool>),
    // 弹幕样式（控制条"弹幕样式"面板）：当前值 / 调节回调 / 面板开关
    danmaku_style: crate::danmaku_settings::DanmakuStyle,
    on_danmaku_style_change: impl Fn(crate::danmaku_settings::DanmakuStyle) + Clone + 'static,
    danmaku_style_open: (bool, SetState<bool>),
    // 字幕"自定义颜色"子视图开关
    color_picker_open: (bool, SetState<bool>),
) -> Element {
    let (play_state, set_play) = play;
    let (is_fullscreen, set_fullscreen) = fullscreen;
    let (is_ended, set_ended) = ended;
    let (ever_played, _set_ever_played) = ever_played;
    let (controls_visible, set_controls_visible, controls_hide_timer, controls_exit_delay) = controls;
    let (style_open, set_style_open) = style_open;
    let (color_picker_open, set_color_picker) = color_picker_open;
    let (danmaku_style_open, set_danmaku_style_open) = danmaku_style_open;
    let (danmaku_input_open, set_danmaku_input_open) = danmaku_input_open;
    // 面板合成缩放（DPI）。SwapChainPanel SizeChanged 给 DIP；Erika 的
    // physical_extent 是 swapchain 物理像素尺寸，须乘上缩放才匹配面板实际
    // 像素，否则 backbuffer 小于面板被拉伸（全屏下更明显）。
    let surface_scale = cx.use_ref(1.0f32);
    // 拖拽进度条时的 tooltip 显示位置（ms）。Slider on_value_changed 用户拖拽
    // 时更新 → 重渲染 tooltip；WinUI Slider 自带 tooltip 显示裸秒数（"1234"），
    // 不符合需求，自绘时间点 tooltip 替代。
    let drag_tip_ms = cx.use_state(0u32);
    // 鼠标悬停在进度条上（PointerEntered/Exited）→ 也显示 thumb 时刻 tooltip。
    // hover 时 tooltip 时刻 = LAST_SHOWN_POS（poll 每 500ms 更新的当前播放位置，
    // 随 set2 重渲染刷新）；此 use_state 只负责 hover 显隐切换。
    let slider_hover = cx.use_state(false);
    // 进度条实际宽度（DIP）：Slider on_size_changed 回调。自绘 tooltip 要
    // 跟随 thumb 定位（canvas_left = value/max × 宽度），必须知道宽度。
    let slider_width = cx.use_state(0.0f64);
    let is_playing = play_state.is_playing;
    // 封面 hover（视频未播放时鼠标悬停 → 显示居中播放按钮，同首页卡片效果；
    // 点击封面/按钮 = 播放/继续播放。暂停只能用控制条播放按钮——播放中不显示）。
    let cover_hover = cx.use_state(false);

    let surface = swap_chain_panel()
        .on_mounted({
            let player = player.clone();
            let danmaku = danmaku.clone();
            let scale_ref = surface_scale.clone();
            let hide_timer = controls_hide_timer.clone();
            let set_controls_visible = set_controls_visible.clone();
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
                // 记录面板合成缩放：resize 时把 DIP 换算成物理像素传给 Erika
                //（Erika physical_extent 是 swapchain 物理尺寸）。
                if let Ok((sx, sy)) = panel.composition_scale() {
                    *scale_ref.borrow_mut() = sx;
                    diag_log(&format!("[surface] composition_scale {sx}x{sy}"));
                }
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
                // 常驻控制条自动隐藏检查：挂载即启动，不依赖鼠标移动事件
                //（全屏下鼠标可能不触发 moved，仅靠 moved ensure 会漏）。
                ensure_controls_hide_timer(&hide_timer, set_controls_visible.clone());
                *guard = Some(p);
            }
        })
        .on_resize({
            let player = player.clone();
            let scale_ref = surface_scale.clone();
            move |w, h| {
                let mut guard = player.borrow_mut();
                if let Some(p) = guard.as_mut() {
                    // DIP→物理像素（SizeChanged 给 DIP；Erika 要面板实际物理像素）
                    let sc = *scale_ref.borrow() as f64;
                    let pw = (w * sc).round() as u32;
                    let ph = (h * sc).round() as u32;
                    diag_log(&format!(
                        "[surface] resize DIP {w:.0}x{h:.0} scale {sc:.3} -> {pw}x{ph}"
                    ));
                    p.resize(pw, ph);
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
    let show_play_error = !is_playing && !ever_played && detail.play_error.is_some();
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
    } else if show_play_error {
        // 无播放地址：展示具体原因（网络/风控/权限/登录），比黑屏封面可操作
        vstack((
            text_block("无法播放").font_size(15.0).foreground(Color {
                a: 255,
                r: 0xFF,
                g: 0xFF,
                b: 0xFF,
            }),
            text_block(detail.play_error.as_deref().unwrap_or("未获取到播放地址"))
                .font_size(12.5)
                .foreground(Color {
                    a: 255,
                    r: 0xCC,
                    g: 0xCC,
                    b: 0xCC,
                }),
        ))
        .spacing(8.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center)
        .into()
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
        // 未播放：从未播放 → 封面；已播放过暂停 → Empty（透出最后一帧）。
        // 两种都叠居中 hover 播放按钮（粉色圆环+白三角，同首页卡片）：
        // 点击封面/按钮 = 播放/继续播放。播放中不显示——暂停只能用控制条按钮。
        let base: Element = if ever_played {
            Element::Empty
        } else {
            Image::new_with_uri(&detail.cover)
                .decode_width(480)
                .stretch(Stretch::UniformToFill)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .vertical_alignment(VerticalAlignment::Stretch)
                .into()
        };
        let cover_white = Color {
            a: 255,
            r: 0xFF,
            g: 0xFF,
            b: 0xFF,
        };
        grid((
            base,
            border(
                text_block("▶")
                    .font_size(16.0)
                    .foreground(cover_white)
                    .horizontal_alignment(HorizontalAlignment::Center)
                    .vertical_alignment(VerticalAlignment::Center),
            )
            .background(Color {
                a: 110,
                r: 0xFB,
                g: 0x72,
                b: 0x99,
            })
            .border_brush(BILI_PINK)
            .border_thickness(Thickness::uniform(2.0))
            .corner_radius(24.0)
            .width(48.0)
            .height(48.0)
            .opacity(if cover_hover.0 { 1.0 } else { 0.0 })
            .with_opacity_transition(Duration::from_millis(150))
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center),
        ))
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .on_pointer_entered({
            let set_hover = cover_hover.1.clone();
            move |_| set_hover.call(true)
        })
        .on_pointer_exited({
            let set_hover = cover_hover.1.clone();
            move || set_hover.call(false)
        })
        // 点击封面任意处 = 播放（与播放按钮一致；暂停只能用控制条按钮）
        .on_tapped({
            let on_play_requested = on_play_requested.clone();
            move || on_play_requested()
        })
        .into()
    } else {
        Element::Empty
    };
    let overlay: Element = border(overlay_content)
        .background(Color {
            a: if is_ended || play_state.buffering || show_play_error { 160 } else { 0 },
            r: 0x10,
            g: 0x10,
            b: 0x14,
        })
        .corner_radius(8.0)
        .padding(if is_ended || play_state.buffering || show_play_error { 20.0 } else { 0.0 })
        // 鼠标交互：overlay 盖在 surface 上（透明背景 Border 也参与 hit test），
        // surface 收不到指针事件——这里才是视频区指针事件的接收者。
        // PiliPlus 桌面端逻辑：移动 → 显示 + 刷新交互时间戳（3s 静止自动隐藏）；
        // 离开视频区 → 延迟确认后隐藏（跨界到控制条不闪）。
        .on_pointer_moved({
            let set_visible = set_controls_visible.clone();
            let hide_timer = controls_hide_timer.clone();
            move |info: PointerEventInfo| {
                CONTROLS_LAST_ACTIVE_AT.store(now_ms(), Ordering::Relaxed);
                diag_log_controls_show(info.x, info.y, "overlay");
                set_visible.call(true);
                ensure_controls_hide_timer(&hide_timer, set_visible.clone());
            }
        })
        .on_pointer_exited({
            let set_visible = set_controls_visible.clone();
            let exit_delay = controls_exit_delay.clone();
            move || schedule_controls_exit_delay(&exit_delay, set_visible.clone())
        })
        // 不固定 960x540：播放器区是 Star 列自适应，固定尺寸会溢出被裁。
        // 改为填充播放器区，内容（结束横幅/缓冲提示/封面）在区内居中。
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .into();
    // 视频区左上角叠加诊断小浮窗（用户要求：统计浮窗放视频区左上角）。
    // 固定结构（surface/overlay/control_bar/diag_float 四层始终存在），
    // 不触发 mirror bug。
    // 控制条 + 弹幕输入条：PiliPlus 式浮层，悬浮在视频底部。
    // 显隐与视频区统一（PiliPlus 桌面端逻辑）：移动显示 + 3s 静止自动隐藏 +
    // 离开立即隐藏。is_ended 时始终显示。
    // 半透明黑底贴满视频区宽度（视频窄它也窄）。
    let control_bar_element: Element = border(
        vstack((
            control_bar(
                &play_state,
                set_play.clone(),
                player.clone(),
                danmaku_enabled.clone(),
                rate_ref.clone(),
                detail,
                on_play_requested,
                on_qn_change,
                is_fullscreen,
                set_fullscreen,
                (drag_tip_ms.0, drag_tip_ms.1.clone()),
                (slider_width.0, slider_width.1.clone()),
                (slider_hover.0, slider_hover.1.clone()),
                subtitle_tracks.clone(),
                subtitle_idx.clone(),
                on_subtitle_select,
                (style_open, set_style_open.clone()),
                (danmaku_style_open, set_danmaku_style_open.clone()),
                (danmaku_input_open, set_danmaku_input_open.clone()),
            ),
        ))
        .spacing(8.0),
    )
    .background(Color {
        a: 190,
        r: 0x10,
        g: 0x10,
        b: 0x14,
    })
    .padding(10.0)
    .opacity(if controls_visible || is_ended { 1.0 } else { 0.0 })
    .with_opacity_transition(Duration::from_millis(200))
    // 控制条自身也是热点：移动 → 显示 + 刷新交互时间戳（与视频区共用
    // CONTROLS_LAST_ACTIVE_AT，跨界不闪烁）；离开 → 延迟确认后隐藏。
    // opacity 0 时 WinUI 不参与 hit test，鼠标点会穿透到 overlay 由视频区接管。
    .on_pointer_moved({
        let set_visible = set_controls_visible.clone();
        let hide_timer = controls_hide_timer.clone();
        move |info: PointerEventInfo| {
            CONTROLS_LAST_ACTIVE_AT.store(now_ms(), Ordering::Relaxed);
            diag_log_controls_show(info.x, info.y, "bar");
            set_visible.call(true);
            ensure_controls_hide_timer(&hide_timer, set_visible.clone());
        }
    })
    .on_pointer_exited({
        let set_visible = set_controls_visible.clone();
        let exit_delay = controls_exit_delay.clone();
        move || schedule_controls_exit_delay(&exit_delay, set_visible.clone())
    })
    .into();

    // 样式面板层（第五层）：固定 border 容器 + 内容动态（overlay 同款防
    // mirror bug）。三个面板互斥显示：字幕"自定义颜色"子视图 > 弹幕样式 >
    // 字幕样式；都关时 Empty（透明背景高度 0，不拦截视频区点击）。
    // 打开时在控制条上方（Bottom+margin 110px）展示。
    let style_panel_layer: Element = border(
        if color_picker_open {
            color_picker_view(
                &subtitle_style,
                on_style_change.clone(),
                {
                    let set_color_picker = set_color_picker.clone();
                    move || set_color_picker.call(false)
                },
            )
            .into()
        } else if danmaku_style_open {
            danmaku_style_panel(
                &danmaku_style,
                on_danmaku_style_change.clone(),
                {
                    let set_danmaku_style_open = set_danmaku_style_open.clone();
                    move || set_danmaku_style_open.call(false)
                },
            )
            .into()
        } else if style_open {
            subtitle_style_panel(
                &subtitle_style,
                on_style_change.clone(),
                {
                    let set_style_open = set_style_open.clone();
                    move || set_style_open.call(false)
                },
                {
                    let set_style_open = set_style_open.clone();
                    let set_color_picker = set_color_picker.clone();
                    move || {
                        set_style_open.call(false);
                        set_color_picker.call(true);
                    }
                },
            )
            .into()
        } else {
            Element::Empty
        },
    )
    .background(Color {
        a: 0,
        r: 0,
        g: 0,
        b: 0,
    })
    .horizontal_alignment(HorizontalAlignment::Right)
    .vertical_alignment(VerticalAlignment::Bottom)
    .margin(Thickness {
        left: 0.0,
        top: 0.0,
        right: 12.0,
        bottom: 110.0,
    })
    .into();

    // 发弹幕输入弹窗层：控制条上方浮出输入框（仅开关打开时挂载，Enter 加速键
    // 随弹窗挂载/卸载——关闭时不拦截输入）。发送成功由外层 effect 收起。
    let danmaku_input_layer: Element = border(
        if danmaku_input_open {
            danmaku_input_panel(
                danmaku_send_state,
                on_send_danmaku,
                on_danmaku_typed,
                {
                    let set_open = set_danmaku_input_open.clone();
                    move || set_open.call(false)
                },
            )
            .into()
        } else {
            Element::Empty
        },
    )
    .background(Color {
        a: 0,
        r: 0,
        g: 0,
        b: 0,
    })
    .horizontal_alignment(HorizontalAlignment::Right)
    .vertical_alignment(VerticalAlignment::Bottom)
    .margin(Thickness {
        left: 0.0,
        top: 0.0,
        right: 12.0,
        bottom: 68.0,
    })
    .into();

    // surface 固定结构（surface/overlay/control_bar/diag_float/style_panel 五层
    // 始终存在，不触发 mirror bug）。control_bar 用 Bottom 对齐悬浮在视频底部，
    // 宽度 Stretch 贴满视频区。显式 Stretch 对齐防止 grid 默认 Auto 列把
    // 宽度收缩到内容宽。
    let surface_element: Element = grid((
        surface,
        overlay,
        control_bar_element
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Bottom),
        diag_float
            .horizontal_alignment(HorizontalAlignment::Left)
            .vertical_alignment(VerticalAlignment::Top)
            .margin(8.0),
        style_panel_layer,
        danmaku_input_layer,
    ))
    .horizontal_alignment(HorizontalAlignment::Stretch)
    .vertical_alignment(VerticalAlignment::Stretch)
    .into();

    // 单行 grid rows/columns [Star]：视频区填满。外层也须 Star 列，否则
    // 内层 grid 按内容宽收缩，控制条不会占满视频宽度。
    // 分P 播放列表已移到侧栏"播放列表" Tab（playlist_panel）。
    grid((surface_element,))
        .rows([GridLength::STAR])
        .columns([GridLength::STAR])
        .into()
}

/// 播放结束推荐横幅（叠加在播放器区）
/// 播放结束推荐（四格卡片网格，叠加在播放器区）。
///
/// 竖版卡片（封面+标题+播放量，参考首页 feed_card），2×2 网格——比横条能
/// 展示更多信息、可逐个看；相关视频不足 4 个时自动少列。
fn ended_overlay(
    detail: &VideoDetailModel,
    _set_ended: SetState<bool>,
    on_switch: impl Fn(String) + Clone + 'static,
) -> Element {
    let white = Color {
        a: 255,
        r: 0xFF,
        g: 0xFF,
        b: 0xFF,
    };
    let cards: Vec<Element> = detail
        .related
        .iter()
        .take(4)
        .map({
            let on_switch = on_switch.clone();
            move |item: &RelatedItem| {
                let bvid = item.bvid.clone();
                let on_switch = on_switch.clone();
                let duration = fmt_duration(item.duration_secs);
                // 封面（grid 叠放：图片 + 右下角时长角标）
                let cover: Element = grid((
                    Image::new_with_uri(&item.cover)
                        .decode_width(360)
                        .stretch(Stretch::UniformToFill)
                        .height(96.0)
                        .horizontal_alignment(HorizontalAlignment::Stretch),
                    border(text_block(&duration).font_size(10.0).foreground(white))
                        .background(Color {
                            a: 150,
                            r: 0,
                            g: 0,
                            b: 0,
                        })
                        .corner_radius(4.0)
                        .padding(3.0)
                        .margin(6.0)
                        .horizontal_alignment(HorizontalAlignment::Right)
                        .vertical_alignment(VerticalAlignment::Bottom),
                ))
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .into();
                border(
                    vstack((
                        cover,
                        text_block(&item.title)
                            .font_size(12.0)
                            .wrap()
                            .foreground(white)
                            .horizontal_alignment(HorizontalAlignment::Stretch),
                        caption(format!("{}播放", fmt_count(item.view)))
                            .foreground(TEXT_SECONDARY)
                            .font_size(10.0),
                    ))
                    .spacing(4.0)
                    .padding(8.0)
                    .horizontal_alignment(HorizontalAlignment::Stretch),
                )
                .corner_radius(8.0)
                .background(Color {
                    a: 230,
                    r: 0x14,
                    g: 0x14,
                    b: 0x18,
                })
                .on_tapped(move || on_switch(bvid.clone()))
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .into()
            }
        })
        .collect();
    // 每列最多 2 个 → 2×2 四格；不足时少列
    let cols: Vec<Element> = cards
        .chunks(2)
        .enumerate()
        .map(|(i, chunk)| {
            vstack(chunk.to_vec())
                .spacing(8.0)
                .grid_column(i as i32)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .into()
        })
        .collect();
    let cols_len = cols.len();
    let cards_grid: Element = if cols_len == 0 {
        Element::Empty
    } else {
        grid(cols)
            .columns(std::iter::repeat_n(GridLength::STAR, cols_len))
            .column_spacing(8.0)
            .into()
    };

    border(
        vstack((
            text_block("播放结束，看看这些")
                .font_size(14.0)
                .bold()
                .foreground(white),
            scroll_viewer(cards_grid),
        ))
        .spacing(10.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center),
    )
    .corner_radius(8.0)
    .padding(16.0)
    .background(Color {
        a: 200,
        r: 0x10,
        g: 0x10,
        b: 0x14,
    })
    .horizontal_alignment(HorizontalAlignment::Stretch)
    .vertical_alignment(VerticalAlignment::Stretch)
    .into()
}

/// 播放列表（分P 纵向列表，抄 PiliPlus 播放列表样式）。
///
/// 每行：P号 + 标题 + 时长，当前播放行高亮，点击切换分P。整个列表在
/// scroll_viewer 里滚动，放在侧栏"播放列表" Tab（一级一级分批查看）。
fn playlist_panel(
    pages: &[PageModel],
    current_cid: u64,
    on_page_change: impl Fn(u64) + Clone + 'static,
) -> Element {
    if pages.is_empty() {
        return Element::Empty;
    }
    let white = Color {
        a: 255,
        r: 0xEE,
        g: 0xEE,
        b: 0xEE,
    };
    let rows: Vec<Element> = pages
        .iter()
        .map(|p| {
            let cid = p.cid;
            let selected = current_cid == cid;
            let label = if p.title.is_empty() {
                format!("P{}", p.index)
            } else {
                format!("P{} {}", p.index, p.title)
            };
            let mut row = border(
                hstack((
                    text_block(format!("P{}", p.index))
                        .font_size(12.0)
                        .width(34.0)
                        .foreground(if selected {
                            BILI_PINK
                        } else {
                            TEXT_SECONDARY
                        })
                        .vertical_alignment(VerticalAlignment::Center),
                    text_block(&label)
                        .font_size(12.0)
                        .wrap()
                        .foreground(white)
                        .horizontal_alignment(HorizontalAlignment::Stretch),
                    text_block(fmt_duration(p.duration_secs))
                        .font_size(10.0)
                        .foreground(TEXT_SECONDARY),
                ))
                .spacing(6.0)
                .padding(8.0),
            )
            .corner_radius(6.0);
            if selected {
                row = row.background(Color {
                    a: 255,
                    r: 0x33,
                    g: 0x33,
                    b: 0x3D,
                });
            }
            row.on_tapped({
                let on_page_change = on_page_change.clone();
                move || on_page_change(cid)
            })
            .into()
        })
        .collect();
    scroll_viewer(vstack(rows).spacing(4.0)).into()
}

/// 控制栏：播放/暂停、进度、音量、倍速、弹幕开关、画质、字幕、全屏
#[allow(clippy::too_many_arguments)]
fn control_bar(
    play: &PlayState,
    set_play: SetState<PlayState>,
    player: HookRef<Option<Player>>,
    danmaku_enabled: HookRef<bool>,
    rate_ref: HookRef<f64>,
    detail: &VideoDetailModel,
    on_play_requested: impl Fn() + Clone + 'static,
    on_qn_change: impl Fn(u64) + Clone + 'static,
    is_fullscreen: bool,
    set_fullscreen: SetState<bool>,
    drag_tip: (u32, SetState<u32>),
    slider_width: (f64, SetState<f64>),
    slider_hover: (bool, SetState<bool>),
    subtitle_tracks: HookRef<Arc<Mutex<Vec<SubtitleTrackModel>>>>,
    subtitle_idx: HookRef<usize>,
    on_subtitle_select: impl Fn(usize) + Clone + 'static,
    // 字幕样式面板开关（面板本体在 player_area 的 style_panel_layer）
    style_open: (bool, SetState<bool>),
    // 弹幕样式面板开关（面板本体同样在 style_panel_layer）
    danmaku_style_open: (bool, SetState<bool>),
    // 发弹幕弹窗开关（点击"发弹幕"按钮弹出输入框）
    danmaku_input_open: (bool, SetState<bool>),
) -> Element {
    let is_playing = play.is_playing;
    let rate = play.rate;
    let volume = play.volume;
    let danmaku_on = play.danmaku_on;
    let position = play.position;
    let duration = play.duration;
    let (drag_tip_ms, set_drag_tip) = drag_tip;
    let (slider_w, set_slider_w) = slider_width;
    let (hovering, set_hovering) = slider_hover;
    let (style_open, set_style_open) = style_open;
    let (danmaku_style_open, set_danmaku_style_open) = danmaku_style_open;
    let (danmaku_input_open, set_danmaku_input_open) = danmaku_input_open;
    // 字幕：轨道列表 + 当前选中索引（0=关闭；1..=轨道第 idx-1 项）
    let subtitle_list: Vec<SubtitleTrackModel> =
        subtitle_tracks.borrow().lock().unwrap().clone();
    let subtitle_current = *subtitle_idx.borrow();
    // 按钮 set_play 基于此快照改字段，保留 position/duration——
    // 否则用 PlayState::default() 重建会把进度条/时间归零（整页刷新观感）。
    let play_snapshot = play.clone();

    let pos_text = format!(
        "{} / {}",
        fmt_duration(position as u64),
        fmt_duration(duration as u64)
    );

    // PiliPlus 式控制条布局：grid 三列让整行占满——
    // col0 播放/暂停 | col1 进度条（STAR 弹性占满）| col2 其余控制（靠右）。
    grid((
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
            })
            .grid_column(0),
        // 进度条 cell：Slider + 拖拽时间 tooltip 叠加。WinUI Slider 自带
        // tooltip 显示裸秒数（"1234"），不符合需求——自绘 tooltip 显示时间点
        // （fmt_duration）。tooltip 元素始终存在（opacity 切换，避免 mirror bug），
        // 显示条件 = 距最近一次**用户拖拽** <600ms（LAST_VALUE_AT 只在用户拖拽
        // 时刷新，轮询程序刷新已过滤）。
        {
            let dragging_tip =
                now_ms().saturating_sub(LAST_VALUE_AT.load(Ordering::Relaxed)) < 600;
            // tooltip 时刻：拖拽中 = 用户正在拖的位置（on_value_changed 更新）；
            // 仅 hover（未拖拽）= 当前播放位置（LAST_SHOWN_POS，poll 每 500ms
            // 更新，随 set2 重渲染刷新）→ tooltip 跟随 thumb 显示所在时刻。
            let tip_ms = if dragging_tip {
                drag_tip_ms as u64
            } else {
                LAST_SHOWN_POS.load(Ordering::Relaxed)
            };
            let show_drag_tip = dragging_tip || hovering;
            // thumb 中心 x（DIP）= value/max × 进度条宽度。Slider 轨道自带
            // 左右内边距，thumb 起点略偏，近似定位已够用。TIP_W 是 tooltip
            // 估算宽度（文本+padding），clamp 防 tooltip 越出进度条边界。
            let ratio = if duration > 1.0 {
                ((tip_ms as f64) / (duration * 1000.0)).clamp(0.0, 1.0)
            } else {
                0.0
            };
            const TIP_W: f64 = 52.0;
            let thumb_x = ratio * slider_w;
            let tip_left = (thumb_x - TIP_W / 2.0).clamp(0.0, slider_w.max(TIP_W) - TIP_W);
            // 诊断：tooltip 时刻与定位
            if show_drag_tip {
                crate::diag(format!(
                    "[dragtip] tip_ms={tip_ms} dur_ms={} ratio={ratio:.3} slider_w={slider_w:.1} tip_left={tip_left:.1}",
                    (duration * 1000.0) as u64
                ));
            }
            let drag_tip: Element = border(
                // tip_ms 是毫秒，jiff 版 fmt_duration_ms 直接吃毫秒——
                // 单位错误从源头消除（手写 /1000 转秒曾把 188000ms 显示成 52 小时）
                text_block(fmt_duration_ms(tip_ms))
                    .font_size(11.0)
                    .foreground(Color {
                        a: 255,
                        r: 0xFF,
                        g: 0xFF,
                        b: 0xFF,
                    }),
            )
            .background(Color {
                a: 210,
                r: 0x10,
                g: 0x10,
                b: 0x14,
            })
            .corner_radius(4.0)
            .padding(6.0)
            .opacity(if show_drag_tip { 1.0 } else { 0.0 })
            .with_opacity_transition(Duration::from_millis(120))
            // 定位：margin 相对 grid cell（Slider 同 cell 叠加）。**不能放
            // Canvas**——WinUI Canvas 的 Arrange 用 child.DesiredSize 定位、
            // 忽略子元素 Stretch，Slider 宽度会塌缩成窄条（进度条拖拽失效、
            // 固定在开始位置）。Grid 保留 Stretch，drag_tip 用 margin 偏移
            // 叠在 Slider 上方（负 top 溢出显示，Grid 默认不裁剪）。
            .margin(Thickness {
                left: tip_left,
                top: -40.0,
                right: 0.0,
                bottom: 0.0,
            })
            .horizontal_alignment(HorizontalAlignment::Left)
            .vertical_alignment(VerticalAlignment::Top)
            .into();
            let slider_elem: Element = Slider::new(position)
                .range(0.0, duration.max(1.0))
                    .step(1.0)
                    // 禁用原生 thumb tooltip（"1234" 数字），由自绘 drag_tip
                    // 显示时间点并跟随 thumb
                    .thumb_tooltip_enabled(false)
                    // 布局宽度回调：自绘 tooltip 定位依赖实际宽度
                    .on_size_changed({
                        let set_w = set_slider_w.clone();
                        move |w| set_w.call(w)
                    })
                    // hover 进度条 → 也显示 thumb 时刻 tooltip（与拖拽 tooltip
                    // 同款元素）。时刻由渲染段读 LAST_SHOWN_POS（当前播放位置），
                    // 回调只切换 hovering 触发显隐重渲染。
                    .on_pointer_entered({
                        let set_hovering = set_hovering.clone();
                        move |_ev| set_hovering.call(true)
                    })
                    .on_pointer_exited({
                        let set_hovering = set_hovering.clone();
                        move || set_hovering.call(false)
                    })
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .vertical_alignment(VerticalAlignment::Stretch)
                    .on_value_changed({
                        let set_drag_tip = set_drag_tip.clone();
                        move |v| {
                            let now_ms = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map(|d| d.as_millis() as u64)
                                .unwrap_or(0);
                            let v_ms = (v * 1000.0) as u64;
                            // 程序刷新识别：时间近 或 值与轮询目标一致。
                            // 全屏渲染卡顿致 reconciler 应用 Slider.Value 延迟
                            // >250ms 时，时间戳判定失效、轮询刷新被误判为用户
                            // 拖拽 → 刷新 LAST_VALUE_AT → auto-hide 的 dragging
                            // 恒真 → 控制条播放中永不隐藏。值匹配免疫延迟。
                            let recent_prog = now_ms
                                .saturating_sub(LAST_PROG_UPDATE_AT.load(Ordering::Relaxed))
                                < 250;
                            let matches_prog =
                                v_ms.abs_diff(LAST_PROG_VALUE.load(Ordering::Relaxed)) < 500;
                            if recent_prog || matches_prog {
                                return;
                            }
                            crate::diag(format!(
                                "[drag] v={v:.2}s v_ms={v_ms} recent_prog={recent_prog} matches_prog={matches_prog}"
                            ));
                            LAST_SHOWN_POS.store(v_ms, Ordering::Relaxed);
                            LAST_VALUE_AT.store(now_ms, Ordering::Relaxed);
                            DRAG_ACTIVE.store(true, Ordering::Relaxed);
                            // 更新拖拽 tooltip 显示位置（时间点）
                            set_drag_tip.call(v_ms as u32);
                        }
                    })
                    .into();
            grid((
                slider_elem
                    .grid_row(0)
                    .grid_column(0),
                drag_tip
                    .grid_row(0)
                    .grid_column(0),
            ))
            // 固定高度防 drag_tip（负 top 叠在 Slider 上方）撑高 Grid
            // DesiredSize → 控制条变高。Slider Stretch 填满，drag_tip 溢出
            // 显示（Grid 默认不裁剪），不影响布局。columns=[STAR] 让 Slider
            // 占满 cell 宽度（否则 Auto 列把宽度收缩到内容宽）。
            .columns([GridLength::STAR])
            .height(34.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Stretch)
            .grid_column(1)
        },
        // col2 右侧控制组（时间/倍速/弹幕/音量/画质/全屏，靠右排）
        hstack((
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
                    let rate_ref = rate_ref.clone();
                    move |idx: i32| {
                        if idx >= 0 && let Some(r) = RATES.get(idx as usize) {
                            // 真实源：先写 use_ref（轮询/按钮都从这里读，防止
                            // 500ms 轮询重建把倍速打回 1.0）
                            *rate_ref.borrow_mut() = *r;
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
        // 弹幕开关（接 Erika set_danmaku_enabled；真实源写 use_ref，
        // 供轮询/喂入 effect 读取——否则 500ms 轮询重建会把开关覆盖回开）
        toggle_button("弹幕", danmaku_on).on_checked({
            let player = player.clone();
            let set = set_play.clone();
            let base = play_snapshot.clone();
            let danmaku_enabled = danmaku_enabled.clone();
            move |on| {
                *danmaku_enabled.borrow_mut() = on;
                let mut guard = player.borrow_mut();
                if let Some(p) = guard.as_mut() {
                    p.set_danmaku_enabled(on);
                }
                let mut cur = base.clone();
                cur.danmaku_on = on;
                set.call(cur);
            }
        }),
        // 发弹幕（点击弹出输入框浮层，控制条上方）。与两个样式面板互斥。
        button(if danmaku_input_open {
            "✎ 发弹幕"
        } else {
            "发弹幕"
        })
        .on_click({
            let set_open = set_danmaku_input_open.clone();
            let set_style = set_style_open.clone();
            let set_danmaku_style = set_danmaku_style_open.clone();
            move || {
                set_style.call(false);
                set_danmaku_style.call(false);
                set_open.call(!danmaku_input_open);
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
        // 字幕（PiliPlus 式：关闭 + 轨道列表，AI 字幕已标（AI））
        subtitle_combo(&subtitle_list, subtitle_current, on_subtitle_select),
        // 字幕样式（打开调节面板；无字幕轨道也可先调好，作用于之后选中的字幕）。
        // 与弹幕面板互斥：开字幕面板先关弹幕面板。
        button("⚙ 样式")
            .on_click({
                let set_open = set_style_open.clone();
                let set_danmaku_open = set_danmaku_style_open.clone();
                move || {
                    set_danmaku_open.call(false);
                    set_open.call(!style_open);
                }
            }),
        // 弹幕样式（打开调节面板：字号/透明度/描边/阴影）。与字幕面板互斥。
        button("弹幕样式")
            .on_click({
                let set_open = set_danmaku_style_open.clone();
                let set_style_open = set_style_open.clone();
                move || {
                    set_style_open.call(false);
                    set_open.call(!danmaku_style_open);
                }
            }),
        // 全屏（F 切换 / Esc 退出，按钮文案带快捷键提示）
        button(if is_fullscreen {
            "⤢ 退出全屏 (F / Esc)"
        } else {
            "⛶ 全屏 (F)"
        })
        .on_click({
            let set_fs = set_fullscreen.clone();
            move || toggle_fullscreen(set_fs.clone())
        }),
        ))
        .spacing(10.0)
        .grid_column(2),
    ))
    .columns([GridLength::Auto, GridLength::STAR, GridLength::Auto])
    .column_spacing(10.0)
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

/// 字幕下拉（PiliPlus 式：第一项"关闭字幕"，其后为轨道列表，AI 字幕已标（AI））。
/// 无字幕轨道时禁用（button 文案提示"字幕 无"）。
fn subtitle_combo(
    tracks: &[SubtitleTrackModel],
    current: usize,
    on_subtitle_select: impl Fn(usize) + Clone + 'static,
) -> Element {
    if tracks.is_empty() {
        return button("字幕 无").enabled(false).into();
    }
    let items: Vec<String> = std::iter::once("关闭字幕".to_string())
        .chain(tracks.iter().map(|t| t.lan_doc.clone()))
        .collect();
    ComboBox::new(items)
        .header("字幕")
        .selected_index(current as i32)
        .on_selection_changed({
            let on_subtitle_select = on_subtitle_select.clone();
            move |idx: i32| {
                if idx >= 0 {
                    on_subtitle_select(idx as usize);
                }
            }
        })
        .into()
}

/// 字幕样式面板的一行：标签 + Slider + 数值（字号/描边/阴影/位置共用）。
fn style_slider_row(
    label: &str,
    min: f64,
    max: f64,
    step: f64,
    value: f64,
    format_value: impl Fn(f64) -> String + 'static,
    on_value: impl Fn(f64) + Clone + 'static,
) -> Element {
    hstack((
        text_block(label).font_size(12.0).foreground(TEXT_SECONDARY).width(44.0),
        Slider::new(value)
            .range(min, max)
            .step(step)
            .horizontal()
            .on_value_changed(on_value)
            .width(130.0),
        text_block(format_value(value)).font_size(11.0).width(42.0),
    ))
    .spacing(8.0)
    .vertical_alignment(VerticalAlignment::Center)
    .into()
}

/// 字幕样式调节面板（控制条"⚙ 样式"按钮弹出，视频区右下、控制条上方）：
/// 字号缩放 / 颜色预设 / 描边 / 粗体 / 阴影 / 底部位置。调节即时触发
/// `on_change`（调用方接住：写播放器 + 持久化 + 更新渲染状态）。
#[allow(clippy::too_many_arguments)]
fn subtitle_style_panel(
    style: &crate::subtitle_settings::SubtitleStyle,
    on_change: impl Fn(crate::subtitle_settings::SubtitleStyle) + Clone + 'static,
    on_close: impl Fn() + Clone + 'static,
    on_open_color: impl Fn() + Clone + 'static,
) -> Element {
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
    let color_cells: Vec<Element> = color_presets
        .iter()
        .map(|(rgba, name)| {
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
                Color { a: 255, r: 0x20, g: 0x20, b: 0x20 }
            } else {
                Color { a: 255, r: 0xff, g: 0xff, b: 0xff }
            };
            border(text_block(*name).font_size(11.0).foreground(fg))
                .corner_radius(6.0)
                .background(Color { a: 255, r, g, b })
                .padding(4.0)
                .border_brush(if cur {
                    Color { a: 255, r: 0xFB, g: 0x72, b: 0x99 }
                } else {
                    Color { a: 0, r: 0, g: 0, b: 0 }
                })
                .border_thickness(Thickness::uniform(2.0))
                .on_tapped(move || {
                    let mut s = base.clone();
                    s.primary_color_rgba = target;
                    on_change(s);
                })
                .into()
        })
        .collect();

    border(
        vstack((
            // 标题行：字幕样式 + 关闭按钮
            hstack((
                text_block("字幕样式").font_size(13.0).bold(),
                text_block("").width(120.0),
                button("✕").on_click({
                    let on_close = on_close.clone();
                    move || on_close()
                }),
            ))
            .spacing(4.0)
            .vertical_alignment(VerticalAlignment::Center),
            // 字号（全局缩放）
            style_slider_row(
                "字号",
                0.5,
                2.0,
                0.05,
                style.font_scale,
                |v| format!("{:.0}%", v * 100.0),
                {
                    let on_change = on_change.clone();
                    let base = style.clone();
                    move |v| {
                        let mut s = base.clone();
                        s.font_scale = v;
                        on_change(s);
                    }
                },
            ),
            // 实时预览（字号/颜色/粗体直观反馈；描边/阴影 WinUI TextBlock 难表达）
            {
                let (pr, pg, pb) = (
                    ((style.primary_color_rgba >> 24) & 0xff) as u8,
                    ((style.primary_color_rgba >> 16) & 0xff) as u8,
                    ((style.primary_color_rgba >> 8) & 0xff) as u8,
                );
                let mut preview: windows_reactor::TextBlock = text_block("预览：字幕文字效果")
                    .font_size(14.0 * style.font_scale)
                    .foreground(Color { a: 255, r: pr, g: pg, b: pb });
                if style.bold {
                    preview = preview.bold();
                }
                let preview_el: Element = preview.into();
                preview_el
            },
            // 文本色：预设色块 + 自定义（WinUI ColorPicker 子视图任意选色）
            hstack((
                text_block("颜色").font_size(12.0).foreground(TEXT_SECONDARY).width(44.0),
                hstack(color_cells).spacing(4.0),
                button("自定义…").on_click({
                    let on_open_color = on_open_color.clone();
                    move || on_open_color()
                }),
            ))
            .spacing(8.0),
            // 描边
            style_slider_row(
                "描边",
                0.0,
                8.0,
                0.5,
                style.outline_width,
                |v| format!("{v:.1}"),
                {
                    let on_change = on_change.clone();
                    let base = style.clone();
                    move |v| {
                        let mut s = base.clone();
                        s.outline_width = v;
                        on_change(s);
                    }
                },
            ),
            // 粗体
            hstack((
                text_block("粗体").font_size(12.0).foreground(TEXT_SECONDARY).width(44.0),
                ToggleSwitch::new(style.bold).on_toggled({
                    let on_change = on_change.clone();
                    let base = style.clone();
                    move |on: bool| {
                        let mut s = base.clone();
                        s.bold = on;
                        on_change(s);
                    }
                }),
            ))
            .spacing(8.0)
            .vertical_alignment(VerticalAlignment::Center),
            // 阴影
            style_slider_row(
                "阴影",
                0.0,
                8.0,
                0.5,
                style.shadow_depth,
                |v| format!("{v:.1}"),
                {
                    let on_change = on_change.clone();
                    let base = style.clone();
                    move |v| {
                        let mut s = base.clone();
                        s.shadow_depth = v;
                        on_change(s);
                    }
                },
            ),
            // 底部位置
            style_slider_row(
                "位置",
                0.0,
                240.0,
                4.0,
                style.margin_vertical as f64,
                |v| format!("{v:.0}"),
                {
                    let on_change = on_change.clone();
                    let base = style.clone();
                    move |v| {
                        let mut s = base.clone();
                        s.margin_vertical = v.round() as i32;
                        on_change(s);
                    }
                },
            ),
            // 底部按钮：重置默认 / 关闭
            hstack((
                button("重置").on_click({
                    let on_change = on_change.clone();
                    move || on_change(crate::subtitle_settings::SubtitleStyle::default())
                }),
                button("关闭").on_click({
                    let on_close = on_close.clone();
                    move || on_close()
                }),
            ))
            .spacing(8.0),
        ))
        .spacing(10.0)
        .padding(14.0),
    )
    .corner_radius(10.0)
    .background(POPUP_BG)
    .width(300.0)
    .into()
}

/// 字幕文本色自定义选择子视图（WinUI ColorPicker）：拖动色相/饱和度/明度
/// 或输 HEX 即时应用（字幕实时变色）；"完成/✕"关闭回到样式面板。
/// 弹幕无全局颜色（数据自带）不做选择。回调 tuple 顺序 (a, r, g, b)。
fn color_picker_view(
    style: &crate::subtitle_settings::SubtitleStyle,
    on_change: impl Fn(crate::subtitle_settings::SubtitleStyle) + Clone + 'static,
    on_close: impl Fn() + Clone + 'static,
) -> Element {
    // 当前文本色（0xRRGGBBAA）→ ColorArgb(a,r,g,b)
    let rgba = style.primary_color_rgba;
    let argb = ColorArgb::with_alpha(
        (rgba & 0xff) as u8,
        ((rgba >> 24) & 0xff) as u8,
        ((rgba >> 16) & 0xff) as u8,
        ((rgba >> 8) & 0xff) as u8,
    );
    border(
        vstack((
            hstack((
                text_block("字幕颜色").font_size(13.0).bold(),
                text_block("").width(140.0),
                button("✕").on_click({
                    let on_close = on_close.clone();
                    move || on_close()
                }),
            ))
            .spacing(4.0)
            .vertical_alignment(VerticalAlignment::Center),
            color_picker(argb).on_color_changed({
                let on_change = on_change.clone();
                let base = style.clone();
                move |(a, r, g, b): (u8, u8, u8, u8)| {
                    let mut s = base.clone();
                    s.primary_color_rgba =
                        ((r as u32) << 24) | ((g as u32) << 16) | ((b as u32) << 8) | (a as u32);
                    on_change(s);
                }
            }),
            hstack((
                button("重置").on_click({
                    let on_change = on_change.clone();
                    move || on_change(crate::subtitle_settings::SubtitleStyle::default())
                }),
                button("完成").on_click({
                    let on_close = on_close.clone();
                    move || on_close()
                }),
            ))
            .spacing(8.0),
        ))
        .spacing(10.0)
        .padding(14.0),
    )
    .corner_radius(10.0)
    .background(POPUP_BG)
    .into()
}

/// 弹幕样式调节面板（控制条"弹幕样式"按钮弹出）：字号 / 透明度 / 描边 /
/// 阴影。B站弹幕无全局颜色（每条弹幕颜色由数据自带），样式只覆盖外观。
/// 调节即时触发 `on_change`（调用方接住：写播放器 + 持久化 + 更新渲染状态）。
/// Erika `set_danmaku_config` 增量应用：字号变化 Layout 重建、透明/描边
/// PaintOnly 刷新、相同配置零开销。
fn danmaku_style_panel(
    style: &crate::danmaku_settings::DanmakuStyle,
    on_change: impl Fn(crate::danmaku_settings::DanmakuStyle) + Clone + 'static,
    on_close: impl Fn() + Clone + 'static,
) -> Element {
    // 阴影样式下拉：无/柔和/中等/强（对应 Erika DanmakuShadowStyle code 0-3）
    let shadow_items: Vec<String> = ["无", "柔和", "中等", "强"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let shadow_idx = style.shadow.clamp(0, 3);

    border(
        vstack((
            // 标题行：弹幕样式 + 关闭按钮
            hstack((
                text_block("弹幕样式").font_size(13.0).bold(),
                text_block("").width(140.0),
                button("✕").on_click({
                    let on_close = on_close.clone();
                    move || on_close()
                }),
            ))
            .spacing(4.0)
            .vertical_alignment(VerticalAlignment::Center),
            // 字号（CSS px，Erika 默认 30）
            style_slider_row(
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
                        on_change(s);
                    }
                },
            ),
            // 透明度
            style_slider_row(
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
                        on_change(s);
                    }
                },
            ),
            // 描边
            style_slider_row(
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
                        on_change(s);
                    }
                },
            ),
            // 阴影（无/柔和/中等/强）
            hstack((
                text_block("阴影").font_size(12.0).foreground(TEXT_SECONDARY).width(44.0),
                ComboBox::new(shadow_items)
                    .selected_index(shadow_idx)
                    .on_selection_changed({
                        let on_change = on_change.clone();
                        let base = style.clone();
                        move |idx: i32| {
                            if (0..=3).contains(&idx) {
                                let mut s = base.clone();
                                s.shadow = idx;
                                on_change(s);
                            }
                        }
                    }),
            ))
            .spacing(8.0)
            .vertical_alignment(VerticalAlignment::Center),
            // 底部按钮：重置默认 / 关闭
            hstack((
                button("重置").on_click({
                    let on_change = on_change.clone();
                    move || on_change(crate::danmaku_settings::DanmakuStyle::default())
                }),
                button("关闭").on_click({
                    let on_close = on_close.clone();
                    move || on_close()
                }),
            ))
            .spacing(8.0),
        ))
        .spacing(10.0)
        .padding(14.0),
    )
    .corner_radius(10.0)
    .background(POPUP_BG)
    .width(300.0)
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
                        .decode_width(480)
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
    cx: &mut RenderCx,
    // 是否已登录：未登录时禁用所有账户操作按钮（点赞/投币/收藏/分享/稍后再看/关注），
    // 避免点了才报"未登录"。登录后按钮立即可用。
    logged_in: bool,
    detail: &VideoDetailModel,
    toview_state: &MutationState<()>,
    on_add_toview: impl Fn() + Clone + 'static,
    action_req: &Option<(PlayAction, u32)>,
    action_state: &MutationState<PlayAction>,
    on_action: impl Fn(PlayAction) + Clone + 'static,
    // 互动状态（点赞/投币/收藏按钮灰亮 + 取消点赞）
    has_like: bool,
    has_coin: bool,
    has_fav: bool,
    // 分享面板（本地操作，无需登录）：开关 + 反馈文字 + 回调
    share_open: bool,
    share_feedback: Option<String>,
    on_toggle_share: impl Fn() + Clone + 'static,
    on_share: impl Fn(ShareAction) + Clone + 'static,
    // 收藏到收藏夹（账号联动）：面板开关 + 收藏夹列表 + 状态
    fav_open: bool,
    fav_folders: &[crate::model::FavFolderModel],
    fav_load_state: &MutationState<()>,
    fav_add_state: &MutationState<()>,
    on_toggle_fav: impl Fn() + Clone + 'static,
    on_add_fav: impl Fn(u64) + Clone + 'static,
    on_refresh_fav: impl Fn() + Clone + 'static,
    // 关闭所有浮窗（点击浮窗遮罩时调用；同时关闭收藏/分享）
    on_close_popup: impl Fn() + Clone + 'static,
    // 关注 UP 主（账号联动）
    followed: bool,
    follow_state: &MutationState<()>,
    on_toggle_follow: impl Fn() + Clone + 'static,
) -> (Element, Element) {
    // 浮窗打开瞬间的按钮水平位置（估算 x）：use_ref 缓存，浮窗打开期间按钮
    // 文案变化（如"收藏中…"→"★ 已收藏"）不影响浮窗水平定位（避免跳动）。
    // 浮窗关闭时不清（下次打开会重新记录）。
    let popup_anchor_x = cx.use_ref((0.0f64, 0.0f64)); // (fav_x, share_x)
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
        border(
            Image::new_with_uri(&detail.up_face)
                .decode_width(96) // 显示 36px，全尺寸解码浪费
                .stretch(Stretch::UniformToFill),
        )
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
                // 第二行：发布时间 + 实时在线人数（x/player/online/total）
                caption(format!(
                    "{} 发布 · {} 人正在看",
                    fmt_pubdate(detail.pubdate),
                    fmt_count(detail.online)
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
                MutationState::Loading => "操作中…".to_string(),
                MutationState::Error(e) => err_summary(e),
                _ if followed => "已关注".to_string(),
                _ => "＋ 关注".to_string(),
            });
            if !followed {
                btn_el = btn_el.accent();
            }
            btn_el
                .grid_column(1)
                .horizontal_alignment(HorizontalAlignment::Right)
                .vertical_alignment(VerticalAlignment::Center)
                .enabled(logged_in)
                .on_click({
                    let on = on_toggle_follow.clone();
                    move || on()
                })
        },
    ))
    .columns([GridLength::Auto, GridLength::STAR])
    .horizontal_alignment(HorizontalAlignment::Stretch);

    // 收藏到收藏夹面板（fav_open 时展开在操作栏下方）
    // has_fav（relation 查询已收藏）时按钮文案带"已收藏"，配合下方 accent 高亮
    let fav_btn_label = match fav_add_state {
        MutationState::Loading => "收藏中…".to_string(),
        MutationState::Error(e) => err_summary(e),
        _ if has_fav => format!("★ 已收藏 {}", fmt_count(detail.favorite)),
        _ => format!("⭐ {}", fmt_count(detail.favorite)),
    };
    // 收藏浮窗内容（居中模态显示；参考 PiliPlus showFavBottomSheet + FavPanel）。
    // 打开时由下方 popup_overlay 承载，不再在操作栏下方展开占位区域。
    let fav_popup_content: Element = {
        let mut rows: Vec<Element> = Vec::new();
        rows.push(
            text_block("收藏到收藏夹")
                .font_size(14.0)
                .bold()
                .foreground(TEXT_PRIMARY)
                .into(),
        );
        match fav_load_state {
            MutationState::Loading => {
                rows.push(
                    text_block("加载收藏夹中…")
                        .foreground(TEXT_SECONDARY)
                        .font_size(13.0)
                        .into(),
                );
            }
            MutationState::Error(e) => {
                rows.push(
                    text_block(format!("加载失败: {}", e.trim()))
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
        .background(POPUP_BG)
        .width(240.0) // 固定宽度，浮窗尺寸稳定
        .into()
    };

    // 分享浮窗内容（居中模态显示；参考 PiliPlus actionShareVideo showDialog +
    // SimpleDialog 列表项）。本地操作反馈到浮窗内文字。
    let share_popup_content: Element = {
        let mut rows: Vec<Element> = Vec::new();
        rows.push(
            text_block("分享")
                .font_size(14.0)
                .bold()
                .foreground(TEXT_PRIMARY)
                .into(),
        );
        for (label, act) in [
            ("📋 复制链接", ShareAction::CopyLink),
            ("🕐 精确分享（当前时间）", ShareAction::CopyPrecise),
            ("📄 复制标题+链接", ShareAction::CopyText),
            ("🌐 浏览器打开", ShareAction::OpenBrowser),
        ] {
            rows.push(
                button(label)
                    .font_size(13.0)
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .on_click({
                        let on = on_share.clone();
                        move || on(act)
                    })
                    .into(),
            );
        }
        if let Some(fb) = share_feedback {
            rows.push(
                text_block(&fb)
                    .foreground(TEXT_SECONDARY)
                    .font_size(12.0)
                    .into(),
            );
        }
        border(
            vstack(rows)
                .spacing(8.0)
                .padding(12.0)
                .horizontal_alignment(HorizontalAlignment::Stretch),
        )
        .corner_radius(8.0)
        .background(POPUP_BG)
        .width(240.0) // 固定宽度，浮窗尺寸稳定
        .into()
    };

    // ---- 浮窗层：锚定在收藏/分享按钮上方的浮窗 + 点击关闭遮罩 ----
    // 旧实现是全屏居中模态（透明 CARD_BG → "寂寞"空窗）。改为：浮窗内容
    // 不透明底板（POPUP_BG），Bottom 对齐到 info_section 底部 + margin_bottom
    // 使浮窗底贴在按钮上方（高度自适应向上展开，溢出到视频区由 Grid 不裁剪
    // 承载）；遮罩负 margin 扩大覆盖到上方视频区，点击关闭。浮窗与遮罩都在
    // 同一 grid：遮罩(z 中) 高于操作栏、浮窗(z 高) 高于遮罩可交互。
    let popup_mask: Element = if share_open || fav_open {
        // 遮罩用 Border + on_tapped，不用 Button：WinUI Button 有 PointerOver
        // 视觉状态，鼠标移到遮罩（浮窗外视频区）会整体变亮；Border 无 hover
        // 效果，点击关闭由 Tapped 事件承担。
        border(Element::Empty)
            .background(Color {
                a: 60,
                r: 0x00,
                g: 0x00,
                b: 0x00,
            })
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Stretch)
            .on_tapped({
                let on_close = on_close_popup.clone();
                move || on_close()
            })
            .into()
    } else {
        Element::Empty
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
    let fav_floating: Element = if fav_open {
        fav_popup_content
            .vertical_alignment(VerticalAlignment::Bottom)
            .horizontal_alignment(HorizontalAlignment::Left)
            .margin(Thickness {
                // 打开瞬间缓存的按钮 x（见按钮 on_click），避免收藏状态文案
                // 变化（"收藏中…"→"★ 已收藏"）导致浮窗水平跳动
                left: popup_anchor_x.borrow().0,
                top: 0.0,
                right: 0.0,
                bottom: popup_anchor_bottom,
            })
            .into()
    } else {
        Element::Empty
    };
    let share_floating: Element = if share_open {
        share_popup_content
            .vertical_alignment(VerticalAlignment::Bottom)
            .horizontal_alignment(HorizontalAlignment::Left)
            .margin(Thickness {
                left: popup_anchor_x.borrow().1,
                top: 0.0,
                right: 0.0,
                bottom: popup_anchor_bottom,
            })
            .into()
    } else {
        Element::Empty
    };

    let action_bar: Element = grid((
        vstack((
            up_row,
        hstack((
            // 点赞：has_like（relation 查询）→ accent 高亮；点击 toggle（取消赞）
            {
                let mut like_btn = button(action_btn_label(
                    PlayAction::Like,
                    action_req,
                    action_state,
                    format!("👍 {}", fmt_count(detail.like)),
                ));
                if has_like {
                    like_btn = like_btn.accent();
                }
                like_btn
                    .enabled(logged_in)
                    .on_click({
                        let on = on_action.clone();
                        move || on(PlayAction::Like)
                    })
            },
            // 投币：has_coin → accent 高亮（已投过币）
            {
                let mut coin_btn = button(action_btn_label(
                    PlayAction::Coin,
                    action_req,
                    action_state,
                    format!("投币 {}", fmt_count(detail.coin)),
                ));
                if has_coin {
                    coin_btn = coin_btn.accent();
                }
                coin_btn
                    .enabled(logged_in)
                    .on_click({
                        let on = on_action.clone();
                        move || on(PlayAction::Coin)
                    })
            },
            // 收藏到收藏夹：点击展开面板选收藏夹（真实接口 VideoFavoriteParams）
            {
                let mut fav_btn = button(fav_btn_label);
                if has_fav {
                    fav_btn = fav_btn.accent();
                }
                fav_btn
                    .enabled(logged_in)
                    .on_click({
                        let anchor = popup_anchor_x.clone();
                        let on = on_toggle_fav.clone();
                        let fx = cur_fav_x;
                        move || {
                            anchor.borrow_mut().0 = fx;
                            on()
                        }
                    })
            },
            // 分享：本地弹窗（复制链接/精确分享/浏览器打开），无需登录
            button(if share_open {
                "分享 ▾".to_string()
            } else {
                format!("🔗 {}", fmt_count(detail.share))
            })
            .on_click({
                let anchor = popup_anchor_x.clone();
                let on = on_toggle_share.clone();
                let sx = cur_share_x;
                move || {
                    anchor.borrow_mut().1 = sx;
                    on()
                }
            }),
            // 稍后再看：真实接口（historytoview add_toview）；mutation 状态反馈
            button(match toview_state {
                MutationState::Loading => "稍后再看…".to_string(),
                MutationState::Success(_) => "✓ 已加入".to_string(),
                MutationState::Error(e) => err_summary(e),
                _ => "📌 稍后再看".to_string(),
            })
            .enabled(logged_in)
            .on_click(move || on_add_toview()),
        ))
        .spacing(8.0),
        // 简介：固定高度 + 内部滚动。简介特别长时不撑爆左列 → 视频区域始终固定
        // （PlayArea 在 grid Star 行，简介在 Auto 行；Auto 行高度锁死就不会挤压播放器）。
        border(
            scroll_viewer(
                text_block(if detail.desc.is_empty() {
                    "该视频暂无简介"
                } else {
                    &detail.desc
                })
                .wrap()
                // 鼠标选中复制（WinUI IsTextSelectionEnabled）
                .selectable()
                .foreground(TEXT_PRIMARY)
                .font_size(13.0)
                .horizontal_alignment(HorizontalAlignment::Stretch),
            )
            .height(DESC_AREA_HEIGHT)
            .vertical_scroll_bar_visibility(ScrollBarVisibility::Auto),
        )
        .corner_radius(8.0)
        .background(CARD_BG)
        .padding(12.0)
        .horizontal_alignment(HorizontalAlignment::Stretch),
        ))
        .spacing(12.0)
        .horizontal_alignment(HorizontalAlignment::Stretch),
    ))
    .rows([GridLength::STAR])
    .columns([GridLength::STAR])
    .into();

    // 浮窗层：grid_row_span(2) 覆盖整个左列（视频 + 操作栏）。遮罩填满点击
    // 关闭；浮窗 Bottom 对齐左列底部锚定按钮上方。z：浮窗 > 遮罩 > 视频/操作栏。
    // 必须放左列顶层：在 info_section（INFO_AREA_H 高）内 Bottom 对齐 + 大
    // margin_bottom 时，Arrange 可用高度只剩 INFO_AREA_H - margin_bottom = 40px，
    // 浮窗被压到只剩标题（用户反馈的现象）；左列顶层可用空间是整个左列。
    let popup_layer: Element = if share_open || fav_open {
        let content: Element = if fav_open {
            fav_floating
        } else {
            share_floating
        };
        grid((
            popup_mask,
            content,
        ))
        .rows([GridLength::STAR])
        .columns([GridLength::STAR])
        .into()
    } else {
        Element::Empty
    };

    (action_bar, popup_layer)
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

/// 账号操作按钮文字：按 mutation 状态 + 当前请求动作给出反馈。
/// 三个操作共享一个 mutation，用 req 里的动作类型区分当前在操作哪个。
/// 参考 PiliPlus ActionItem：成功**不**把按钮换成"完成"文字——保持图标+计数，
/// 高亮（accent）由 has_like/has_coin 状态驱动；只短暂显示"操作中…"。
fn action_btn_label(
    action: PlayAction,
    req: &Option<(PlayAction, u32)>,
    state: &MutationState<PlayAction>,
    idle: String,
) -> String {
    let current = req.as_ref().map(|(a, _)| *a) == Some(action);
    match state {
        MutationState::Loading if current => "操作中…".to_string(),
        MutationState::Error(e) if current => err_summary(e),
        _ => idle,
    }
}

/// 操作失败摘要（按钮宽度有限，取错误前缀 + 省略号）。
/// 不再用"失败（未登录）"这种固定误导文案——未登录时按钮已禁用，
/// 走到 Error 的都是"已登录但请求被拒"（如 B 站 -403 风控），如实显示原因。
fn err_summary(e: &str) -> String {
    let trimmed = e.trim();
    if trimmed.is_empty() {
        "失败".to_string()
    } else {
        let head: String = trimmed.chars().take(6).collect();
        format!("失败({head}…)")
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

/// 右侧 tab 面板：相关视频 / 评论 左右切换。tab 头 + 内容容器填满右列高度。
fn side_panel(
    active: u32,
    on_select: impl Fn(u32) + Clone + 'static,
    related: &[RelatedItem],
    on_switch: impl Fn(String) + Clone + 'static,
    comments: &[CommentItem],
    total: u64,
    error: Option<String>,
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
    // 播放列表（分P）：见 playlist_panel
    pages: &[PageModel],
    current_cid: u64,
    on_page_change: impl Fn(u64) + Clone + 'static,
) -> Element {
    let content: Element = if active == 0 {
        related_list(related, on_switch)
    } else if active == 1 {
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
    } else {
        playlist_panel(pages, current_cid, on_page_change)
    };
    // tab 头 Auto 行 + 内容 Star 行：内容填满右列剩余高度。
    // 不能用 vstack——StackPanel 主轴不拉伸，tab 内容高度会塌缩/溢出。
    grid((
        hstack((
            tab_button("相关视频", active == 0, 0, on_select.clone()),
            tab_button("评论", active == 1, 1, on_select.clone()),
            tab_button("播放列表", active == 2, 2, on_select.clone()),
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
    error: Option<String>,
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
        text_block(match &error {
            // 显示具体原因（如"评论功能已关闭"/网络错误），不再笼统报失败
            Some(e) => format!("评论加载失败：{}", err_summary(e)),
            None => "暂无评论".to_string(),
        })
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
        // 宽度撑满右列：scroll_viewer 内 vstack 默认宽度=内容，长评论的
        // text_block 因无界宽度不换行，撑出屏幕（用户反馈"字跑到屏幕外"）。
        .horizontal_alignment(HorizontalAlignment::Stretch)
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
    // 楼中楼切换按钮：只有存在回复才显示（"X 条回复"/"收起回复"）。无回复时
    // 只保留右侧"回复"按钮——避免两个"回复"按钮并列混淆（用户反馈）。
    let toggle_btn: Element = if c.reply_count > 0 {
        let label = if is_expanded {
            "收起回复".to_string()
        } else {
            format!("{} 条回复", fmt_count(c.reply_count.max(0) as u64))
        };
        button(label)
            .subtle()
            .on_click({
                let on_toggle = on_toggle.clone();
                move || on_toggle(rpid)
            })
            .into()
    } else {
        Element::Empty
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
    // 头像列固定（Auto）+ 文本列星号（STAR 有界宽 → message text_block 的
    // wrap 生效）。不能用 hstack：hstack 内 vstack 宽度=内容，text_block 无界
    // 宽不换行、长评论撑到屏幕外/被截断（用户反馈）。
    grid((
        Image::new_with_uri(&c.avatar)
            .decode_width(96) // 显示 28px，全尺寸解码浪费 100 倍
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
                toggle_btn,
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
        .grid_column(1),
    ))
    .columns([GridLength::Auto, GridLength::STAR])
    .column_spacing(6.0)
    .horizontal_alignment(HorizontalAlignment::Stretch)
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
    // 头像列固定（Auto）+ 文本列星号（STAR 有界宽 → message wrap 生效，同上）。
    vstack((
        grid((
            Image::new_with_uri(&r.avatar)
                .decode_width(96) // 显示 24px，全尺寸解码浪费 100 倍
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
            .grid_column(1),
        ))
        .columns([GridLength::Auto, GridLength::STAR])
        .column_spacing(6.0)
        .horizontal_alignment(HorizontalAlignment::Stretch),
        reply_box,
    ))
    .margin(Thickness {
        left: 36.0,
        top: 0.0,
        right: 0.0,
        bottom: 0.0,
    })
    .horizontal_alignment(HorizontalAlignment::Stretch)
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

/// 发弹幕弹窗输入：输入框 + 发送/取消（浮在控制条上方）。
/// Enter 发送：accelerator 挂在弹窗 border 上，仅弹窗挂载（打开）时生效，
/// 关闭即卸载不拦截其他输入。发送成功后外层 effect 收起弹窗。
fn danmaku_input_panel(
    send_state: &MutationState<()>,
    on_send: impl Fn() + Clone + 'static,
    on_typed: impl Fn(String) + Clone + 'static,
    on_cancel: impl Fn() + Clone + 'static,
) -> Element {
    let btn_text = match send_state {
        MutationState::Loading => "发送中…".to_string(),
        MutationState::Error(_) => "发送失败，重试".to_string(),
        _ => "发送".to_string(),
    };
    border(
        hstack((
            text_box(String::new())
                .placeholder_text("发个友善的弹幕见证当下…")
                .on_text_changed({
                    let on_typed = on_typed.clone();
                    move |s: String| on_typed(s)
                })
                .width(320.0),
            button(btn_text)
                .on_click({
                    let on_send = on_send.clone();
                    move || on_send()
                })
                .enabled(!matches!(send_state, MutationState::Loading)),
            button("取消").subtle().on_click({
                let on_cancel = on_cancel.clone();
                move || on_cancel()
            }),
        ))
        .spacing(8.0)
        .padding(10.0),
    )
    .background(Color {
        a: 235,
        r: 0x1a,
        g: 0x1c,
        b: 0x22,
    })
    .corner_radius(6.0)
    .keyboard_accelerator(KeyboardAccelerator::new(
        VirtualKey::Enter,
        VirtualKeyModifiers::None,
        {
            let on_send = on_send.clone();
            move || on_send()
        },
    ))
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

/// 当前时间戳（ms）
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 全屏/控制条/渲染尺寸诊断日志（追加写临时文件；每次测试前清空，
/// 用于定位"全屏播放闪一下后视频只占左上角（L 型空白）"与"控制条
/// 全屏下常态显示"两个问题的根因）。
fn diag_log(msg: &str) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(std::env::temp_dir().join("bili-rs-fullscreen.log"))
    {
        let _ = writeln!(f, "{}", msg);
    }
}

/// 控制条"最后交互"时间戳（ms）：视频区/控制条的 pointer_moved 刷新。
static CONTROLS_LAST_ACTIVE_AT: AtomicU64 = AtomicU64::new(0);
/// 控制条"显示"日志节流（moved 高频触发，1s 内只记一条）
static DIAG_LAST_SHOW_LOG: AtomicU64 = AtomicU64::new(0);

/// 记录一次控制条显示事件（节流 1s）。日志带指针坐标与触发来源（overlay/
/// bar），用于确认"静止后自动隐藏"链路：moved 是否在鼠标静止时也持续触发、
/// 坐标是否原地跳动（→ reconciler 重建重投递而非真实移动）。
fn diag_log_controls_show(x: f64, y: f64, src: &str) {
    let now = now_ms();
    let last = DIAG_LAST_SHOW_LOG.swap(now, Ordering::Relaxed);
    if now.saturating_sub(last) > 1_000 {
        diag_log(&format!(
            "[controls] show (idle_since {}ms) at {x:.0},{y:.0} from {src}",
            now.saturating_sub(CONTROLS_LAST_ACTIVE_AT.load(Ordering::Relaxed))
        ));
    }
}

/// 启动控制条自动隐藏检查（若未在跑）。每 1s 判定一次"静止超 3s"：
/// 距最后一次交互 <3s（鼠标在动）或正在拖进度条 → 保持显示，下个周期再查；
/// 否则（静止无交互）→ 隐藏。对应 PiliPlus showControlDuration=3s 行为——
/// 鼠标停下控制条就消失（不挡画面），再动又出现。1s 周期比 3s 周期响应更
/// 及时（静止后最多滞后 1s 隐藏）。timer 常驻：surface 挂载即启动，不依赖
/// 鼠标移动事件（全屏下鼠标可能不触发 moved，仅靠 moved ensure 会漏）。
fn ensure_controls_hide_timer(
    timer_ref: &HookRef<Option<DispatcherTimer>>,
    set_visible: SetState<bool>,
) {
    if timer_ref.borrow().is_some() {
        return;
    }
    if let Ok(t) = DispatcherTimer::new(Duration::from_millis(1000), move || {
        let now = now_ms();
        let last = CONTROLS_LAST_ACTIVE_AT.load(Ordering::Relaxed);
        // 拖进度条中不自动隐藏（PiliPlus isSeeking 保护）。LAST_VALUE_AT 仅
        // 用户真实拖拽刷新（轮询程序刷新的 ValueChanged 被时间戳过滤掉）
        let dragging = now.saturating_sub(LAST_VALUE_AT.load(Ordering::Relaxed)) < 1200;
        // 诊断：每次 tick 记录判定输入，确认全屏下 auto-hide 为何不触发
        //（idle 一直 <3000 = moved 持续；dragging=true = 轮询刷新误判为拖拽）。
        diag_log(&format!(
            "[controls] tick idle={}ms dragging={dragging} value_age={}ms",
            now.saturating_sub(last),
            now.saturating_sub(LAST_VALUE_AT.load(Ordering::Relaxed))
        ));
        if now.saturating_sub(last) < 3000 || dragging {
            return; // 期间有交互或在拖 → 下个周期再查
        }
        diag_log(&format!(
            "[controls] auto-hide idle={}ms",
            now.saturating_sub(last)
        ));
        set_visible.call(false);
    }) {
        *timer_ref.borrow_mut() = Some(t);
    }
}

/// 鼠标离开视频区/控制条：200ms 延迟确认——若期间无新交互（鼠标没落到
/// 另一热点，CONTROLS_LAST_ACTIVE_AT 未刷新），才真正隐藏。跨界
/// （视频区↔控制条）几 ms 内不算离开，避免闪烁。
fn schedule_controls_exit_delay(
    delay_ref: &HookRef<Option<DispatcherTimer>>,
    set_visible: SetState<bool>,
) {
    if let Ok(t) = DispatcherTimer::new_one_shot(Duration::from_millis(200), move || {
        let now = now_ms();
        let idle = now.saturating_sub(CONTROLS_LAST_ACTIVE_AT.load(Ordering::Relaxed));
        if idle >= 200 {
            diag_log(&format!("[controls] exit-hide idle={idle}ms"));
            set_visible.call(false);
        }
    }) {
        *delay_ref.borrow_mut() = Some(t);
    }
}

/// 把全屏 presenter 应用到**播放窗口自身**（PLAYER_WINDOW 槽里的 host），
/// 而非全局 set_presenter——后者作用于 with_active_host（可能是主窗口），
/// 点全屏会让主窗口变全屏弹到最前、覆盖在播放窗口上面（"主窗口突然
/// 覆盖视频窗口"）。
fn apply_player_presenter(kind: PresenterKind) {
    PLAYER_WINDOW.with(|slot| {
        if let Some(h) = slot.borrow().as_ref() {
            h.apply_presenter(kind);
        }
    });
}

/// 全屏切换（全屏按钮 / F 键共用）：翻转镜像并同步 presenter。
/// 用 load/store 翻转而非 swap(true)——旧实现 swap(true) 会把镜像锁死为
/// true，第二次按 F 后 next 恒为 false，无法再进入全屏。
fn toggle_fullscreen(set_fs: SetState<bool>) {
    let next = !FULLSCREEN_ON.load(Ordering::Relaxed);
    FULLSCREEN_ON.store(next, Ordering::Relaxed);
    diag_log(&format!(
        "[fullscreen] toggle -> {next} ({}ms)",
        now_ms()
    ));
    apply_player_presenter(if next {
        PresenterKind::FullScreen
    } else {
        PresenterKind::Default
    });
    set_fs.call(next);
}

/// 退出全屏（ESC 键）：仅在全屏时生效，其余情况忽略
fn exit_fullscreen(set_fs: SetState<bool>) {
    if FULLSCREEN_ON.swap(false, Ordering::Relaxed) {
        diag_log(&format!("[fullscreen] exit -> false ({}ms)", now_ms()));
        apply_player_presenter(PresenterKind::Default);
        set_fs.call(false);
    }
}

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
/// 最近一次 seek 的时间戳（ms）与目标（ms）。seek 后 shown_pos 据此锁定显示。
static LAST_SEEK_AT: AtomicU64 = AtomicU64::new(0);
static LAST_SEEK_TARGET: AtomicU64 = AtomicU64::new(0);
