//! 直播服务：推荐列表 / 直播间详情
//!
//! 全部走 bpi-rs 直播 API（无需登录即可访问推荐与房间公开信息）。
//! 注意：Erika 内核当前 ffmpeg 构建 `--disable-network`、无 flv demuxer，
//! 因此直播流地址只能获取展示，尚不能在播放器内直接播放。

use bpi_rs::ids::{Mid, RoomId};
use bpi_rs::live::{
    LiveDanmakuHistoryParams, LiveMasterParams, LiveRoomPlayInfoParams,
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
