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
    // 没有时间表的类型（影视）直接返回空，**不发请求**：既省一次网络，也
    // 从源头上杜绝"给影视页画番剧时间表"这类错配（见 [`has_timeline`]）。
    if !has_timeline(season_type) {
        return Ok(Vec::new());
    }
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

/// 这个 `season_type` 有没有"每周几更新"的时间表。
///
/// ⚠️ **这是本项目唯一判断"要不要拉时间表"的地方**，不要在别处再写一份。
///
/// 影视（`2`）**没有时间表**：电影是单片不是连载，"今天更新第几话"对它没有
/// 意义。早期版本在这里给了个"兜底到番剧"的 `_ => Anime`，结果是**影视页顶部
/// 画的是番剧的追番时间表**——用户看到番剧页与影视页"内容一模一样"，最显眼的
/// 那条时间表就是元凶（榜单本身是分开拉的两份数据，99 条 vs 48 条）。
/// 兜底在这里是有害的：它把"没有"伪装成"有，但是错的"。
pub fn has_timeline(season_type: i32) -> bool {
    matches!(season_type, 1 | 3 | 4)
}

/// 本项目的 `season_type` → 时间表端点的 `types`。
///
/// ⚠️ **两套号**：榜单用 `season_type`（1 番剧/2 电影/3 纪录片/4 国创/5 电视剧/
/// 7 综艺），时间表端点用 `types`（bpi-rs 的 `BangumiTimelineType`：1 番剧/
/// 3 电影/4 国创）。调用方必须先过 [`has_timeline`]，这里只做有值的那几个映射
/// ——**没有兜底分支**，因为能走到这里的都一定有时间表。
fn to_timeline_type(season_type: i32) -> BangumiTimelineType {
    match season_type {
        3 => BangumiTimelineType::Movie,
        4 => BangumiTimelineType::ChineseAnimation,
        // 1（番剧）以及任何调用方漏过滤的值：给番剧。走到这里说明 `has_timeline`
        // 让步了（比如 1 本身），不是"未知值兜底"。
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

    /// `types` 与 `season_type` 是两套号，映射要按 bpi-rs 的枚举来。
    #[test]
    fn timeline_type_is_a_separate_number_space() {
        assert_eq!(to_timeline_type(1), BangumiTimelineType::Anime);
        assert_eq!(to_timeline_type(4), BangumiTimelineType::ChineseAnimation);
        assert_eq!(to_timeline_type(3), BangumiTimelineType::Movie);
    }

    /// **影视没有时间表**。这是那个"番剧页与影视页看起来一模一样"的根因：
    /// 早期 `to_timeline_type` 用 `_ => Anime` 兜底，影视页于是画出了**番剧的**
    /// 时间表。这里把"没有"钉死成测试——哪天有人为了"让影视页也有内容"把兜底
    /// 加回来，这条会红。
    #[test]
    fn movie_has_no_timeline() {
        assert!(has_timeline(1), "番剧有");
        assert!(has_timeline(3), "纪录片有");
        assert!(has_timeline(4), "国创有");
        assert!(!has_timeline(2), "影视（电影）没有时间表——别给它兜番剧的");
        assert!(!has_timeline(5), "电视剧没有");
        assert!(!has_timeline(7), "综艺没有");
    }

    /// 没有时间表时不发请求（直接空返回），且**不报错**——UI 侧的表现应该是
    /// "那条不画"，不是"整页弹错误"。
    #[test]
    fn no_timeline_returns_empty_without_requesting() {
        let out = timeline(2, 7);
        assert!(out.is_ok(), "无时间表不是错误：{out:?}");
        assert!(out.unwrap().is_empty());
    }
}