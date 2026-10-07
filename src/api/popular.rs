//! 全站热门流：`/x/web-interface/popular` → 首页卡片。
//!
//! 与 [`super::zone`]（分区榜）分开的原因：**数据源不同**（全站热门 vs
//! 按分区排行），且**分页语义不同**——`popular` 有 `pn` 页码（真的能翻页），
//! `ranking/v2` 一次给 100 条定榜。
//!
//! 端点与字段在 bpi-rs 的 `video_ranking::popular_list`，这里只做映射。

use bpi_rs::video_ranking::VideoPopularListParams;
use bpi_rs::video_ranking::popular::PopularItem;

use super::Service;
use crate::core::diag::diag;
use crate::model::FeedItem;

/// 拉全站热门一页。
///
/// `page` / `page_size` 由调用方决定：热门流**真的能翻页**（与分区榜不同），
/// 所以首屏多页合并与触底分页都照推荐流的规矩来。
pub fn popular_feed(page: u32, page_size: u32) -> Result<Vec<FeedItem>, String> {
    if page == 0 || page_size == 0 {
        return Err("分页参数必须为正（B 站页码从 1 开始）".to_string());
    }
    let service = Service::get();
    let params = VideoPopularListParams::new()
        .with_page(page)
        .map_err(|e| e.to_string())?
        .with_page_size(page_size)
        .map_err(|e| e.to_string())?;
    let out = service.block_on(async {
        service
            .client()
            .video_ranking()
            .popular_list(params)
            .await
    });
    match out {
        Ok(data) => {
            let items: Vec<FeedItem> = data.list.iter().filter_map(feed_item).collect();
            diag(format!(
                "[popular] 第 {page} 页取回 {}/{} 条（no_more={}）",
                items.len(),
                data.list.len(),
                data.no_more
            ));
            Ok(items)
        }
        Err(e) => Err(super::friendly(&e, "热门流加载失败")),
    }
}

/// `popular` 的一条 → [`FeedItem`]。
///
/// 封面要与 `From<RcmdItem>` 一致地补 https（首页其余流都做了这个，
/// 混着来会让某些卡在 https 页面下裂图）。
fn feed_item(item: &PopularItem) -> Option<FeedItem> {
    let bvid = item.bvid.trim();
    if bvid.is_empty() {
        return None;
    }
    Some(FeedItem {
        bvid: bvid.to_string(),
        title: super::zone::strip_keyword_tags(&item.title),
        cover: item.pic.replacen("http://", "https://", 1),
        duration_secs: item.duration.max(0) as u64,
        up_name: item
            .owner
            .as_ref()
            .map(|o| o.name.clone())
            .unwrap_or_default(),
        view: item.stat.as_ref().map(|s| s.view.max(0)).unwrap_or(0) as u64,
        danmaku: item
            .stat
            .as_ref()
            .map(|s| s.danmaku.max(0))
            .unwrap_or(0) as u64,
        // 热门榜没有"推荐理由"，但它有二级分区名——放 `reason` 位比留空有信息量
        // （与分区榜同一个理由，见 `zone::feed_item`）。
        reason: item
            .tname
            .clone()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_bad_paging() {
        assert!(popular_feed(0, 20).is_err(), "页码 0 必须被拒");
        assert!(popular_feed(1, 0).is_err(), "每页 0 条必须被拒");
    }
}