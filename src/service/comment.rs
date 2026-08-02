//! 评论区服务：bpi-rs comment 封装（list 主评论 + replies 二级回复）
//!
//! 游客态可读（无需登录）。目标 type=1（视频）、oid=视频 **aid**。
//! 注意：B 站评论接口对 type=1 视频的 oid 是 aid（av 号对应 ID），不是分 P 的
//! cid——用 cid 会返回 -404「啥都木有」。评论区按视频整体（aid）划分，不分 P。

use bpi_rs::comment::{CommentAddParams, CommentListParams, CommentRepliesParams, CommentSort, CommentTarget, CommentType};

use crate::model::CommentItem;
use crate::service::Service;

/// bpi-rs 评论条目 → UI 模型
fn to_item(c: bpi_rs::comment::types::Comment) -> CommentItem {
    CommentItem {
        rpid: c.rpid,
        root: c.root,
        uname: c.member.uname,
        avatar: c.member.avatar,
        message: c.content.message,
        like: c.like,
        ctime: c.ctime,
        reply_count: c.count,
    }
}

fn target(aid: u64) -> Result<CommentTarget, String> {
    CommentTarget::new(1, aid as i64).map_err(|e| e.to_string())
}

/// 主评论列表（第 `page` 页）。返回 (评论列表, 根评论总条数)。
pub fn list(aid: u64, page: u32) -> Result<(Vec<CommentItem>, u64), String> {
    let service = Service::get();
    service.block_on(async {
        let params = CommentListParams::new(target(aid)?)
            .with_page(page)
            .map_err(|e| e.to_string())?
            .with_page_size(20)
            .map_err(|e| e.to_string())?
            .with_sort(CommentSort::Time);
        let data = service
            .client()
            .comment()
            .list(params)
            .await
            .map_err(|e| e.to_string())?;
        let items = data
            .replies
            .unwrap_or_default()
            .into_iter()
            .map(to_item)
            .collect();
        let total = data.page.as_ref().map(|p| p.count).unwrap_or(0);
        Ok((items, total))
    })
}

/// 根评论下的二级回复（第 1 页）。
pub fn replies(aid: u64, root: i64) -> Result<Vec<CommentItem>, String> {
    let service = Service::get();
    service.block_on(async {
        let params = CommentRepliesParams::new(target(aid)?, root)
            .map_err(|e| e.to_string())?
            .with_page(1)
            .map_err(|e| e.to_string())?
            .with_page_size(20)
            .map_err(|e| e.to_string())?;
        let data = service
            .client()
            .comment()
            .replies(params)
            .await
            .map_err(|e| e.to_string())?;
        Ok(data
            .replies
            .unwrap_or_default()
            .into_iter()
            .map(to_item)
            .collect())
    })
}

/// 发表评论 / 回复（账号联动；需登录）。
/// root==0 && parent==0 → 一级评论；root>0 → 楼中楼回复（parent 为被回复的二级评论，0 表示直接回根评论）。
pub fn add(aid: u64, message: &str, root: i64, parent: i64) -> Result<(), String> {
    let service = Service::get();
    service.block_on(async {
        let mut params = CommentAddParams::new(CommentType::Video, aid, message.to_string())
            .map_err(|e| e.to_string())?;
        if root > 0 {
            params = params.root(root as u64).map_err(|e| e.to_string())?;
        }
        if parent > 0 {
            params = params.parent(parent as u64).map_err(|e| e.to_string())?;
        }
        service
            .client()
            .comment()
            .add(params)
            .await
            .map_err(|e| e.to_string())?;
        Ok(())
    })
}

