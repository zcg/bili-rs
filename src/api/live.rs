//! 直播服务：推荐列表 / 直播间详情 / 实时弹幕
//!
//! 全部走 bpi-rs 直播 API（无需登录即可访问推荐与房间公开信息）。
//! 直播间详情拿到流地址后交给 Erika `open_live`（flv HttpStream）直接播放。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use bpi_rs::ids::{Mid, RoomId};
use bpi_rs::live::{
    LiveDanmakuHistoryParams, LiveMasterParams, LiveMessage, LiveRoomPlayInfoParams,
    LiveSecondListParams,
};
use bpi_rs::AppSigner;

use crate::model::{LiveAreaTab, LiveDanmakuLine, LiveRoomDetail, LiveRoomItem};

use super::Service;
use crate::api::auth::load_access_token;
use crate::core::diag::diag;
use std::collections::HashSet;
use std::thread::sleep;
use std::thread::spawn;

/// 直播推荐列表（Web 首页推荐，未登录可用）。
///
/// `getMoreRecList` 每页固定约 12 条，滚动分页从 page=0 起。这里循环拉
/// `LIVE_RECOMMEND_PAGES` 页合并去重，让直播页展示足量卡片（而非一页）。
const LIVE_RECOMMEND_PAGES: i32 = 5;

pub fn live_recommend() -> Result<Vec<LiveRoomItem>, String> {
    let service = Service::get();
    // 包 `guarded`：推荐列表连拉 5 页（`LIVE_RECOMMEND_PAGES`），任何一页撞风控都
    // 该整体退避重放 —— 包在**外层**的循环上，而不是每页各包一次：包内层的话第 3 页
    // 命中只会重放第 3 页，而前两页的结果已经在 `seen`/`out` 里，重放逻辑要跟着改。
    service.guarded_block_on("直播推荐加载失败", || async {
        let mut seen = HashSet::new();
        let mut out: Vec<LiveRoomItem> = Vec::new();
        for page in 0..LIVE_RECOMMEND_PAGES {
            let data = service
                .client()
                .live()
                .recommend(Some(page))
                .await?;
            for r in data.recommend_room_list {
                let room_id = r.roomid.max(0) as u64;
                if !seen.insert(room_id) {
                    continue; // 跨页去重
                }
                out.push(LiveRoomItem {
                    room_id,
                    title: r.title,
                    cover: r.cover,
                    up_name: r.uname,
                    face: r.face,
                    online: r.online.max(0) as u64,
                    area: if r.area_v2_name.is_empty() {
                        r.area_v2_parent_name
                    } else {
                        r.area_v2_name
                    },
                });
            }
        }
        Ok(out)
    })
}

/// 直播父分区列表（web `Area/getList`，无需登录）。
///
/// 返回全部父分区（网游/手游/单机游戏/娱乐/电台/虚拟主播/聊天室/生活/知识/
/// 赛事/互动玩法/购物），供直播页顶部 tab 栏使用。UI 侧缓存一次。
pub fn live_area_list() -> Result<Vec<LiveAreaTab>, String> {
    let service = Service::get();
    // 包 `guarded`：分区表是登录门槛之后的第一发，请求量小但失败会让整页 tab 空掉。
    service.guarded_block_on("直播分区加载失败", || async {
        let data = service.client().live().area_list().await?;
        Ok(data
            .into_iter()
            .map(|p| LiveAreaTab { id: p.id, name: p.name })
            .collect())
    })
}

/// 按父分区拉取直播列表（APP `second/getList`，每页约 20 条）。
///
/// 需要登录——接口签名依赖持久化 access_token（TV 扫码/短信登录产物），
/// 未登录时返回 Err（UI 展示"需登录"提示）。`page` 从 1 起。
/// 卡片 `area` 字段取子分区名（`area_v2_name`，父分区混排时标注具体分区）。
pub fn live_room_by_area(parent_area_id: i32, page: u32) -> Result<Vec<LiveRoomItem>, String> {
    // 走内存缓存（`auth::load_access_token`）而不是每次读文件：直播页无限
    // 滚动每翻一页都会到这里，一次 `fs::read_to_string` 看着便宜，但它把
    // 磁盘 IO 放进了翻页的关键路径上；而 `auth::LOGGED_IN` 早就确立了
    // "高频路径不读文件"的口径，token 这条路径当时漏了。
    //
    // ★ 刻意留在 `guarded_block_on` **外面**：这是本地前置条件检查、不是 B 站接口
    // 错误，提示文案（"分区直播需登录…"）也不该被 `friendly` 套上场景名前缀。
    let token = load_access_token()
        .ok_or_else(|| "分区直播需登录（TV 扫码或短信登录）".to_string())?;
    let service = Service::get();
    diag(format!(
        "[live] live_room_by_area area={parent_area_id} page={page} token_len={}",
        token.len()
    ));
    // `guarded` 闭包只包"发请求 → 拿原始响应"这一段，响应解析（含 `code≠0` 那条
    // **手写的中文业务错误**）留在外面保住原文案：`second_list` 回的是裸 `Value`，
    // bpi-rs 不会把 `code≠0` 变成 `BpiError`，硬塞进闭包就只能让 `friendly` 把它
    // 改写成"分区直播加载失败：…"，那是行为变更。
    let data = service.guarded_block_on("分区直播加载失败", || async {
        let signer = AppSigner::android();
        let params = LiveSecondListParams::new_signed(&signer, AppSigner::now())?
            .parent_area(parent_area_id as u64)
            // clone：闭包必须是 `Fn`（guarded 要能多次重放造新 future），把
            // `token` 直接 move 进去会让它退化成 `FnOnce`。
            .access_key(token.clone())
            .page(page)?;
        service.client().live().second_list(params).await
    })?;
    let code = data.get("code").and_then(|v| v.as_i64());
    let msg = data.get("message").and_then(|v| v.as_str()).unwrap_or("");
    diag(format!(
        "[live] second_list area={parent_area_id} page={page} code={code:?} msg={msg}"
    ));
    // 解析房间列表。B 站此接口有两种响应形态：
    // 1. 早期/错误：`{"code":N,"message":"...","data":{...}}`（code≠0 时
    //    data 可能为 null）——业务错误要显式返回 Err（让 UI 显示失败，
    //    而非"静默空列表 → UI 卡转圈"）。
    // 2. 当前正常：**直接返回裸数据对象**（`{"activity_banner":[],
    //    "banner":[...],"list":[...]}`，顶层无 code 也无 data 包装）——
    //    旧代码 `data.data.list` 解析出 0 条 → 分区一直转圈（根因）。
    let rooms = if let Some(c) = code {
        if c != 0 {
            // **按字符截断，不能按字节**：body 是含房间标题/主播名的 JSON，
            // 出现中文是常态。`&body[..300]` 是字节索引，第 300 字节只要
            // 落在一个多字节字符中间就会 `panic: byte index 300 is not a
            // char boundary` —— 而这一行恰恰只在**业务错误路径**执行，
            // 也就是用户最容易撞上的那条路（一次日志埋点把整个进程带走）。
            let body = serde_json::to_string(&data).unwrap_or_default();
            let preview: String = body.chars().take(300).collect();
            diag(format!(
                "[live] second_list 业务错误 code={c} body={preview}"
            ));
            return Err(format!("分区直播接口返回错误 code={c}（{msg}）"));
        }
        // code=0 的包装响应：取 data.list
        data.get("data")
            .and_then(|d| d.get("list"))
            .and_then(|l| l.as_array())
            .cloned()
            .unwrap_or_default()
    } else {
        // 无 code 字段的裸数据响应：顶层即 list
        data.get("list")
            .and_then(|l| l.as_array())
            .cloned()
            .unwrap_or_default()
    };
    diag(format!(
        "[live] second_list area={parent_area_id} 解析出 {} 条房间",
        rooms.len()
    ));
    let mut out = Vec::with_capacity(rooms.len());
    for r in rooms {
        let Some(room_id) = r.get("roomid").and_then(|v| v.as_i64()) else {
            continue;
        };
        if room_id <= 0 {
            continue;
        }
        out.push(LiveRoomItem {
            room_id: room_id as u64,
            title: r.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            cover: r
                .get("user_cover")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    r.get("system_cover").and_then(|v| v.as_str())
                })
                .unwrap_or("")
                .to_string(),
            up_name: r.get("uname").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            face: String::new(), // APP 接口无主播头像字段
            online: r.get("online").and_then(|v| v.as_i64()).unwrap_or(0).max(0) as u64,
            area: r
                .get("area_v2_name")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    r.get("area_v2_parent_name").and_then(|v| v.as_str())
                })
                .unwrap_or("")
                .to_string(),
        });
    }
    Ok(out)
}

/// 直播间详情：房间公开信息 + 主播信息 + 直播流地址 + 最近历史弹幕。
/// 任一子接口失败即返回 Err（整页加载失败，由 UI 展示重试）。
pub fn live_room_detail(room_id: u64) -> Result<LiveRoomDetail, String> {
    let service = Service::get();
    // 包 `guarded`：房间详情是 4 个子接口的聚合，任一撞风控都该整体退避重放。
    // 放在 `try_join!` **外面**（而不是每个 future 各包一层）：三发并发里弹一次极验
    // 窗就够了，逐个包会出现"第一个 future 在弹窗、另两个还在飞"的错位。
    service.guarded_block_on("直播间信息加载失败", || async {
        let rid = RoomId::new(room_id)?;
        // 1. 房间公开信息（标题/封面/在线/关注/分区/状态/简介）
        let info = service
            .client()
            .live()
            .room_info(room_id.max(1) as i64)
            .await?;
        // 2-4. 主播信息 + 直播流地址 + 历史弹幕：三者彼此独立，**并发**拉取。
        // 原串行 4 连等（每接口一次 RTT）→ 关键路径降到 room_info + 一次并发，
        // 显著缩短"正在加载直播"等待。current-thread runtime 下 IO 多路复用
        // 同样并发（各 future 持有对同一 client 的不可变借用，安全）。
        let uid = Mid::new(info.uid.max(0) as u64)?;
        // 绑定一次 LiveClient，三个 future 共享同一借用（避免临时值存活不足）
        let live = service.client().live();
        let (master, play, history) = tokio::try_join!(
            live.master_info(LiveMasterParams::new(uid)),
            live.room_play_info(LiveRoomPlayInfoParams::new(rid)),
            live.danmaku_history(LiveDanmakuHistoryParams::new(rid)),
        )?;
        let stream_url = if play.live_status == 1 {
            play.first_stream_url()
        } else {
            None
        };
        let danmaku: Vec<LiveDanmakuLine> = history
            .room
            .iter()
            .take(30)
            .map(|d| LiveDanmakuLine {
                uname: d.nickname.clone(),
                message: d.text.clone(),
                time: d.timeline.clone(),
            })
            .collect();

        Ok(LiveRoomDetail {
            room_id: info.room_id.max(0) as u64,
            title: info.title,
            cover: if info.user_cover.is_empty() {
                info.keyframe
            } else {
                info.user_cover
            },
            up_name: master.info.uname,
            face: master.info.face,
            uid: info.uid.max(0) as u64,
            online: info.online,
            area: info.area_name,
            live_status: info.live_status,
            attention: info.attention,
            follower_num: master.follower_num,
            sign: master.info.sign,
            description: info.description,
            stream_url,
            danmaku,
        })
    })
}

// ===================== 实时弹幕（WebSocket） =====================

/// 发送直播间弹幕（账号联动；需登录——依赖持久化 cookie 中的 csrf，未登录时
/// B 站接口直接拒绝）。发送成功后弹幕会经实时弹幕 WS 回显到弹幕列表。
pub fn send_live_danmaku(room_id: u64, msg: &str) -> Result<(), String> {
    let service = Service::get();
    // 刻意**不**包 `guarded`（改用窄口 `raw_block_on`）：发弹幕不是幂等的——
    // 一次发送 = 一条独立消息，而 `guarded` 会重放闭包。B 站风控最阴的形态是
    // `BpiError::RiskControl`：接口回 `code=0` 的**成功**响应、只在 data 里塞
    // `v_voucher`，那一刻弹幕已经发出，重放会让用户凭空多发一条。
    service.raw_block_on(async {
        service
            .client()
            .live()
            .live_send_danmu(room_id, msg, None, None)
            .await
            .map_err(|e| super::friendly(&e, "弹幕发送失败"))?;
        Ok(())
    })
}


/// 实时弹幕事件（后台线程 → UI 队列）
#[derive(Debug, Clone, PartialEq)]
pub enum LiveDanmakuEvent {
    /// 普通弹幕
    Danmaku {
        uname: String,
        text: String,
        /// 十进制颜色（0xFFFFFF 白色）
        color: u32,
    },
    /// 系统消息（礼物/SC/进场/上舰，已格式化为可读文本）
    System { text: String },
}

/// 实时弹幕队列容量上限。
///
/// 为什么必须有上限：队列由后台 WS 线程 `push_back`，消费端是"有新弹幕才唤醒"
/// 的批量搬运（见 [`LiveDanmakuStream::wait_for_events`]）——两个速率完全不耦合：
/// 一旦消费端停下（窗口失焦、UI 线程正在做别的同步 IO、窗口被最小化），生产端
/// 不会因此减速。实测口径：热门房间 100 条/s，10 分钟 ≈ 6~12 MB（每条弹幕含
/// 2~3 个 String），而且是只涨不跌的单调增长。
///
/// 为什么可以丢：弹幕是**实时字幕**语义，不是需要全量送达的消息队列。丢最旧
/// 的一条对用户的真实影响是"翻上去看半分钟前的弹幕少了一条"，而保留它换来
/// 的可能是十几 MB 的常驻内存。
///
/// **500 而不是 2000**：消费端是**事件驱动 + 攒批**——被 `wait_for_events`
/// 唤醒后，播放侧再等 `DANMAKU_BATCH_WINDOW`（200ms，见 `window/live.rs`）把
/// 窗口内到达的攒成一批**一次性全量搬走**（热门房间 100 条/s ⇒ 一批约 20 条）。
/// 所以队列只在**消费端卡住**时才增长：UI 线程被长同步 IO 占住、窗口最小化。
/// 2000 条 ≈ 卡 20 秒、10 分钟 ≈ 6~12MB 单调增长；而"卡 20 秒"只可能发生在
/// 窗口最小化期间——那期间用户根本看不见弹幕。500 条 ≈ 卡 5 秒，仍覆盖"UI
/// 线程一次长同步 IO"，常驻量降到 1/4（约 0.3~0.4MB/窗）。
const DANMAKU_QUEUE_CAP: usize = 500;

/// 等待者重新检查"是否该退出"的兜底间隔（见 [`LiveDanmakuStream::wait_for_events`]）。
const DANMAKU_WAIT_SLICE: Duration = Duration::from_millis(200);

/// 实时弹幕流句柄：持有共享队列 + 停止标记。
/// 后台线程维持 WS 连接（断线自动重连）并把消息 push 进 `queue`；
/// 消费端阻塞在 [`wait_for_events`](Self::wait_for_events) 上，队列非空才被唤醒。
/// 窗口关闭时调用 `stop()`。
pub struct LiveDanmakuStream {
    queue: Arc<Mutex<VecDeque<LiveDanmakuEvent>>>,
    /// 队列"由空变非空"时广播（与 `queue` 的锁配对使用）：
    /// 消费端由此变成**事件驱动**，不再需要一个 250ms 定时器空转唤醒 UI。
    ready: Arc<Condvar>,
    stop: Arc<AtomicBool>,
}

impl LiveDanmakuStream {
    /// 停止后台线程（窗口关闭）
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        // 唤醒等待者：否则它最长要等一个 `DANMAKU_WAIT_SLICE` 才看见停止标记，
        // 关窗期间白占一个线程池 worker。
        self.ready.notify_all();
    }

    /// 取走当前缓冲的全部事件
    pub fn drain(&self) -> Vec<LiveDanmakuEvent> {
        let mut guard = self.queue.lock().unwrap();
        guard.drain(..).collect()
    }

    /// 阻塞等到"队列里有事件可取"。返回 `true` = 队列非空；`false` = 已 `stop()`
    /// 或 `cancelled()` 为真（调用方应放弃，别再排下一次等待）。
    ///
    /// 为什么需要它：reactor 的 `LocalSender` 内部的队列是 UI 线程私有的 `Rc`，
    /// 后台 WS 线程根本拿不到它，`spawn_background` 的**返回消息**是后台线程回到
    /// 组件的唯一通道。于是 UI 侧派一个后台任务**在这里阻塞**，弹幕一到就返回并把
    /// 唤醒消息投给组件——替代"定时器无条件唤醒 + 无事发生也重渲染整窗"。
    ///
    /// 超时**不是轮询**：正常路径下 `push` 的 `notify_all` 立刻唤醒；`WAIT_SLICE`
    /// 只兜底"通知丢失 / 组件已卸载"时等待者仍能退出（否则线程池 worker 被永久占住）。
    pub fn wait_for_events(&self, cancelled: impl Fn() -> bool) -> bool {
        let mut guard = self.queue.lock().unwrap();
        loop {
            if !guard.is_empty() {
                return true;
            }
            if self.stop.load(Ordering::Relaxed) || cancelled() {
                return false;
            }
            let (next, _) = self
                .ready
                .wait_timeout(guard, DANMAKU_WAIT_SLICE)
                .unwrap_or_else(|e| e.into_inner());
            guard = next;
        }
    }
}

/// 入队一个事件：统一做容量约束 + 唤醒等待者。
///
/// `notify_all` 在**持锁**状态下发：等待者是"持锁检查空 → 原子地进入等待"，
/// 两者在同一把锁下互斥，所以入队与通知不可能被等待者错过（不持锁通知则存在
/// "刚检查完还没进 wait"的窗口，虽然靠超时兜底也能醒，但要白等一个 slice）。
fn enqueue_danmaku(
    queue: &Arc<Mutex<VecDeque<LiveDanmakuEvent>>>,
    ready: &Condvar,
    event: LiveDanmakuEvent,
) {
    let mut q = queue.lock().unwrap();
    // 入队前做容量约束：满了先丢最旧的一条（见 DANMAKU_QUEUE_CAP 的取舍说明
    // ——弹幕允许丢旧）
    if q.len() >= DANMAKU_QUEUE_CAP {
        q.pop_front();
    }
    q.push_back(event);
    ready.notify_all();
}

/// 启动直播间实时弹幕（后台专用线程，断线自动重连，间隔 `DANMAKU_RECONNECT_DELAY`）。
pub fn start_danmaku_stream(room_id: u64) -> LiveDanmakuStream {
    let queue = Arc::new(Mutex::new(VecDeque::new()));
    let ready = Arc::new(Condvar::new());
    let stop = Arc::new(AtomicBool::new(false));
    let q = queue.clone();
    let r = ready.clone();
    let s = stop.clone();
    spawn(move || {
        // 刻意**不**包 `guarded`：这里是长连接（WS 弹幕流），"退避后重放闭包"对一条
        // 要维持数分钟的连接没有意义（重放只会多开一条）。单次握手失败走下面自己
        // 的"提示 + DANMAKU_RECONNECT_DELAY 后重连"。
        // 连接故障提示按"故障轮"节流：连续失败（3 秒一次自动重连）只提示一次，
        // 重新连上时再提示一次。不节流的话断网期间弹幕面板会被"连接失败"刷满，
        // 反而把真正的弹幕挤走。
        let mut failure_notified = false;
        while !s.load(Ordering::Relaxed) {
            let keep = Service::get().block_on(async {
                let mut stream =
                    match Service::get().client().live().message_stream(room_id).await {
                        Ok(s) => s,
                        Err(e) => {
                            diag(format!("[danmaku] 连接失败: {e}"));
                            // 反馈给用户：此前这里只有 diag 日志，界面上弹幕只是
                            // 悄悄不再更新，"连接挂了"和"房间没人说话"看起来一样。
                            if !failure_notified {
                                failure_notified = true;
                                enqueue_danmaku(
                                    &q,
                                    &r,
                                    LiveDanmakuEvent::System {
                                        text: format!(
                                            "弹幕连接失败：{e}（每 {DANMAKU_RECONNECT_DELAY} 秒自动重试）"
                                        ),
                                    },
                                );
                            }
                            return true; // 需要重连（sleep 后重试）
                        }
                    };
                diag(format!("[danmaku] 已连接 room_id={room_id}"));
                if failure_notified {
                    failure_notified = false;
                    enqueue_danmaku(
                        &q,
                        &r,
                        LiveDanmakuEvent::System {
                            text: "弹幕已重新连接".to_string(),
                        },
                    );
                }
                // select 同时等 recv 与 500ms 心跳轮询：stop 标记置位后
                // 最多 500ms 内退出（否则会一直阻塞在 recv 上，线程泄漏）。
                loop {
                    if s.load(Ordering::Relaxed) {
                        return false;
                    }
                    tokio::select! {
                        msg = stream.recv() => {
                            let Some(msg) = msg else {
                                break; // 连接断开
                            };
                            if s.load(Ordering::Relaxed) {
                                return false;
                            }
                            let ev = match msg {
                                LiveMessage::Danmaku(d) => LiveDanmakuEvent::Danmaku {
                                    uname: d.uname,
                                    text: d.text,
                                    color: d.color,
                                },
                                LiveMessage::Cmd { cmd, data } => {
                                    match format_cmd_message(&cmd, &data) {
                                        Some(text) => LiveDanmakuEvent::System { text },
                                        None => continue,
                                    }
                                }
                                // 人气（心跳回包）不进弹幕队列
                                LiveMessage::OnlineCount(_) => continue,
                            };
                            enqueue_danmaku(&q, &r, ev);
                        }                        _ = tokio::time::sleep(Duration::from_millis(500)) => {}
                    }
                }
                diag(format!("[danmaku] 连接断开 room_id={room_id}"));
                if !s.load(Ordering::Relaxed) {
                    // 非主动停止 → 断开提示 + 进入下一轮重连。置位 `failure_notified`
                    // 让紧随其后的"连接失败"不再重复提示同一次故障。
                    failure_notified = true;
                    enqueue_danmaku(
                        &q,
                        &r,
                        LiveDanmakuEvent::System {
                            text: format!(
                                "弹幕连接已断开，{DANMAKU_RECONNECT_DELAY} 秒后自动重连…"
                            ),
                        },
                    );
                }
                !s.load(Ordering::Relaxed) // 非主动停止 → 重连
            });
            if keep {
                sleep(Duration::from_secs(DANMAKU_RECONNECT_DELAY));
            }
        }
    });
    LiveDanmakuStream {
        queue,
        ready,
        stop,
    }
}

/// 断线重连间隔（秒）
const DANMAKU_RECONNECT_DELAY: u64 = 3;

/// 把互动 cmd 转成可读的系统消息文本；不需要展示的 cmd 返回 None。
fn format_cmd_message(cmd: &str, data: &serde_json::Value) -> Option<String> {
    let d = data.get("data")?;
    match cmd {
        // 礼物投喂：{uname} {action} {giftName}×{num}
        "SEND_GIFT" | "SEND_GIFT_PC" => {
            let uname = d.get("uname").and_then(|v| v.as_str()).unwrap_or("?");
            let action = d.get("action").and_then(|v| v.as_str()).unwrap_or("送");
            let gift = d.get("giftName").and_then(|v| v.as_str()).unwrap_or("礼物");
            let num = d.get("num").and_then(|v| v.as_u64()).unwrap_or(1);
            Some(format!("{uname} {action} {gift}×{num}"))
        }
        // 醒目留言 SC：{uname} 发送醒目留言（¥{price/10 元}）：{message}
        // price 单位：角（0.1 元），如 300 = 30 元
        "SUPER_CHAT_MESSAGE" | "SUPER_CHAT_MESSAGE_JPN" => {
            let uname = d
                .get("user_info")
                .and_then(|u| u.get("uname"))
                .and_then(|v| v.as_str())
                .unwrap_or("?");
            let price = d.get("price").and_then(|v| v.as_u64()).unwrap_or(0);
            let message = d.get("message").and_then(|v| v.as_str()).unwrap_or("");
            Some(format!(
                "{uname} 发送醒目留言 ¥{}.{}：{message}",
                price / 10,
                price % 10
            ))
        }
        // 进场/关注/分享：{uname} {msg}
        "INTERACT_WORD" => {
            let uname = d.get("uname").and_then(|v| v.as_str()).unwrap_or("?");
            let msg = d.get("msg").and_then(|v| v.as_str()).unwrap_or("进入直播间");
            Some(format!("{uname} {msg}"))
        }
        // 上舰：{username} 开通 {gift_name}
        "GUARD_BUY" => {
            let uname = d.get("username").and_then(|v| v.as_str()).unwrap_or("?");
            let gift = d.get("gift_name").and_then(|v| v.as_str()).unwrap_or("舰长");
            Some(format!("{uname} 开通 {gift}"))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::diag::diag;
    use std::thread::sleep;

    /// 实时弹幕流生命周期集成测试：Service::init → 启动弹幕流（真实 WS）→
    /// 等待 → drain → stop。验证后台线程能连上真实直播间并把事件写进队列。
    /// `#[ignore]` 手动运行（`cargo test -- --ignored`），需真实网络。
    #[ignore]
    #[test]
    fn danmaku_stream_lifecycle() {
        Service::init();
        let room_id = 25016488; // 长期直播的公共直播间
        let stream = start_danmaku_stream(room_id);
        // bpi-rs real_connect 已验证 5s 内能收到消息；这里放宽到 8s
        sleep(Duration::from_secs(8));
        let events = stream.drain();
        diag(format!(
            "[test] danmaku_stream_lifecycle: 收到 {} 条事件",
            events.len()
        ));
        stream.stop(); // 后台线程随后退出；此处仅验证 stop 不死锁
        assert!(
            !events.is_empty(),
            "房间 {room_id} 8 秒内未收到任何弹幕事件"
        );
    }

    /// 分区直播列表诊断：Service::init → 拉父分区 → 拉第一个分区的直播列表，
    /// 结果写 diag 日志（看业务 code / 条数），定位"非推荐分区卡转圈"。
    /// `#[ignore]` 手动运行（`cargo test -- --ignored`），需真实网络 + 已登录。
    #[ignore]
    #[test]
    fn area_list_diag() {
        Service::init();
        let tabs = live_area_list().expect("area list 失败");
        diag(format!(
            "[test] area_tabs={:?}",
            tabs.iter().map(|t| (t.id, t.name.clone())).collect::<Vec<_>>()
        ));
        for t in tabs.iter().take(3) {
            diag(format!("[test] 拉分区 id={} name={} page=1", t.id, t.name));
            match live_room_by_area(t.id, 1) {
                Ok(rooms) => diag(format!(
                    "[test] OK {} 条: {:?}",
                    rooms.len(),
                    rooms
                        .iter()
                        .take(3)
                        .map(|r| (r.room_id, r.title.clone()))
                        .collect::<Vec<_>>()
                )),
                Err(e) => diag(format!("[test] ERR {e}")),
            }
        }
    }
}

