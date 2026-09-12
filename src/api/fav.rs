//! 收藏 / 云历史 / 稍后再看服务（bpi-rs fav + historytoview）
//!
//! 这些接口需要登录（BpiClient 已注入持久化 cookie）。未登录时 B站
//! 返回 412/-101 → 经 [`super::friendly`] 转写成中文提示（"需要登录后重试"），
//! 页面据此提示"需要登录"。
//!
//! 为什么统一走 `friendly` 而不是 `e.to_string()`：bpi-rs 的 `Display` 是开发者
//! 视角的（`API错误 [xxx]: ...`），透传给用户既看不懂、又丢掉了"该去登录"这类
//! 可操作信息——而本模块的注释一直承诺"未登录 → 页面提示需要登录"，旧代码里
//! 却连 412 / `requires_login()` 判定都没有，承诺一直是空的。

use bpi_rs::fav::{FavCreatedListParams, FavListDetailParams};
use bpi_rs::historytoview::{HistoryListParams, ToViewAddParams};
use bpi_rs::ids::{Bvid, MediaId, Mid};

use crate::model::{FavFolderModel, FavVideoModel, HistoryItemModel, ToViewItemModel};
use super::Service;

/// 当前用户创建的收藏夹列表（未登录报错）
pub fn fav_folders(mid: u64) -> Result<Vec<FavFolderModel>, String> {
    let service = Service::get();
    service.block_on(async {
        let mid = Mid::new(mid).map_err(|e| super::friendly(&e, "收藏夹列表加载失败"))?;
        let params = FavCreatedListParams::new(mid);
        let data = service
            .client()
            .fav()
            .created_list(params)
            .await
            .map_err(|e| super::friendly(&e, "收藏夹列表加载失败"))?;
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
///
/// **注意**：本函数会**丢弃**没有 bvid 的收藏项（约 [52] 行的 `?` 短路）。
/// 收藏夹里可以放番剧/课程/直播回放等非稿件内容，它们没有 bvid、无法进
/// 视频播放页，所以只能跳过；最终**返回条数可能少于 `media_count`**。
/// 旧实现是彻底静默的（用户只会觉得"收藏夹少了几条"却毫无线索），现在
/// 每次丢弃都写一行 diag（见下面的 dropped 计数）。
pub fn fav_folder_videos(media_id: u64) -> Result<Vec<FavVideoModel>, String> {
    let service = Service::get();
    service.block_on(async {
        let media_id = MediaId::new(media_id)
            .map_err(|e| super::friendly(&e, "收藏夹内容加载失败"))?;
        let params = FavListDetailParams::new(media_id);
        let data = service
            .client()
            .fav()
            .list_detail(params)
            .await
            .map_err(|e| super::friendly(&e, "收藏夹内容加载失败"))?;
        let raw_len = data.medias.len();
        let items: Vec<FavVideoModel> = data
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
            .collect();
        // 接口返回 N 条、转换出 M 条（M<N）= 有非稿件内容被跳过。
        // 不改调用方签名（`Vec<FavVideoModel>` 是多处共用的契约），
        // 所以只落诊断——排查"收藏数对不上"时至少有一条线索。
        let dropped = raw_len.saturating_sub(items.len());
        if dropped > 0 {
            crate::core::diag::diag(format!(
                "[fav] 收藏夹 media_id={media_id} 返回 {raw_len} 条，其中 {dropped} 条无 bvid（番剧/课程等非稿件内容）已跳过"
            ));
        }
        Ok(items)
    })
}

/// 云历史记录（只看 UGC 稿件：`business == "archive"` 且带 bvid）。
///
/// `max` 为上一页返回的游标（`cursor.max`）；第一页传 `None`。返回
/// `(条目列表, 下一页游标)`——`next` 为 `None` 表示已到末尾（列表为空或
/// 返回条数 < 请求页大小）。B 站 `x/web-interface/history/cursor` 用游标
/// 分页（非页码），首页 ps=20。
pub fn history_list(max: Option<u64>) -> Result<(Vec<HistoryItemModel>, Option<u64>), String> {
    let service = Service::get();
    service.block_on(async {
        let mut params = HistoryListParams::new();
        params = match max {
            Some(m) => params.with_max(m),
            None => params,
        };
        params = params.with_page_size(20).map_err(|e| super::friendly(&e, "历史记录加载失败"))?;
        let data = service
            .client()
            .historytoview()
            .history_list(params)
            .await
            .map_err(|e| super::friendly(&e, "历史记录加载失败"))?;
        // 先取原始列表长度再消费：下一页判断必须基于**原始页**是否满页，
        // 而非 archive 过滤后的 items——某页全是直播/番剧历史时过滤结果为空，
        // 按 items 判空会把后续真正的视频历史误判成"已到末尾"。
        let full_page = data.list.len() >= 20;
        let items: Vec<HistoryItemModel> = data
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
            .collect();
        // 下一页游标：cursor.max 是本页最后一项的时间节点。满页才可能有
        // 下一页；空列表/不足一页即到底。
        let next = if full_page { Some(data.cursor.max) } else { None };
        Ok((items, next))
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
            .map_err(|e| super::friendly(&e, "稍后再看加载失败"))?;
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
        let bvid: Bvid = bvid
            .parse()
            .map_err(|e: bpi_rs::BpiError| super::friendly(&e, "稍后再看添加失败"))?;
        let params = ToViewAddParams::new(None, Some(bvid.as_str().to_string()))
            .map_err(|e| super::friendly(&e, "稍后再看添加失败"))?;
        service
            .client()
            .historytoview()
            .add_toview(params)
            .await
            .map_err(|e| super::friendly(&e, "稍后再看添加失败"))?;
        Ok(())
    })
}
