//! 直播服务：推荐列表 / 直播间详情 / 实时弹幕
//!
//! 全部走 bpi-rs 直播 API（无需登录即可访问推荐与房间公开信息）。
//! 直播间详情拿到流地址后交给 Erika `open_live`（flv HttpStream）直接播放。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bpi_rs::ids::{Mid, RoomId};
use bpi_rs::live::{
    LiveDanmakuHistoryParams, LiveMasterParams, LiveMessage, LiveRoomPlayInfoParams,
    LiveSecondListParams,
};
use bpi_rs::AppSigner;

use crate::model::{LiveAreaTab, LiveDanmakuLine, LiveRoomDetail, LiveRoomItem};

use super::Service;

/// 直播推荐列表（Web 首页推荐，未登录可用）。
///
/// `getMoreRecList` 每页固定约 12 条，滚动分页从 page=0 起。这里循环拉
/// `LIVE_RECOMMEND_PAGES` 页合并去重，让直播页展示足量卡片（而非一页）。
const LIVE_RECOMMEND_PAGES: i32 = 5;

pub fn live_recommend() -> Result<Vec<LiveRoomItem>, String> {
    let service = Service::get();
    service.block_on(async {
        let mut seen = std::collections::HashSet::new();
        let mut out: Vec<LiveRoomItem> = Vec::new();
        for page in 0..LIVE_RECOMMEND_PAGES {
            let data = service
                .client()
                .live()
                .recommend(Some(page))
                .await
                .map_err(|e| super::friendly(&e, "直播推荐加载失败"))?;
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
    service.block_on(async {
        let data = service
            .client()
            .live()
            .area_list()
            .await
            .map_err(|e| super::friendly(&e, "直播分区加载失败"))?;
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
    let service = Service::get();
    service.block_on(async {
        // 走内存缓存（`auth::load_access_token`）而不是每次读文件：直播页无限
        // 滚动每翻一页都会到这里，一次 `fs::read_to_string` 看着便宜，但它把
        // 磁盘 IO 放进了翻页的关键路径上；而 `auth::LOGGED_IN` 早就确立了
        // "高频路径不读文件"的口径，token 这条路径当时漏了。
        let token = crate::api::auth::load_access_token()
            .ok_or_else(|| "分区直播需登录（TV 扫码或短信登录）".to_string())?;
        crate::core::diag::diag(format!(
            "[live] live_room_by_area area={parent_area_id} page={page} token_len={}",
            token.len()
        ));
        let signer = AppSigner::android();
        let params = LiveSecondListParams::new_signed(&signer, AppSigner::now())
            .map_err(|e| super::friendly(&e, "分区直播请求构造失败"))?
            .parent_area(parent_area_id as u64)
            .access_key(token)
            .page(page)
            .map_err(|e| super::friendly(&e, "分区直播请求构造失败"))?;
        let data = service
            .client()
            .live()
            .second_list(params)
            .await
            .map_err(|e| super::friendly(&e, "分区直播加载失败"))?;
        let code = data.get("code").and_then(|v| v.as_i64());
        let msg = data.get("message").and_then(|v| v.as_str()).unwrap_or("");
        crate::core::diag::diag(format!(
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
                crate::core::diag::diag(format!(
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
        crate::core::diag::diag(format!(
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
    })
}

/// 直播间详情：房间公开信息 + 主播信息 + 直播流地址 + 最近历史弹幕。
/// 任一子接口失败即返回 Err（整页加载失败，由 UI 展示重试）。
pub fn live_room_detail(room_id: u64) -> Result<LiveRoomDetail, String> {
    let service = Service::get();
    service.block_on(async {
        let rid = RoomId::new(room_id)
            .map_err(|e| super::friendly(&e, "直播间信息加载失败"))?;
        // 1. 房间公开信息（标题/封面/在线/关注/分区/状态/简介）
        let info = service
            .client()
            .live()
            .room_info(room_id.max(1) as i64)
            .await
            .map_err(|e| super::friendly(&e, "直播间信息加载失败"))?;
        // 2-4. 主播信息 + 直播流地址 + 历史弹幕：三者彼此独立，**并发**拉取。
        // 原串行 4 连等（每接口一次 RTT）→ 关键路径降到 room_info + 一次并发，
        // 显著缩短"正在加载直播"等待。current-thread runtime 下 IO 多路复用
        // 同样并发（各 future 持有对同一 client 的不可变借用，安全）。
        let uid = Mid::new(info.uid.max(0) as u64)
            .map_err(|e| super::friendly(&e, "直播间信息加载失败"))?;
        // 绑定一次 LiveClient，三个 future 共享同一借用（避免临时值存活不足）
        let live = service.client().live();
        let (master, play, history) = tokio::try_join!(
            live.master_info(LiveMasterParams::new(uid)),
            live.room_play_info(LiveRoomPlayInfoParams::new(rid)),
            live.danmaku_history(LiveDanmakuHistoryParams::new(rid)),
        )
        .map_err(|e| super::friendly(&e, "直播间信息加载失败"))?;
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
    service.block_on(async {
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
/// 为什么必须有上限：队列由后台 WS 线程 `push_back`、UI 侧每 250ms `drain`
/// 一次消费。两个速率完全不耦合——一旦 UI 停止 drain（窗口失焦、正在做别的
/// 同步 IO、DispatcherTimer 被卡住），生产端不会因此减速。实测口径：热门房
/// 间 100 条/s，10 分钟 ≈ 6~12 MB（每条弹幕含 2~3 个 String），而且是只涨
/// 不跌的单调增长。
///
/// 为什么可以丢：弹幕是**实时字幕**语义，不是需要全量送达的消息队列。丢最旧
/// 的一条对用户的真实影响是"翻上去看半分钟前的弹幕少了一条"，而保留它换来
/// 的是可能几十 MB 的常驻内存。取 2000 ≈ 热门房间 20 秒的缓冲，足够覆盖
/// 任何"UI 短暂卡一下"的场景。
const DANMAKU_QUEUE_CAP: usize = 2000;

/// 实时弹幕流句柄：持有共享队列 + 停止标记。
/// 后台线程维持 WS 连接（断线自动重连），消息 push 进 `queue`；
/// UI 侧 DispatcherTimer 批量 drain 消费。窗口关闭时调用 `stop()`。
pub struct LiveDanmakuStream {
    queue: Arc<Mutex<VecDeque<LiveDanmakuEvent>>>,
    stop: Arc<AtomicBool>,
}

impl LiveDanmakuStream {
    /// 停止后台线程（窗口关闭）
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    /// 取走当前缓冲的全部事件（UI 线程 drain）
    pub fn drain(&self) -> Vec<LiveDanmakuEvent> {
        let mut guard = self.queue.lock().unwrap();
        guard.drain(..).collect()
    }
}

/// 启动直播间实时弹幕（后台专用线程，断线自动重连，间隔 `DANMAKU_RECONNECT_DELAY`）。
pub fn start_danmaku_stream(room_id: u64) -> LiveDanmakuStream {
    let queue = Arc::new(Mutex::new(VecDeque::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let q = queue.clone();
    let s = stop.clone();
    std::thread::spawn(move || {
        while !s.load(Ordering::Relaxed) {
            let keep = Service::get().block_on(async {
                let mut stream =
                    match Service::get().client().live().message_stream(room_id).await {
                        Ok(s) => s,
                        Err(e) => {
                            crate::core::diag::diag(format!("[danmaku] 连接失败: {e}"));
                            return true; // 需要重连（sleep 后重试）
                        }
                    };
                crate::core::diag::diag(format!("[danmaku] 已连接 room_id={room_id}"));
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
                            // 入队前做容量约束：满了先丢最旧的一条（见
                            // DANMAKU_QUEUE_CAP 的取舍说明——弹幕允许丢旧）
                            let mut q = q.lock().unwrap();
                            if q.len() >= DANMAKU_QUEUE_CAP {
                                q.pop_front();
                            }
                            q.push_back(ev);
                        }                        _ = tokio::time::sleep(Duration::from_millis(500)) => {}
                    }
                }
                crate::core::diag::diag(format!("[danmaku] 连接断开 room_id={room_id}"));
                !s.load(Ordering::Relaxed) // 非主动停止 → 重连
            });
            if keep {
                std::thread::sleep(Duration::from_secs(DANMAKU_RECONNECT_DELAY));
            }
        }
    });
    LiveDanmakuStream { queue, stop }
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
        std::thread::sleep(Duration::from_secs(8));
        let events = stream.drain();
        crate::core::diag::diag(format!(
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
        crate::core::diag::diag(format!(
            "[test] area_tabs={:?}",
            tabs.iter().map(|t| (t.id, t.name.clone())).collect::<Vec<_>>()
        ));
        for t in tabs.iter().take(3) {
            crate::core::diag::diag(format!("[test] 拉分区 id={} name={} page=1", t.id, t.name));
            match live_room_by_area(t.id, 1) {
                Ok(rooms) => crate::core::diag::diag(format!(
                    "[test] OK {} 条: {:?}",
                    rooms.len(),
                    rooms
                        .iter()
                        .take(3)
                        .map(|r| (r.room_id, r.title.clone()))
                        .collect::<Vec<_>>()
                )),
                Err(e) => crate::core::diag::diag(format!("[test] ERR {e}")),
            }
        }
    }
}

