//! PGC（番剧 / 影视）详情：bpi-rs `/pgc/view/web/season` → UI 模型。
//!
//! 上游对照：PiliPlus 的 PGC 详情页在视频页的 intro tab
//! （`lib/pages/video/introduction/pgc/view.dart` + `widgets/pgc_panel.dart`），
//! 数据来自 `PgcInfoModel`（同一个 season 接口）。本仓库里它做成**独立窗口**
//! ——搜索页点一条番剧/影视结果，直接进详情（剧集表 / 评分 / 简介 / 追番），
//! 不必先有播放器：这正是"搜到了却点不开"的那个坑。
//!
//! 两件事在这里发生：
//! 1. 网络：`pgc_detail`（详情）/ `set_pgc_follow`（追番 / 取消追番）；
//! 2. 映射：bpi-rs 的 `BangumiDetailResult` → [`PgcDetailModel`]（纯函数，
//!    见 [`map_detail`]，单测直接喂 JSON 反序列化出来的结构体）。
//!
//! ⚠️ 调用纪律：`Service::block_on` / `Service::guarded_block_on` 都是同步阻塞，
//! 调用点必须在后台线程（窗口组件里走 `cx.spawn_background`）。

use bpi_rs::bangumi::BangumiFollowParams;
use bpi_rs::bangumi::info::{BangumiDetailResult, BangumiEpisode, BangumiSectionEpisode};
use bpi_rs::ids::SeasonId;

use super::Service;
use crate::model::{PgcDetailModel, PgcEpisodeModel, PgcSeasonBrief, PgcSectionModel};
use crate::core::diag::diag;
use std::collections::HashSet;

/// 拉取番剧 / 影视详情（`/pgc/view/web/season?season_id=`）。
///
/// 接口匿名可用：游客就能拿到完整剧集表 + 评分 + 简介 + 播放/弹幕/追番数；
/// 登录后接口额外返回 `user_status.follow`（是否已追番）。
/// 失败返回可直接展示的中文原因。
pub fn pgc_detail(season_id: u64) -> Result<PgcDetailModel, String> {
    if season_id == 0 {
        return Err("番剧详情：season_id 无效（0）".to_string());
    }
    let service = Service::get();
    diag(format!(
        "[pgc] 拉取详情 season_id={season_id}（/pgc/view/web/season）"
    ));
    // 包 `guarded`：与主链共用同一套风控恢复（剧集表 + 评分 + 简介一次拉全）。
    let out = service.guarded_block_on("番剧详情加载失败", || async {
        let season = SeasonId::new(season_id)?;
        let data = service
            .client()
            .bangumi()
            .detail_by_season_id(season)
            .await?;
        Ok(map_detail(&data))
    });
    match &out {
        Ok(m) => diag(format!(
            "[pgc] 详情完成 season_id={} title=\"{}\" 正片={}话 分组={}组 总话数={} 评分={} 评分人数={} 追番={} 播放={} 弹幕={} 简介={}字",
            m.season_id,
            m.title,
            m.episodes.len(),
            m.sections.len(),
            m.total_episodes(),
            m.score.map(|s| format!("{s:.1}")).unwrap_or_else(|| "无".to_string()),
            m.score_count,
            m.follow_count,
            m.views,
            m.danmakus,
            m.evaluate.chars().count(),
        )),
        Err(e) => diag(format!("[pgc] 详情失败 season_id={season_id}: {e}")),
    }
    out
}

/// 追番 / 取消追番（`/pgc/web/follow/add|del`）。返回接口确认后的状态。
///
/// 未登录时 bpi-rs 取不到 csrf，会给出可读错误——不要在这里"假装成功"。
pub fn set_pgc_follow(season_id: u64, follow: bool) -> Result<bool, String> {
    let service = Service::get();
    diag(format!(
        "[pgc] {} season_id={season_id}",
        if follow { "追番" } else { "取消追番" }
    ));
    // 包 `guarded`：追番/取消追番是**幂等**的设置语义（同一个 season 重复 follow
    // 仍是"已追"），重放安全——对照 `comment::add` 那类不幂等的写接口为什么必须裸调。
    let out = service.guarded_block_on(
        if follow { "追番失败" } else { "取消追番失败" },
        || async {
            let season = SeasonId::new(season_id)?;
            let params = BangumiFollowParams::new(season);
            let client = service.client().bangumi();
            let result = if follow {
                client.follow(params).await
            } else {
                client.unfollow(params).await
            }?;
            Ok(result.relation)
        },
    );
    match &out {
        Ok(rel) => diag(format!(
            "[pgc] 追番请求完成 season_id={season_id} relation={rel}"
        )),
        Err(e) => diag(format!("[pgc] 追番请求失败 season_id={season_id}: {e}")),
    }
    out
}

/// bpi-rs 详情 → UI 模型（纯函数，无网络/无锁：单测直接构造输入）。
pub fn map_detail(d: &BangumiDetailResult) -> PgcDetailModel {
    // 标题：主 `title` 为空时退到 `season_title`（接口偶发只给后者）
    let title = if d.title.trim().is_empty() {
        d.season_title.trim().to_string()
    } else {
        d.title.trim().to_string()
    };
    let episodes = d.episodes.iter().map(map_episode).collect::<Vec<_>>();
    let sections = d
        .section
        .as_ref()
        .map(|list| {
            list.iter()
                .filter(|s| !s.episodes.is_empty())
                .map(|s| PgcSectionModel {
                    title: if s.title.trim().is_empty() {
                        "花絮".to_string()
                    } else {
                        s.title.trim().to_string()
                    },
                    episodes: s.episodes.iter().map(map_section_episode).collect(),
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    // 关联季：跳掉自己（点自己等于原地不动），并按 season_id 去重（同一季接口里
    // 可能既出现在 seasons 又在 series 里重复给）
    let mut seen = HashSet::new();
    let seasons = d
        .seasons
        .iter()
        .filter(|s| s.season_id != d.season_id && s.season_id > 0)
        .filter(|s| seen.insert(s.season_id))
        .map(|s| PgcSeasonBrief {
            season_id: s.season_id,
            title: s.season_title.trim().to_string(),
            cover: s.cover.clone(),
            badge: s.badge.clone(),
            season_type: s.season_type,
        })
        .collect::<Vec<_>>();

    PgcDetailModel {
        season_id: d.season_id,
        media_id: d.media_id,
        title,
        cover: d.cover.clone(),
        // bkg_cover 空 → 回落竖版封面（窗口头图不空一块）
        bkg_cover: if d.bkg_cover.trim().is_empty() {
            d.cover.clone()
        } else {
            d.bkg_cover.clone()
        },
        score: d.rating.as_ref().map(|r| r.score).filter(|s| *s > 0.0),
        score_count: d.rating.as_ref().map(|r| r.count).unwrap_or(0),
        evaluate: d.evaluate.trim().to_string(),
        styles: d
            .styles
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        areas: d
            .areas
            .iter()
            .map(|a| a.name.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        pub_time_show: d.publish.pub_time_show.trim().to_string(),
        is_finish: d.publish.is_finish == 1,
        new_ep_desc: d.new_ep.desc.trim().to_string(),
        views: d.stat.views,
        danmakus: d.stat.danmakus,
        // 追番人数：`stat.favorites` 是本季追番数（`favorite` 是"收藏"位）
        follow_count: d.stat.favorites,
        actors: d.actors.trim().to_string(),
        staff: d.staff.trim().to_string(),
        episodes,
        sections,
        seasons,
        // 未登录时接口给 login=0 / follow=0：**不猜**成"未追番"，一律 None
        followed: d.user_status.as_ref().map(|u| u.follow == 1),
        season_type: if d.show_season_type > 0 {
            d.show_season_type
        } else {
            d.r#type
        },
    }
}

/// 正片一话 → UI 模型
fn map_episode(e: &BangumiEpisode) -> PgcEpisodeModel {
    PgcEpisodeModel {
        ep_id: e.ep_id,
        bvid: e.bvid.clone(),
        cid: e.cid,
        title: e.title.trim().to_string(),
        long_title: e.long_title.trim().to_string(),
        duration_secs: e.duration,
        badge: e.badge.trim().to_string(),
        cover: e.cover.clone(),
        pub_time: e.pub_time,
    }
}

/// 分组（花絮 / PV / OVA）一话 → UI 模型
fn map_section_episode(e: &BangumiSectionEpisode) -> PgcEpisodeModel {
    PgcEpisodeModel {
        ep_id: e.ep_id,
        bvid: e.bvid.clone(),
        cid: e.cid,
        title: e.title.trim().to_string(),
        long_title: e.long_title.trim().to_string(),
        duration_secs: e.duration,
        badge: e.badge.trim().to_string(),
        cover: e.cover.clone(),
        pub_time: e.pub_time,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::episode_labels;

    /// 一份 season 接口响应 fixture（形状 = `/pgc/view/web/season?season_id=1172`
    /// 的实测返回，数值取自轻音少女第一季）。
    ///
    /// **必须写全所有非 `Option` 字段**：bpi-rs 的 `BangumiDetailResult` 没有
    /// `#[serde(default)]`，漏一个字段反序列化就整个失败——这正是本测试要守的
    /// 契约（我们的映射建立在"接口真的会给这些字段"之上）。
    const SEASON_JSON: &str = r#"{
      "season_id": 1172,
      "media_id": 28220978,
      "title": "轻音少女 第一季",
      "season_title": "轻音少女 第一季",
      "alias": "K-ON!",
      "jp_title": "けいおん！",
      "cover": "http://i0.hdslb.com/bfs/bangumi/a.jpg",
      "bkg_cover": "",
      "square_cover": "",
      "evaluate": "春天，在樱花盛开的季节…",
      "styles": ["音乐", "漫画改", "日常", "校园"],
      "areas": [{"id": 2, "name": "日本"}],
      "actors": "平泽唯：丰崎爱生",
      "staff": "原作：kakifly",
      "total": 14,
      "show_season_type": 1,
      "type": 1,
      "mode": 0,
      "status": 13,
      "delivery_fragment_video": false,
      "enable_vt": false,
      "hide_ep_vv_vt_dm": 0,
      "link": "https://www.bilibili.com/bangumi/play/ss1172",
      "record": "",
      "share_copy": "",
      "share_sub_title": "",
      "share_url": "",
      "subtitle": "",
      "rating": {"score": 9.9, "count": 98736},
      "stat": {"views": 107358853, "danmakus": 2245781, "favorites": 3986001, "coins": 0, "favorite": 0, "follow_text": "398.6万追番", "likes": 0, "reply": 0, "share": 0, "vt": 0, "hot": null},
      "publish": {"is_finish": 1, "is_started": 1, "pub_time": "2009-04-03 00:00:00", "pub_time_show": "2009年4月2日", "unknow_pub_date": 0, "weekday": 0},
      "new_ep": {"id": 21278, "desc": "全14话", "is_new": 0, "title": "14"},
      "rights": {"allow_bp": 1, "allow_bp_rank": 1, "allow_download": 1, "allow_review": 1, "area_limit": 0, "ban_area_show": 1, "can_watch": 1, "copyright": "bilibili", "forbid_pre": 1, "freya_white": 0, "is_cover_show": 1, "is_preview": 0, "only_vip_download": 0, "resource": "", "watch_platform": 0},
      "seasons": [
        {"season_id": 1172, "media_id": 28220978, "season_title": "轻音少女 第一季", "cover": "", "badge": "", "season_type": 1, "enable_vt": false, "badge_type": 0, "horizontal_cover_1610": "", "horizontal_cover_169": ""},
        {"season_id": 1173, "media_id": 28220978, "season_title": "轻音少女 第二季", "cover": "http://i0.hdslb.com/bfs/bangumi/b.jpg", "badge": "完结", "season_type": 1, "enable_vt": false, "badge_type": 0, "horizontal_cover_1610": "", "horizontal_cover_169": ""}
      ],
      "episodes": [
        {"ep_id": 21265, "aid": 1, "bvid": "BV1b4411a75j", "cid": 91549662, "title": "1", "long_title": "废部！", "duration": 1452, "badge": "", "badge_type": 0, "cover": "http://i0.hdslb.com/bfs/bangumi/c.jpg", "pub_time": 1238601600, "pv": 0, "release_date": "2009-04-03", "from": "bangumi", "id": 21265, "link": "", "is_view_hide": false, "status": 13, "section_type": 0, "show_title": "", "showDrmLoginDialog": false, "share_copy": "", "share_url": "", "short_link": "", "subtitle": "", "vid": "", "enable_vt": false},
        {"ep_id": 21266, "aid": 2, "bvid": "BV1b4411a75k", "cid": 91549663, "title": "2", "long_title": "乐器！", "duration": 1452, "badge": "会员", "badge_type": 1, "cover": "", "pub_time": 1238601601, "pv": 0, "release_date": "2009-04-10", "from": "bangumi", "id": 21266, "link": "", "is_view_hide": false, "status": 13, "section_type": 0, "show_title": "", "showDrmLoginDialog": false, "share_copy": "", "share_url": "", "short_link": "", "subtitle": "", "vid": "", "enable_vt": false}
      ],
      "section": [
        {"id": 100, "title": "花絮", "type": 1, "type2": 0, "attr": 0, "episode_id": 0, "episode_ids": [], "episodes": [
          {"ep_id": 30001, "aid": 3, "bvid": "BV1b4411a75z", "cid": 91549699, "title": "花絮1", "long_title": "", "duration": 300, "badge": "", "badge_type": 0, "cover": "", "pub_time": 1238601602, "pv": 0, "release_date": "2009-04-20", "from": "bangumi", "id": 30001, "link": "", "link_type": "", "is_view_hide": false, "status": 13, "section_type": 1, "show_title": "", "showDrmLoginDialog": false, "share_copy": "", "share_url": "", "short_link": "", "subtitle": "", "toast_title": "", "vid": "", "enable_vt": false}
        ]}
      ],
      "user_status": null
    }"#;

    fn sample() -> BangumiDetailResult {
        serde_json::from_str(SEASON_JSON).expect("fixture 必须能被 bpi-rs 的模型反序列化")
    }

    #[test]
    fn map_detail_maps_core_fields() {
        let m = map_detail(&sample());

        assert_eq!(m.season_id, 1172);
        assert_eq!(m.media_id, 28220978);
        assert_eq!(m.title, "轻音少女 第一季");
        assert_eq!(m.score, Some(9.9));
        assert_eq!(m.score_count, 98736);
        assert_eq!(m.views, 107358853);
        assert_eq!(m.danmakus, 2245781);
        assert_eq!(m.follow_count, 3986001);
        assert_eq!(m.pub_time_show, "2009年4月2日");
        assert!(m.is_finish);
        assert_eq!(m.new_ep_desc, "全14话");
        assert_eq!(m.areas, vec!["日本".to_string()]);
        assert_eq!(m.styles.len(), 4);
        assert_eq!(m.follow_label(), "追番");
        assert!(m.followed.is_none(), "未登录不得猜成已追番/未追番");
    }

    #[test]
    fn map_detail_total_episodes_counts_main_and_sections() {
        let m = map_detail(&sample());

        assert_eq!(m.episodes.len(), 2);
        assert_eq!(m.sections.len(), 1);
        assert_eq!(m.total_episodes(), 3);
        assert_eq!(m.first_playable().map(|e| e.ep_id), Some(21265));
    }

    #[test]
    fn map_detail_drops_self_reference_season() {
        let m = map_detail(&sample());

        assert_eq!(m.seasons.len(), 1, "关联季必须剔除自己、按 season_id 去重");
        assert_eq!(m.seasons[0].season_id, 1173);
    }

    #[test]
    fn map_detail_falls_back_to_cover_when_bkg_cover_missing() {
        let m = map_detail(&sample());

        assert_eq!(m.bkg_cover, m.cover);
    }

    #[test]
    fn first_playable_skips_episodes_without_bvid() {
        let mut d = sample();
        d.episodes[0].bvid = String::new();
        let m = map_detail(&d);

        assert_eq!(
            m.first_playable().map(|e| e.ep_id),
            Some(21266),
            "没有 bvid 的话开不了播放窗口，必须跳到下一话"
        );
    }

    #[test]
    fn first_playable_falls_back_to_section_when_main_is_unplayable() {
        let mut d = sample();
        for ep in d.episodes.iter_mut() {
            ep.bvid = String::new();
        }
        let m = map_detail(&d);

        assert_eq!(m.first_playable().map(|e| e.ep_id), Some(30001));
    }

    #[test]
    fn map_detail_without_rating_keeps_score_none() {
        let mut d = sample();
        d.rating = None;
        let m = map_detail(&d);

        assert!(m.score.is_none(), "没有评分就不能显示 0.0 分");
        assert_eq!(m.score_count, 0);
    }

    #[test]
    fn movie_season_type_labels_as_chase_drama() {
        let mut d = sample();
        d.show_season_type = 2;
        let m = map_detail(&d);

        assert_eq!(m.follow_label(), "追剧");
    }

    #[test]
    fn episode_labels_prefers_readable_chase_number() {
        assert_eq!(
            episode_labels(0, "1", "废部！"),
            ("第1话".to_string(), "废部！".to_string())
        );
        // 非数字话号原样保留（OVA / PV / 特别篇）
        assert_eq!(
            episode_labels(3, "OVA1", ""),
            ("OVA1".to_string(), String::new())
        );
        // 话号缺失 → 用序号兜底
        assert_eq!(
            episode_labels(4, "  ", "  "),
            ("第5话".to_string(), String::new())
        );
    }
}
