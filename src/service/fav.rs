//! 收藏 / 云历史 / 稍后再看服务（bpi-rs fav + historytoview）
//!
//! 这些接口需要登录（BpiClient 已注入持久化 cookie）。未登录时 B站
//! 返回 412/无权限 → 返回 Err，页面据此提示"需要登录"。

use bpi_rs::fav::{FavCreatedListParams, FavListDetailParams};
use bpi_rs::historytoview::{HistoryListParams, ToViewAddParams};
use bpi_rs::ids::{Bvid, MediaId, Mid};

use crate::model::{FavFolderModel, FavVideoModel, HistoryItemModel, ToViewItemModel};
use super::Service;

/// 当前用户创建的收藏夹列表（未登录报错）
pub fn fav_folders(mid: u64) -> Result<Vec<FavFolderModel>, String> {
    let service = Service::get();
    service.block_on(async {
        let mid = Mid::new(mid).map_err(|e| e.to_string())?;
        let params = FavCreatedListParams::new(mid);
        let data = service
            .client()
            .fav()
            .created_list(params)
            .await
            .map_err(|e| e.to_string())?;
        Ok(data
            .list
            .into_iter()
            .map(|f| FavFolderModel {
                id: f.id,
                title: f.title,
                media_count: f.media_count,
            })
            .collect())
    })
}

/// 收藏夹内视频列表（默认每页 20）
pub fn fav_folder_videos(media_id: u64) -> Result<Vec<FavVideoModel>, String> {
    let service = Service::get();
    service.block_on(async {
        let media_id = MediaId::new(media_id).map_err(|e| e.to_string())?;
        let params = FavListDetailParams::new(media_id);
        let data = service
            .client()
            .fav()
            .list_detail(params)
            .await
            .map_err(|e| e.to_string())?;
        Ok(data
            .medias
            .into_iter()
            .filter_map(|m| {
                let bvid = m.bvid.clone().or(m.bv_id.clone())?;
                Some(FavVideoModel {
                    bvid,
                    title: m.title,
                    cover: m.cover,
                    up_name: m.upper.name,
                    duration_secs: m.duration,
                    view: m.cnt_info.play,
                })
            })
            .collect())
    })
}

/// 云历史记录（只看 UGC 稿件：`business == "archive"` 且带 bvid）
pub fn history_list() -> Result<Vec<HistoryItemModel>, String> {
    let service = Service::get();
    service.block_on(async {
        let params = HistoryListParams::new();
        let data = service
            .client()
            .historytoview()
            .history_list(params)
            .await
            .map_err(|e| e.to_string())?;
        Ok(data
            .list
            .into_iter()
            .filter(|h| h.history.business == "archive")
            .filter_map(|h| {
                let bvid = h.history.bvid.clone()?;
                Some(HistoryItemModel {
                    bvid,
                    title: h.title,
                    cover: h.cover.unwrap_or_default(),
                    up_name: h.author_name.unwrap_or_default(),
                    view_at: h.view_at,
                    progress_secs: h.progress.max(0) as u32,
                    duration_secs: h.duration.unwrap_or(0),
                })
            })
            .collect())
    })
}

/// 稍后再看列表
pub fn toview_list() -> Result<Vec<ToViewItemModel>, String> {
    let service = Service::get();
    service.block_on(async {
        let data = service
            .client()
            .historytoview()
            .toview_list()
            .await
            .map_err(|e| e.to_string())?;
        Ok(data
            .list
            .into_iter()
            .map(|v| ToViewItemModel {
                bvid: v.bvid,
                title: v.title,
                cover: v.pic,
                up_name: v.owner.name,
                duration_secs: v.duration,
                view: v.stat.view,
                progress_secs: v.progress.max(0) as u32,
            })
            .collect())
    })
}

/// 添加视频到稍后再看（播放页控制栏入口）
pub fn add_toview(bvid: &str) -> Result<(), String> {
    let service = Service::get();
    service.block_on(async {
        let bvid: Bvid = bvid.parse().map_err(|e: bpi_rs::BpiError| e.to_string())?;
        let params = ToViewAddParams::new(None, Some(bvid.as_str().to_string()))
            .map_err(|e| e.to_string())?;
        service
            .client()
            .historytoview()
            .add_toview(params)
            .await
            .map_err(|e| e.to_string())?;
        Ok(())
    })
}
