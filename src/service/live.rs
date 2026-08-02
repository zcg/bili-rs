//! 直播服务：推荐列表 / 直播间详情 / 实时弹幕
//!
//! 全部走 bpi-rs 直播 API（无需登录即可访问推荐与房间公开信息）。
//! 注意：Erika 内核当前 ffmpeg 构建 `--disable-network`、无 flv demuxer，
//! 因此直播流地址只能获取展示，尚不能在播放器内直接播放。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bpi_rs::ids::{Mid, RoomId};
use bpi_rs::live::{
    LiveDanmakuHistoryParams, LiveMasterParams, LiveMessage, LiveRoomPlayInfoParams,
};

use crate::model::{LiveDanmakuLine, LiveRoomDetail, LiveRoomItem};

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
                .map_err(|e| e.to_string())?;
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

/// 直播间详情：房间公开信息 + 主播信息 + 直播流地址 + 最近历史弹幕。
/// 任一子接口失败即返回 Err（整页加载失败，由 UI 展示重试）。
pub fn live_room_detail(room_id: u64) -> Result<LiveRoomDetail, String> {
    let service = Service::get();
    service.block_on(async {
        let rid = RoomId::new(room_id).map_err(|e| e.to_string())?;
        // 1. 房间公开信息（标题/封面/在线/关注/分区/状态/简介）
        let info = service
            .client()
            .live()
            .room_info(room_id.max(1) as i64)
            .await
            .map_err(|e| e.to_string())?;
        // 2. 主播信息（头像/昵称/签名/粉丝数）
        let uid = Mid::new(info.uid.max(0) as u64).map_err(|e| e.to_string())?;
        let master = service
            .client()
            .live()
            .master_info(LiveMasterParams::new(uid))
            .await
            .map_err(|e| e.to_string())?;
        // 3. 直播流地址（仅直播中时尝试取流；未开播时接口返回无流）
        let play = service
            .client()
            .live()
            .room_play_info(LiveRoomPlayInfoParams::new(rid))
            .await
            .map_err(|e| e.to_string())?;
        let stream_url = if play.live_status == 1 {
            play.first_stream_url()
        } else {
            None
        };
        // 4. 最近历史弹幕（room 普通弹幕，取前 30 条）
        let history = service
            .client()
            .live()
            .danmaku_history(LiveDanmakuHistoryParams::new(rid))
            .await
            .map_err(|e| e.to_string())?;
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
                            crate::diag(format!("[danmaku] 连接失败: {e}"));
                            return true; // 需要重连（sleep 后重试）
                        }
                    };
                crate::diag(format!("[danmaku] 已连接 room_id={room_id}"));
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
                            q.lock().unwrap().push_back(ev);
                        }
                        _ = tokio::time::sleep(Duration::from_millis(500)) => {}
                    }
                }
                crate::diag(format!("[danmaku] 连接断开 room_id={room_id}"));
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
        crate::diag(format!(
            "[test] danmaku_stream_lifecycle: 收到 {} 条事件",
            events.len()
        ));
        stream.stop(); // 后台线程随后退出；此处仅验证 stop 不死锁
        assert!(
            !events.is_empty(),
            "房间 {room_id} 8 秒内未收到任何弹幕事件"
        );
    }
}

