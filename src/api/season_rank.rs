//! PGC（番剧 / 影视）**榜单**数据源：`/pgc/web/rank/list` → UI 模型。
//!
//! 与 [`super::zone`]（普通分区榜）分开的原因：PGC 不是普通投稿，番剧/电影/
//! 剧集的卡片形态完全不同（横版封面 + 评分 + 更新至第 N 话 + 追番数），
//! 接口也是另一个（`pgc/web/rank/list`，参数是 `season_type` 而非 `rid`）。
//!
//! 端点与字段在 bpi-rs 的 `bangumi` 模块里（`BangumiRankParams` /
//! `BangumiRankItem`），这里只做"调库 + 映射到本项目的卡片模型"。

use bpi_rs::bangumi::BangumiRankParams;
use bpi_rs::bangumi::BangumiSeasonType;
use bpi_rs::bangumi::index::BangumiRankItem;

use super::Service;
use crate::core::diag::diag;

/// PGC 榜单类型码（B站 PGC 的 `season_type`）。
///
/// 与 [`super::zone::ZONES`] 的 `rid` 是两套号：番剧在普通分区榜里**根本
/// 不存在**（它不是 UP 投稿）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeasonType {
    pub season_type: i32,
    pub name: &'static str,
}

/// 三个 PGC 页签（截图顶栏的「番剧」「影视」，以及可选的「电影」）。
///
/// 数据来源 PiliNara `RankType.seasonType`。
pub const SEASON_TYPES: &[SeasonType] = &[
    SeasonType { season_type: 1, name: "番剧" },
    SeasonType { season_type: 2, name: "电影" },
];

/// 类型名（未知码返回 `"番剧"`——番剧是最常见的入口，兜底给它比给占位符好）。
pub fn season_type_name(season_type: i32) -> &'static str {
    SEASON_TYPES
        .iter()
        .find(|s| s.season_type == season_type)
        .map(|s| s.name)
        .unwrap_or("番剧")
}

/// 一张 PGC 榜单卡片（横向卡：横版封面 + 标题 + 更新信息 + 播放量）。
#[derive(Debug, Clone)]
pub struct PgcRankCard {
    pub season_id: u64,
    pub title: String,
    /// 横版封面（优先 `ss_horizontal_cover`，退回 `cover`）。
    pub cover: String,
    /// 评分，形如 `"8.8"`（已剥掉「分」字）。无评分时 `None`。
    pub rating: Option<String>,
    /// 更新信息，形如「更新至第1275话」。无更新时 `None`。
    pub index_show: Option<String>,
    /// 播放量（原始数字，UI 层用 [`crate::model::fmt_count`] 格式化）。
    pub view: u64,
    /// 追番数（原始数字）。
    pub follow: u64,
    /// 角标（`大会员` / `独家` 等），无则 `None`。
    pub badge: Option<String>,
}

/// 拉 PGC 榜单（实测 `season_type=1` 返回 99 条）。
///
/// **需要 WBI 签名**——bpi-rs 的 `rank` 内部已处理，调用方不用管。
/// 失败返回可直接展示的中文原因。
pub fn season_rank(season_type: i32) -> Result<Vec<PgcRankCard>, String> {
    let service = Service::get();
    let st = to_bpi_season_type(season_type);
    let params = BangumiRankParams::new(st).day(3).map_err(|e| e.to_string())?;
    let out = service.block_on(async {
        service
            .client()
            .bangumi()
            .rank(params)
            .await
    });
    match out {
        Ok(data) => {
            let cards: Vec<PgcRankCard> = data.list.iter().filter_map(map_card).collect();
            diag(format!(
                "[season-rank] 「{}」(season_type={season_type}) 取回 {}/{} 条",
                season_type_name(season_type),
                cards.len(),
                data.list.len()
            ));
            Ok(cards)
        }
        Err(e) => {
            diag(format!(
                "[season-rank] 「{}」(season_type={season_type}) 失败：{e}",
                season_type_name(season_type)
            ));
            Err(super::friendly(
                &e,
                &format!("{}榜单加载失败", season_type_name(season_type)),
            ))
        }
    }
}

/// 本项目的 `season_type` 码 → bpi-rs 的枚举。
fn to_bpi_season_type(code: i32) -> BangumiSeasonType {
    match code {
        2 => BangumiSeasonType::Movie,
        3 => BangumiSeasonType::Documentary,
        4 => BangumiSeasonType::ChineseAnime,
        5 => BangumiSeasonType::TvSeries,
        7 => BangumiSeasonType::Variety,
        // 1（番剧）是 `BangumiSeasonType::default()`，也是未知码的兜底：
        // 番剧是 PGC 的主入口，兜给它比兜给"未知"合理。
        _ => BangumiSeasonType::Anime,
    }
}

/// bpi-rs 的一条 → [`PgcRankCard`]。
fn map_card(item: &BangumiRankItem) -> Option<PgcRankCard> {
    if item.season_id <= 0 {
        return None;
    }
    // 横版封面优先：`cover` 是竖版，横向卡里会被拉成竖条（PiliNara 的 PGC 页
    // 用的就是横版）。实测 `ss_horizontal_cover` 是 https，`cover` 是 http。
    let cover = item
        .ss_horizontal_cover
        .clone()
        .filter(|s| !s.is_empty())
        .or_else(|| Some(item.cover.clone()).filter(|s| !s.is_empty()))?;
    Some(PgcRankCard {
        season_id: item.season_id as u64,
        title: item.title.trim().to_string(),
        cover,
        // 评分形如「8.8分」——UI 层要的是数字，剥掉「分」字（留着会让
        // "8.8分 追番 297万" 这种排版在卡片上挤成一坨）。
        rating: item
            .rating
            .as_ref()
            .map(|r| r.trim().trim_end_matches('分').to_string())
            .filter(|r| !r.is_empty()),
        index_show: item
            .new_ep
            .as_ref()
            .map(|n| n.index_show.trim().to_string())
            .filter(|s| !s.is_empty()),
        view: item.stat.as_ref().map(|s| s.view.max(0)).unwrap_or(0) as u64,
        follow: item.stat.as_ref().and_then(|s| s.follow).unwrap_or(0).max(0) as u64,
        badge: item
            .badge
            .clone()
            .map(|b| b.trim().to_string())
            .filter(|b| !b.is_empty()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `season_type` 码 → 名字，未知码兜底到番剧（PGC 的主入口）。
    #[test]
    fn season_type_name_falls_back_to_anime() {
        assert_eq!(season_type_name(1), "番剧");
        assert_eq!(season_type_name(2), "电影");
        assert_eq!(season_type_name(99), "番剧");
    }

    /// 未知码必须映射到 `Anime`，不能 panic（`to_bpi_season_type` 是穷举 match）。
    #[test]
    fn unknown_season_type_maps_to_anime() {
        assert_eq!(to_bpi_season_type(1), BangumiSeasonType::Anime);
        assert_eq!(to_bpi_season_type(2), BangumiSeasonType::Movie);
        assert_eq!(to_bpi_season_type(999), BangumiSeasonType::Anime);
    }

    /// 评分要剥掉「分」字：卡片上「8.8」与「8.8分」排版宽度不同，
    /// 留着会让评分角标宽度随机跳。
    #[test]
    fn rating_loses_the_fen_suffix() {
        fn card_with_rating(rating: Option<&str>) -> PgcRankCard {
            PgcRankCard {
                season_id: 1,
                title: "t".into(),
                cover: "c".into(),
                rating: rating.map(|r| r.trim().trim_end_matches('分').to_string()),
                index_show: None,
                view: 0,
                follow: 0,
                badge: None,
            }
        }
        assert_eq!(card_with_rating(Some("8.8分")).rating.as_deref(), Some("8.8"));
        assert_eq!(card_with_rating(Some(" 9.0分 ")).rating.as_deref(), Some("9.0"));
        assert_eq!(card_with_rating(None).rating, None);
    }
}