//! 追番时间表（`/pgc/web/timeline`）→ PGC 页顶部那条横滚的"追番日历"。
//!
//! 与 [`super::season_rank`]（榜单）分开：榜单是"谁最火"，时间表是"今天谁更新"。
//! 前者不随日期变，后者每天变——混在一份 struct 里就会把"今天"这个词的含义
//! 搞混（榜单里没有"今天"这回事）。
//!
//! 端点与字段在 bpi-rs 的 `bangumi::timeline`，这里只做映射。

use bpi_rs::bangumi::BangumiTimelineParams;
use bpi_rs::bangumi::BangumiTimelineType;

use super::Service;
use crate::core::diag::diag;

/// 时间表里的一天（一天 = 一个更新日，跨周对齐）。
#[derive(Debug, Clone)]
pub struct TimelineDay {
    /// `MM-DD`（B站原样给的，如 `"10-07"`）。
    pub date: String,
    /// 星期几，1=周一 … 7=周日（B站约定，**不是** `weekday()` 的 0=周一）。
    pub day_of_week: i32,
    /// 是否是今天（对应 B站的 `is_today`，1/0）。
    pub is_today: bool,
    /// 当天更新的剧集。
    pub episodes: Vec<TimelineEpisode>,
}

/// 时间表里的一集。
#[derive(Debug, Clone)]
pub struct TimelineEpisode {
    pub season_id: u64,
    /// 番剧名（进详情窗口用的也是 `season_id`）。
    pub title: String,
    /// 竖版方形封面（`square_cover` 优先，退回 `cover`）。
    pub cover: String,
    /// 更新到第几话（如 `"12"`）。
    pub pub_index: String,
    /// 更新时刻（如 `"20:00"`）。
    pub pub_time: String,
}

/// 拉追番时间表。
///
/// `season_type` 用 B站 PGC 的 `season_type`，但**时间表端点不收它**——它收的是
/// `types`（1 番剧 / 3 电影 / 4 国创，另一套号，见 [`to_timeline_type`]）。两套
/// 号混用是最容易踩的坑，所以单独一个转换函数而不是就地 `as i32`。
///
/// `days` 是返回的天数（实测 13 天）。
pub fn timeline(season_type: i32, days: u32) -> Result<Vec<TimelineDay>, String> {
    let service = Service::get();
    let tt = to_timeline_type(season_type);
    let params = BangumiTimelineParams::new(tt, days as i32, 0)
        .map_err(|e| e.to_string())?;
    let out = service.block_on(async {
        service
            .client()
            .bangumi()
            .timeline(params)
            .await
    });
    match out {
        Ok(raw_days) => {
            let total = raw_days.len();
            let mapped: Vec<TimelineDay> = raw_days
                .into_iter()
                .map(|d| TimelineDay {
                    date: d.date.trim().to_string(),
                    day_of_week: d.day_of_week,
                    is_today: d.is_today == 1,
                    episodes: d.episodes.iter().filter_map(map_episode).collect(),
                })
                .filter(|d| !d.episodes.is_empty())
                .collect();
            diag(format!(
                "[timeline] season_type={season_type} 取回 {total} 天（有内容 {} 天）",
                mapped.len()
            ));
            Ok(mapped)
        }
        Err(e) => Err(super::friendly(&e, "追番时间表加载失败")),
    }
}

/// 本项目的 `season_type` → 时间表端点的 `types`。
///
/// ⚠️ **两套号**：榜单用 `season_type`（1 番剧/2 电影/3 纪录片/4 国创/5 电视剧/
/// 7 综艺），时间表用 `types`（1 番剧/3 电影/4 国创）。所以"影视"（`2`）在时间表
/// 端点上**没有对应值**——兜到番剧（`Anime`），而不是硬编一个 `2` 发过去
/// （实测 `types=2` 返回空数组）。
fn to_timeline_type(season_type: i32) -> BangumiTimelineType {
    match season_type {
        3 | 4 => BangumiTimelineType::ChineseAnimation,
        _ => BangumiTimelineType::Anime,
    }
}

/// bpi-rs 的一集 → [`TimelineEpisode`]。
///
/// `square_cover` 优先：时间表条里的卡片是正方形小图，用竖版 `cover` 会被拉成
/// 竖条（截图里那排是正方形）。
fn map_episode(ep: &bpi_rs::bangumi::BangumiTimelineEpisode) -> Option<TimelineEpisode> {
    if ep.season_id <= 0 {
        return None;
    }
    // `square_cover` 优先：时间表条里是正方形小图，用竖版 `cover` 会被拉成竖条。
    // 两处都是"可能为空串"（B站对某些集不给图），所以过滤空串。
    let cover = if !ep.square_cover.is_empty() {
        ep.square_cover.clone()
    } else if !ep.cover.is_empty() {
        ep.cover.clone()
    } else {
        return None;
    };
    Some(TimelineEpisode {
        season_id: ep.season_id as u64,
        title: ep.title.trim().to_string(),
        cover: cover.replacen("http://", "https://", 1),
        pub_index: ep.pub_index.trim().to_string(),
        pub_time: ep.pub_time.trim().to_string(),
    })
}

/// 星期几 → 中文单字（截图里时间表条上是「周四」这种）。
pub fn weekday_cn(day_of_week: i32) -> &'static str {
    match day_of_week {
        1 => "周一",
        2 => "周二",
        3 => "周三",
        4 => "周四",
        5 => "周五",
        6 => "周六",
        7 => "周日",
        // B站的 `day_of_week` 约定 1..=7；越界只可能是我们解析错了，给"周一"
        // 比给空字符串好（空字符串会让日期头变成"10-07 "这种半截）。
        _ => "周一",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 星期映射：B站是 1=周一..7=周日（**不是** Rust 的 0=周一），越界要兜住。
    #[test]
    fn weekday_cn_is_one_based() {
        assert_eq!(weekday_cn(1), "周一");
        assert_eq!(weekday_cn(7), "周日");
        assert_eq!(weekday_cn(0), "周一", "0 在 B站约定里非法，要兜住不能 panic");
        assert_eq!(weekday_cn(99), "周一");
    }

    /// `types` 与 `season_type` 是两套号：影视(2) 在时间表端点没有对应值，
    /// 必须兜番剧（硬编 2 会拿到空数组）。
    #[test]
    fn timeline_type_is_a_separate_number_space() {
        assert_eq!(to_timeline_type(1), BangumiTimelineType::Anime);
        assert_eq!(to_timeline_type(2), BangumiTimelineType::Anime, "影视无对应 → 兜番剧");
        assert_eq!(to_timeline_type(4), BangumiTimelineType::ChineseAnimation);
        assert_eq!(to_timeline_type(3), BangumiTimelineType::ChineseAnimation);
    }
}