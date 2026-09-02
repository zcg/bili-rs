//! 独立播放窗口（专用 UI 线程）
//!
//! 主窗口点卡片 → `run_thread_window_render` 在独立线程开播放窗口。
//! 播放器渲染（Erika present）与控制 UI 全部独占该线程，主窗口的
//! 拖拽/滚动/输入不再被播放渲染拖累（卡顿根治）。

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows_reactor::*;

use crate::model::{
    CommentItem, PageModel, RelatedItem, SubtitleTrackModel, VideoDetailModel, fmt_count,
    fmt_duration, fmt_duration_ms,
};
use crate::player::{NetworkDiag, Player};
use crate::service;

#[allow(non_snake_case)]
fn BILI_PINK() -> Color {
    crate::theme::accent()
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
    // 当前期望详情的 bvid（防陈旧响应写回）：拉详情 fire 无 generation 机制，
    // 快速连点相关视频 B→C 时 B 的慢响应晚到会把 C 的详情覆盖成 B 的
    //（标题/相关视频错位）。fire 闭包写回前与它比对，过期即丢弃。
    let expected_bvid = cx.use_ref(Arc::new(Mutex::new(bvid.0.clone())));
    let detail_error = cx.use_state(false);
    let (detail_mutation, detail_trigger) = cx.use_mutation::<()>();
    // use_reducer（Updater）：函数式更新——弹幕加载完成等场景需保留 prev
    //（position/duration），SetState 只能整值替换、无 getter 读当前值。
    let play_state = cx.use_reducer(PlayState::default());
    // 弹幕开关真实源（use_ref）：播放轮询 effect 每 500ms 用快照重建
    // play_state，若硬编码 danmaku_on: true 会覆盖用户 toggle（"弹幕消失
    // 一下又重新出现"）。toggle 写这里，轮询/喂入 effect 从这里读。
    let danmaku_enabled = cx.use_ref(true);
    // 倍速真实源（use_ref）：与弹幕开关同理——轮询每 500ms 用
    // PlayState::default() 重建会覆盖 rate（回 1.0，按钮跳回"1.00x"）。
    // 倍速选择写这里，轮询重建/同步从这里读。
    let rate_ref = cx.use_ref(1.0f64);
    let play_timer = cx.use_ref::<Option<DispatcherTimer>>(None);
    // 一次性定时器注册表：**容量上限 + 淘汰最旧**（防缓慢内存泄漏——
    // 之前只 push 从不清理：每次 open/画质切换一个 DispatcherTimer 连同
    // 闭包捕获（HookRef/Player clone、弹幕 timeline、PlayState）常驻。
    // 这些一次性 timer 100ms 后必然完成，留最近 16 个足够（超时器完成
    // 后再 Drop 无害）；被淘汰的旧 timer 立即释放闭包捕获。
    let one_shot_timers = cx.use_ref(Arc::new(Mutex::new(Vec::<(u64, DispatcherTimer)>::new())));
    // 画质切换请求（非 0 执行）
    let switch_qn = cx.use_state(0u64);
    // 画质"自动"模式（实时源，ABR 升降档的依据）：**由用户显式选择，绝不
    // 默认开启**（用户定规 2026-08-29：选固定档位就绝不自动降级，"自动"
    // 必须自己选）。初始值跟随设置页画质偏好：偏好=「自动」→ ABR 生效；
    // 偏好=固定档 → 只按偏好播，饥饿仅换源/暂停提示。播放器画质菜单可
    // 临时切换（选"自动"或具体档位），不改设置页偏好。
    let auto_qn = cx.use_ref(crate::playback_pref::is_auto());
    // 画质/分P 切换过渡提示（"正在切换画质…"）：切档时设置、open 完成清除。
    // 切档黑屏/缓冲期给用户明确反馈（用户要求），避免"只看到黑屏"。
    let switch_notice = cx.use_state(None::<String>);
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
    // 饥饿换源专用游标：与 self-heal 的 retry_index 解耦。此前两路共用同一
    // 游标且只增不减——饥饿换源几次就把候选链游标推进到尽头，真·源失败
    // （state=Error）触发 self-heal 时 `sources.get(idx)` 为 None 直接
    // `heal_exhausted`，哪怕本应从第一跳重开也错过（"真断流却无源可换"）。
    // 两路各自维护游标后，互不吃掉对方候选，且同 tick 内不再连续 ++ 跳过候选。
    let starve_index = cx.use_ref(Arc::new(AtomicUsize::new(0)));
    // 自愈候选耗尽标志：耗尽后 poll 不再每 500ms 重复执行耗尽分支（重复
    // diag + PlayState 打回 Default = 进度/时长 0↔实际值来回闪的"UI 鬼畜"）。
    // 完整重开（open-effect 重新登记候选链）时清零。
    let heal_exhausted = cx.use_ref(Arc::new(AtomicBool::new(false)));
    // ===== 空降助手（SponsorBlock）=====
    // 片段列表（后台拉取）/ 跳过 Toast（文本+时刻，3s 自动消失）/
    // "跳过一次"已消费 UUID / 手动跳过按钮当前激活片段（uuid,start,end,标签）
    let sb_segments = cx.use_ref(Arc::new(Mutex::new(Vec::<bpi_rs::sponsorblock::SegmentItem>::new())));
    let sb_toast = cx.use_state(None::<(String, std::time::Instant)>);
    let sb_skipped_once = cx.use_ref(Arc::new(Mutex::new(std::collections::HashSet::<String>::new())));
    let sb_manual = cx.use_ref(Arc::new(Mutex::new(None::<(String, f64, f64, String)>)));
    // 弱网自适应（ABR）状态：连续饥饿/充裕 tick 计数（500ms poll 累计）/
    // 上次升降档时刻(ms)。"自动"模式（auto_qn，默认开）下：供给速度持续低于
    // 当前画质需求（×1.15 容差）4s → 自动降一档续播；带宽充裕（≥需求×1.6）
    // 持续 10s → 自动升一档。调整后 30s 冷却。用户手动选具体档位退出自动。
    let abr_ticks = cx.use_ref(Arc::new(AtomicU32::new(0)));
    let abr_last_downshift_ms = cx.use_ref(Arc::new(AtomicU64::new(0)));
    // 卡死保护状态：播放中位置冻结累计 tick / 上次位置(ms) / 上次重开时刻(ms)。
    // 位置冻结且网络供给≈0 持续 15s → 触发一次重开（重建 demux 与连接：
    // 网络抖动恢复后立即续播，不必等 Erika 60s body 超时）；重开后 30s 冷却。
    let stall_ticks = cx.use_ref(Arc::new(AtomicU32::new(0)));
    let stall_last_pos_ms = cx.use_ref(Arc::new(AtomicU64::new(u64::MAX)));
    let stall_last_reopen_ms = cx.use_ref(Arc::new(AtomicU64::new(0)));
    // —— 饥饿暂停（网络不足时明确告知并停播，用户指定行为）——
    // 一卡一卡 = 供给持续低于解码消费（缓冲饥饿），位置仍在走，卡死保护
    // 管不到。持续饥饿 3s → 暂停 + 说明原因；供给恢复 5s → 自动清提示。
    let starve_ticks = cx.use_ref(Arc::new(AtomicU32::new(0)));
    // 起播缓冲门槛兜底放行时刻（ms；0 = 未拦截）：刚开播窗口 <1MB 时先
    // preload 再播，8s 内无论攒够与否强制放行（极慢源宁可早播不无限等）
    let start_gate_deadline_ms = cx.use_ref(Arc::new(AtomicU64::new(0)));
    let net_notice_active = cx.use_ref(Arc::new(AtomicBool::new(false)));
    let healthy_ticks = cx.use_ref(Arc::new(AtomicU32::new(0)));
    // 连续播放时长（tick 计数）：启动/换源后的缓冲爬坡期不判饥饿
    let playing_run_ticks = cx.use_ref(Arc::new(AtomicU32::new(0)));
    // ABR 降档专用「累计播放」计数（tick）。与 playing_run_ticks 的关键区别：
    // **不因卡顿/暂停清零**。慢网下播放会被缓冲耗尽反复打断，连续计数永远
    // 达不到阈值 → ABR 永不降档 → 持续"放一点卡一下"的死循环（2026-09-01
    // 用户实测：供给 33~95KB/s < 需求 182KB/s，diag 里一条 [abr] 降档都没有）。
    // 仅在降档/换源/换视频时清零。
    let abr_played_ticks = cx.use_ref(Arc::new(AtomicU32::new(0)));
    // 当前源打开时刻 + 老化轮换标记：源存活 ≥45s 且缓冲收缩 → 抢在它被
    // CDN 掐死之前主动换源（实测源寿命 13~70s 不定，被动等 Error 必卡顿）
    let source_opened_at_ms = cx.use_ref(Arc::new(AtomicU64::new(0)));
    let age_rotated = cx.use_ref(Arc::new(AtomicBool::new(false)));
    // 最近一次有效播放位置（ms）：每 tick 播放中记录（见下方 pos 采集处）。
    // self-heal 进入 Error 时 Erika 已把 media_time 清零，`p.position()` 返回 0，
    // 若直接用它会把续播目标记成 0 → 换源后从 0 重播（"重新播放/进度归零"根因
    // 之一）。用本值作为换源续播回退点才是用户真实位置。
    let last_good_pos_ms = cx.use_ref(Arc::new(AtomicU64::new(0)));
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
    // 评论游标（PiliPlus /wbi/main 游标式分页）：next_offset + 是否到底 +
    // 拉取触发序号。无限滚动/切排序/发送后刷新都通过 seq+1 触发重新拉取。
    let comment_cursor = cx.use_ref(Arc::new(Mutex::new(None::<String>)));
    let comment_is_end = cx.use_ref(Arc::new(AtomicBool::new(false)));
    let comment_fetch_seq = cx.use_state(0u64);
    // 评论排序：0=热度（默认，like）｜1=时间（官方时序，最新在前）
    let comment_sort = cx.use_state(0u32);
    let comment_total = cx.use_ref(Arc::new(Mutex::new(0u64)));
    // 加载失败标记（后台线程写入，须 Arc<Mutex> 而非 SetState）
    let comment_error = cx.use_ref(Arc::new(Mutex::new(None::<String>)));
    let (comment_mutation, comment_trigger) = cx.use_mutation::<()>();
    // ===== 楼中楼下钻视图（PiliPlus/官方客户端同款交互）=====
    // 点"查看 N 条回复"→ 面板内容整体替换为【返回栏 + 根评论置顶 + 回复
    // 列表】；回复独立分页（每页 20 条）无限滚动懒加载——几十上百条的楼
    // 不再内联展开撑爆主列表，滚到哪加载到哪。
    let thread_root = cx.use_state(None::<CommentItem>);
    let thread_replies = cx.use_ref(Arc::new(Mutex::new(Vec::<CommentItem>::new())));
    let thread_loaded_pages = cx.use_ref(Arc::new(AtomicU32::new(0)));
    let thread_total = cx.use_ref(Arc::new(Mutex::new(0u64)));
    let thread_is_end = cx.use_ref(Arc::new(AtomicBool::new(false)));
    // 拉取触发序号：打开楼/滚动触底 → seq+1 重跑分页 effect
    let thread_fetch_seq = cx.use_state(0u64);
    let (thread_mutation, thread_trigger) = cx.use_mutation::<()>();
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
    cx.use_effect(action_req.0, {
        let detail = detail.borrow().clone();
        let trig = action_trigger.clone();
        move || {
            let Some((act, _)) = action_req.0 else {
                return;
            };
            let d = detail.lock().unwrap().clone();
            let Some(d) = d else {
                return;
            };
            let bvid = d.bvid.clone();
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
            let d = detail.lock().unwrap().clone();
            let Some(d) = d else {
                return;
            };
            let bvid = d.bvid.clone();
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
            if matches!(&rm, MutationState::Success(_))
                && let Some(v) = sync.lock().unwrap().take() {
                    lk.call(v.like);
                    ck.call(v.coin > 0);
                    fk.call(v.favorite);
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
            let d = detail.lock().unwrap().clone();
            let Some(d) = d else {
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
            if matches!(&fq, MutationState::Success(_))
                && let Some(v) = sync.lock().unwrap().take() {
                    fol.call(v);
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
            let d = detail.lock().unwrap().clone();
            let Some(d) = d else {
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
    // 弹窗与播放联动：打开弹窗暂停视频并记录原状态，关闭（取消/发送成功/toggle）
    // 时若打开前在播放则恢复。单一 effect 监听弹窗开关 → 三处 set_open.call(false)
    // 自动触发恢复，无需侵入 player_area/control_bar。用户要求"点发弹幕先暂停"、
    // "发送后弹幕飘过"——暂停保证输入的弹幕时间点准确，恢复保证发完接着看。
    let danmaku_was_playing = cx.use_ref(false);
    cx.use_effect(danmaku_input_open.0, {
        let player = player.clone();
        let was = danmaku_was_playing.clone();
        move || {
            let mut guard = player.borrow_mut();
            if let Some(p) = guard.as_mut() {
                if danmaku_input_open.0 {
                    *was.borrow_mut() = p.is_playing();
                    if p.is_playing() {
                        p.pause();
                    }
                } else {
                    let wp = *was.borrow();
                    if wp && !p.is_playing() {
                        p.play();
                    }
                }
            }
        }
    });
    // 乐观回显：点击发送立即注入自发言弹幕（白框）并收起弹窗，**不等网络结果**。
    // 原实现把回显挂在 mutation Success 分支——网络差时 send_danmaku 失败/超时
    // → 永不进入 Success → 用户看不到自己的弹幕飘过（#21 反馈失效根因）。现在
    // 注入/清输入/收弹窗在请求发出时即完成（UI 线程），请求结果只影响面板的
    // "发送失败，重试"提示（MutationState::Error）。
    cx.use_effect(danmaku_send_req.0, {
        let detail = detail.borrow().clone();
        let pending = pending_danmaku.borrow().clone();
        let input = danmaku_input.borrow().clone();
        let trig = danmaku_send_trigger.clone();
        let player = player.clone();
        let set_open = danmaku_input_open.1.clone();
        move || {
            if danmaku_send_req.0 == 0 {
                return;
            }
            let Some(msg) = pending.lock().unwrap().take() else {
                return;
            };
            let d = detail.lock().unwrap().clone();
            let Some(d) = d else {
                return;
            };
            let bvid = d.bvid.clone();
            let cid = d.cid.clone();
            // 弹幕时间点 = 当前播放位置（req 变化时 effect 重建捕获最新快照）
            let progress_ms = (play_state.0.position.max(0.0) * 1000.0) as u32;
            // 乐观回显：注入播放器自发言弹幕 + 清空输入 + 收起弹窗。
            // set_open(false) 触发暂停/恢复 effect → 发完自动继续播放，弹幕飘过。
            // try_borrow_mut：借用冲突（其他回调持有期间重入）时跳过本地回显，
            // 服务器发送照常 fire——弹幕仍会经实时流回来，只是少了即时回显。
            if let Ok(mut guard) = player.try_borrow_mut()
                && let Some(p) = guard.as_mut()
            {
                p.inject_self_danmaku(&msg, 0xFFFFFF, progress_ms as f64 / 1000.0);
            }
            *input.lock().unwrap() = String::new();
            set_open.call(false);
            // 后台发送（失败时面板显示"发送失败，重试"，可重发）
            let t = trig.clone();
            t.fire(move || crate::service::video::send_danmaku(&bvid, cid, &msg, progress_ms));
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
    // 发送成功的 rpid + 内容 + root（后台风控检测线程读取）
    let sent_rpid = cx.use_ref(Arc::new(Mutex::new(None::<(u64, String, i64)>)));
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
            let d = detail.lock().unwrap().clone();
            let Some(d) = d else {
                return;
            };
            let aid = d.aid;
            let video_title = d.title.clone();
            let t = trig.clone();
            // fire 返回值：mutation 成功时把 add 的 rpid 存入共享槽（风控检测用）
            let sent_arc = sent_rpid.borrow().clone();
            t.fire(move || {
                let rpid = crate::service::comment::add(aid, &msg, root, parent)?;
                *sent_arc.lock().unwrap() = Some((rpid, msg.clone(), root));
                Ok(())
            });
            // **发送后风控双遍延迟检测**（PiliPlus biliSendCommAntifraud 同款）：
            // 15s 首检（B站审核初步放行）+ 10min 复检（AI 审核长延迟），
            // 结果走 Windows 系统通知（不弹窗打断）。独立线程不占 UI。
            let sent_arc2 = sent_rpid.borrow().clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(15));
                let sent = sent_arc2.lock().unwrap().clone();
                let Some((rpid, msg, root)) = sent else {
                    return; // 发送失败（mutation Error），无需检测
                };
                let run_check = |round: &str, notify_always: bool| {
                    let result = crate::service::comment::check_comment(
                        aid, rpid, &msg, root,
                    );
                    let (ok, body) = match result {
                        Ok(text) => (true, text),
                        Err(text) => (false, text),
                    };
                    crate::diag(format!(
                        "[comment-check] {round} aid={aid} rpid={rpid} ok={ok} {body}"
                    ));
                    // 通知策略：首检必通知；复检只在异常时通知（正常静默）
                    if notify_always || !ok {
                        let shown = match video_title.chars().count() {
                            n if n > 24 => format!("{}…", video_title.chars().take(24).collect::<String>()),
                            _ => video_title.clone(),
                        };
                        let title = format!("评论检查（{round}）· {shown}");
                        let _ = windows_reactor::send_app_notification(&title, &body);
                    }
                };
                // 首检（15s）：无论好坏都通知用户
                run_check("15秒", true);
                // 复检（10min）：AI 审核可能长延迟才放行；正常则静默
                std::thread::sleep(Duration::from_secs(600));
                run_check("10分钟", false);
            });
        }
    });
    // 评论发送成功 → 重置游标刷新第一页（新评论/回复上屏）
    cx.use_effect(comment_send_mutation.clone(), {
        let comment_cursor = comment_cursor.clone();
        let comment_is_end = comment_is_end.clone();
        let comment_fetch_seq = comment_fetch_seq.clone();
        // 楼中楼下钻视图：若正开着，重置后重拉第一页（回复上屏）
        let thread_open_now = thread_root.0.clone();
        let thread_replies_refresh = thread_replies.borrow().clone();
        let thread_pages_refresh = thread_loaded_pages.borrow().clone();
        let thread_total_refresh = thread_total.borrow().clone();
        let thread_end_refresh = thread_is_end.borrow().clone();
        let set_thread_seq = thread_fetch_seq.1.clone();
        let thread_seq_now = thread_fetch_seq.0;
        let state = comment_send_mutation.clone(); // 闭包内 clone 快照，不 move 原值
        move || {
            if !matches!(state, MutationState::Success(_)) {
                return;
            }
            // 发送成功 → 重置游标刷新第一页（新评论上屏）
            *comment_cursor.borrow().lock().unwrap() = None;
            comment_is_end.borrow().store(false, Ordering::Relaxed);
            let set_seq = comment_fetch_seq.1.clone();
            set_seq.call(comment_fetch_seq.0 + 1);
            // 楼中楼详情开着 → 同步刷新回复列表
            if thread_open_now.is_some() {
                *thread_replies_refresh.lock().unwrap() = Vec::new();
                thread_pages_refresh.store(0, Ordering::Relaxed);
                *thread_total_refresh.lock().unwrap() = 0;
                thread_end_refresh.store(false, Ordering::Relaxed);
                set_thread_seq.call(thread_seq_now + 1);
            }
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
    cx.use_effect(fav_add_req.0, {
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
                // **try_borrow_mut 防闪退**：渲染回调每帧触发，其他 UI 回调
                //（如 open 的 borrow_mut 持有期间消息泵重入）可能正持有借用。
                // 冲突时跳过本帧（下一帧再 tick），绝不能 panic——reactor 把
                // 回调 panic 视为致命错误直接 abort 进程（闪退根因之一）。
                let Ok(mut guard) = player.try_borrow_mut() else {
                    return;
                };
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
                static LAST_DECODED: AtomicU64 = AtomicU64::new(0);
                static LAST_DROPS: AtomicU64 = AtomicU64::new(0);
                let frames = UI_FRAMES.load(Ordering::Relaxed);
                let ui_fps = frames.saturating_sub(LAST_FRAMES.swap(frames, Ordering::Relaxed));
                let tick_ms = TICK_US.load(Ordering::Relaxed) as f64 / 1000.0;
                // 每帧 tick 耗时聚合取走（无条件取，空闲期计数清零，避免
                // 暂停后恢复时 avg/max 混入长时间窗的陈旧采样）
                let (tick_n, tick_avg, tick_max) = crate::perf_log::take_ticks();
                // 播放渲染帧率：rendered_video_frames 微分
                let mut video_fps = 0.0f64;
                let mut stats = erika::presenter::PresenterStats::default();
                // try_borrow 同渲染回调：与其他回调的 borrow_mut 撞车时跳过本轮
                //（下轮 timer 再采样），不能 panic abort。
                if let Ok(g) = player.try_borrow()
                    && let Some(p) = g.as_ref()
                {
                    stats = p.stats();
                    video_fps = stats
                        .rendered_video_frames
                        .saturating_sub(LAST_RENDERED.swap(
                            stats.rendered_video_frames,
                            Ordering::Relaxed,
                        )) as f64;
                    // 流诊断浮窗数据：网络/缓冲快照。**速度用字节差分自算**——
                    // Erika est_bps 是源内 2s EMA，慢网下长时间贴底不动，观感
                    // "速度不可信"（用户反馈）。这里按累计下载字节每秒差分，
                    // 真实反映当前下载速率（随网络波动实时变化）。
                    static LAST_DL_V: AtomicU64 = AtomicU64::new(0);
                    static LAST_DL_A: AtomicU64 = AtomicU64::new(0);
                    static LAST_DL_AT: AtomicU64 = AtomicU64::new(0);
                    let mut nd = p.network_diag();
                    let now_ms_dl = now_ms();
                    let at = LAST_DL_AT.swap(now_ms_dl, Ordering::Relaxed);
                    let dt_s = now_ms_dl.saturating_sub(at) as f64 / 1000.0;
                    if dt_s >= 0.3 {
                        let v_dl = nd.video.downloaded_bytes;
                        let a_dl = nd.audio.downloaded_bytes;
                        let pv = LAST_DL_V.swap(v_dl, Ordering::Relaxed);
                        let pa = LAST_DL_A.swap(a_dl, Ordering::Relaxed);
                        nd.video.download_speed_bps =
                            v_dl.saturating_sub(pv) as f64 / dt_s;
                        nd.audio.download_speed_bps =
                            a_dl.saturating_sub(pa) as f64 / dt_s;
                    }
                    // —— 播放性能 1s 汇总（[perf][CLIENT][1s] 行，实时落盘
                    // diag 日志）——有活动播放（渲染过帧或任一流未销毁）才
                    // 输出，窗口空闲不打噪音。字段分五段：状态/渲染/内核/
                    // 缓冲/网络/内存，逐项对应排查目标（见 perf_log 模块注释）。
                    if stats.rendered_video_frames > 0 || nd.video.active || nd.audio.active {
                        // 解码 fps / 背压丢帧：内核累计计数每秒差分。解码 fps
                        // 持续低于渲染 fps = 解码跟不上 = 内核侧瓶颈（硬解正常
                        // 时两者相等且远高于源帧率）。背压丢帧 = 帧池满被丢。
                        let decode_fps = stats
                            .decoded_video_frames
                            .saturating_sub(
                                LAST_DECODED.swap(stats.decoded_video_frames, Ordering::Relaxed),
                            )
                            as f64;
                        let drop_delta = stats
                            .video_frame_backpressure_drops
                            .saturating_sub(LAST_DROPS.swap(
                                stats.video_frame_backpressure_drops,
                                Ordering::Relaxed,
                            ));
                        // 音频队列/下溢：内核运行时快照。队列持续走低 + 下溢
                        // 增长 = 缓冲不足型卡顿（内核供给跟不上音频消费）。
                        let snap = p.runtime_snapshot();
                        let mem = better_mimalloc_rs::ProcessInfo::get();
                        // 双流缓冲窗口：已缓存字节 / 占媒体总长百分比（总长
                        // 未知或首段未完成时为 0%——慢网起播期的正常现象）。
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
                        crate::perf_log::event(
                            crate::perf_log::Source::Client,
                            "1s",
                            format!(
                                "state={state:?} t={pos:.1}/{dur:.1}s | 渲染 ui={ui_fps}fps tick(n={tick_n} avg={tick_avg:.2} max={tick_max:.2}ms) | 内核 视频={video_fps:.1}fps 解码={decode_fps:.1}fps 背压丢帧+{drop_delta} 导入失败={} 渲染失败={} 音频下溢累计={} 队列={:.2}s | 缓冲 v={v_pct:.0}%({:.1}MB) a={a_pct:.0}%({:.1}MB) 在飞v+a={}/{} | 网络 v={:.0}KB/s(est {:.0}) a={:.0}KB/s(est {:.0}) | mem rss={:.0}MB commit={:.0}MB",
                                stats.import_failures,
                                stats.render_failures,
                                snap.audio_output_underflow_frames,
                                snap.audio_output_queued_duration
                                    .map_or(0.0, |d| d.as_secs_f64()),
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
                    set_net.call(nd);
                }
                set_stats.call(stats);
                // 进程内存（WS MB）挂进 FPS 行：测"越用越多"的增长曲线
                let mem_txt = proc_working_set_mb()
                    .map(|m| format!(" · mem {m:.0}MB"))
                    .unwrap_or_default();
                set_fps.call(format!(
                    "UI {ui_fps} fps · tick {tick_ms:.1}ms · 视频 {video_fps:.0} fps{mem_txt}"
                ));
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
        let expected = expected_bvid.borrow().clone();
        let player = player.clone();
        let auto_qn = auto_qn.clone();
        move || {
            let bvid2 = bvid.clone();
            let trig = trigger.clone();
            let detail2 = detail.clone();
            let expected2 = expected.clone();
            // 偏好画质（PiliPlus defaultVideoQa 策略）：拉流直接按偏好档请求，
            // 一次选定——不做"先最高再降档"的二次切换（切档=重开流=跳回开头）。
            let prefer_qn = crate::playback_pref::load();
            // 自动模式标志**随每次开视频从设置偏好重新同步**：设置页是唯一
            // 权威（用户定规——选固定档绝不自动降级）。此前 flag 只在窗口
            // 创建时初始化，设置页改为固定档后已开的窗口仍会继续 ABR 连环
            // 降档。窗口内画质菜单的选择仍可临时覆盖（不回写设置页）。
            auto_qn.borrow_mut().clone_from(&crate::playback_pref::is_auto());
            // **切换生效帧先清旧详情**：本帧各 effect 的 detail_mutation 快照
            // 仍是上一个视频的 Success（新请求还在后台），同一批 flush 里靠
            // Success 放行的下游（open/进度恢复/URL 探测/字幕/空降助手）会
            // 全部拿旧视频的数据跑——open 旧流正是"点相关视频后标题换了、
            // 播的还是上一个"的根因。清 None 让它们全部早退；新详情到达
            // （Success）后各 effect 以新数据正常重跑。画质/分P 切换不走
            // 本 effect（它们只 fire 更新 dash URL，不清详情，不受影响）。
            // 清空前保存旧视频进度（此刻播放器尚未被重置 effect stop，位置
            // 准确）——进度只在关窗 cleanup 保存，切换后 detail 即被清空，
            // 不在这里补存则切视频必丢进度。**try_borrow 防闪退**：open/
            // 自愈重开在借用内阻塞泵消息时本回调可能重入，冲突则放弃本次
            // 补存（与库内其他 try_borrow 同策略，不 panic）。
            {
                let d = detail2.lock().unwrap().clone();
                if let Some(d) = d
                    && let Ok(pguard) = player.try_borrow()
                {
                    let bvid = d.bvid.clone();
                    let pos = pguard.as_ref().map(|p| p.position()).unwrap_or(0.0);
                    if pos > 10.0 {
                        save_progress(&bvid, pos);
                    }
                }
            }
            *detail2.lock().unwrap() = None;
            *expected2.lock().unwrap() = bvid2.clone();
            trig.fire(move || match service::video::video_detail(&bvid2, prefer_qn) {
                Ok(d) => {
                    // 陈旧响应丢弃：写回时若期望 bvid 已变（期间又点了别的
                    // 视频），本次结果覆盖上去就是新一轮错位，直接扔掉
                    if *expected2.lock().unwrap() != bvid2 {
                        crate::diag(format!(
                            "[detail] 丢弃陈旧响应 bvid={bvid2}（当前期望 {}）",
                            expected2.lock().unwrap()
                        ));
                        return Ok(());
                    }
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
        // 换视频必须清掉"最近有效播放位置"：self-heal 在 Error 态用它做续播
        // 回退点（此时 p.position() 已被 Erika 清零）。不清 → 新视频首源失败时
        // 会拿**上一个视频**的进度当续播目标，表现为"新视频从中途/越界位置起播"。
        let last_good_pos_ms = last_good_pos_ms.borrow().clone();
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
        // 评论游标重置（新视频 → 从首页重新拉取）
        let comment_cursor_reset = comment_cursor.clone();
        let comment_is_end_reset = comment_is_end.clone();
        let comment_error = comment_error.borrow().clone();
        // 楼中楼下钻视图重置（新视频）
        let set_thread_root = thread_root.1.clone();
        let thread_replies_reset = thread_replies.borrow().clone();
        let thread_pages_reset = thread_loaded_pages.borrow().clone();
        let thread_total_reset = thread_total.borrow().clone();
        let thread_end_reset = thread_is_end.borrow().clone();
        move || {
            req_atomic.store(0, Ordering::Relaxed);
            preload_pending.store(false, Ordering::Relaxed);
            resume_after_heal.store(false, Ordering::Relaxed);
            heal_resume_pos_ms.store(0, Ordering::Relaxed);
            last_good_pos_ms.store(0, Ordering::Relaxed);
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
            *comment_cursor_reset.borrow().lock().unwrap() = None;
            comment_is_end_reset.borrow().store(false, Ordering::Relaxed);
            *comment_error.lock().unwrap() = None;
            // 重置楼中楼下钻视图（新视频）
            set_thread_root.call(None);
            *thread_replies_reset.lock().unwrap() = Vec::new();
            thread_pages_reset.store(0, Ordering::Relaxed);
            *thread_total_reset.lock().unwrap() = 0;
            thread_end_reset.store(false, Ordering::Relaxed);
            // 停止旧媒体
            let mut guard = player.borrow_mut();
            if let Some(p) = guard.as_mut() {
                p.stop();
            }
        }
    });

    // 空降助手：片段拉取（详情加载完成且 cid 变化时重拉；后台线程更新数据）
    cx.use_effect((detail_mutation.clone(), bvid.0.clone(), switch_page.0), {
        let detail = detail.borrow().clone();
        let sb_segments = sb_segments.borrow().clone();
        let expected = expected_bvid.borrow().clone();
        move || {
            if !crate::sponsorblock::enabled() {
                return;
            }
            // 只借出所需字段：空降助手只需要 bvid + 当前分P 的 cid
            let Some((bvid, cid)) = detail
                .lock()
                .unwrap()
                .as_ref()
                .map(|d| (d.bvid.clone(), Some(d.current_cid)))
            else {
                return;
            };
            let segs = sb_segments.clone();
            let expected2 = expected.clone();
            std::thread::spawn(move || match crate::sponsorblock::fetch_segments(&bvid, cid) {
                Ok(list) => {
                    // 陈旧响应丢弃：期间已切别的视频，旧片段写回会按错时间点跳过
                    if *expected2.lock().unwrap() != bvid {
                        return;
                    }
                    crate::diag(format!("[sb] 拉取到 {} 个片段", list.len()));
                    *segs.lock().unwrap() = list;
                }
                // 无片段（404）或失败：清空即可（不打扰播放）
                Err(_) => {
                    if *expected2.lock().unwrap() == bvid {
                        *segs.lock().unwrap() = Vec::new();
                    }
                }
            });
        }
    });

    // 弹幕拉取（详情加载完成且 cid 变化时重拉；后台线程只更新数据）
    cx.use_effect((detail_mutation.clone(), bvid.0.clone(), switch_page.0), {
        let detail = detail.borrow().clone();
        let trigger = danmaku_trigger.clone();
        let danmaku = danmaku.borrow().clone();
        let expected = expected_bvid.borrow().clone();
        move || {
            // 只借出所需字段：弹幕拉取只需要 cid（数据源）+ bvid（陈旧校验）
            let Some((cid, bvid2)) = detail
                .lock()
                .unwrap()
                .as_ref()
                .map(|d| (d.current_cid, d.bvid.clone()))
            else {
                return;
            };
            let dm2 = danmaku.clone();
            let trig = trigger.clone();
            let expected2 = expected.clone();
            trig.fire(move || match service::video::danmaku_timeline(cid) {
                Ok(timeline) => {
                    // 陈旧响应丢弃：期间已切别的视频，旧弹幕喂进去会错屏
                    if *expected2.lock().unwrap() != bvid2 {
                        return Ok(());
                    }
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
            // 直接传值（SetState 支持函数式更新）；弹幕加载通常在播放
            // 开始前完成，进度本就为 0，Default 重建无实际影响。
            // **必须保留 prev 状态**：播放中弹幕加载完成时若用 `..Default::default()`
            // 会把 position 重置为 0 → 之后切画质/降档的 resume 快照读到 0
            // → 新流从 0 播（"切画质跳回开头"根因之一）。
            // danmaku_on 尊重 toggle（从 use_ref 读）
            let danmaku_on = *danmaku_enabled.borrow();
            set_state.call(move |prev| PlayState {
                danmaku_on,
                ..prev
            });
        }
    });

    // ===== 评论区（M4 楼中楼） =====
    // 主评论列表：游标式拉取（/wbi/main）。触发条件：视频就绪 / 无限滚动
    // 触底（seq+1）/ 切排序（重置游标后 seq+1）。首页替换、后续追加。
    cx.use_effect(
        (
            detail_mutation.clone(),
            bvid.0.clone(),
            switch_page.0,
            comment_fetch_seq.0,
            comment_sort.0,
        ),
        {
            let detail = detail.borrow().clone();
            let comments = comments.borrow().clone();
            let total = comment_total.borrow().clone();
            let trigger = comment_trigger.clone();
            let set_error = comment_error.borrow().clone();
            let cursor_ref = comment_cursor.clone();
            let is_end_ref = comment_is_end.clone();
            // fire 闭包要求 Send：HookRef(!Send) 只能在 UI 线程解引用，
            // 把内部 Arc clone 出去供后台闭包读写
            let cursor_arc = cursor_ref.borrow().clone();
            let is_end_arc = is_end_ref.borrow().clone();
            move || {
                let d = detail.lock().unwrap().clone();
                let Some(d) = d else {
                    return;
                };
                let aid = d.aid;
                let bvid_owner = d.bvid.clone();
                let hot = comment_sort.0 == 0;
                let offset = cursor_arc.lock().unwrap().clone();
                // 首次请求（offset=None）整体替换；带游标的追加
                let is_first_page = offset.is_none();
                // 内存上限（COMMENTS_CAP）：追加模式已达上限 → 不再发请求，
                // 置 is_end 让 UI 显示"已加载上限"且滚动触发不再进来。
                if !is_first_page && comments.lock().unwrap().len() >= COMMENTS_CAP {
                    is_end_arc.store(true, Ordering::Relaxed);
                    return;
                }
                let comments2 = comments.clone();
                let total2 = total.clone();
                let trig = trigger.clone();
                let err2 = set_error.clone();
                trig.fire(move || {
                    match service::comment::list(aid, hot, offset.clone()) {
                        Ok(page) => {
                            // 陈旧响应丢弃：只比 bvid 字段（此前克隆整个
                            // Option<VideoDetailModel> 只为这一次比较——每次
                            // 评论回包都要深拷贝 related/collection）。
                            // 判据保持原样 `!= Some(&bvid_owner)`：详情已被清空
                            // （切视频瞬间）时同样丢弃。
                            let d = detail.lock().unwrap().clone();
                            let cur_bvid = d.map(|c| c.bvid.clone());
                            if cur_bvid.as_ref() != Some(&bvid_owner) {
                                return Ok(()); // 已切走，丢弃旧视频结果
                            }
                            // 首页替换（切排序/换视频）；后续页追加（无限滚动）
                            let mut list = comments2.lock().unwrap();
                            if is_first_page {
                                *list = page.items;
                            } else {
                                list.extend(page.items);
                            }
                            *total2.lock().unwrap() = page.total;
                            *cursor_arc.lock().unwrap() = page.next_offset;
                            is_end_arc.store(page.is_end, Ordering::Relaxed);
                            // 成功必须清 error：否则上次失败（如翻页失败/切视频时旧
                            // 请求报错）会把这次的正常评论误显示成"评论加载失败"。
                            *err2.lock().unwrap() = None;
                            Ok(())
                        }
                        Err(e) => {
                            eprintln!("[comment] list aid={aid} hot={hot} 失败: {e}");
                            // 存具体错误（UI 显示原因；并让重渲染用错误覆盖"暂无"）
                            *err2.lock().unwrap() = Some(e.clone());
                            Err(e)
                        }
                    }
                });
            }
        },
    );

    // ===== 楼中楼下钻视图：回复分页懒加载（无限滚动）=====
    // 触发条件：打开某楼（root 变化）/ 滚动触底（seq+1）。已加载页数存
    // thread_loaded_pages，每次拉下一页追加；空页/不满页/拉满总数 → 置底。
    // root 快照在闭包外取（闭包内不可引用状态元组，见其他 effect 同款处理）
    cx.use_effect(
        (thread_fetch_seq.0, thread_root.0.clone()),
        {
            let detail = detail.borrow().clone();
            let thread_replies_list = thread_replies.borrow().clone();
            let thread_total_out = thread_total.borrow().clone();
            let thread_pages = thread_loaded_pages.borrow().clone();
            let thread_end = thread_is_end.borrow().clone();
            let trigger = thread_trigger.clone();
            let root_snapshot = thread_root.0.clone();
            move || {
                let Some(root) = root_snapshot.clone() else {
                    return; // 未打开任何楼
                };
                if thread_end.load(Ordering::Relaxed) {
                    return; // 已到底
                }
                // 内存上限（COMMENTS_CAP）：该楼已加载回复达上限 → 视为到底，
                // 不再拉下一页（与主评论区同款策略）
                if thread_replies_list.lock().unwrap().len() >= COMMENTS_CAP {
                    thread_end.store(true, Ordering::Relaxed);
                    return;
                }
                let d = detail.lock().unwrap().clone();
                let Some(d) = d else {
                    return;
                };
                let aid = d.aid;
                let page = thread_pages.load(Ordering::Relaxed) + 1;
                let root_rpid = root.rpid;
                let list2 = thread_replies_list.clone();
                let total2 = thread_total_out.clone();
                let pages2 = thread_pages.clone();
                let end2 = thread_end.clone();
                let trig = trigger.clone();
                trig.fire(move || match service::comment::replies_page(aid, root_rpid, page)
                {
                    Ok(p) => {
                        let mut list = list2.lock().unwrap();
                        list.extend(p.items.iter().cloned());
                        if p.total > 0 {
                            *total2.lock().unwrap() = p.total;
                        }
                        pages2.store(page, Ordering::Relaxed);
                        // 判底：空页 / 累计拉满该楼总数 / 本页不满一页
                        let fetched = list.len() as u64;
                        let done =
                            p.items.is_empty()
                                || (p.total > 0 && fetched >= p.total)
                                || p.items.len() < 20;
                        end2.store(done, Ordering::Relaxed);
                        Ok(())
                    }
                    Err(e) => {
                        eprintln!(
                            "[comment] replies_page aid={aid} root={root_rpid} page={page} 失败: {e}"
                        );
                        Err(e)
                    }
                });
            }
        },
    );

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
            let Some(d) = d else {
                return;
            };
            // 续播位置 = max(本地进度, 服务端「看到一半」)——跨设备续播：
            // 在手机 B站看到的位置，PC 打开同一条视频接着播
            let saved = load_progress(&d.bvid).max(d.server_progress_secs.unwrap_or(0) as f64);
            let dur = d
                .pages
                .first()
                .map(|p| p.duration_secs as f64)
                .unwrap_or(f64::MAX);
            if saved > 10.0 && saved < dur - 30.0 {
                *resume.borrow_mut() = saved;
            }
            // 画质：**偏好档已在 detail 拉流时一次性生效**（video_detail 按偏好
            // qn 请求，actual_qn 即生效档），这里不再做"上次画质记忆 / 720P
            // 起步"等二次切换——每次切档 = 重开流 = "播一小段跳回开头"。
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
                    crate::service::video::report_watch_progress(
                        aid,
                        cid,
                        saved_pos as u64,
                    );
                }
                // 立即停止播放（关闭窗口后不得继续出声/解码）
                // **take() 释放 Player**：Player drop 即销毁 Erika runtime
                //（解码器/GPU 表面/流缓冲/弹幕纹理全部回收）。不依赖组件树
                // 卸载时 HookRef 引用计数链（若 timer 闭包仍持 Rc，Player 会
                // 晚释放甚至不释放——"关窗后内存不回落"的根因路径）。
                // 树卸载后 HookRef 自然清空，这里主动归零不冲突。
                let mut guard = player.borrow_mut();
                if let Some(p) = guard.as_mut() {
                    p.stop();
                }
                *guard = None;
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
            let Some(d) = d else {
                return;
            };
            let Some(url) = d.dash_video_url else {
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
        let expected = expected_bvid.borrow().clone();
        move || {
            let d = detail.lock().unwrap().clone();
            let Some(d) = d else {
                return;
            };
            let bvid = d.bvid.clone();
            let cid = d.current_cid;
            *idx.borrow_mut() = 0;
            *tracks.lock().unwrap() = Vec::new();
            let t2 = tracks.clone();
            let expected2 = expected.clone();
            std::thread::spawn(move || match service::video::subtitle_tracks(&bvid, cid) {
                Ok(list) => {
                    // 陈旧响应丢弃：期间已切别的视频，旧字幕列表会残留到新视频
                    if *expected2.lock().unwrap() != bvid {
                        return;
                    }
                    crate::diag(format!("[subtitle] 轨道 {} 条", list.len()));
                    *t2.lock().unwrap() = list;
                }
                Err(e) => crate::diag(format!("[subtitle] 拉取失败: {e}")),
            });
        }
    });

    // 后台预热多源候选缓存：detail 就绪（dash 双流 URL 已定）即并行测速，
    // 用户点播放时 open_streams 命中 CANDIDATE_CACHE → 无需在 UI 线程同步
    // 测速冻结（详见 player/mod.rs）。纯增量：若用户极快点击致预热未命中，
    // open_streams 仍回退同步测速兜底，无回归。同视频仅预热一次避免重复打网络。
    let warm_bvid = cx.use_ref(String::new());
    cx.use_effect(
        (detail_mutation.clone(), bvid.0.clone()),
        {
            let detail = detail.borrow().clone();
            let warm_bvid = warm_bvid.clone();
            let bvid_now = bvid.0.clone();
            move || {
                if *warm_bvid.borrow() == bvid_now {
                    return;
                }
                // 只取两条流 URL（预热线程只做 CDN 探测，不需要整套详情）
                let Some((v, a)) = detail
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
                let names = crate::cdn::current_names();
                *warm_bvid.borrow_mut() = bvid_now;
                std::thread::spawn(move || {
                    let _ = crate::player::build_cdn_candidates(&v, &names);
                    let _ = crate::player::build_cdn_candidates(&a, &names);
                });
            }
        }
    );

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
            // 渲染时快照的 bvid：open 前与 detail.bvid 校验一致（见函数体内
            // 纵深防御注释）。快照即本帧生效值，正确对应闭包捕获的 detail 状态。
            let bvid_snapshot = bvid.0.clone();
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
            let starve_index = starve_index.borrow().clone();
            let heal_exhausted = heal_exhausted.borrow().clone();
            let set_notice = switch_notice.1.clone();
            // timer100 的 Opening 分支要写"委托 poll 续播"标志（Ready 后 seek+play）
            let resume_after_heal = resume_after_heal.borrow().clone();
            let heal_resume_pos_ms = heal_resume_pos_ms.borrow().clone();
            // 独立 clone（shadow）：timer 里 push 用；hooks 区变量不能被本 effect 的
            // move 闭包捕获走（播放轮询 effect 也要用它——use after move 编译错）。
            let one_shot_timers = one_shot_timers.clone();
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
                // 纵深防御：detail 必须对应当前选中的视频。bvid 切换帧的
                // detail_mutation 快照可能仍是旧 Success（依赖拉详情 effect
                // 先清 detail 兜底），一旦 detail 与 bvid 错位还走到这里，
                // 开播 = "标题已是新视频、内容还是上一个"。不一致只等新详情。
                if d.bvid != bvid_snapshot {
                    crate::diag(format!(
                        "[open-effect] detail({})≠当前 bvid({})，跳过 open 等新详情",
                        d.bvid, bvid_snapshot
                    ));
                    return;
                }
                let mut d = d;
                // 播放器处于 Error（流失败/自愈耗尽）：下方两条"捷径"（同 URL
                // play / 已打开 play）都不适用——play() 会被拒（Error→Playing
                // 非法转换），必须完整重开（Error→Opening 合法）。重开前：
                // ① 当前进度种进 resume——重开后的续播从这里 seek，不种会把
                //    "点播放"变成"从头播放"（resume 已被首次 open 消费成 0）；
                // ② 若自愈链曾耗尽（该镜像对本视频已多次致命失败）→ 按
                //    default 重拉 play_url：放弃镜像重写、换一批 B站分配的源，
                //    并 Toast 告知。仅本次拉取生效，设置里的镜像偏好不变。
                let player_in_error = {
                    let guard = player.borrow();
                    guard
                        .as_ref()
                        .is_some_and(|p| p.state() == erika::core::PlayerState::Error)
                };
                if play_requested.0 > 0
                    && player_in_error
                    // 自愈进行中（已提交重开、等 Ready 补播）不另起炉灶：双 open
                    // 竞态会把播放器落在"pos=0 暂停"的黑屏死态（两次重开互踩、
                    // 续播标记被消费）。此时点播放由 Erika 在 Opening 排队，或
                    // 由 poll 换源/续播接手；链耗尽后 resume_after_heal 已清，
                    // 旁路才接管（降级重拉）。
                    && !resume_after_heal.load(Ordering::Relaxed)
                {
                    let cur = {
                        let guard = player.borrow();
                        guard.as_ref().map(|p| p.position()).unwrap_or(0.0)
                    };
                    if cur > 1.0 {
                        *resume.borrow_mut() = cur;
                    }
                    if heal_exhausted.load(Ordering::Relaxed) {
                        let downgrade = crate::cdn::current_name() != "default";
                        if downgrade {
                            crate::diag(
                                "[open] 自愈链耗尽 → 按 default 重拉 play_url（镜像临时降级）",
                            );
                        } else {
                            crate::diag("[open] 自愈链耗尽 → 重拉 play_url（换一批源）");
                        }
                        match crate::service::video::play_stream_for_qn_with_cdn(
                            &d.bvid,
                            d.current_cid,
                            d.current_qn,
                            Some("default"),
                        ) {
                            Ok(stream) => {
                                // 一次 take 双流（此前先判空克隆一对、写回时又
                                // 克隆一对，四条 URL 被复制两遍）
                                let (v, a) = (stream.dash_video, stream.dash_audio);
                                if let (Some(v), Some(a)) = (v, a) {
                                    if let Some(model) = detail.lock().unwrap().as_mut() {
                                        model.dash_video_url = Some(v.clone());
                                        model.dash_audio_url = Some(a.clone());
                                        model.alt_video_url = stream.alt_video_url.clone();
                                        model.alt_audio_url = stream.alt_audio_url.clone();
                                        model.current_qn = stream.actual_qn;
                                    }
                                    d.dash_video_url = Some(v);
                                    d.dash_audio_url = Some(a);
                                    d.alt_video_url = stream.alt_video_url;
                                    d.alt_audio_url = stream.alt_audio_url;
                                    if downgrade {
                                        set_notice.call(Some(
                                            "所选镜像多次失败，本视频已临时改用官方源播放"
                                                .to_string(),
                                        ));
                                    }
                                }
                            }
                            Err(e) => crate::diag(format!("[open] 降级重拉 play_url 失败: {e}")),
                        }
                    }
                }
                // 目标流：DASH 双流（本客户端只走 DASH，无 MP4 兜底——
                // 用户明确要求不使用 MP4 直链播放）。
                let dash_video = d.dash_video_url.clone();
                let dash_audio = d.dash_audio_url.clone();
                let Some(primary) = dash_video else {
                    crate::diag(format!(
                        "[play] 无 DASH 视频流 bvid={} detail.play_error={:?}",
                        d.bvid,
                        d.play_error
                    ));
                    return;
                };
                let Some(dash_audio) = dash_audio else {
                    crate::diag(format!(
                        "[play] 无 DASH 音频流 bvid={} detail.play_error={:?}",
                        d.bvid,
                        d.play_error
                    ));
                    return;
                };
                let opened_url = {
                    let guard = player.borrow();
                    guard.as_ref().and_then(|p| p.opened_url().map(String::from))
                };
                // player_in_error 已在上方计算：Error 态不走下面两条"捷径"
                //（play() 被拒、同 URL 重试已证明不可用），直接完整重开。
                let open_key = format!("{primary}#{dash_audio}");
                if !player_in_error && opened_url.as_deref() == Some(open_key.as_str()) {
                    // 已 open 同一地址。**只在用户点过播放时才 play**——effect 可能
                    // 因无关重渲染/循环而重跑，进入窗口的 preload 不该被误触发成播放。
                    if play_requested.0 == 0 {
                        return;
                    }
                    let mut guard = player.borrow_mut();
                    if let Some(p) = guard.as_mut() {
                        // **Opening 中不排队裸 play**：pending_play 会在 bg_open
                        // 完成后从 0 自动开播，抢在续播 seek 之前（实测"播两三
                        // 秒跳回从零"鬼打墙）。timer100 已委托 poll Ready 续播
                        //（带 resume 位置），这里只需等；"播放中纠偏"兜底。
                        if p.state() == erika::core::PlayerState::Opening {
                            return;
                        }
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
                // Error 态不走捷径（见上方 player_in_error 注释）。
                if !player_in_error && opened {
                    if play_requested.0 == 0 {
                        return;
                    }
                    let mut guard = player.borrow_mut();
                    if let Some(p) = guard.as_mut() {
                        // **Opening 中不排队裸 play**：pending_play 会在 bg_open
                        // 完成后从 0 自动开播，抢在续播 seek 之前（实测"播两三
                        // 秒跳回从零"鬼打墙）。timer100 已委托 poll Ready 续播
                        //（带 resume 位置），这里只需等；"播放中纠偏"兜底。
                        if p.state() == erika::core::PlayerState::Opening {
                            return;
                        }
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
                    // 只置 buffering，保留其余字段（position/rate/danmaku_on
                    // 等——Default 重建会让按钮闪回默认值直到下轮 poll）
                    set_state.call(|mut prev| {
                        prev.buffering = true;
                        prev
                    });
                }
                // probe 结果仅作诊断参考（不再参与选源）：probe HEAD 无 cookie
                // 被拒 ≠ GET 拒（B 站 CDN 行为），DASH 真失败由 poll 自愈换源
                // 兜底；只走 DASH，无 MP4 mirror 选择分支。
                // 持锁直接比对（原实现把 (String,bool) 克隆出来只为一次相等判断）
                let _probe_ok = probe
                    .lock()
                    .unwrap()
                    .as_ref()
                    .is_some_and(|(u, ok)| u == &primary && *ok);
                let (video_target, audio_target): (String, String) = (primary, dash_audio);
                // 构建自愈候选源：poll 检测 open 失败（state=Error）时按序换源重开。
                // **两跳链**：主源（CDN策略选出的）→ 备用（官方直链，与主源不同）。
                // 主源失败（URL 404/镜像失效）自动切备用；备用也失败则停重试提示用户。
                {
                    let mut sources = retry_sources.lock().unwrap();
                    sources.clear();
                    sources.push((video_target.clone(), Some(audio_target.clone())));
                    if let (Some(alt_v), Some(alt_a)) =
                        (&d.alt_video_url, &d.alt_audio_url)
                    {
                        let alt_pair = (alt_v.clone(), Some(alt_a.clone()));
                        if !sources.contains(&alt_pair) {
                            crate::diag("[open] 登记自愈备用源（官方直链）");
                            sources.push(alt_pair);
                        }
                    }
                    // 第三跳：兜底镜像重写（与已登记候选都不同才加）。镜像模式
                    // 下主源=用户镜像、备用=原始直链（常为 PCDN 原样），这跳
                    // 给出真正异源的可用退路（用户镜像整体抽风时仍可落回）。
                    if let Some(fb_v) =
                        crate::service::video::fallback_mirror_url(&video_target)
                    {
                        let fb_pair = (fb_v, Some(audio_target.clone()));
                        if !sources.contains(&fb_pair) {
                            crate::diag("[open] 登记自愈第三跳（兜底镜像）");
                            sources.push(fb_pair);
                        }
                    }
                    // 候选链按源质量稳定排序：**原始 PCDN/MCDN 永远垫底**。
                    // 自愈逐跳尝试时先把好源用完（主源/官方直链/兜底镜像），
                    // 垃圾源只在全灭前的最终一步出场——绝不主动使用。
                    // 双键稳定排序：原始 PCDN 永远垫底；同类内按 host 失败
                    // 分升序——死过的镜像/源自动沉到健康源之后（会话级熔断）
                    sources.sort_by_key(|(v, _)| {
                        (
                            crate::service::video::is_pcdn_url(v) as u8,
                            crate::service::video::host_error_score(v),
                        )
                    });
                    retry_index.store(0, Ordering::Relaxed);
                    starve_index.store(0, Ordering::Relaxed);
                    heal_exhausted.store(false, Ordering::Relaxed);
                }
                set_ended.call(false);
                // **try_borrow_mut 防闪退**：open_dash 在借用内做阻塞网络 IO，
                // Erika 内部等待时可能泵消息 → 其他回调（渲染/定时器/点击）重入。
                // 冲突时放弃本次 open：opened_ref 未置位，用户再点播放或 poll
                // 自愈（retry_sources 已登记候选）会重新走到这里重试。
                let Ok(mut guard) = player.try_borrow_mut() else {
                    crate::diag("[open] player 正被借用，本次 open 跳过（待重试）");
                    return;
                };
                if let Some(p) = guard.as_mut() {
                    p.pause_rendering();
                    let open_result = p.open_dash(&video_target, &audio_target);
                    match open_result {
                        Ok(_) => crate::diag("[open] open OK"),
                        Err(e) => {
                            crate::diag(format!("[open] open 失败: {e}"));
                            eprintln!("open failed: {e}");
                            // 无 MP4 回退（只走 DASH）：提交期失败 → 恢复渲染，
                            // 由 poll 自愈（state=Error 检测）换源重试同一 DASH。
                            p.resume_rendering();
                            return;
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
                            // **try_borrow_mut 防闪退**：曾出现 "RefCell already
                            // borrowed" panic（timer 闭包执行时 player 被另一处
                            // 借用持有，UI 线程重入）→ 进程 abort 闪退。冲突时
                            // 跳过本次，由 poll 的 Ready 续播/自愈逻辑兜底
                            // （resume_after_heal 机制不依赖 timer100）。
                            let Ok(mut g) = p2.try_borrow_mut() else {
                                crate::diag("[timer100] player 正被借用，跳过本次");
                                return;
                            };
                            if let Some(pp) = g.as_mut() {
                                pp.resume_rendering();
                                // 画质/分P 切换场景：切前播放状态记录在 switch_ref。
                                // 重开完成后按它 play / 保持暂停——切换不递增 req，
                                // 走 req_atomic 会误判成 preload，导致"切完不播"。用一次即清。
                                let switch_now = std::mem::take(&mut *switch_ref.borrow_mut());
                                // 用户点过播放（实时计数 >0）才真正 play；否则 preload。
                                // 读 AtomicU32 而非 state 快照——见 effect 捕获处注释。
                                let req_now = req_atomic.load(Ordering::Relaxed);
                                // open 是异步的（后台拉流）：立即返回 Ok 不代表成功。
                                // 若 bg_open 已失败（状态回填 Error）→ 不能盲目显示"播放中"，
                                // 交播放轮询自愈换源重试（open from Error 合法）。
                                let p_state_now = pp.state();
                                if p_state_now == erika::core::PlayerState::Error {
                                    crate::diag("[timer100] open 已失败（state=Error），等自愈换源重试");
                                    set_notice.call(None);
                                    set2.call(|_| PlayState {
                                        is_playing: false,
                                        buffering: false,
                                        ..Default::default()
                                    });
                                } else if p_state_now == erika::core::PlayerState::Opening {
                                    // **bg_open 未完成（慢网拉流 8-13s 常态）**：
                                    // 此刻 seek()/play() 会失败（Erika playback 尚未创建，
                                    // seek 直接 Err、被静默丢弃）→ 降档/切档后从 0 播放
                                    // （用户看到的"黑屏后重新开始"）。委托 poll：
                                    // Ready 后按 resume_after_heal 机制 seek 回位置 + play。
                                    let saved = *resume.borrow();
                                    *resume.borrow_mut() = 0.0;
                                    if saved > 1.0 {
                                        heal_resume_pos_ms
                                            .store((saved * 1000.0) as u64, Ordering::Relaxed);
                                    } else {
                                        heal_resume_pos_ms.store(0, Ordering::Relaxed);
                                    }
                                    resume_after_heal
                                        .store(switch_now == Some(true) || req_now > 0, Ordering::Relaxed);
                                    crate::diag(format!(
                                        "[timer100] open 仍在 Opening（bg_open 未完成），委托 poll Ready 续播（resume={saved:.1}s switch={switch_now:?}）"
                                    ));
                                    // 黑屏期反馈"缓冲中"（转圈），open 完成由 poll 清
                                    set2.call(|_| PlayState {
                                        is_playing: false,
                                        buffering: true,
                                        ..Default::default()
                                    });
                                } else if switch_now == Some(true) {
                                    // 切画质/分P 前在播放 → 恢复播放（seek 在下文恢复）
                                    set_notice.call(None); // 切换完成，清除过渡提示
                                    let saved = *resume.borrow();
                                    if saved > 1.0 {
                                        *resume.borrow_mut() = 0.0;
                                        pp.seek(saved);
                                    }
                                    pp.play();
                                    set2.call(|_| PlayState {
                                        is_playing: true,
                                        buffering: false, // open 完成 → 清除"缓冲中"
                                        ..Default::default()
                                    });
                                } else if switch_now == Some(false) {
                                    // 切画质/分P 前暂停 → 保持暂停（不 preload，避免顶掉暂停态）
                                    set_notice.call(None);
                                    set2.call(|_| PlayState {
                                        is_playing: false,
                                        buffering: false,
                                        ..Default::default()
                                    });
                                } else if req_now > 0 {
                                    set_notice.call(None); // 切换完成，清除过渡提示
                                    let saved = *resume.borrow();
                                    if saved > 1.0 {
                                        *resume.borrow_mut() = 0.0;
                                        pp.seek(saved);
                                    }
                                    pp.play();
                                    set2.call(|_| PlayState {
                                        is_playing: true,
                                        buffering: false, // open 完成 → 清除"缓冲中"
                                        ..Default::default()
                                    });
                                } else {
                                    // 进入窗口未点播放 → 预载第一段缓存（不播放），
                                    // 用户点播放时命中缓存秒开。is_playing 保持 false：
                                    // 未播放状态（否则按钮误显示"暂停"，观感像自动播放）。
                                    set_notice.call(None);
                                    pp.preload(Duration::from_secs(60));
                                    set2.call(|_| PlayState {
                                        is_playing: false,
                                        buffering: false, // open 完成 → 清除"缓冲中"
                                        ..Default::default()
                                    });
                                }
                            }
                        },
                    ) {
                        // 容量 16 淘汰最旧（见 hook 注释：防一次性 timer 泄漏）
                        let cell = one_shot_timers.borrow().clone();
                        let mut v = cell.lock().unwrap();
                        v.push((ONE_SHOT_TID.fetch_add(1, Ordering::Relaxed), timer));
                        while v.len() > 16 {
                            v.remove(0);
                        }
                    } else {
                        eprintln!("[play] Player 未创建（SwapChainPanel 未挂载）");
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
        let player = player.clone();
        // 播放状态快照（effect 因 switch_qn 变化重建，捕获的是最近一次
        // 500ms 轮询的 PlayState）
        let play_now = play_state.0.clone();
        move || {
            let qn = switch_qn.0;
            if qn == 0 {
                return;
            }
            // 只借出当前画质与 cid（一次加锁）：画质切换按 effect 依赖重建，
            // 画质未变即早退；无需克隆整套详情
            let snapshot = detail
                .lock()
                .unwrap()
                .as_ref()
                .map(|d| (d.current_qn, d.cid));
            let Some((current_qn, d_cid)) = snapshot else {
                return;
            };
            if current_qn == qn {
                return;
            }
            // 记录切换前播放位置 + 播放状态：重开后 seek 回原位置、保持播放/暂停
            //（否则重开从头播 + 画面跳回开头，就是用户看到的"切画质鬼畜"）。
            // 位置**直接从播放器取**（权威值）：连环降档时轮询快照可能还是
            // 上一次重开尚未恢复位置时的 0——拿 0 恢复 = "切一次画质从头播
            // 一次"（实测反馈）。快照仅作播放器不可借时的兜底。
            let live_position = player
                .try_borrow()
                .ok()
                .and_then(|guard| guard.as_ref().map(|p| p.position()));
            *resume.borrow_mut() = match live_position {
                Some(pos) if pos > 1.0 => pos,
                _ if play_now.position > 1.0 => play_now.position,
                _ => 0.0,
            };
            crate::diag(format!(
                "[switch] qn→{qn} 续播位={:.1}s（live={live_position:?} 快照={:.1}）",
                resume.borrow(),
                play_now.position
            ));
            *switch_ref.borrow_mut() = Some(play_now.is_playing);
            *opened_ref.borrow_mut() = false; // 新地址 → 重新 open
            let detail2 = detail.clone();
            let trig = trigger.clone();
            let bvid2 = bvid.clone();
            let cid = switch_page;
            let cid = if cid != 0 { cid } else { d_cid };
            trig.fire(move || {
                match service::video::play_stream_for_qn(&bvid2, cid, qn) {
                    Ok(stream) => {
                        let mut guard = detail2.lock().unwrap();
                        if let Some(model) = guard.as_mut() {
                            model.dash_video_url = stream.dash_video;
                            model.dash_audio_url = stream.dash_audio;
                            model.alt_video_url = stream.alt_video_url;
                            model.alt_audio_url = stream.alt_audio_url;
                            model.current_qn = stream.actual_qn;
                        }
                        drop(guard);
                        // 画质记忆（手动切换与自动降档都走这里）：持久化实际生效
                        // 画质，下次打开视频默认应用（弱网用户不用每次重新降档）。
                        // 服务端可能降级（actual_qn < qn），存生效值而非请求值。
                        if stream.actual_qn > 0 {
                            save_last_qn(stream.actual_qn);
                        }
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
        // 分P 切换 = 换一条流：清掉"最近有效位置"，理由同 bvid 重置 effect
        //（新分P 首源失败时不能拿上一条流的进度续播）。
        let last_good_pos_ms = last_good_pos_ms.borrow().clone();
        move || {
            let cid = switch_page;
            if cid == 0 {
                return;
            }
            let d = detail.lock().unwrap().clone();
            let Some(d) = d else {
                return;
            };
            let current_cid = d.current_cid;
            if current_cid == cid {
                return; // 已切换
            }
            // 记录切换前播放位置 + 播放状态（同画质切换）
            *resume.borrow_mut() = if play_now.position > 1.0 {
                play_now.position
            } else {
                0.0
            };
            *switch_ref.borrow_mut() = Some(play_now.is_playing);
            last_good_pos_ms.store(0, Ordering::Relaxed);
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
                            model.alt_video_url = stream.alt_video_url;
                            model.alt_audio_url = stream.alt_audio_url;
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
        let starve_index = starve_index.borrow().clone();
        let heal_exhausted = heal_exhausted.borrow().clone();
        let req_atomic = play_req_atomic.borrow().clone();
        let set_ever = ever_played.1.clone();
        let ever_ref = ever_played_ref.borrow().clone();
        let preload_pending = preload_pending.borrow().clone();
        let resume_after_heal = resume_after_heal.borrow().clone();
        let heal_resume_pos_ms = heal_resume_pos_ms.borrow().clone();
        let last_good_pos_ms = last_good_pos_ms.borrow().clone();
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
        // 观看进度上报：实时读 detail 取 aid/cid（timer 内每次上报时取最新值，
        // 不依赖 effect 重建时机——首次进入时 detail 可能还没加载完成）。
        let detail_for_report = detail.clone();
        // 弱网自适应（ABR-lite）与卡死保护状态（见 hooks 区注释）
        let abr_ticks = abr_ticks.borrow().clone();
        let abr_last_downshift_ms = abr_last_downshift_ms.borrow().clone();
        let auto_qn = auto_qn.clone();
        let stall_ticks = stall_ticks.borrow().clone();
        let stall_last_pos_ms = stall_last_pos_ms.borrow().clone();
        let stall_last_reopen_ms = stall_last_reopen_ms.borrow().clone();
        let starve_ticks = starve_ticks.borrow().clone();
        let net_notice_active = net_notice_active.borrow().clone();
        let healthy_ticks = healthy_ticks.borrow().clone();
        let playing_run_ticks = playing_run_ticks.borrow().clone();
        let abr_played_ticks = abr_played_ticks.borrow().clone();
        let start_gate_deadline_ms = start_gate_deadline_ms.borrow().clone();
        let source_opened_at_ms = source_opened_at_ms.borrow().clone();
        let age_rotated = age_rotated.borrow().clone();
        let set_qn = switch_qn.1.clone();
        let set_notice = switch_notice.1.clone();
        // 空降助手：片段/跳过记录/手动按钮状态/Toast
        let sb_segments = sb_segments.borrow().clone();
        let sb_skipped_once = sb_skipped_once.borrow().clone();
        let sb_manual = sb_manual.borrow().clone();
        let set_sb_toast = sb_toast.1.clone();
        let one_shot_timers = one_shot_timers.clone();
        move || {
            let p2 = player.clone();
            let set2 = set_state.clone();
            let t_ref = timer_ref.clone();
            let set_end = set_ended.clone();
            let was_ended = get_ended;
            let opened_ref = opened_ref.clone();
            let retry_sources = retry_sources.clone();
            let retry_index = retry_index.clone();
            let starve_index = starve_index.clone();
            let heal_exhausted = heal_exhausted.clone();
            let req_atomic = req_atomic.clone();
            let preload_pending = preload_pending.clone();
            let resume_after_heal = resume_after_heal.clone();
            let heal_resume_pos_ms = heal_resume_pos_ms.clone();
            let last_good_pos_ms = last_good_pos_ms.clone();
            let danmaku_enabled = danmaku_enabled.clone();
            let rate_ref = rate_ref.clone();
            let pending_subtitle = pending_subtitle.clone();
            let saved_style = saved_style.clone();
            let danmaku_style_ref = danmaku_style_ref.clone();
            let detail_for_report = detail_for_report.clone();
            let abr_ticks = abr_ticks.clone();
            let abr_last_downshift_ms = abr_last_downshift_ms.clone();
            let auto_qn = auto_qn.clone();
            let stall_ticks = stall_ticks.clone();
            let stall_last_pos_ms = stall_last_pos_ms.clone();
            let stall_last_reopen_ms = stall_last_reopen_ms.clone();
            let starve_ticks = starve_ticks.clone();
            let net_notice_active = net_notice_active.clone();
            let healthy_ticks = healthy_ticks.clone();
            let playing_run_ticks = playing_run_ticks.clone();
            let abr_played_ticks = abr_played_ticks.clone();
            let start_gate_deadline_ms = start_gate_deadline_ms.clone();
            let source_opened_at_ms = source_opened_at_ms.clone();
            let age_rotated = age_rotated.clone();
            let set_qn = set_qn.clone();
            let set_notice = set_notice.clone();
            let one_shot_timers = one_shot_timers.clone();
            static LAST_KEY: AtomicU64 = AtomicU64::new(u64::MAX);
            static ENDED_ONCE: AtomicBool = AtomicBool::new(false);
            if let Ok(t) = DispatcherTimer::new(Duration::from_millis(500), move || {
                // try_borrow_mut 防闪退（同 timer100：UI 线程重入 borrow 冲突会
                // panic abort）。冲突时跳过本轮（位置/自愈等下轮，罕见场景）。
                let Ok(mut guard) = p2.try_borrow_mut() else {
                    return;
                };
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
                            crate::perf_log::event(
                                crate::perf_log::Source::Kernel,
                                "state",
                                format!(
                                    "{}→{} pos={:.2}s wall={}",
                                    perf_state_name(prev),
                                    perf_state_name(code),
                                    p.position(),
                                    crate::perf_log::wall_now()
                                ),
                            );
                        }
                    }
                    if p_state == erika::core::PlayerState::Error {
                        // 给刚失败的源记一次 host 失败分（会话级熔断/排序用）
                        if let Some(failed) = p.opened_url().map(String::from) {
                            crate::service::video::note_host_error(&failed);
                        }
                        // 自愈：open 失败（state=Error）→ 按序换源重开。**未点播放也换**
                        // ——进入窗口的预载同样依赖可用源：若 DASH 首选失败而不换源，
                        // 预载永远无效（缓存空），用户点播放只能现下现播（黑屏缓冲）。
                        if heal_exhausted.load(Ordering::Relaxed) {
                            // 候选链已耗尽：什么都不做。此前这里每 500ms 重复
                            // diag + PlayState 整体重置——进度/时长 0↔实际值来回
                            // 闪的"UI 鬼畜"根源。点播放 → open-effect 检测 Error
                            // 绕过捷径完整重开，会重新登记候选链并清本标志。
                            return;
                        }
                        // 自愈换源：跳过"当前正在用"的源（就是刚失败的那个）。用
                        // `opened_url()` 精确比对而非死认 index 0——排序后主源未必
                        // 在 index 0，且从 0 取会重试一遍已失败的主源（实测 08h 镜像
                        // 失败后重复 open 08h，备用官方直链永远轮不到 → 播不出来）。
                        let sources = retry_sources.lock().unwrap();
                        let mut next: Option<(usize, String, Option<String>)> = None;
                        loop {
                            let idx = retry_index.fetch_add(1, Ordering::Relaxed);
                            let Some(cand) = sources.get(idx).cloned() else {
                                break;
                            };
                            // 跳过刚失败的那个源。**比对必须剥 `#音频` 后缀**：
                            // `opened_url()` 对 DASH 返回 "视频url#音频url"，候选链
                            // 存纯视频 url——不剥则比对恒 false，"跳过失败源"形同
                            // 虚设（实测 08h 失败后仍重复 open 08h，备用直链永远
                            // 轮不到 → 播不出来的又一根源）。
                            if p
                                .opened_url()
                                .is_some_and(|cur| cur.split('#').next().unwrap_or(cur) == cand.0)
                            {
                                continue; // 跳过刚失败的那个源
                            }
                            next = Some((idx, cand.0, cand.1));
                            break;
                        }
                        if let Some((idx, v, a)) = next {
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
                                // Error 态下 p.position() 已被 Erika 清零，必须用
                                // 最近有效位置（last_good_pos_ms）作为续播回退点，
                                // 否则换源后从 0 重播（"重新播放/进度归零"根因之一）。
                                let cur = last_good_pos_ms.load(Ordering::Relaxed) as f64 / 1000.0;
                                if cur > 1.0 {
                                    heal_resume_pos_ms.store((cur * 1000.0) as u64, Ordering::Relaxed);
                                } else {
                                    heal_resume_pos_ms.store(0, Ordering::Relaxed);
                                }
                                resume_after_heal.store(true, Ordering::Relaxed);
                                set2.call(|_| PlayState {
                                    is_playing: false,
                                    buffering: true, // 换源重试中，反馈"缓冲中"而非黑屏
                                    ..Default::default()
                                });
                            } else {
                                // 预载：换源后等 Ready 补发 preload。重新 open 会清
                                // Erika 的 pending_preload（bg_open_ok 置 None），
                                // 不能依赖排队自动执行 → 置标记由下方分支补发。
                                preload_pending.store(true, Ordering::Relaxed);
                                set2.call(|_| PlayState {
                                    is_playing: false,
                                    buffering: false,
                                    ..Default::default()
                                });
                            }
                        } else {
                            heal_exhausted.store(true, Ordering::Relaxed);
                            crate::diag("[self-heal] 所有候选源均已失败，停止重试（点播放可重开）");
                            preload_pending.store(false, Ordering::Relaxed);
                            resume_after_heal.store(false, Ordering::Relaxed);
                            heal_resume_pos_ms.store(0, Ordering::Relaxed);
                            // 保留其余字段（position/duration/rate 等）——Default
                            // 重建会让进度/时长归零闪烁（此前鬼畜的另一半根源）
                            set2.call(|mut prev| {
                                prev.is_playing = false;
                                prev.buffering = false;
                                prev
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
                    } else if !wants_play
                        && p_state == erika::core::PlayerState::Ready
                        && !p.is_playing()
                        && !heal_exhausted.load(Ordering::Relaxed)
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
                        static LAST_PRELOAD_DL: AtomicU64 = AtomicU64::new(u64::MAX);
                        static LAST_PRELOAD_GROWTH_MS: AtomicU64 = AtomicU64::new(0);
                        static LAST_PRELOAD_SWITCH_MS: AtomicU64 = AtomicU64::new(0);
                        let ndp = p.network_diag();
                        let total_dl = ndp.video.downloaded_bytes + ndp.audio.downloaded_bytes;
                        let now_ms = now_ms();
                        if LAST_PRELOAD_DL.swap(total_dl, Ordering::Relaxed) != total_dl {
                            LAST_PRELOAD_GROWTH_MS.store(now_ms, Ordering::Relaxed);
                        }
                        // 停滞基准取「上次增长」与「本源 open」较新者：换源后
                        // downloaded_bytes 从 0 重计，沿用旧基准会把新源起速期
                        // 误判成停滞（与饥饿换源同款处理）。
                        let growth_base = LAST_PRELOAD_GROWTH_MS
                            .load(Ordering::Relaxed)
                            .max(source_opened_at_ms.load(Ordering::Relaxed));
                        let stalled_ms = now_ms.saturating_sub(growth_base);
                        let in_flight =
                            ndp.video.prefetch_in_flight + ndp.audio.prefetch_in_flight;
                        let stalled = stalled_ms >= 12_000 && in_flight > 0;
                        // 冷却 15s：新源 open + 桶起速需要数秒，连续换只会
                        // 换源风暴（与饥饿换源 20s 冷却同义，预载期无播放
                        // 压力可稍短）。
                        let cooldown_ok = now_ms
                            .saturating_sub(LAST_PRELOAD_SWITCH_MS.load(Ordering::Relaxed))
                            >= 15_000;
                        if stalled && cooldown_ok {
                            if let Some(failed) = p.opened_url().map(String::from) {
                                crate::service::video::note_host_error(&failed);
                            }
                            // 跳过当前源取下一候选（与 Error 自愈共用 retry_index
                            // 游标；比对剥 `#音频` 后缀，见 Error 分支注释）
                            let current = p
                                .opened_url()
                                .map(|s| s.split('#').next().unwrap_or(s).to_string());
                            let mut next: Option<(String, Option<String>)> = None;
                            {
                                let sources = retry_sources.lock().unwrap();
                                for _ in 0..sources.len() {
                                    let idx = retry_index.fetch_add(1, Ordering::Relaxed);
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
                                crate::diag(format!(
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
                                    LAST_PRELOAD_SWITCH_MS.store(now_ms, Ordering::Relaxed);
                                    source_opened_at_ms.store(now_ms, Ordering::Relaxed);
                                    LAST_PRELOAD_GROWTH_MS.store(now_ms, Ordering::Relaxed);
                                    // 换源后 Ready → 由 preload_pending 分支补发 preload
                                    preload_pending.store(true, Ordering::Relaxed);
                                }
                            } else {
                                heal_exhausted.store(true, Ordering::Relaxed);
                                crate::diag(
                                    "[preload-heal] 候选链已尽，停止预载期换源（点播放由 open-effect 兜底重开）",
                                );
                            }
                        }
                    } else if resume_after_heal.load(Ordering::Relaxed)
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
                        // 窗口 <1MB 时：先 seek 到续播位 + preload(30s)（暂停
                        // 态持续拉流，并行预取 ×3 生效），攒够或 8s 兜底到点
                        // 再 seek+play——等待期 UI 显示"缓冲中"转圈。
                        let gate_nd = p.network_diag();
                        let gate_window = gate_nd
                            .video
                            .cache_end
                            .saturating_sub(gate_nd.video.cache_start);
                        let gate_wall = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_millis() as u64)
                            .unwrap_or(0);
                        let gate_deadline =
                            start_gate_deadline_ms.load(Ordering::Relaxed);
                        let gate_open = gate_deadline != 0 && gate_wall >= gate_deadline;
                        // 起播水位按画质分级（8s 码率）：4K≈6MB / 1080P≈2.9MB
                        // / 720P≈1.9MB / 480P≈1MB——第一段缓冲要猛（用户定规）
                        let gate_qn = detail_for_report
                            .borrow()
                            .lock()
                            .unwrap()
                            .as_ref()
                            .map(|d| d.current_qn)
                            .unwrap_or(80);
                        let gate_start_at = (qn_demand_bps(gate_qn) as u64).max(512 * 1024);
                        if gate_window < gate_start_at && !gate_open {
                            if gate_deadline == 0 {
                                start_gate_deadline_ms
                                    .store(gate_wall + 8_000, Ordering::Relaxed);
                                let pos_ms0 = heal_resume_pos_ms.load(Ordering::Relaxed);
                                if pos_ms0 > 1000 {
                                    p.seek(pos_ms0 as f64 / 1000.0);
                                }
                                // **不调用 p.preload**：UI 路径上的 preload 与
                                // 播放内核锁互斥（实测整窗冻结）。窗口由 demux
                                // worker 暂停态自然预读增长（并行预取仍生效）。
                                crate::diag(format!(
                                    "[start-gate] 窗口 {:.2}MB <1MB → 等待自然预读，8s 兜底放行",
                                    gate_window as f64 / 1024.0 / 1024.0
                                ));
                            }
                            set2.call(|mut prev| {
                                prev.buffering = true;
                                prev
                            });
                        } else {
                            start_gate_deadline_ms.store(0, Ordering::Relaxed);
                            resume_after_heal.store(false, Ordering::Relaxed);
                            let pos_ms = heal_resume_pos_ms.load(Ordering::Relaxed);
                            let was_playing = p.is_playing();
                            if pos_ms > 1000 {
                                p.seek(pos_ms as f64 / 1000.0);
                            }
                            if !was_playing {
                                p.play();
                            }
                            crate::diag(format!(
                                "[self-heal] 换源 Ready → 续播 @{:.1}s（{}）",
                                pos_ms as f64 / 1000.0,
                                if was_playing { "Erika 已自动播，seek 归位" } else { "补 play" }
                            ));
                            set2.call(|_| PlayState {
                                is_playing: true,
                                buffering: false,
                                ..Default::default()
                            });
                        }
                    }
                    let pos = p.position();
                    let playing = p.is_playing();
                    let dur = p.duration().unwrap_or(0.0);
                    // 记录最近有效位置：播放中且位置>0.5s 才记（避免 0/起播抖动
                    // 污染）。self-heal（Error 态 position()=0）换源续播时取此值。
                    if playing && pos > 0.5 {
                        last_good_pos_ms.store((pos * 1000.0) as u64, Ordering::Relaxed);
                    }
                    // 新播放 run 第一 tick → 记录源打开时刻（源老化计时起点；
                    // 暂停/续播会重置连续播放计数，老化以连续播放时长近似）
                    if playing && playing_run_ticks.load(Ordering::Relaxed) == 0 {
                        let wall_now = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_millis() as u64)
                            .unwrap_or(0);
                        source_opened_at_ms.store(wall_now, Ordering::Relaxed);
                        age_rotated.store(false, Ordering::Relaxed);
                    }
                    // —— 续播纠偏：heal/降档重开期间用户又点了播放 → Erika 的
                    // pending_play 在 Ready 后从 0 自动开播，抢在续播 seek 之前
                    //（实测"播两三秒跳回从零"鬼打墙）。在播但明显低于续播目标
                    // 位 → 立即 seek 纠偏；到达/超过目标位 → 续播完成清标记。
                    if resume_after_heal.load(Ordering::Relaxed) && playing {
                        let resume_target =
                            heal_resume_pos_ms.load(Ordering::Relaxed) as f64 / 1000.0;
                        if resume_target > 1.0 && pos < resume_target - 5.0 {
                            p.seek(resume_target);
                            crate::diag(format!(
                                "[resume] 播放中纠偏 {pos:.1}s → {resume_target:.1}s（pending_play 抢跑）"
                            ));
                        } else {
                            resume_after_heal.store(false, Ordering::Relaxed);
                            heal_resume_pos_ms.store(0, Ordering::Relaxed);
                            start_gate_deadline_ms.store(0, Ordering::Relaxed);
                        }
                    }
                    // ===== 空降助手：片段跳过（赞助/推广/过场等）=====
                    // 每 tick 检查当前位置是否落在片段内，按类别动作处理：
                    // 总是跳过 → 直接 seek 到片段尾；跳过一次 → 本视频只跳一次；
                    // 手动跳过 → 置激活片段（控制栏上方显示"跳过片段"按钮）；
                    // 禁用 → 忽略。跳过时 Toast 提示 + 按设置上报统计。
                    if crate::sponsorblock::enabled() && pos > 0.5 {
                        let s = crate::sponsorblock::snapshot();
                        // 持锁借用而非克隆：本 tick 每 500ms 跑一次，旧实现把整个
                        // 片段 Vec（含 uuid/category 等 String）复制一遍只为只读
                        // 扫描。注意锁顺序固定 segs → skipped_once，无反向路径。
                        let segs_guard = sb_segments.lock().unwrap();
                        let mut manual_now: Option<(String, f64, f64, String)> = None;
                        let mut skip_to: Option<(f64, String, String)> = None; // (目标秒, 类别, uuid)
                        for seg in segs_guard.iter() {
                            if seg.action_type != "skip" {
                                continue; // mute/full/poi/chapter 暂不处理
                            }
                            let (start, end) = (seg.segment[0], seg.segment[1]);
                            if end - start < s.min_duration {
                                continue;
                            }
                            let action = crate::sponsorblock::action_of(&s, &seg.category);
                            let in_segment = pos >= start && pos < end;
                            match action {
                                crate::sponsorblock::SegmentAction::Disabled => {}
                                crate::sponsorblock::SegmentAction::AlwaysSkip
                                | crate::sponsorblock::SegmentAction::SkipOnce => {
                                    let already = action
                                        == crate::sponsorblock::SegmentAction::SkipOnce
                                        && sb_skipped_once.lock().unwrap().contains(&seg.uuid);
                                    if in_segment && !already {
                                        skip_to = Some((end, seg.category.clone(), seg.uuid.clone()));
                                        break;
                                    }
                                }
                                crate::sponsorblock::SegmentAction::ManualButton => {
                                    if in_segment {
                                        manual_now = Some((
                                            seg.uuid.clone(),
                                            start,
                                            end,
                                            // category_label 返回 &'static str，
                                            // 原实现 .to_string() 又分配一次
                                            crate::sponsorblock::category_label(&seg.category)
                                                .to_owned(),
                                        ));
                                        break;
                                    }
                                }
                            }
                        }
                        drop(segs_guard);
                        // 手动跳过按钮状态（渲染层 ≤500ms 延迟显示）
                        let mut m = sb_manual.lock().unwrap();
                        if *m != manual_now {
                            *m = manual_now;
                        }
                        drop(m);
                        // 执行跳过（每 tick 最多一个）
                        if let Some((target, category, uuid)) = skip_to {
                            p.seek(target);
                            // 只在这里为去重集合复制一份 uuid，后续上报/日志直接
                            // 用所有权转移（此前两次调用都各自克隆）
                            sb_skipped_once.lock().unwrap().insert(uuid.clone());
                            if s.show_toast {
                                set_sb_toast.call(Some((
                                    format!(
                                        "已跳过 {}（{:.0}秒）",
                                        crate::sponsorblock::category_label(&category),
                                        target - pos
                                    ),
                                    std::time::Instant::now(),
                                )));
                            }
                            if s.track_stats {
                                crate::sponsorblock::report_viewed(&uuid);
                            }
                            crate::diag(format!(
                                "[sb] 跳过 {category} 片段 → {target:.1}s"
                            ));
                        }
                    }
                    // 观看进度上报（B 站历史记录云同步根因）：播放中每 15s 向
                    // x/v2/history/report 上报一次当前位置。不报 → 账号云历史里
                    // 没有本客户端看过的视频 → 我的页历史记录永远是空的。
                    // 未登录/失败静默（report_watch_progress 内部处理）。
                    if playing && pos > 1.0 {
                        static LAST_REPORT_AT: AtomicU64 = AtomicU64::new(0);
                        let rep_now = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_millis() as u64)
                            .unwrap_or(0);
                        if rep_now.saturating_sub(LAST_REPORT_AT.load(Ordering::Relaxed)) >= 15_000 {
                            LAST_REPORT_AT.store(rep_now, Ordering::Relaxed);
                            let d = detail_for_report.borrow().lock().unwrap().clone();
                            let meta = d.map(|d| (d.aid, d.cid));
                            if let Some((aid, cid)) = meta {
                                crate::service::video::report_watch_progress(
                                    aid,
                                    cid,
                                    pos.max(0.0) as u64,
                                );
                            }
                        }
                    }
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
                    // —— 网络变化检测（用户要求）—— 每 30s 读一次 WiFi SSID：
                    // 网络名变化 = 网络环境切换 → 打日志 + 重置 ABR 冷却/计数，
                    // 让画质按新网络的实测带宽立即重新评估（est_bps 由 Erika
                    // 源实时估算，2s 内跟上新网络；重置冷却让升/降档不用等）。
                    {
                        static LAST_SSID_CHECK_AT: AtomicU64 = AtomicU64::new(0);
                        static LAST_SSID: std::sync::Mutex<Option<String>> =
                            std::sync::Mutex::new(None);
                        if now_ms.saturating_sub(LAST_SSID_CHECK_AT.load(Ordering::Relaxed))
                            >= 30_000
                        {
                            LAST_SSID_CHECK_AT.store(now_ms, Ordering::Relaxed);
                            if let Some(ssid) = current_ssid() {
                                let mut last = LAST_SSID.lock().unwrap();
                                if last.as_deref() != Some(ssid.as_str()) {
                                    crate::diag(format!(
                                        "[net] 网络切换: {:?} -> {ssid}（重置 ABR 冷却，重新评估画质）",
                                        *last
                                    ));
                                    *last = Some(ssid);
                                    abr_last_downshift_ms.store(0, Ordering::Relaxed);
                                    abr_ticks.store(0, Ordering::Relaxed);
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
                        crate::diag(format!(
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
                        crate::diag(format!(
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
                    // —— 画质"自动"模式（ABR）：带宽感知动态升降档 ——
                    // 仅在用户显式选择「自动」（设置页偏好或画质菜单）时生效
                    //（auto_on）；固定档位绝不自动升降（用户定规）。
                    // - 饥饿：实测供给（视频+音频源内 est_bps，字节/秒×8 与
                    //   位/秒需求对齐）持续低于当前画质需求 ×1.15 达 2s →
                    //   **一次跳到带宽可承载的最高档**（qualities 里需求
                    //   ≤ 供给的最高档；720P 起步的弱网用户在数秒内直达
                    //   360P/480P，不再逐档试探死扛）——用户要求"卡顿就降"。
                    // - 充裕：供给持续 ≥ 需求 ×1.6 达 10s → 自动升一档
                    //   （逐步试探，升档谨慎防抖动）。
                    // 任何调整后 10s 防抖（降档方向）；升档额外要求距上次
                    // 调整 30s（防刚降就升的乒乓）。已到最低/最高可用档不调。
                    // 手动模式（用户选过具体档）：不干预，尊重手动选择。
                    let nd2 = p.network_diag();
                    // ABR 与 starve 同 tick 防双开：本 tick 若 ABR 已触发重开（降档
                    // **或升档**——两者都是 set_qn 重开、都从 0 起步），跳过 starve
                    // 换源，避免一次 tick 内既 set_qn 重开又 open_dash 重开的竞态
                    //（观感"重新播放"）。
                    let mut abr_reopened_this_tick = false;
                    // **策略判定用源内 est_bps，不用宿主 0.3s 差分**（download_speed_bps）。
                    // 差分基于「段完成才累加」的 downloaded_bytes：慢网下一个预取段要
                    // 数秒到十几秒才完成，传输期间它不增长 → 差分恒为 0 → 把「正在
                    // 缓慢下载」误判成「无供给」，于是饥饿换源 / ABR 连环降档——用户
                    // 反馈的「无故换源」「自动降级画质」正源于此。
                    // est_bps 是 Erika 源内 2s 滑动 EMA，跨 poll 平滑累积，才反映真实的
                    // 供给能力（source.rs 的 est_bps 注释明确警告过宿主差分会误导 ABR）。
                    // 差分仍保留在 download_speed_bps 供诊断浮窗显示（观感灵敏）。
                    let supply_bps = nd2.video.est_bps + nd2.audio.est_bps;
                    let auto_on = *auto_qn.borrow();
                    // ABR poll 每 250ms 一次：只读 current_qn + qualities。**clone
                    // 整模型而非持锁借用**——250ms 频率下 clone 几十 KB 开销微秒级
                    // 可忽略，但持锁借用会把 guard 延长到 tick 末尾，使同 tick 后续
                    // 任何 detail.lock() 变成非递归锁重入自死锁（2026-09-01 事故：
                    // 进度心跳/stall 重开撞车 → AppHang）。独立 clone 锁立即释放，
                    // 零风险。clone 出 owned Option，下方 .as_ref() 语义不变。
                    let detail_now = detail_for_report.borrow().lock().unwrap().clone();
                    if auto_on && playing && supply_bps > 0.0 {
                        let demand_bps = detail_now
                            .as_ref()
                            .map(|d| qn_demand_bps(d.current_qn))
                            .unwrap_or(f64::INFINITY);
                        // 视频缓冲窗（字节）= ABR 判定的核心信号。瞬时 supply
                        // 单独用会误判：CDN 在缓冲填满后节流，supply≈consumption
                        // 属健康稳态；切档/换源后爬坡期 supply 又必然偏低——
                        // 二者都会被当成"饥饿"，导致 1080P→360P 连环降档（实测
                        // 反馈）。窗大=余粮充足不降；窗收缩到低位+供给不足=真
                        // 断粮才降。
                        let v_window =
                            nd2.video.cache_end.saturating_sub(nd2.video.cache_start);
                        let since_adjust = now_ms
                            .saturating_sub(abr_last_downshift_ms.load(Ordering::Relaxed));
                        // 降档阈值 **0.8×**（曾有 1.15×）：实测 B站 CDN 把单流
                        // 限速到「≈1×码率」（1080P 给 379KB/s、720P 给 241KB/s，
                        // 全程贴着需求）——1.15× 在任何档位都达不到，导致每个
                        // 档位都被判饥饿、一路降到 360P（实测反馈）。供给 ≥0.8×
                        // 需求时缓冲（demux 队列 40s+）足以吸收波动，不降。
                        if supply_bps * 8.0 < demand_bps * 0.8 {
                            // —— 饥饿 → 逐档降级（用户策略）——
                            // 降档序列：**优先 720P**（画质还行、勉强能看）；720P 仍
                            // 卡顿才降 480P；360P 一般不用，仅作 480P 也卡死时的
                            // 保底。不再"一步跳到带宽可承载最高档"（那会直接从
                            // 1080P 掉到 360P，画质跳变太大）。
                            let ticks = abr_ticks.fetch_add(1, Ordering::Relaxed) + 1;
                            // 三重稳定门槛：降档计时达成 + 距上次调整 10s +
                            // **连续播放 ≥15s**（切档/换源后缓冲爬坡期数据失真，
                            // 不判）+ **缓冲窗 <8MB**（窗大=余粮充足，绝不降）
                            if ticks >= 4
                                && since_adjust >= 10_000
                                // 用**累计**播放计数（不因卡顿清零）判定，而非
                                // 连续计数：慢网下播放被缓冲耗尽反复打断，连续
                                // 计数永远达不到阈值 → ABR 永不降档 → 持续卡顿。
                                // 12 tick × 500ms = 累计播放 6s 即可降档。
                                && abr_played_ticks.load(Ordering::Relaxed) >= 12
                                && v_window < 8 * 1024 * 1024
                            {
                                // **一次跳到实测带宽可承载的最高档**（需求 ≤
                                // 供给×0.75 留余量），绝不逐档试探——每档切换
                                // = 一次重开，1080P→720→480→360 四连跳（实测
                                // 反馈）是极差体验。跳到目标档后若仍饥饿，走
                                // 饥饿换源/受控缓冲；网络转好由升档路径升回。
                                let next_qn = detail_now.as_ref().and_then(|d| {
                                    d.qualities
                                        .iter()
                                        .map(|(q, _)| *q)
                                        .filter(|q| {
                                            *q < d.current_qn
                                                && qn_demand_bps(*q) <= supply_bps * 8.0 * 0.75
                                        })
                                        .max()
                                        // 全部档位都不达标（供给低于最低档需求×
                                        // 余量）→ 最低可用档保底
                                        .or_else(|| d.qualities.iter().map(|(q, _)| *q).min())
                                });
                                if let Some(nq) = next_qn {
                                    crate::diag(format!(
                                        "[abr] 自动降档 {} -> {}（供给 {:.0}KB/s < 需求 {:.0}KB/s）",
                                        detail_now.as_ref().map(|d| d.current_qn).unwrap_or(0),
                                        nq,
                                        supply_bps / 1024.0,
                                        demand_bps / 8.0 / 1024.0
                                    ));
                                    abr_last_downshift_ms.store(now_ms, Ordering::Relaxed);
                                    abr_ticks.store(0, Ordering::Relaxed);
                                    // 降档后新档缓冲爬坡期数据失真 → 累计播放重新计
                                    abr_played_ticks.store(0, Ordering::Relaxed);
                                    let nq_label = detail_now
                                        .as_ref()
                                        .and_then(|d| d.qualities.iter().find(|(q, _)| *q == nq))
                                        .map(|(_, l)| l.clone())
                                        .unwrap_or_else(|| format!("qn={nq}"));
                                    set_notice.call(Some(format!(
                                        "网速不足，自动降到「{nq_label}」以保证流畅播放…"
                                    )));
                                    // 标记本 tick 已重开（=一次重开），starve
                                    // 判据据此跳过，避免与换源重开同 tick 双开。
                                    abr_reopened_this_tick = true;
                                    set_qn.call(nq);
                                } else {
                                    // 已是最低可用档：重置计数，避免每次 poll 空转
                                    abr_ticks.store(0, Ordering::Relaxed);
                                }
                            }
                        } else if supply_bps * 8.0 > demand_bps * 1.6 {
                            // —— 带宽充裕 → 升档（网络质量分层，用户策略）——
                            // **网络质量界定（标准确定）**：
                            //   好网络 = 实测供给 ≥ 2MB/s（用户标准）→ 优先
                            //   最高可用档（4K/1080P60/1080P，能流畅就行）。
                            //   中网络 = 0.48~2MB/s（1080P 实际码率 ~3Mbps，
                            //   0.48MB/s≈3.8Mbps 是"能流畅 1080P"的物理分界）
                            //   → 升到 1080P 系列（不试 4K，卡顿少）。
                            //   差网络 = < 0.48MB/s → 不升档（720P 策略，
                            //   卡顿走降档到 480P/360P）。
                            // 实测供给 = 源内 est_bps（持续测速，网络切换后
                            // 2s 内自动跟上；SSID 变化还会重置冷却立即评估）。
                            let up_ticks = abr_ticks.fetch_add(1, Ordering::Relaxed) + 1;
                            // 升档额外要求缓冲窗 >12MB：余粮充足才说明当前网络
                            // 有真实富余（防止刚降完就升的乒乓）
                            if up_ticks >= 20
                                && since_adjust >= 30_000
                                && v_window > 12 * 1024 * 1024
                            {
                                if supply_bps >= 2.0 * 1024.0 * 1024.0 {
                                    // 好网络（≥2MB/s）：升到最高可用档
                                    let next_qn = detail_now.as_ref().and_then(|d| {
                                        d.qualities
                                            .iter()
                                            .filter(|(q, _)| {
                                                *q > d.current_qn && *q <= d.max_available_qn
                                            })
                                            .map(|(q, _)| *q)
                                            .max()
                                    });
                                    if let Some(nq) = next_qn {
                                        crate::diag(format!(
                                            "[abr] 好网络（{:.0}KB/s ≥ 2MB/s）升最高档 {} -> {}",
                                            supply_bps / 1024.0,
                                            detail_now.as_ref().map(|d| d.current_qn).unwrap_or(0),
                                            nq
                                        ));
                                        abr_last_downshift_ms.store(now_ms, Ordering::Relaxed);
                                        abr_ticks.store(0, Ordering::Relaxed);
                                        // 升档同样是"重开当前流、从 0 爬坡"，与降档
                                        // 一样要让 starve 本 tick 让路（否则升档 +
                                        // 换源双开 → 连续两次重开 = 重新播放观感）。
                                        abr_reopened_this_tick = true;
                                        set_notice.call(Some("正在切换画质…".to_string()));
                                        set_qn.call(nq);
                                    } else {
                                        abr_ticks.store(0, Ordering::Relaxed); // 已最高
                                    }
                                } else if supply_bps >= 480.0 * 1024.0 {
                                    // 中网络（0.48~2MB/s）：升到 1080P 系列（≤116）
                                    let next_qn = detail_now.as_ref().and_then(|d| {
                                        d.qualities
                                            .iter()
                                            .filter(|(q, _)| {
                                                *q > d.current_qn
                                                    && *q <= d.max_available_qn
                                                    && *q <= 116
                                            })
                                            .map(|(q, _)| *q)
                                            .max()
                                    });
                                    if let Some(nq) = next_qn {
                                        crate::diag(format!(
                                            "[abr] 中网络（{:.0}KB/s）升 1080P 档 {} -> {}",
                                            supply_bps / 1024.0,
                                            detail_now.as_ref().map(|d| d.current_qn).unwrap_or(0),
                                            nq
                                        ));
                                        abr_last_downshift_ms.store(now_ms, Ordering::Relaxed);
                                        abr_ticks.store(0, Ordering::Relaxed);
                                        abr_reopened_this_tick = true; // 同上升档让路
                                        set_notice.call(Some("正在切换画质…".to_string()));
                                        set_qn.call(nq);
                                    } else {
                                        abr_ticks.store(0, Ordering::Relaxed); // 已最高/已是 1080P
                                    }
                                } else {
                                    // 差网络：不升档（720P 策略稳定），重置计数
                                    abr_ticks.store(0, Ordering::Relaxed);
                                }
                            }
                        } else {
                            abr_ticks.store(0, Ordering::Relaxed);
                        }
                    } else {
                        abr_ticks.store(0, Ordering::Relaxed);
                    }
                    // 饥饿判据与卡死重开共用的"下载增长"基准静态量（模块级作用域，
                    // 供下方 stall 与 starve 两个并列分支共同读取——此前它们声明在
                    // starve 分支内部，stall 分支看不到 → 编译报错）。
                    static LAST_STARVE_DL: AtomicU64 = AtomicU64::new(u64::MAX);
                    static LAST_DL_GROWTH_MS: AtomicU64 = AtomicU64::new(0);
                    static LAST_SOURCE_SWITCH_MS: AtomicU64 = AtomicU64::new(0);
                    // —— 卡死保护：播放中位置冻结 + 网络供给≈0 持续 15s → 重开 ——
                    // 场景：网络瞬断/连接挂起，Erika 要等 60s body 超时才报错；
                    // 主动重开（重建 demux + 连接）让恢复的网络立即续播。
                    // seek 锁定期不判（seek 后追赶阶段 pos 本来就冻结）。重开
                    // 复用 self-heal 的"Ready 后补 play + seek"机制续播当前位置。
                    let seek_lock =
                        now_ms.saturating_sub(LAST_SEEK_AT.load(Ordering::Relaxed)) < SEEK_LOCK_MS;
                    if playing && !seek_lock {
                        let pos_ms = (pos * 1000.0) as u64;
                        let last_ms = stall_last_pos_ms.load(Ordering::Relaxed);
                        let stalled = last_ms != u64::MAX && pos_ms.abs_diff(last_ms) <= 150;
                        if stalled && supply_bps < 10.0 * 1024.0 {
                            let ticks = stall_ticks.fetch_add(1, Ordering::Relaxed) + 1;
                            let since_reopen =
                                now_ms.saturating_sub(stall_last_reopen_ms.load(Ordering::Relaxed));
                            if ticks >= 30 && since_reopen >= 30_000 {
                                stall_last_reopen_ms.store(now_ms, Ordering::Relaxed);
                                stall_ticks.store(0, Ordering::Relaxed);
                                // 刷新源打开时刻：重开后新源从 0 重新累计下载，避免
                                // 饥饿判据的 growth_base 沿用旧基准把新源起速期误判
                                // 成停滞（否则重开后又被饥饿换源，形成转圈循环）。
                                source_opened_at_ms.store(now_ms, Ordering::Relaxed);
                                // 同步刷新"下载增长基准"：growth_base 取它与
                                // source_opened_at_ms 的较新者，只刷前者在当下等价；
                                // 但那是一层隐式耦合——哪天 .max() 被改成单值读取，
                                // stall 重开会立刻退化为换源风暴。显式双写更安全。
                                LAST_DL_GROWTH_MS.store(now_ms, Ordering::Relaxed);
                                crate::diag(format!(
                                    "[stall] 播放冻结约 {}s 且供给≈0 → 重开当前源 @{pos:.1}s",
                                    ticks / 2
                                ));
                                // 重开当前源：先 pause_rendering（open 期竞态防护，
                                // 与 open-effect 同款时序），100ms 后恢复渲染。
                                let d = detail_for_report.borrow().lock().unwrap().clone();
                                if let Some(d) = d {
                                    p.pause_rendering();
                                    let r = match (&d.dash_video_url, &d.dash_audio_url) {
                                        (Some(v), Some(a)) => Some(p.open_dash(v, a)),
                                        _ => None,
                                    };
                                    match r {
                                        Some(Ok(())) => {
                                            // 续播标记：新源 Ready 后 poll 补 play + seek
                                            resume_after_heal.store(true, Ordering::Relaxed);
                                            heal_resume_pos_ms
                                                .store((pos.max(0.0) * 1000.0) as u64, Ordering::Relaxed);
                                            let p2 = player.clone();
                                            let opened2 = opened_ref.clone();
                                            if let Ok(timer) = DispatcherTimer::new_one_shot(
                                                Duration::from_millis(100),
                                                move || {
                                                    *opened2.borrow_mut() = true;
                                                    let mut g = p2.borrow_mut();
                                                    if let Some(pp) = g.as_mut() {
                                                        pp.resume_rendering();
                                                    }
                                                },
                                            ) {
                                                let cell = one_shot_timers.borrow().clone();
                                                let mut v = cell.lock().unwrap();
                                                v.push((ONE_SHOT_TID.fetch_add(1, Ordering::Relaxed), timer));
                                                while v.len() > 16 {
                                                    v.remove(0);
                                                }
                                            }
                                        }
                                        Some(Err(e)) => {
                                            crate::diag(format!("[stall] 重开提交失败: {e}"));
                                            p.resume_rendering();
                                        }
                                        None => p.resume_rendering(),
                                    }
                                }
                            }
                        } else {
                            stall_ticks.store(0, Ordering::Relaxed);
                            stall_last_pos_ms.store(pos_ms, Ordering::Relaxed);
                        }
                    } else {
                        stall_ticks.store(0, Ordering::Relaxed);
                    }
                    // —— 饥饿处理：供给持续低于画质需求 → 先换源，链尽才停播 ——
                    // 一卡一卡 = 缓冲饥饿（下载速度跟不上解码消费），位置仍在
                    // 走，上面的卡死保护（冻结检测）管不到。
                    // 判定门槛（三个都满足才算真饥饿）：
                    //   1. 连续播放 ≥10s——启动/换源后的缓冲爬坡期速度低+窗口小
                    //      是正常填充（修"刚开播 @1.6s 被误暂停"）；
                    //   2. 视频缓冲窗 <3MB——窗大说明余粮充足，缓冲充满时 CDN
                    //      节流停发的 supply=0 不是饥饿；
                    //   3. 供给 < 0.6×画质需求。
                    // 处置：持续 3s → 链里还有候选就静默换下一跳（Ready 后从
                    // 当前位置续播）；候选链已尽 → 暂停 + 明确告知（15s 冷却）。
                    if playing && !seek_lock {
                        let playing_run = playing_run_ticks.fetch_add(1, Ordering::Relaxed) + 1;
                        // ABR 累计播放计数：不因卡顿/暂停清零（见定义处注释）
                        abr_played_ticks.fetch_add(1, Ordering::Relaxed);
                        let demand_bps = qn_demand_bps(
                            detail_now.as_ref().map(|d| d.current_qn).unwrap_or(80),
                        );
                        let v_window =
                            nd2.video.cache_end.saturating_sub(nd2.video.cache_start);
                        // —— 饥饿换源的「有效性确认」+ 冷却（修"无故换源/连续转圈"）——
                        // 换源成立的前提是「当前源不给数据」。若数据正在缓慢到达，
                        // 换到别的源同样慢，换源只带来重新 open + 转圈 + 从零爬坡，
                        // 是纯粹的体验倒退（用户反馈的"无故换源"正来源于此）。
                        // 因此只在源确实没在产出时才判饥饿：
                        //   ① 没有任何在飞预取段（prefetch_in_flight == 0）；或
                        //   ② 有在飞段但累计下载字节已停滞 ≥8s（连接挂死）。
                        // 慢而连续的下载（字节持续在涨）= 单纯网络慢，交给缓冲与
                        // ABR 降档吸收，绝不换源。
                        let total_dl =
                            nd2.video.downloaded_bytes + nd2.audio.downloaded_bytes;
                        let prev_dl = LAST_STARVE_DL.swap(total_dl, Ordering::Relaxed);
                        if prev_dl == u64::MAX || total_dl > prev_dl {
                            LAST_DL_GROWTH_MS.store(now_ms, Ordering::Relaxed);
                        }
                        // 停滞基准取「上次增长时刻」与「本源 open 时刻」的较新者：
                        // 换源后 downloaded_bytes 从 0 重新累计，沿用旧基准会把
                        // 换源瞬间误判成停滞（新源还没来得及开始下数据）。
                        let growth_base = LAST_DL_GROWTH_MS
                            .load(Ordering::Relaxed)
                            .max(source_opened_at_ms.load(Ordering::Relaxed));
                        let stalled = now_ms.saturating_sub(growth_base) >= 8_000;
                        let source_idle = nd2.video.prefetch_in_flight == 0 || stalled;
                        // 换源冷却 20s：新源 open + 预取起速需要数秒，若供给还没爬
                        // 起来就判"新源也慢"继续换，会形成连续换源风暴（一直转圈、
                        // 反复重播）。冷却期内只缓冲、不换源。
                        let switch_ready = now_ms
                            .saturating_sub(LAST_SOURCE_SWITCH_MS.load(Ordering::Relaxed))
                            >= 20_000;
                        let starving = playing_run >= 20
                            && v_window < 3 * 1024 * 1024
                            && supply_bps * 8.0 < 0.6 * demand_bps
                            && source_idle
                            && switch_ready
                            // 本 tick 已因 ABR 升降档重开过一次，不再叠加换源重开
                            // （避免一次 tick 内双开 → 从 0 重播的观感）。
                            && !abr_reopened_this_tick;
                        if starving {
                            let ticks = starve_ticks.fetch_add(1, Ordering::Relaxed) + 1;
                            if ticks >= 6 {
                                starve_ticks.store(0, Ordering::Relaxed);
                                // —— 挑下一个候选源（两个约束）——
                                // ① **跳过正在播的那个源**：候选链 index 0 就是本次
                                //    open 的主源，重开自己 = 一次纯转圈、零收益
                                //   （换源的意义是换到**别的**节点）。用
                                //   `opened_url()` 精确比对而非死认 index 0——自愈
                                //   可能已经把当前源换成链中间某一跳。
                                // ② **扫描有界**：至多把链走一遍就停（此前
                                //    starve_index 无上界，长视频连续饥饿会一路
                                //    fetch_add 越界，每 tick 白拿一次锁）。
                                // 比对剥 `#音频` 后缀（DASH opened_url 是
                                // "视频url#音频url"，候选链存纯视频 url，不剥恒
                                // 不等 → "跳过当前源"失效，换源会重开自己）。
                                let current_url = p
                                    .opened_url()
                                    .map(|s| s.split('#').next().unwrap_or(s).to_string());
                                let chain_len = retry_sources.lock().unwrap().len();
                                let mut next: Option<(String, Option<String>)> = None;
                                for _ in 0..chain_len {
                                    let idx = starve_index.fetch_add(1, Ordering::Relaxed);
                                    let Some(cand) =
                                        retry_sources.lock().unwrap().get(idx).cloned()
                                    else {
                                        break;
                                    };
                                    if current_url.as_deref() == Some(cand.0.as_str()) {
                                        continue;
                                    }
                                    next = Some(cand);
                                    break;
                                }
                                if let Some((v, a)) = next {
                                    // 饥饿换源：复用自愈续播机制（Ready 后补
                                    // seek+play），对用户只是"缓冲一下"而非暂停
                                    crate::diag(format!(
                                        "[starve] 供给 {:.0}KB/s < 需求 {:.0}KB/s 持续 3s → 换源 @{pos:.1}s",
                                        supply_bps / 1024.0,
                                        demand_bps / 8.0 / 1024.0
                                    ));
                                    resume_after_heal.store(true, Ordering::Relaxed);
                                    heal_resume_pos_ms
                                        .store((pos.max(0.0) * 1000.0) as u64, Ordering::Relaxed);
                                    let r = match &a {
                                        Some(audio) => p.open_dash(&v, audio),
                                        None => p.open(&v),
                                    };
                                    match r {
                                        Ok(()) => {
                                            // **提交成功后才计时**（修"故障源白拿宽限"）：
                                            // 冷却/爬坡宽限是给"新源起速"用的，open
                                            // 提交失败说明根本没换成——此时若已刷新，
                                            // 坏源会额外白拿 20s 冷却 + 8s 停滞宽限
                                            // 才可能被下一次换源替换掉。
                                            LAST_SOURCE_SWITCH_MS.store(now_ms, Ordering::Relaxed);
                                            // 刷新源打开时刻与下载增长基准：新源从 0
                                            // 重新累计 downloaded_bytes，沿用旧基准会
                                            // 把新源起速期误判成"停滞≥8s"→ 冷却一过
                                            // 立刻再换（换源风暴）。刷新后新源有完整
                                            // 的 8s 爬坡宽限。
                                            source_opened_at_ms.store(now_ms, Ordering::Relaxed);
                                            LAST_DL_GROWTH_MS.store(now_ms, Ordering::Relaxed);
                                        }
                                        Err(e) => {
                                            crate::diag(format!("[starve] 换源提交失败: {e}（不进入冷却，下 tick 可立即重试）"));
                                        }
                                    }
                                    set2.call(|mut prev| {
                                        prev.is_playing = false;
                                        prev.buffering = true; // 换源中反馈"缓冲中"
                                        prev
                                    });
                                } else {
                                    // 候选链已尽：**不暂停**（用户定规：缓冲不
                                    // 足也保持播放态，只显示缓冲——自动暂停会让
                                    // 用户困惑并反复点播放，与续播逻辑打架）。
                                    // 内核缓冲耗尽后自然定格末帧等数据，到位自
                                    // 动续播；冻结 >15s 由卡死保护换源兜底。
                                    // net_notice_active 兼作提示去重（供给恢复
                                    // 15s 后由健康检测清除）。
                                    if !net_notice_active.swap(true, Ordering::Relaxed) {
                                        crate::diag(format!(
                                            "[starve] 供给 {:.0}KB/s < 需求 {:.0}KB/s 且候选链已尽 → 缓冲中（不暂停）@{pos:.1}s",
                                            supply_bps / 1024.0,
                                            demand_bps / 8.0 / 1024.0
                                        ));
                                        set_notice.call(Some(
                                            "网络较慢，正在缓冲，稍后自动继续播放…可降低画质或更换 CDN 镜像".to_string(),
                                        ));
                                    }
                                    set2.call(|mut prev| {
                                        prev.buffering = true;
                                        prev
                                    });
                                }
                            }
                        } else {
                            starve_ticks.store(0, Ordering::Relaxed);
                        }
                        // 恢复检测：供给充足持续 5s → 自动清除网络提示
                        if supply_bps * 8.0 >= demand_bps {
                            let healthy = healthy_ticks.fetch_add(1, Ordering::Relaxed) + 1;
                            if healthy >= 10 && net_notice_active.swap(false, Ordering::Relaxed) {
                                healthy_ticks.store(0, Ordering::Relaxed);
                                set_notice.call(None);
                                crate::diag("[starve] 供给恢复 → 清除网络提示");
                            }
                        } else {
                            healthy_ticks.store(0, Ordering::Relaxed);
                        }
                    } else {
                        starve_ticks.store(0, Ordering::Relaxed);
                        playing_run_ticks.store(0, Ordering::Relaxed);
                    }
                    // —— 进度心跳（每 5s 落盘，PiliPlus 同款节奏）——
                    // 切视频/关窗时已有进度保存，但崩溃/强杀/断电会丢掉整个
                    // 会话的进度；心跳把丢失窗口压到 ≤5s。只在播放中写（暂停
                    // 时位置不变，重复写无意义）。
                    {
                        static LAST_PROGRESS_SAVE_MS: AtomicU64 = AtomicU64::new(0);
                        let wall_ms = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_millis() as u64)
                            .unwrap_or(0);
                        if playing
                            && wall_ms.saturating_sub(
                                LAST_PROGRESS_SAVE_MS.load(Ordering::Relaxed),
                            ) >= 5_000
                        {
                            LAST_PROGRESS_SAVE_MS.store(wall_ms, Ordering::Relaxed);
                            if pos > 10.0
                                && let Some(d) = detail_for_report.borrow().lock().unwrap().clone()
                                {
                                    save_progress(&d.bvid, pos);
                                // 服务端上报由 poll 的 15s 路径负责（见
                                // report_watch_progress 既有调用点），不在此重复
                            }
                        }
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
                    };
                    // 程序更新 Slider：记录时间戳与目标值。reconciler 在下一 UI 帧
                    // 异步应用 Slider.Value，on_value_changed 那时才触发——布尔标志会
                    // 提前复位，必须用时间戳让回调识别程序刷新（循环播放根因）。
                    // 同时存目标值：全屏渲染卡顿导致应用延迟 >250ms 时时间戳判定
                    // 失效，on_value_changed 用值匹配兜底识别程序刷新。
                    LAST_PROG_UPDATE_AT.store(now_ms, Ordering::Relaxed);
                    LAST_PROG_VALUE.store((shown_pos * 1000.0) as u64, Ordering::Relaxed);
                    set2.call(move |_| cur);
                }
                let _ = was_ended;
            }) {
                *t_ref.borrow_mut() = Some(t);
            }
        }
    });

    // ===================== 渲染 =====================
    // detail 未就绪：**立即进播放页**（PiliPlus 式——点击卡片直接看到播放器，
    // 加载全程在后台，不做"正在加载视频"转圈页）。**版式与正常布局完全一致**
    // （左列播放器 STAR + 简介区 + 右列 320），播放器区黑底占位——不会出现
    // 占位播放器占满整个窗口、详情区被挤没的版式跳变。只有加载失败才提示。
    if detail.borrow().lock().unwrap().is_none() {
        // 失败反馈：detail_mutation 变 Error 即加载失败（bvid 无效/view 接口
        // 报错/12s 超时）。此前仅依赖 detail_error bool，但全工程没有置 true
        // 的路径 → 失败后永远停留黑屏占位，用户看到的是"点开就卡住"而非报错
        // （APP 推荐 bvid 生成算法坏掉时必现）。Error 文案多为友好中文
        // （网络/风控/超时），直接展示；异常路径兜底通用提示。
        let detail_fail_reason = match &detail_mutation {
            MutationState::Error(e) => Some(e.clone()),
            _ => None,
        };
        let body: Element = if detail_error.0 || detail_fail_reason.is_some() {
            vstack((
                text_block("加载失败")
                    .font_size(18.0)
                    .bold()
                    .foreground(TEXT_PRIMARY),
                text_block(
                    detail_fail_reason
                        .as_deref()
                        .unwrap_or("请检查网络后重试"),
                )
                .foreground(TEXT_SECONDARY)
                .wrap(),
            ))
            .spacing(8.0)
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .into()
        } else {
            // 纯黑播放器区占位（无转圈无文字——PiliPlus 直进播放页）
            Element::Empty
        };
        // 主布局：左列（播放器 STAR + 简介区占位）+ 右列 320 占位，与正常
        // 布局相同的 rows/cols/padding（播放器区高度 = 正常播放页的高度）。
        let body_grid = grid((
            grid((
                border(body)
                    .background(Color {
                        a: 255,
                        r: 0x0B,
                        g: 0x0B,
                        b: 0x0F,
                    })
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .vertical_alignment(VerticalAlignment::Stretch),
                // 简介区占位（INFO_AREA_H 高度，透明）
                border(Element::Empty),
            ))
            .rows([GridLength::STAR, GridLength::Pixel(INFO_AREA_H)])
            .row_spacing(12.0),
            // 右列占位（320，透明）
            border(Element::Empty),
        ))
        .columns([GridLength::STAR, GridLength::Pixel(320.0)])
        .column_spacing(16.0)
        .padding(Thickness {
            top: TITLEBAR_H + 16.0,
            ..Thickness::uniform(16.0)
        });
        // 叠加 WinUI 标题栏（不占布局行，同正常布局）
        let body_element: Element = body_grid.into();
        return grid((
            body_element,
            TitleBar::new("Bili-rs 播放")
                .vertical_alignment(VerticalAlignment::Top)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .height(TITLEBAR_H),
        ))
        .into();
    }

    // detail 同评论区数据：持锁借用而非每 tick 克隆（VideoDetailModel 含
    // 标题/简介/分P/related 全套 String，渲染 tick 高频重跑时纯浪费）。
    // 所有使用点均为只读借用，无 move；guard 存活到渲染函数结束。
    let detail_ref = detail.borrow();
    let detail_guard = detail_ref.lock().unwrap();
    let detail_data: &VideoDetailModel = detail_guard.as_ref().expect("checked");

    let set_bvid = bvid.1.clone();
    let set_play = play_state.1.clone();

    // 评论区渲染数据（comment_mutation 状态变化驱动重渲染）：
    // **持锁借用而非每帧克隆**。渲染函数由播放状态 500ms tick + 各交互
    // 高频重跑，旧实现每次重渲染把整个评论/回复 Vec 连同全部 String 克隆
    // 一遍（几百条 = 上千次 String 分配），克隆结果只用于本次构建 Element。
    // 换成 guard 存活到渲染函数结束、直接传 slice——零分配。
    // 安全性：渲染期间没有其他路径 lock 这两个 Mutex 或 borrow 这些
    // HookRef（后台 fetch / 滚动回调都在渲染函数之外执行）；后台线程在
    // 渲染期间恰好写回时会被锁短暂阻塞几 ms，无害。
    let comments_ref = comments.borrow();
    let comment_items = comments_ref.lock().unwrap();
    let comment_total_val = *comment_total.borrow().lock().unwrap();
    let comment_loading = matches!(&comment_mutation, MutationState::Loading);
    // 楼中楼下钻视图快照（thread_mutation 驱动重渲染）——同上持锁借用
    let thread_open_item = thread_root.0.clone();
    let thread_replies_ref = thread_replies.borrow();
    let thread_items = thread_replies_ref.lock().unwrap();
    let thread_total_val = *thread_total.borrow().lock().unwrap();
    let thread_is_end_val = thread_is_end.borrow().load(Ordering::Relaxed);
    let thread_loading = matches!(&thread_mutation, MutationState::Loading);

    // 流诊断小浮窗（叠在视频区左上角）：实时流状态摘要，点击展开大浮窗。
    //
    // 「缓冲百分比」用 cache_end / content_length（总缓冲进度，单调递增，反映桶覆盖），
    // 而非旧版的 cache_end - cache_start（demux 滑动窗口，恒定 ~4.3MB，对用户无意义）。
    let net = diag_net.0;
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
        Some(
            (net.audio.cache_end.saturating_sub(net.audio.cache_start)) as f64 / 1_048_576.0,
        )
    } else {
        None
    };
    let has_media = total_mb > 0.0;
    let status = if play_state.0.buffering {
        "● 缓冲"
    } else if play_state.0.is_playing {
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
    let set_diag = diag_open.1.clone();
    let diag_btn = button(diag_summary)
        .subtle()
        .on_click(move || set_diag.call(!diag_open.0))
        .padding(8.0);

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
            // 右列 400：评论区加宽（用户反馈 360 窄 → 440 又略宽，取 400）——
            // 正文行宽 ~330px，字号已上调（soft_wrap_column 列宽换算见其文档）
            [GridLength::STAR, GridLength::Pixel(400.0)],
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
                    // 只借出分享文案需要的 bvid/title（不克隆整套详情：
                    // related/collection 上百个 String 用不上）
                    let Some(snapshot) = detail
                        .lock()
                        .unwrap()
                        .as_ref()
                        .map(|d| (d.bvid.clone(), d.title.clone(), d.up_name.clone()))
                        else {
                        return Err("视频信息未就绪".to_string());
                    };
                    let (bvid, title, up_name) = snapshot;
                    let link = format!("https://www.bilibili.com/video/{bvid}");
                    match act {
                        ShareAction::CopyLink => copy_to_clipboard(&link),
                        // 精确分享：带当前播放时间（PiliPlus 同款 ?t= 秒）
                        ShareAction::CopyPrecise => {
                            copy_to_clipboard(&format!("{}?t={}", link, pos.max(0.0) as u64))
                        }
                        ShareAction::CopyText => copy_to_clipboard(&format!(
                            "{title} UP主: {up_name} - {link}"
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
        // 合集已并入右侧面板"合集"tab——信息列不再接收合集数据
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
                    // 画质选择（含"自动"）：选"自动"→ 进入自动模式（ABR 接管
                    // 升降档，不立即切流，从当前档继续）；选具体档 → 退出自动、
                    // 尊重手动选择（切流 + 记忆该档）。
                    let set_qn = switch_qn.1.clone();
                    let auto_ref = auto_qn.clone();
                    let set_notice = switch_notice.1.clone();
                    move |qn: u64| {
                        if qn == AUTO_QN {
                            *auto_ref.borrow_mut() = true;
                            crate::diag("[abr] 画质切为自动（ABR 接管升降档）");
                        } else {
                            *auto_ref.borrow_mut() = false;
                            set_notice.call(Some("正在切换画质…".to_string()));
                            set_qn.call(qn);
                        }
                    }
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
                *auto_qn.borrow(),
                // 切画质过渡提示（切档黑屏/缓冲期显示，open 完成清除）
                switch_notice.0.clone(),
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
                // 已缓冲位置（秒）＝ 缓存字节末尾/总字节 × 总时长（PiliPlus
                // `stream.buffer` 等价）。主函数 net 在这里计算，player_area
                // 透传给控制条画进度条缓存条。
                {
                    let v = &net.video;
                    let dur = play_state.0.duration;
                    match v.content_length {
                        Some(t) if t > 0 && dur > 0.0 => {
                            (v.cache_end as f64 / t as f64) * dur
                        }
                        _ => 0.0,
                    }
                },
                rendering.clone(),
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
            comment_items.as_slice(),
            comment_total_val,
            comment_error.borrow().lock().unwrap().clone(),
            comment_loading,
            // 无限滚动：滚到底部（提前 450px）→ 带游标拉下一批。到底/加载中不触发
            {
                let set_seq = comment_fetch_seq.1.clone();
                let is_end = comment_is_end.borrow().clone();
                let loading_now = comment_loading;
                move || {
                    if loading_now || is_end.load(Ordering::Relaxed) {
                        return;
                    }
                    set_seq.call(comment_fetch_seq.0 + 1);
                }
            },
            comment_sort.0,
            {
                // 切排序：重置游标 + 触发重拉（热度/时间）
                let set_sort = comment_sort.1.clone();
                let cursor_reset = comment_cursor.clone();
                let is_end_reset = comment_is_end.clone();
                let set_seq = comment_fetch_seq.1.clone();
                move |s: u32| {
                    if s != comment_sort.0 {
                        diag_log(&format!(
                            "[comment] 排序切为 {}（重置游标）",
                            if s == 1 { "时间" } else { "热度" }
                        ));
                        *cursor_reset.borrow().lock().unwrap() = None;
                        is_end_reset.borrow().store(false, Ordering::Relaxed);
                        set_sort.call(s);
                        set_seq.call(comment_fetch_seq.0 + 1);
                    }
                }
            },
            // ===== 楼中楼下钻视图 =====
            thread_open_item.as_ref(),
            thread_items.as_slice(),
            thread_total_val,
            thread_is_end_val,
            thread_loading,
            {
                // 打开某楼：重置回复分页数据 → 置根评论 + seq+1 触发首页拉取
                let set_root = thread_root.1.clone();
                let replies_reset = thread_replies.borrow().clone();
                let pages_reset = thread_loaded_pages.borrow().clone();
                let total_reset = thread_total.borrow().clone();
                let end_reset = thread_is_end.borrow().clone();
                let set_seq = thread_fetch_seq.1.clone();
                let seq_now = thread_fetch_seq.0;
                move |root_item: CommentItem| {
                    *replies_reset.lock().unwrap() = Vec::new();
                    pages_reset.store(0, Ordering::Relaxed);
                    *total_reset.lock().unwrap() = 0;
                    end_reset.store(false, Ordering::Relaxed);
                    set_seq.call(seq_now + 1);
                    set_root.call(Some(root_item));
                }
            },
            {
                // 返回主评论区（保留已加载的主列表数据，仅切换视图）
                let set_root = thread_root.1.clone();
                move || set_root.call(None)
            },
            {
                // 楼中楼无限滚动：滚到底（提前 450px）→ seq+1 拉下一页。
                // 到底/加载中不触发（懒加载：滚到哪加载到哪）
                let set_seq = thread_fetch_seq.1.clone();
                let end = thread_is_end.borrow().clone();
                let loading_now = thread_loading;
                let seq_now = thread_fetch_seq.0;
                move || {
                    if loading_now || end.load(Ordering::Relaxed) {
                        return;
                    }
                    set_seq.call(seq_now + 1);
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
                    // 输入框内容：先校验再克隆（原实现无条件 clone 后才发现为空）。
                    // 输入框保留原文（发送失败可重试），故 pending 需要独立一份。
                    let trimmed_is_empty = input.lock().unwrap().trim().is_empty();
                    if trimmed_is_empty {
                        return;
                    }
                    let msg = input.lock().unwrap().clone();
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
            detail_data.collection.as_ref(),
            &detail_data.bvid,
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
    let fps_overlay = border(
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
    .vertical_alignment(VerticalAlignment::Top);

    // FPS 面板（右上角叠加；诊断小浮窗已移入视频区左上角）
    let corner = fps_overlay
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
    let diag_overlay = border(if diag_open.0 {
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
    .vertical_alignment(VerticalAlignment::Center);
    // 空降助手 Toast（顶部中央，3 秒自动消失）+ 手动跳过按钮（右下角）
    let sb_toast_el: Element = match &sb_toast.0 {
        Some((text, at)) if at.elapsed() < std::time::Duration::from_secs(3) => border(
            text_block(text)
                .font_size(13.0)
                .foreground(Color {
                    a: 255,
                    r: 0xFF,
                    g: 0xFF,
                    b: 0xFF,
                }),
        )
        .background(Color {
            a: 200,
            r: 0x10,
            g: 0x12,
            b: 0x16,
        })
        .border_brush(BILI_PINK())
        .border_thickness(Thickness::uniform(1.0))
        .corner_radius(6.0)
        .padding(Thickness {
            left: 14.0,
            top: 8.0,
            right: 14.0,
            bottom: 8.0,
        })
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Top)
        .margin(Thickness {
            top: if fullscreen.0 { 12.0 } else { TITLEBAR_H + 12.0 },
            ..Thickness::uniform(8.0)
        })
        .into(),
        _ => Element::Empty,
    };
    // 手动跳过按钮：当前位置处于"手动跳过"类别片段内时显示。
    // 渲染路径持锁借用（不 clone）：按钮显示期间每次重渲染（500ms 轮询、
    // hover 等）都走到这里，旧实现把 Option<(String,f64,f64,String)> 深拷贝
    // 一遍只为了 match 出 end/label 两个值。
    let sb_manual_el: Element = {
        let manual_ref = sb_manual.borrow();
        let manual_guard = manual_ref.lock().unwrap();
        match manual_guard.as_ref() {
            Some((_uuid, _start, end, label)) => {
                // end 是借用字段，先拷贝成值：on_click 闭包要求 'static，
                // 不能捕获指向 Mutex guard 数据的引用
                let end = *end;
                border(
                hstack((
                    text_block(format!("正在播放 {}", label))
                        .font_size(12.0)
                        .foreground(Color {
                            a: 230,
                            r: 0xFF,
                            g: 0xFF,
                            b: 0xFF,
                        }),
                    button(format!("跳过 ›"))
                        .background(BILI_PINK())
                        .foreground(Color {
                            a: 255,
                            r: 0xFF,
                            g: 0xFF,
                            b: 0xFF,
                        })
                        .on_click({
                            let player = player.clone();
                            move || {
                                if let Some(p) = player.borrow_mut().as_mut() {
                                    p.seek(end);
                                }
                            }
                        }),
                ))
                .spacing(10.0),
            )
            .background(Color {
                a: 210,
                r: 0x10,
                g: 0x12,
                b: 0x16,
            })
            .border_brush(BILI_PINK())
            .border_thickness(Thickness::uniform(1.0))
            .corner_radius(8.0)
            .padding(Thickness {
                left: 12.0,
                top: 8.0,
                right: 12.0,
                bottom: 8.0,
            })
            .horizontal_alignment(HorizontalAlignment::Right)
            .vertical_alignment(VerticalAlignment::Bottom)
            .margin(Thickness::uniform(12.0))
            .into()
            }
            None => Element::Empty,
        }
    };

    grid((
        body_element,
        // WinUI 标题栏叠加层：Top 对齐 + 固定高度，**不占布局行**（TitleBar 参与
        // grid 行布局会让 STAR 行退化为内容高度，见 TITLEBAR_H 注释）。全屏隐藏。
        TitleBar::new(title_bar_text(&detail_data.title))
            .vertical_alignment(VerticalAlignment::Top)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .height(if fullscreen.0 { 0.0 } else { TITLEBAR_H }),
        corner,
        sb_toast_el,
        sb_manual_el,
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
    let cache_v_pct = v.content_length.map(|t| {
        if t > 0 {
            (v.cache_end as f64 / t as f64 * 100.0).min(100.0)
        } else {
            0.0
        }
    }).unwrap_or(0.0);
    let cache_a_pct = a.content_length.map(|t| {
        if t > 0 {
            (a.cache_end as f64 / t as f64 * 100.0).min(100.0)
        } else {
            0.0
        }
    }).unwrap_or(0.0);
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
    // 流类型：DASH 双流（video+audio m4s）优先，MP4 单文件兜底；
    // 全无时显示具体失败原因（网络/风控/权限/登录），诊断面板可直接定位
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
    let source_policy = match crate::cdn::current_name().as_str() {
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
    // MP4 单流（音视频一体）没有独立音频源 → 不显示音频行，避免"有声音
    // 但音频缓冲 0%"的困惑。
    let mut diag_body: Vec<Element> = vec![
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
        ProgressBar::new(cache_v_pct).height(4.0).into(),
        diag_row("缓冲窗宽（视频）", format!("{cache_v_mb:.2} MB")),
    ];
    if detail.dash_audio_url.is_some() {
        diag_body.push(diag_row(
            "缓冲前沿（音频）",
            format!("{frontier_a_mb:.1} / {total_mb_a:.0} MB（{cache_a_pct:.1}%）"),
        ));
        diag_body.push(ProgressBar::new(cache_a_pct).height(4.0).into());
        diag_body.push(diag_row(
            "缓冲窗宽（音频）",
            format!("{cache_a_mb:.2} MB"),
        ));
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
    let body: Element = vstack(diag_body).spacing(8.0).into();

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

/// 控制栏显隐状态组：可见 / 显隐 setter / 静止自动隐藏 timer / 离开延迟 timer
type ControlsVisibility = (
    bool,
    SetState<bool>,
    HookRef<Option<DispatcherTimer>>,
    HookRef<Option<DispatcherTimer>>,
);

/// 播放器区：SwapChainPanel + 控制栏 + 分P 选集 + 结束横幅
#[allow(clippy::too_many_arguments)]
fn player_area(
    cx: &mut RenderCx,
    player: HookRef<Option<Player>>,
    play: (PlayState, Updater<PlayState>),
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
    controls: ControlsVisibility,
    // 画质"自动"模式（渲染快照，500ms 轮询刷新）：ABR 动态升降档开关
    auto_qn: bool,
    // 切画质过渡提示（"正在切换画质…"）：切档黑屏/缓冲期显示
    switch_notice: Option<String>,
    diag_float: Button,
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
    // 已缓冲位置（秒，PiliPlus `stream.buffer` 等价）：进度条缓存条数据源
    buffered_secs: f64,
    // 渲染循环句柄（UI 帧驱动 present）：卸载时须在面板销毁前打破，否则面板
    // 释放后仍在跑的帧 present 命中悬垂 ISwapChainPanelNative →
    // Microsoft.ui.xaml.dll 访问违规（0xc0000005，本次崩溃根因）。
    rendering: HookRef<Option<Rendering>>,
) -> Grid {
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
    // resize 去抖 + 离屏执行：SizeChanged 内同步重建 DXGI 交换链会与 XAML 布局/
    // 合成重入，是 SwapChainPanel 命中 Microsoft.ui.xaml.dll 访问违规（0xc0000005）
    // 的已知诱因。这里只记录最新尺寸，由 0ms 一次性 DispatcherTimer 在消息泵下一
    // 次调度（离开 SizeChanged 调用栈）再执行，顺带合并拖拽期间的连续 resize。
    let pending_size = cx.use_ref(None::<(u32, u32)>);
    let resize_timer = cx.use_ref::<Option<DispatcherTimer>>(None);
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
                // **try_borrow_mut 防闪退**：on_mounted 同为 extern 回调。幂等
                // 检查前先拿借用——冲突时跳过本次挂载（极罕见：此时渲染/轮询
                // 正忙；窗口未挂载则 surface 无画面，待下次窗口重开挂载）。
                let Ok(mut guard) = player.try_borrow_mut() else {
                    crate::diag("[surface] mount 跳过（player 正被借用）");
                    return;
                };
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
                // **take() 而非 clone**：热门视频弹幕时间线可达数万条（数 MB），
                // 旧实现 clone 一份喂入后原份仍留在槽里常驻整个会话。喂入是
                // 本槽的最终消费（effect 与本处二选一命中），取走即释放。
                if let Some(timeline) = danmaku.borrow().lock().unwrap().take() {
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
            let pending = pending_size.clone();
            let timer_ref = resize_timer.clone();
            move |w, h| {
                // 仅记录最新尺寸，真正的 swapchain 重建推迟到消息泵下一次调度
                //（离开 SizeChanged 调用栈），避免与 XAML 布局/合成再入触发
                // Microsoft.ui.xaml.dll 访问违规。DIP→物理像素（Erika 要面板
                // 实际物理像素）；尺寸下限 1 防止 0 尺寸 configure 报错。
                let sc = *scale_ref.borrow() as f64;
                let pw = (w * sc).max(1.0).round() as u32;
                let ph = (h * sc).max(1.0).round() as u32;
                diag_log(&format!(
                    "[surface] resize DIP {w:.0}x{h:.0} scale {sc:.3} -> {pw}x{ph}（推迟执行）"
                ));
                *pending.borrow_mut() = Some((pw, ph));
                // 已有挂起的 resize timer 则只更新尺寸（去抖），不重复排程。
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
                                // **try_borrow_mut 防闪退**：UI 线程消息泵重入期间
                                // 其他回调可能正持有 player 借用，冲突时跳过本次
                                // resize（下一帧 SizeChanged 不会再触发，但窗口
                                // 拖动会继续产生新 SizeChanged，尺寸自会跟上）。
                                let Ok(mut guard) = player.try_borrow_mut() else {
                                    crate::diag("[surface] resize 跳过（player 正被借用）");
                                    return;
                                };
                                if let Some(p) = guard.as_mut() {
                                    // Opening 中跳过 resize：bg_open 异步拉流期间 Erika
                                    // 内部锁状态未知，player.resize 可能与拉流线程抢锁
                                    // 致 UI 线程挂起（点最大化卡死闪退的诱因之一）。把
                                    // 尺寸塞回 pending，下一次 SizeChanged 再尝试；若
                                    // 窗口长时间无 resize 事件，swapchain 维持旧尺寸至
                                    // 下次拖动，避免崩溃优先。
                                    if p.state() == erika::core::PlayerState::Opening {
                                        *pending.borrow_mut() = Some((pw, ph));
                                        crate::diag("[surface] resize 跳过（Opening 中，保留 pending）");
                                        return;
                                    }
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
            let pending = pending_size.clone();
            let timer_ref = resize_timer.clone();
            move |panel| {
                // 0) **先取消挂起的 resize 去抖 timer 并清空待处理尺寸**：面板销毁
                // 后 timer 回调若仍执行 Player::resize，Erika 会拿**已失效的
                // ISwapChainPanelNative** 重建 swapchain → panel_set_swap_chain 解
                // vtbl 时访问违规（0xc0000005 @ bili_rs+0x15c065a，拖拽窗口必现）。
                // 清空 pending 后回调首行 take() 得 None 直接返回；再 drop timer
                // 解除排队回调。此前只停了渲染循环 + 解绑交换链，漏了这一步。
                *pending.borrow_mut() = None;
                if let Some(t) = timer_ref.borrow_mut().take() {
                    drop(t);
                }
                // 面板销毁前先打断渲染循环 + 解绑交换链，杜绝"面板释放后仍在跑的
                // 帧 present 命中悬垂 ISwapChainPanelNative"导致的
                // Microsoft.ui.xaml.dll 访问违规（0xc0000005，本次崩溃根因）。
                // canvas_bridge 同款范式：卸载即停循环。
                crate::diag("[surface] unmount：停渲染循环 + 解绑交换链");
                // 1) 停渲染循环：render tick 检测到无 loop 后不再 present。
                if let Some(r) = rendering.borrow_mut().take() {
                    drop(r);
                }
                // 2) 从面板摘掉 DXGI 交换链（SetSwapChain(null)）。此刻面板仍有效，
                // 摘掉后 XAML 合成器不再引用该 swapchain；即便后续 Player drop 释放
                // 它也不会被悬垂引用。
                if let Err(e) = panel.clear_swap_chain() {
                    crate::diag(format!("[surface] clear_swap_chain 失败: {e}"));
                }
                // Player 释放交由外层 use_effect_with_cleanup（负责保存进度 + stop），
                // 此处不抢先丢弃，避免关窗进度丢失回归。循环已停 + 链已摘，面板释放
                // 后不会再有任何 present/resize 触碰它。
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
        // 缓冲中：中央小转圈（PiliPlus 式克制反馈，不盖满屏文字）。缓冲
        // 进度由进度条缓存条实时体现；视频最后一帧保留（遮罩很淡，见下方）。
        // 切画质/换流时叠加"正在切换画质…"过渡提示（用户要求：黑屏要有
        // 明确反馈，否则只看到黑屏）。open 完成后提示清除。
        let mut rows = vec![
            ProgressRing::indeterminate().width(26.0).height(26.0).into(),
        ];
        if let Some(notice) = switch_notice.as_deref() {
            rows.push(
                text_block(notice)
                    .font_size(13.0)
                    .foreground(Color {
                        a: 255,
                        r: 0xE8,
                        g: 0xE8,
                        b: 0xEC,
                    })
                    .into(),
            );
        }
        vstack(rows)
            .spacing(10.0)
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
                .decode_width(320)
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
            .border_brush(BILI_PINK())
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
        .into()
    } else {
        Element::Empty
    };
    let overlay: Element = border(overlay_content)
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
        // 点击视频区 = 播放/暂停 toggle（用户要求"随便点一下随时暂停"）。
        // 统一收敛在 overlay：播放中点暂停；封面/暂停/结束/错误态走 on_play_requested
        //（内部区分首次 open 与暂停恢复）。overlay_content 不再挂 on_tapped，
        // 避免封面点击时"播放后又被 overlay 判为正在播放→立即暂停"的双重触发。
        // 缓冲中不响应点击（避免打断加载）。
        .on_tapped({
            let player = player.clone();
            let on_play_requested = on_play_requested.clone();
            let is_buffering = play_state.buffering;
            move || {
                if is_buffering || is_ended {
                    // 缓冲中不打断加载；结束态 overlay 是推荐横幅，点卡片切视频
                    // 会冒泡到这里——跳过，避免"点推荐卡片又重播当前视频"。
                    return;
                }
                let mut guard = player.borrow_mut();
                match guard.as_mut() {
                    Some(p) if p.is_playing() => p.pause(),
                    _ => {
                        drop(guard);
                        on_play_requested();
                    }
                }
            }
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
    let control_bar_element = border(
        vstack((
            control_bar(
                &play_state,
                set_play.clone(),
                player.clone(),
                danmaku_enabled.clone(),
                rate_ref.clone(),
                detail,
                auto_qn,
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
                buffered_secs,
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
    });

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
        } else if danmaku_style_open {
            danmaku_style_panel(
                &danmaku_style,
                on_danmaku_style_change.clone(),
                {
                    let set_danmaku_style_open = set_danmaku_style_open.clone();
                    move || set_danmaku_style_open.call(false)
                },
            )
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
    let surface_element = grid((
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
    .vertical_alignment(VerticalAlignment::Stretch);

    // 单行 grid rows/columns [Star]：视频区填满。外层也须 Star 列，否则
    // 内层 grid 按内容宽收缩，控制条不会占满视频宽度。
    // 分P 播放列表已移到侧栏"播放列表" Tab（playlist_panel）。
    grid((surface_element,))
        .rows([GridLength::STAR])
        .columns([GridLength::STAR])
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
                // grid [Pixel(34), STAR, Auto]：标题 STAR 列有界宽 → 单行
                // 省略号 + 悬停 Tooltip（原 hstack 无界宽长标题溢出）
                grid((
                    text_block(format!("P{}", p.index))
                        .font_size(12.0)
                        .foreground(if selected {
                            BILI_PINK()
                        } else {
                            TEXT_SECONDARY
                        })
                        .vertical_alignment(VerticalAlignment::Center)
                        .grid_column(0),
                    row_title(&label, 12.0, white)
                        .vertical_alignment(VerticalAlignment::Center)
                        .grid_column(1),
                    text_block(fmt_duration(p.duration_secs))
                        .font_size(10.0)
                        .foreground(TEXT_SECONDARY)
                        .vertical_alignment(VerticalAlignment::Center)
                        .grid_column(2),
                ))
                .columns([GridLength::Pixel(34.0), GridLength::STAR, GridLength::Auto])
                .column_spacing(6.0)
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
    set_play: Updater<PlayState>,
    player: HookRef<Option<Player>>,
    danmaku_enabled: HookRef<bool>,
    rate_ref: HookRef<f64>,
    detail: &VideoDetailModel,
    // 画质"自动"模式：菜单显示 + ABR 动态升降档开关
    auto_qn: bool,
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
    // 已缓冲到的位置（秒；PiliPlus `stream.buffer` 等价）。进度条上画一条
    // "已缓冲"缓存条（mpv buffered 区），缓冲进度一目了然，不需要全屏转圈。
    buffered_secs: f64,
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
    // 字幕：轨道列表 + 当前选中索引（0=关闭；1..=轨道第 idx-1 项）。
    // 控制条每帧重渲染：持锁借用轨道列表，不整表克隆（subtitle_combo 只读）
    let subtitle_tracks_ref = subtitle_tracks.borrow();
    let subtitle_list = subtitle_tracks_ref.lock().unwrap();
    let subtitle_current = *subtitle_idx.borrow();
    // 按钮 set_play 用函数式更新（Updater），基于最新状态改单字段——
    // 无需渲染期快照，也不会把 position/duration 归零。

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
            .background(BILI_PINK())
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
                move || {
                    if is_playing {
                        let mut guard = player.borrow_mut();
                        if let Some(p) = guard.as_mut() {
                            p.pause();
                        }
                    } else {
                        on_play_requested();
                    }
                    // 函数式更新：基于最新状态翻转 is_playing，保留其余字段
                    set.call(move |mut cur| {
                        cur.is_playing = !is_playing;
                        cur
                    });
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
            let drag_tip = border(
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
            .vertical_alignment(VerticalAlignment::Top);
            let slider_elem = Slider::new(position)                .range(0.0, duration.max(1.0))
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
                    });
            // 已缓冲缓存条（PiliPlus `_drawBufferedBar` 等价）：叠在 Slider
            // **上方**的半透明细条。
            //
            // 显示**绝对**缓冲范围 [0 → buffered_secs]，不绑定当前播放位置。
            // 之前用 [position → buffered_secs]（相对范围），seek 回退时整条跟随
            // position 左移——用户反馈「拖回进度条时缓冲条跟着退，缓冲不应该
            // 跟着降低」。缓冲是独立于播放位置的下载状态，seek 不应影响其显示。
            let buf_ratio = if duration > 1.0 {
                (buffered_secs / duration).clamp(0.0, 1.0)
            } else {
                0.0
            };
            // 有缓存时至少 2px 可见（慢网下缓存占总长比例极小（如 0.3%），
            // 纯按比例算宽度 <1px 完全看不到——用户反馈"缓存进度条看不到"）。
            let buf_w = (slider_w * buf_ratio.max(0.0))
                .max(if buffered_secs > 0.0 { 2.0 } else { 0.0 });
            // PiliPlus `bufferedBarColor = primary.withValues(alpha: 0.4)`：
            // 主题粉 40% 透明度（#FB7299 @ 40%），与已播区粉色 fill 同色系。
            let buffered_bar = border(Element::Empty)
                .height(4.0)
                .width(buf_w)
                .background(Color {
                    a: 102,
                    r: 0xFB,
                    g: 0x72,
                    b: 0x99,
                })
                .corner_radius(2.0)
                .hit_test_visible(false)
                .margin(Thickness {
                    left: 0.0,
                    top: 0.0,
                    right: 0.0,
                    bottom: 0.0,
                })
                .horizontal_alignment(HorizontalAlignment::Left)
                .vertical_alignment(VerticalAlignment::Center);
            grid((
                slider_elem
                    .grid_row(0)
                    .grid_column(0),
                buffered_bar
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
                            set.call(move |mut cur| {
                                cur.rate = *r;
                                cur
                            });
                        }
                    }
                })
        },
        // 弹幕开关（接 Erika set_danmaku_enabled；真实源写 use_ref，
        // 供轮询/喂入 effect 读取——否则 500ms 轮询重建会把开关覆盖回开）
        toggle_button("弹幕", danmaku_on).on_checked({
            let player = player.clone();
            let set = set_play.clone();
            let danmaku_enabled = danmaku_enabled.clone();
            move |on| {
                *danmaku_enabled.borrow_mut() = on;
                let mut guard = player.borrow_mut();
                if let Some(p) = guard.as_mut() {
                    p.set_danmaku_enabled(on);
                }
                set.call(move |mut cur| {
                    cur.danmaku_on = on;
                    cur
                });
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
                move |v| {
                    let mut guard = player.borrow_mut();
                    if let Some(p) = guard.as_mut() {
                        p.set_volume(v);
                    }
                    set.call(move |mut cur| {
                        cur.volume = v;
                        cur
                    });
                }
            }),
        // 画质
        quality_combo(detail, auto_qn, on_qn_change),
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

/// 画质菜单"自动"项的哨兵 qn（真实 qn 不会到达此值；switch_qn 的 0 已被
/// "无请求"占用）。点击后进入 ABR 自动模式（不立即切流）。
const AUTO_QN: u64 = u64::MAX;

/// 画质下拉（MenuFlyout 菜单式）：列表头"自动"项 + 可用档位。
/// "自动"模式（auto_qn=true）下按钮显示"画质 自动"，ABR 按实测带宽动态
/// 升降档；点具体档位退出自动并切流。
///
/// 会员专属档位（qn > max_available_qn）用 disabled 菜单项：字灰 + 不可点。
/// 用 MenuFlyout 而非 ComboBox——ComboBox 的 items 是纯字符串列表，无法按项
/// 禁用；MenuFlyout 的 MenuItemDef 支持 is_enabled（disabled 置灰且不触发点击）。
/// 免费 4K 视频 max_available_qn=120（不屏蔽）；会员 4K 视频非会员被服务端
/// 降级到 80 → 4K/1080P60 置灰。服务端仍按权限兜底降级（即使绕过 UI 点会员档，
/// actual_qn 也会回落到可用档，不会缓冲卡死）。
fn quality_combo(
    detail: &VideoDetailModel,
    auto_qn: bool,
    on_qn_change: impl Fn(u64) + Clone + 'static,
) -> Element {
    if detail.qualities.is_empty() {
        return button("画质 自动").enabled(false).into();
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
    let items: Vec<MenuItemDef> = snapshot
        .iter()
        .map(|(_qn, desc, enabled)| {
            if *enabled {
                menu_item(desc.clone())
            } else {
                menu_item_disabled(format!("{desc}（会员）"))
            }
        })
        .collect();
    button(format!(
        "画质 {}",
        // 自动模式也显示当前实际档位（用户要求：不能只显示"自动"让用户
        // 猜当前分辨率）——"自动(1080P)"随 ABR 升降档实时变化。
        if auto_qn {
            format!("自动({cur_desc})")
        } else {
            cur_desc
        }
    ))
    .menu_flyout(items)
    .on_item_clicked({
        let snapshot = snapshot.clone();
        let on_qn_change = on_qn_change.clone();
        move |text: String| {
            // disabled 项不触发点击，text 恒为可用项的 desc（无"（会员）"后缀）
            if let Some((qn, _, _)) = snapshot.iter().find(|(_, d, _)| d == &text) {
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
/// 列表行标题：**单行省略号截断 + 悬停 Tooltip 显示全名**（移开即消失，
/// WinUI ToolTipService 原生行为）。
/// 超长视频名不再水平溢出（用户反馈合集/播放列表标题超出显示不全）。
/// **必须放在有界宽容器（grid STAR 列）内**——hstack 子元素宽度无界，
/// trimming 永不生效；调用处需用 grid 而非 hstack 排版行。
fn row_title(text: &str, font_size: f64, color: Color) -> TextBlock {
    text_block(text)
        .font_size(font_size)
        .max_lines(1)
        .text_trimming(TextTrimming::CharacterEllipsis)
        .foreground(color)
        .tooltip(text)
}

fn related_list(items: &[RelatedItem], on_switch: impl Fn(String) + Clone + 'static) -> Element {
    let cards: Vec<Element> = items
        .iter()
        .map(|item| {
            let bvid = item.bvid.clone();
            let on_switch = on_switch.clone();
            border(
                grid((
                    Image::new_with_uri(&item.cover)
                        .decode_width(320)
                        .stretch(Stretch::UniformToFill)
                        .width(130.0)
                        .height(73.0),
                    vstack((
                        // 标题 STAR 列有界宽：2 行上限省略号截断 + 悬停看全名
                        row_title(&item.title, 13.0, TEXT_PRIMARY)
                            .bold()
                            .wrap(),
                        caption(format!(
                            "{} · {}播放",
                            fmt_duration(item.duration_secs),
                            fmt_count(item.view)
                        ))
                        .foreground(TEXT_SECONDARY)
                        .font_size(11.0),
                    ))
                    .spacing(4.0)
                    .grid_column(1),
                ))
                .columns([GridLength::Pixel(130.0), GridLength::STAR])
                .column_spacing(8.0),
            )
            .corner_radius(8.0)
            .padding(8.0)
            .on_tapped(move || on_switch(bvid.clone()))
            .into()
        })
        .collect();

    border(
        // 卡片多时内部滚动；Stretch 填满右列剩余高度。内容根包 border：
        // ScrollViewer 内容无界宽，vstack Stretch 也拿不到有界宽 → 卡片
        // 文本被右缘裁切（同评论区修复）。
        scroll_viewer(border(vstack(cards).spacing(8.0)).horizontal_alignment(HorizontalAlignment::Stretch))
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
) -> (Grid, Grid) {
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
    // 参考 B 站播放页：名字下是简介/统计，右侧是关注。整个头像+名字区域可点击
    // → 打开 UP 主空间窗口（user.space_info + 投稿列表）。
    let up_mid = detail.up_mid;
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
                // 第三行：AV/BV 号（可选中复制，方便分享/排查）
                text_block(format!("AV{} · {}", detail.aid, detail.bvid))
                    .font_size(11.0)
                    .selectable()
                    .foreground(TEXT_SECONDARY),
            ))
            .spacing(2.0)
            .horizontal_alignment(HorizontalAlignment::Left),
        ))
        .spacing(8.0)
        .grid_column(0)
        .horizontal_alignment(HorizontalAlignment::Left)
        .on_tapped(move || crate::up_window::open_up_window(up_mid)),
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
    let fav_popup_content = {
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
    };

    // 分享浮窗内容（居中模态显示；参考 PiliPlus actionShareVideo showDialog +
    // SimpleDialog 列表项）。本地操作反馈到浮窗内文字。
    let share_popup_content = {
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

    let action_bar = grid((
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
            .on_click(on_add_toview),
        ))
        .spacing(8.0),
        // 合集已并入右侧面板"合集"tab（竖直列表，条件显示）——此处不再放横条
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
    .columns([GridLength::STAR]);

    // 浮窗层：grid_row_span(2) 覆盖整个左列（视频 + 操作栏）。遮罩填满点击
    // 关闭；浮窗 Bottom 对齐左列底部锚定按钮上方。z：浮窗 > 遮罩 > 视频/操作栏。
    // 必须放左列顶层：在 info_section（INFO_AREA_H 高）内 Bottom 对齐 + 大
    // margin_bottom 时，Arrange 可用高度只剩 INFO_AREA_H - margin_bottom = 40px，
    // 浮窗被压到只剩标题（用户反馈的现象）；左列顶层可用空间是整个左列。
    let popup_layer = grid((
        if share_open || fav_open { popup_mask } else { Element::Empty },
        if fav_open {
            fav_floating
        } else if share_open {
            share_floating
        } else {
            Element::Empty
        },
    ))
    .rows([GridLength::STAR])
    .columns([GridLength::STAR]);

    (action_bar, popup_layer)
}

/// 一次性定时器 id 分配器（one_shot_timers 淘汰用）
static ONE_SHOT_TID: AtomicU64 = AtomicU64::new(0);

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

/// 合集竖直列表（右侧面板"合集"tab）：标题 + 分集行（序号/标题/时长），
/// 当前集高亮。点击切换视频（on_switch_video → bvid 变化重走加载流程）。
fn collection_list(
    collection: &crate::model::VideoCollectionModel,
    current_bvid: &str,
    on_switch_video: impl Fn(String) + Clone + 'static,
) -> Element {
    let rows: Vec<Element> = collection
        .videos
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let is_cur = v.bvid == current_bvid;
            let on = on_switch_video.clone();
            let bvid = v.bvid.clone();
            border(
                // grid [Auto, STAR, Auto]：标题进 STAR 列拿有界宽 → 省略号
                // 截断生效（原 hstack 无界宽，长标题水平溢出——用户反馈）
                grid((
                    text_block(format!("{}", i + 1))
                        .font_size(12.0)
                        .foreground(if is_cur { TEXT_PRIMARY } else { TEXT_SECONDARY })
                        .vertical_alignment(VerticalAlignment::Center)
                        .grid_column(0),
                    row_title(
                        if v.title.is_empty() {
                            format!("第{}集", i + 1)
                        } else {
                            v.title.clone()
                        }
                        .as_str(),
                        13.0,
                        if is_cur { BILI_PINK() } else { TEXT_PRIMARY },
                    )
                    .grid_column(1),
                    text_block(fmt_duration(v.duration_secs))
                        .font_size(11.0)
                        .foreground(TEXT_SECONDARY)
                        .vertical_alignment(VerticalAlignment::Center)
                        .grid_column(2),
                ))
                .columns([GridLength::Auto, GridLength::STAR, GridLength::Auto])
                .column_spacing(10.0),
            )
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
            .corner_radius(6.0)
            .padding(Thickness { left: 10.0, top: 8.0, right: 10.0, bottom: 8.0 })
            .on_tapped(move || on(bvid.clone()))
            .into()
        })
        .collect();

    // 标题 Auto + 列表 STAR：列表高度受限才能滚动（用户反馈"合集右侧看不到
    // 滚动条、无法上下滚动"——scroll_viewer 在 vstack 里高度=内容撑出 STAR
    // 行被裁，滚动无触发）。
    let header: Element = border(
        text_block(format!(
            "📚 {} · 共 {} 集",
            collection.title,
            collection.videos.len()
        ))
        .font_size(14.0)
        .bold()
        .foreground(TEXT_PRIMARY),
    )
    .grid_row(0)
    .horizontal_alignment(HorizontalAlignment::Stretch)
    .into();
    let list = border(
        scroll_viewer(vstack(rows).spacing(4.0))
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Stretch)
            .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible),
    )
    .grid_row(1)
    .horizontal_alignment(HorizontalAlignment::Stretch);
    border(
        grid((header, list))
            .rows([GridLength::Auto, GridLength::STAR])
            .row_spacing(8.0),
    )
    .padding(8.0)
    .horizontal_alignment(HorizontalAlignment::Stretch)
    .into()
}

/// 右侧 tab 面板：相关视频 / 评论 左右切换。tab 头 + 内容容器填满右列高度。
#[allow(clippy::too_many_arguments)]
fn side_panel(
    active: u32,
    on_select: impl Fn(u32) + Clone + 'static,
    related: &[RelatedItem],
    on_switch: impl Fn(String) + Clone + 'static,
    comments: &[CommentItem],
    total: u64,
    error: Option<String>,
    loading: bool,
    // 无限滚动 + 排序（评论）：见 comment_section
    on_load_more: impl Fn() + Clone + 'static,
    sort: u32,
    on_sort: impl Fn(u32) + Clone + 'static,
    // ===== 楼中楼下钻视图：Some(root)=正在查看该楼的回复详情 =====
    thread_root: Option<&CommentItem>,
    thread_replies: &[CommentItem],
    thread_total: u64,
    thread_is_end: bool,
    thread_loading: bool,
    on_open_thread: impl Fn(CommentItem) + Clone + 'static,
    on_close_thread: impl Fn() + Clone + 'static,
    // 楼中楼无限滚动（懒加载下一页）
    on_load_more_replies: impl Fn() + Clone + 'static,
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
    // 合集（仅当视频属于合集时 Some → 追加"合集"tab；否则不显示该 tab）
    collection: Option<&crate::model::VideoCollectionModel>,
    current_bvid: &str,
) -> Grid {
    let content: Element = if active == 0 {
        related_list(related, on_switch)
    } else if active == 1 {
        comment_section(
            comments,
            total,
            error,
            loading,
            on_load_more,
            sort,
            on_sort,
            thread_root,
            thread_replies,
            thread_total,
            thread_is_end,
            thread_loading,
            on_open_thread,
            on_close_thread,
            on_load_more_replies,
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
    } else if active == 3 {
        // 合集 tab：仅在视频属于合集时可达（tab 头按条件渲染）
        match collection {
            Some(col) => collection_list(col, current_bvid, on_switch),
            None => related_list(related, on_switch),
        }
    } else if pages.len() > 1 {
        playlist_panel(pages, current_cid, on_page_change)
    } else {
        // 单 P 且停在播放列表 tab（tab 已隐藏）：回落相关视频
        related_list(related, on_switch)
    };
    // tab 头 Auto 行 + 内容 Star 行：内容填满右列剩余高度。
    // 不能用 vstack——StackPanel 主轴不拉伸，tab 内容高度会塌缩/溢出。
    let mut tabs: Vec<Element> = vec![
        tab_button("相关视频", active == 0, 0, on_select.clone()),
        tab_button("评论", active == 1, 1, on_select.clone()),
    ];
    // 播放列表 tab：仅多 P（>1）时显示——单 P 视频没有"列表"可言（用户反馈）
    if pages.len() > 1 {
        tabs.push(tab_button("播放列表", active == 2, 2, on_select.clone()));
    }
    // 合集 tab 条件显示：单视频/不在合集内 → 无此 tab
    if collection.is_some() {
        tabs.push(tab_button("合集", active == 3, 3, on_select.clone()));
    }
    grid((
        hstack(tabs).spacing(8.0).grid_row(0),
        // content 是 if-else 分支产物（Element，类型不统一）：包一层 border
        // 获得具体类型再设 grid 位置（新 reactor 只在具体控件类型上开放修饰）。
        // **必须水平 Stretch**：默认 border 宽度=内容宽，评论长行/操作行超
        // 360 列时溢出右缘被窗口裁切、wrap 因无界宽失效（用户截图实锤）。
        border(content)
            .grid_row(1)
            .horizontal_alignment(HorizontalAlignment::Stretch),
    ))
    .rows([GridLength::Auto, GridLength::STAR])
    .row_spacing(8.0)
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

/// 评论区（M4 楼中楼）：一级评论列表 + 楼中楼下钻视图。
///
/// 纯渲染：数据与回调由播放窗口传入（hooks 固定在 player_window 顶层固定序列）。
/// 列表区固定高度内部滚动——评论多时不撑爆窗口、视频区不被无限挤压。
///
/// **下钻视图**（PiliPlus/官方客户端同款）：点"查看 N 条回复"→ 整个面板内容
/// 替换为【← 返回栏 + 根评论置顶 + 回复列表】；回复独立无限滚动懒加载，
/// 几十上百条的楼不撑爆主列表；返回键随时回到主评论区（主列表数据保留）。
#[allow(clippy::too_many_arguments)]
fn comment_section(
    comments: &[CommentItem],
    total: u64,
    error: Option<String>,
    loading: bool,
    // 无限滚动：接近列表底部时回调（加载下一页）
    on_load_more: impl Fn() + Clone + 'static,
    // 排序：0=热度（默认）｜1=时间（最新在前）
    sort: u32,
    on_sort: impl Fn(u32) + Clone + 'static,
    // ===== 楼中楼下钻视图 =====
    thread_root: Option<&CommentItem>,
    thread_replies: &[CommentItem],
    thread_total: u64,
    thread_is_end: bool,
    thread_loading: bool,
    on_open_thread: impl Fn(CommentItem) + Clone + 'static,
    on_close_thread: impl Fn() + Clone + 'static,
    on_load_more_replies: impl Fn() + Clone + 'static,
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
    // ===== 下钻视图：某楼的回复详情（覆盖主评论区）=====
    if let Some(root) = thread_root {
        return thread_view(
            root,
            thread_replies,
            thread_total,
            thread_is_end,
            thread_loading,
            on_close_thread,
            on_load_more_replies,
            reply_target,
            reply_input,
            on_reply_typed,
            on_open_reply,
            on_send_reply,
            on_cancel_reply,
        );
    }

    // ===== 主评论区 =====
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
        // 排序切换：热度（默认）/ 时间（官方时序，最新在前）。切换即重置分页重拉
        hstack((
            sort_chip("热度", sort == 0, 0, on_sort.clone()),
            sort_chip("时间", sort == 1, 1, on_sort.clone()),
        ))
        .spacing(6.0),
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
                        on_open_thread.clone(),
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
    // ScrollViewer 内容根 **必须用 border 包**：WinUI ScrollViewer 内容默认
    // 期望尺寸宽（unbounded），vstack 即使 Stretch 也拿不到有界宽 → 评论
    // 正文 wrap 失效、被右缘裁切（用户三连反馈）。border(content)
    // 在 ScrollViewer 中按 viewport 宽度约束子元素——wrap 才能生效。
    // **右 16px 边距**：垂直滚动条 ~12px 叠在内容右缘盖字（用户拍图实锤），
    // 内容区主动右缩，文本行终点永远落在滚动条内侧、互不接触。
    let inner_shell = border(inner)
        .padding(Thickness {
            left: 0.0,
            top: 0.0,
            right: 16.0,
            bottom: 0.0,
        })
        .horizontal_alignment(HorizontalAlignment::Stretch);
    let list = scroll_viewer(inner_shell)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible);

    // 分页栏废除 → 无限滚动（on_view_changed 提前 300px 触发加载）：底部
    // 显示"加载中/已到底"轻提示（保持行存在防布局跳变）。
    let footer: Element = if loading {
        hstack((
            ProgressRing::indeterminate().width(12.0).height(12.0),
            caption("加载中…").foreground(TEXT_SECONDARY),
        ))
        .spacing(6.0)
        .into()
    } else if comments.len() as u64 >= total && !comments.is_empty() {
        caption("· 已到底 ·").foreground(TEXT_SECONDARY).into()
    } else if comments.len() >= COMMENTS_CAP {
        // 内存上限触发的停止加载（is_end 已置位不再拉取）——明示用户原因，
        // 否则表现为"滚到底没反应"
        caption(format!("· 已加载上限 {} 条 ·", COMMENTS_CAP))
            .foreground(TEXT_SECONDARY)
            .into()
    } else {
        Element::Empty
    };

    // 列表区要在"标题/输入/页脚"夹层中填满剩余高度才能真正滚动。不能用
    // vstack——StackPanel 主轴不拉伸，scroll_viewer 高度=内容高度，长评论时
    // 整体溢出被外层 STAR 行裁剪，底部被截断（用户反馈"只能显示屏幕高度"）。
    // 用 Grid [Auto, Auto, STAR, Auto]：列表进 STAR 行 → 高度受限 → 内部滚动。
    // list 的 on_view_changed 驱动无限滚动（offset+viewport 接近 scrollable）。
    {
        let on_load_more = on_load_more.clone();
        let list = list.on_view_changed(move |offset, scrollable| {
            // scrollable=可滚动总距离（content-viewport）；offset+450 触到底部
            if scrollable > 0.0 && offset + 450.0 >= scrollable {
                on_load_more();
            }
        });
        border(
            grid((
                title_row.grid_row(0),
                top_input.grid_row(1),
                list.grid_row(2),
                // footer 是 Element 分支产物：包一层 border（无视觉）获得
                // 具体类型才能设 grid_row（注释见 side_panel 同款处理）
                border(footer).grid_row(3),
            ))
            .rows([
                GridLength::Auto,
                GridLength::Auto,
                GridLength::STAR,
                GridLength::Auto,
            ])
            .row_spacing(8.0),
        )
        .corner_radius(8.0)
        .background(CARD_BG)
        .padding(12.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .into()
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

/// 当前进程工作集（MB）：路径级内存观测（诊断面板/FPS 行）。
/// 用 PSAPI GetProcessMemoryInfo——每 1s 采样，查明"内存越用越多"是
/// 慢涨（泄漏）还是快涨（图片累积/缓冲扩张），先数据后优化。
fn proc_working_set_mb() -> Option<f64> {
    use windows::Win32::psapi::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::processthreadsapi::GetCurrentProcess;
    let mut pmc = PROCESS_MEMORY_COUNTERS::default();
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

/// 评论排序切换 chip：选中高亮，点击回调 idx。
/// 评论排序切换 chip：选中高亮，点击回调 idx。
fn sort_chip(
    label: &str,
    selected: bool,
    idx: u32,
    on_select: impl Fn(u32) + Clone + 'static,
) -> Element {
    border(
        text_block(label)
            .font_size(12.0)
            .foreground(if selected { Color { a: 255, r: 0xFF, g: 0xFF, b: 0xFF } } else { TEXT_SECONDARY }),
    )
    .background(if selected {
        BILI_PINK()
    } else {
        Color { a: 40, r: 0xFB, g: 0x72, b: 0x99 }
    })
    .corner_radius(5.0)
    .padding(6.0)
    .on_tapped({
        let cb = on_select.clone();
        move || cb(idx)
    })
    .into()
}

/// 主评论区单条一级评论：头像 + 昵称 + 正文（可选中复制）+ 元信息 +
/// 操作行（回复 / 查看 N 条回复下钻）+ 回复输入框。
#[allow(clippy::too_many_arguments)]
fn comment_item(
    c: &CommentItem,
    on_open_thread: impl Fn(CommentItem) + Clone + 'static,
    reply_target: Option<(i64, i64, String)>,
    reply_input: String,
    on_reply_typed: impl Fn(String) + Clone + 'static,
    on_open_reply: impl Fn((i64, i64, String)) + Clone + 'static,
    on_send_reply: impl Fn() + Clone + 'static,
    on_cancel_reply: impl Fn() + Clone + 'static,
) -> Element {
    let rpid = c.rpid;
    // 楼中楼下钻入口：只有存在回复才显示（"查看 N 条回复"）。无回复时
    // 只保留右侧"回复"按钮——避免两个"回复"按钮并列混淆（用户反馈）。
    let thread_btn: Element = if c.reply_count > 0 {
        button(format!("💬 查看 {} 条回复", fmt_count(c.reply_count.max(0) as u64)))
            .subtle()
            .on_click({
                let on_open = on_open_thread.clone();
                let item = c.clone();
                move || on_open(item.clone())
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
            .decode_width(96) // 显示 32px，全尺寸解码浪费 100 倍
            .stretch(Stretch::UniformToFill)
            .width(32.0)
            .height(32.0),
        vstack((
            text_block(&c.uname)
                .font_size(13.0)
                .bold()
                .foreground(TEXT_PRIMARY),
            // soft_wrap_column：按右列文本域实际宽度提前换行。列宽节奏：
            // 440 − padding 24 − 头像 32 − 间距 6 − **滚动条 12+边距 8** ≈ 358px
            // ≈ 55 ASCII 列（13px 字）。按 54 折行保证行终点落在滚动条内侧。
            // selectable：WinUI 原生文本选择，选中后 Ctrl+C / 右键"复制"
            text_block(soft_wrap_column(&c.message, 48))
                .font_size(13.0)
                .wrap()
                .selectable()
                .foreground(TEXT_PRIMARY),
            // 元信息行：👍 + 时间（只两个小部件，绝无溢出）
            hstack((
                caption(format!("👍 {}", fmt_count(c.like.max(0) as u64)))
                    .foreground(TEXT_SECONDARY),
                caption(fmt_comment_time(c.ctime)).foreground(TEXT_SECONDARY),
            ))
            .spacing(10.0),
            // 操作行（第二行）：回复 / 查看回复——**单独一行**。按钮与时间
            // 挤一行时总宽 > 右列内容宽（WinUI Button 最小宽），整体溢出被
            // 窗口右缘裁切（用户截图那一竖排悬空"回复"）。拆行后每行宽度
            // 都远低于列宽，内容必然收缩进父容器。
            hstack((button("回复").subtle().on_click({
                let on_open = on_open_reply.clone();
                let uname = c.uname.clone();
                // 闭包内 clone 局部副本，避免 move 走 uname 导致 FnOnce
                move || {
                    let u = uname.clone();
                    on_open((rpid, 0, u))
                }
            }), thread_btn,))
            .spacing(8.0),
            reply_box,
        ))
        .spacing(2.0)
        // 文本列 Stretch：铺满 STAR 列有界宽 → 内部操作行 grid 的 STAR 才
        // 是"剩余有限宽"（否则无约束链一路向上，回复按钮被推到列外）
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .grid_column(1),
    ))
    .columns([GridLength::Auto, GridLength::STAR])
    .column_spacing(6.0)
    .horizontal_alignment(HorizontalAlignment::Stretch)
    // 按评论 rpid 做稳定 key：评论列表每渲染都 `.map().collect()` 重建全部
    // Element 树，悬停高亮 / 评论轮询 / 滚动回调都会触发重渲染。加 keyed 后
    // reconciler 按 rpid 复用 native 控件（头像 Image 等），不变化的卡片跳过
    // diff 与 remount（避免整片重解码头像 + 重新挂事件），首页 feed_card 同款。
    // 评论无固定上限外的无界增长风险（COMMENTS_CAP=300 已封顶），故只做 keyed
    // 复用即可，不必像首页那样再做可视区间裁剪。
    .with_key(rpid.to_string())
    .into()
}

/// ===== 楼中楼下钻视图 =====
/// 【← 返回栏】+【根评论置顶】+【回复列表无限滚动懒加载】。
/// 整体覆盖主评论区；返回键随时回到主评论列表（主列表数据保留不重拉）。
#[allow(clippy::too_many_arguments)]
fn thread_view(
    root: &CommentItem,
    replies: &[CommentItem],
    total: u64,
    is_end: bool,
    loading: bool,
    on_close: impl Fn() + Clone + 'static,
    on_load_more: impl Fn() + Clone + 'static,
    reply_target: Option<(i64, i64, String)>,
    reply_input: String,
    on_reply_typed: impl Fn(String) + Clone + 'static,
    on_open_reply: impl Fn((i64, i64, String)) + Clone + 'static,
    on_send_reply: impl Fn() + Clone + 'static,
    on_cancel_reply: impl Fn() + Clone + 'static,
) -> Element {
    // 返回栏：← 回主评论区 + 该楼总数
    let header = hstack((
        button("← 返回评论")
            .subtle()
            .on_click(move || on_close()),
        text_block(format!(
            "回复详情 · 共 {} 条",
            fmt_count(total.max(replies.len() as u64))
        ))
        .font_size(14.0)
        .bold()
        .foreground(TEXT_PRIMARY),
    ))
    .spacing(10.0);

    // 根评论置顶卡片：同 comment_item 的版式，但无下钻入口；
    // 回复框 root=root.rpid, parent=0（直接回根）
    let root_rpid = root.rpid;
    let root_reply_open = reply_target
        .as_ref()
        .map(|(r, p, _)| *r == root_rpid && *p == 0)
        .unwrap_or(false);
    let root_card = grid((
        Image::new_with_uri(&root.avatar)
            .decode_width(96)
            .stretch(Stretch::UniformToFill)
            .width(32.0)
            .height(32.0),
        vstack((
            text_block(&root.uname)
                .font_size(13.0)
                .bold()
                .foreground(TEXT_PRIMARY),
            text_block(soft_wrap_column(&root.message, 48))
                .font_size(13.0)
                .wrap()
                .selectable()
                .foreground(TEXT_PRIMARY),
            hstack((
                caption(format!("👍 {}", fmt_count(root.like.max(0) as u64)))
                    .foreground(TEXT_SECONDARY),
                caption(fmt_comment_time(root.ctime)).foreground(TEXT_SECONDARY),
                button("回复").subtle().on_click({
                    let on_open = on_open_reply.clone();
                    let uname = root.uname.clone();
                    move || {
                        let u = uname.clone();
                        on_open((root_rpid, 0, u))
                    }
                }),
            ))
            .spacing(10.0),
            if root_reply_open {
                reply_input_box(
                    format!("回复 @{}", root.uname),
                    reply_input.clone(),
                    on_reply_typed.clone(),
                    on_send_reply.clone(),
                    on_cancel_reply.clone(),
                )
            } else {
                Element::Empty
            },
        ))
        .spacing(2.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .grid_column(1),
    ))
    .columns([GridLength::Auto, GridLength::STAR])
    .column_spacing(6.0)
    .horizontal_alignment(HorizontalAlignment::Stretch);

    // 分隔线（根评论与回复列表之间）
    let divider: Element = border(Element::Empty)
        .height(1.0)
        .background(Color {
            a: 28,
            r: 0xFF,
            g: 0xFF,
            b: 0xFF,
        })
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .into();

    // 回复列表 + 底部状态（加载中 / 已到底）
    let mut children: Vec<Element> = vec![root_card.into(), divider];
    if replies.is_empty() && !loading {
        children.push(
            text_block(if is_end { "暂无回复" } else { "" })
                .font_size(13.0)
                .foreground(TEXT_SECONDARY)
                .into(),
        );
    }
    for r in replies {
        children.push(comment_reply_item(
            r,
            root_rpid,
            reply_target.clone(),
            reply_input.clone(),
            on_reply_typed.clone(),
            on_open_reply.clone(),
            on_send_reply.clone(),
            on_cancel_reply.clone(),
        ));
    }
    if loading {
        children.push(
            hstack((
                ProgressRing::indeterminate().width(12.0).height(12.0),
                caption("加载中…").foreground(TEXT_SECONDARY),
            ))
            .spacing(6.0)
            .into(),
        );
    } else if is_end && !replies.is_empty() {
        children.push(caption("· 已到底 ·").foreground(TEXT_SECONDARY).into());
    }

    let inner_shell = border(vstack(children).spacing(10.0).horizontal_alignment(HorizontalAlignment::Stretch))
        .padding(Thickness {
            left: 0.0,
            top: 0.0,
            right: 16.0,
            bottom: 0.0,
        })
        .horizontal_alignment(HorizontalAlignment::Stretch);
    // 无限滚动：滚到底部（提前 450px）→ seq+1 拉下一页回复（懒加载：
    // 滚到哪加载到哪，几十上百条的楼不再一次全量请求）
    let list = scroll_viewer(inner_shell)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible);
    {
        let list = list.on_view_changed(move |offset, scrollable| {
            if scrollable > 0.0 && offset + 450.0 >= scrollable {
                on_load_more();
            }
        });
        border(
            grid((header.grid_row(0), list.grid_row(1)))
                .rows([GridLength::Auto, GridLength::STAR])
                .row_spacing(8.0),
        )
        .corner_radius(8.0)
        .background(CARD_BG)
        .padding(12.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .into()
    }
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
    // 正文 selectable：可选中复制；soft_wrap 54 列与主评论一致（下钻视图
    // 全宽展示，不再缩进 36px——楼就是这里的主体列表）
    vstack((
        grid((
            Image::new_with_uri(&r.avatar)
                .decode_width(96) // 显示 28px，全尺寸解码浪费 100 倍
                .stretch(Stretch::UniformToFill)
                .width(28.0)
                .height(28.0),
            vstack((
                text_block(&r.uname)
                    .font_size(12.0)
                    .bold()
                    .foreground(TEXT_PRIMARY),
                text_block(soft_wrap_column(&r.message, 48))
                    .font_size(12.5)
                    .wrap()
                    .selectable()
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
        left: 4.0,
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
        button("发送").on_click(on_send),
        button("取消").subtle().on_click(on_cancel),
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

// ---- 播放进度记忆（数据目录 progress.json）----

fn progress_path() -> std::path::PathBuf {
    crate::storage::data_dir().join("progress.json")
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

/// 保存播放进度（关闭播放窗口时）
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

// ---- 画质记忆与码率需求（弱网自适应 ABR-lite）----

/// 按 qn 粗估播放码率需求（bps）。B 站 DASH 实际码率随视频源波动，
/// 此表用于"供给速度 vs 当前画质需求"的自动降档判定，取典型值即可：
/// 360P≈0.5 / 480P≈1.0 / 720P≈2.0 / 1080P≈3.0 / 1080P60≈4.0 / 4K≈6.0 Mbps。
fn qn_demand_bps(qn: u64) -> f64 {
    match qn {
        120 | 125 | 126 => 6.0 * 1_000_000.0, // 4K / HDR / 杜比
        112 | 116 => 4.0 * 1_000_000.0,       // 1080P+ / 1080P60
        80 | 100 => 3.0 * 1_000_000.0,        // 1080P
        64 => 2.0 * 1_000_000.0,              // 720P
        32 => 1.0 * 1_000_000.0,              // 480P
        16 => 0.5 * 1_000_000.0,              // 360P
        _ => 1.5 * 1_000_000.0,
    }
}

fn last_qn_path() -> std::path::PathBuf {
    crate::storage::data_dir().join("last_qn.txt")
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

/// 当前 WiFi SSID（网络标识；非 WiFi/无权限返回 None）。
/// 用户要求"网络名变化 → 自动重新测速评估"：SSID 变化说明网络环境切换
/// （换 WiFi/热点/恢复），重置 ABR 冷却让画质立即按新网络的实测带宽
/// 重新评估（est_bps 由 Erika 源实时估算，2s 内跟上新网络）。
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
/// 全屏/控制条/渲染尺寸诊断日志（追加写临时文件；每次测试前清空，
/// 用于定位"全屏播放闪一下后视频只占左上角（L 型空白）"与"控制条
/// 全屏下常态显示"两个问题的根因）。
/// 写入走 main.rs 的异步日志线程（文件句柄常驻复用）——本函数挂在
/// pointer_moved / 1s tick 等高频路径上，旧版每次打开/关闭文件是输入
/// 链路上的同步 IO。
fn diag_log(msg: &str) {
    crate::diag_file(
        std::env::temp_dir().join("bili-rs-fullscreen.log"),
        msg,
    );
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
        // （曾有的每秒一条 "[controls] tick" 诊断已移除：窗口开着就永久写日志，
        // 文件无限增长，且该问题已定位修复）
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

