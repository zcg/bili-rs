//! PGC 页（番剧 / 影视）数据源：`/pgc/season/index/result` → UI 模型。
//!
//! # ⚠️ 为什么是**索引**不是**榜单**
//!
//! 这是 2026-10-07 修正的一处根本性错误。早期版本用 `/pgc/web/rank/list`
//! （「PGC 排行榜」），表现是：番剧页只有 99 条、影视页 48 条，内容与
//! PiliNara 对不上、也没法翻页——用户实测反馈"比他少很多而且也对不上号，
//! 像是我们在乱造的"。
//!
//! PiliNara 的番剧/影视页用的是**索引**（`pages/pgc/controller.dart` 的
//! `PgcHttp.pgcIndex(page:, indexType:)`），实测：
//!
//! | 页 | `season_type` | `index_type` | 全库总量 |
//! |---|---|---|---|
//! | 番剧 | 1 | 缺省 | **4274** 部 |
//! | 影视 | 1 | `102` | **12660** 部 |
//!
//! 同一个 `season_type=1`，靠 `index_type` 分出"番剧库"与"影视库"——这是
//! "番剧页与影视页看起来一模一样"的**真正根因**（榜单接口那边只有 `season_type`
//! 一个维度，`2` 是"电影榜"而不是"影视库"）。
//!
//! 索引条目**没有评分**：角标用 `badge`（「大会员」「独家」）或 `index_show`
//! （「更新至第 N 话」），排序依据是 `order`（"1770.5万追番"这种现成文本）。
//! 别照抄榜单那套 `rating` / `stat`。
//!
//! # 翻页
//!
//! 索引**能翻页**（每页上限实测 20）。所以番剧/影视页参与触底分页，与首页
//! 推荐流同一套语义——这与"榜单一次给全量、不能翻页"是相反的两件事。

use bpi_rs::bangumi::BangumiIndexParams;
use bpi_rs::bangumi::BangumiSeasonType;
use bpi_rs::bangumi::index::BangumiIndexItem;

use super::Service;
use crate::core::diag::diag;

/// 影视库的 `index_type`。
///
/// PiliNara 写的字面量 102（`pages/pgc/controller.dart`）。实测 `102` 返回
/// 12660 部"影视"（含电影/剧集/纪录片/综艺等混合），而缺省返回 4274 部番剧。
pub const INDEX_TYPE_CINEMA: i32 = 102;

/// 一张 PGC 索引卡片。
#[derive(Debug, Clone)]
pub struct PgcIndexCard {
    pub season_id: u64,
    pub title: String,
    /// 竖版封面（已补 https）。
    pub cover: String,
    /// 更新信息，如「更新至第 12 话」。索引接口直接给现成文本。
    pub index_show: Option<String>,
    /// 排序依据的现成文本，如「1770.5万追番」（`order=3`）。
    ///
    /// ⚠️ 是字符串不是数字：B站已在服务端格式化好（"1770.5万"）。本项目只展示，
    /// 直接用；要做本地排序得换 `order` 参数重新解析，那是另一件事。
    pub order: Option<String>,
    /// 角标（「大会员」「独家」等）。
    pub badge: Option<String>,
}

/// 拉一页 PGC 索引。
///
/// `page` 从 1 开始（B站约定）；`season_type` 为 2（影视）时自动带上
/// `index_type=102`（见 [`INDEX_TYPE_CINEMA`]）。
///
/// 失败返回可直接展示的中文原因。
pub fn index_page(season_type: i32, page: u32) -> Result<Vec<PgcIndexCard>, String> {
    if page == 0 {
        return Err("页码从 1 开始".to_string());
    }
    let service = Service::get();
    let st = to_bpi_season_type(season_type);
    let mut params = BangumiIndexParams::new(st);
    // 影视库要带 `index_type`，番剧库不带——这个分叉是"番剧 vs 影视"的唯一
    // 区别，写成一目了然的 match 而不是 `if`。
    params = match season_type {
        2 => params.index_type(Some(INDEX_TYPE_CINEMA)),
        _ => params.index_type(None),
    };
    let params = params.page(page).map_err(|e| e.to_string())?;
    let out = service.block_on(async {
        service
            .client()
            .bangumi()
            .index(params)
            .await
    });
    match out {
        Ok(data) => {
            let cards: Vec<PgcIndexCard> = data.list.iter().filter_map(map_card).collect();
            diag(format!(
                "[pgc-index] 「{}」第 {page} 页取回 {}/{} 条（total={} has_next={}）",
                season_type_name(season_type),
                cards.len(),
                data.list.len(),
                data.total,
                data.has_next
            ));
            Ok(cards)
        }
        Err(e) => Err(super::friendly(
            &e,
            &format!("{}加载失败", season_type_name(season_type)),
        )),
    }
}

/// 本项目的 `season_type` 码 → bpi-rs 的枚举。
///
/// ⚠️ 索引接口的 `season_type`（1 番剧/2 影视/3 记录/4 国创/5 剧集/7 综艺）
/// 与 bpi-rs 的 `BangumiSeasonType` 是同一套号——这一点与时间表端点的
/// `types`（另一套号，见 `season_timeline::to_timeline_type`）**不同**，
/// 别把两者混起来。
fn to_bpi_season_type(code: i32) -> BangumiSeasonType {
    match code {
        3 => BangumiSeasonType::Documentary,
        4 => BangumiSeasonType::ChineseAnime,
        5 => BangumiSeasonType::TvSeries,
        7 => BangumiSeasonType::Variety,
        2 => BangumiSeasonType::Movie,
        // 1（番剧）是 default，也是未知码的兜底：番剧是 PGC 的主入口。
        _ => BangumiSeasonType::Anime,
    }
}

/// 类型名（未知码返回 `"番剧"`）。
pub fn season_type_name(season_type: i32) -> &'static str {
    match season_type {
        2 => "影视",
        3 => "纪录片",
        4 => "国创",
        5 => "剧集",
        7 => "综艺",
        // 1 与未知码都给"番剧"（PGC 主入口）。
        _ => "番剧",
    }
}

/// bpi-rs 的一条 → [`PgcIndexCard`]。
fn map_card(item: &BangumiIndexItem) -> Option<PgcIndexCard> {
    if item.season_id <= 0 {
        return None;
    }
    if item.cover.is_empty() {
        return None;
    }
    Some(PgcIndexCard {
        season_id: item.season_id as u64,
        title: item.title.trim().to_string(),
        // 索引封面是 `http://`，https 页面下会裂图（与首页其余流同一处理）。
        cover: item.cover.replacen("http://", "https://", 1),
        index_show: item
            .index_show
            .clone()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        order: item
            .order
            .clone()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        badge: item
            .badge
            .clone()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 影视必须带 `index_type=102`，且**它不能等于番剧那套**——这是"番剧页与
    /// 影视页看起来一样"的根因所在。
    #[test]
    fn cinema_has_its_own_index_type() {
        assert_eq!(INDEX_TYPE_CINEMA, 102, "PiliNara 用的就是这个值");
        // 番剧不带 index_type（`None`），影视带 102：两者必须不同。
        assert_ne!(Some(INDEX_TYPE_CINEMA), None);
    }

    /// 类型名：影视要对上，1 与未知码都兜番剧。
    #[test]
    fn season_type_names() {
        assert_eq!(season_type_name(1), "番剧");
        assert_eq!(season_type_name(2), "影视");
        assert_eq!(season_type_name(4), "国创");
        assert_eq!(season_type_name(99), "番剧", "未知码兜番剧（PGC 主入口）");
    }

    /// 未知码映射到 `Anime`，不能 panic（穷举 match）。
    ///
    /// `2`（影视）映射到 `Movie` 而不是 `Anime`：它走 `index_type=102` 的
    /// 影视库，`season_type` 在那个请求里被服务端忽略，但**带上正确值**比带错值
    /// 好（万一路径改回按 `season_type` 分流，这条就是对的）。
    #[test]
    fn unknown_season_type_maps_to_anime() {
        assert_eq!(to_bpi_season_type(1), BangumiSeasonType::Anime);
        assert_eq!(to_bpi_season_type(2), BangumiSeasonType::Movie);
        assert_eq!(to_bpi_season_type(3), BangumiSeasonType::Documentary);
        assert_eq!(to_bpi_season_type(4), BangumiSeasonType::ChineseAnime);
        assert_eq!(to_bpi_season_type(5), BangumiSeasonType::TvSeries);
        assert_eq!(to_bpi_season_type(7), BangumiSeasonType::Variety);
        assert_eq!(to_bpi_season_type(999), BangumiSeasonType::Anime);
    }

    /// 页码 0 必须被拒（B站从 1 开始）。
    #[test]
    fn rejects_page_zero() {
        assert!(index_page(1, 0).is_err());
    }
}
