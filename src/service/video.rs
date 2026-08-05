//! 视频服务：首页推荐流分页 + 视频详情

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use bpi_rs::danmaku::danmaku_xml::DanmakuXmlListParams;
use bpi_rs::danmaku::DanmakuViewParams;
use bpi_rs::err::error::ErrorCategory;
use bpi_rs::search::{
    SearchArticleParams, SearchBangumiParams, SearchBiliUserParams, SearchLiveRoomParams,
    SearchMovieParams, SearchVideoParams,
};
use bpi_rs::search::suggest::SearchSuggestParams;
use bpi_rs::video::params::{
    VideoDescParams, VideoHomepageRecommendationsParams, VideoOnlineTotalParams,
    VideoPlayerInfoParams, VideoPlayUrlParams, VideoRelatedParams, VideoViewParams, VideoId,
};
use bpi_rs::video::{SubtitleParams, VideoCoinParams, VideoFavoriteParams, VideoLikeParams, VideoRelationParams};
use bpi_rs::ids::{Bvid, Cid, Mid};
use erika::danmaku::{DanmakuColor, DanmakuItem, DanmakuMode, DanmakuTimeline};

use crate::cdn::{self, Cdn};
use crate::model::{
    CategorySearchItem, FeedItem, PageModel, PlayStream, RelatedItem, SearchKind,
    SearchResultItem, SubtitleTrackModel, VideoDetailModel,
};
use super::Service;

/// 测速样本视频（固定 BVID/cid，参考 PiliPlus）
const SPEED_TEST_BVID: &str = "BV1fK4y1t7hj";
const SPEED_TEST_CID: u64 = 196_018_899;

/// 拉取首页推荐流一页。
///
/// 分页约定（bpi-rs）：`fresh_idx` 每次 +12（与 page_size 相同），
/// `fetch_row` 每次 +1。首页 fresh_idx=1, fetch_row=1。
pub fn feed_page(fresh_idx: u32, fetch_row: u32) -> Result<Vec<FeedItem>, String> {
    let service = Service::get();
    service.block_on(async {
        let params = VideoHomepageRecommendationsParams::new()
            .page_size(12)
            .and_then(|p| p.fresh_idx(fresh_idx))
            .and_then(|p| p.fetch_row(fetch_row))
            .map_err(|e| e.to_string())?;

        let data = service
            .client()
            .video()
            .homepage_recommendations(params)
            .await
            .map_err(|e| e.to_string())?;

        // 只保留视频卡片（过滤直播/ogv 边栏）
        Ok(data
            .item
            .into_iter()
            .filter(|i| i.goto == "av")
            .map(FeedItem::from)
            .collect())
    })
}

/// 搜索视频（按关键字分页）。
///
/// 返回 (结果列表, 总结果数)。`page` 从 1 起；分页结果直接追加，
/// 由调用方决定是清空还是续传（页 1 时通常是新搜索）。
pub fn search_videos(keyword: &str, page: u32) -> Result<(Vec<SearchResultItem>, u64), String> {
    let service = Service::get();
    service.block_on(async {
        let params = SearchVideoParams::new(keyword)
            .map_err(|e| e.to_string())?
            .with_page(page)
            .map_err(|e| e.to_string())?;
        let data = service
            .client()
            .search()
            .video(params)
            .await
            .map_err(|e| e.to_string())?;
        let total = data.num_results.max(0) as u64;
        let items = data.result.unwrap_or_default();
        Ok((items.into_iter().map(SearchResultItem::from).collect(), total))
    })
}

/// 分类搜索：按 `kind` 路由到对应 bpi-rs 分类接口，统一映射为 `CategorySearchItem`
/// （分类 tab 切换时结果区一致渲染）。返回 (结果列表, 总结果数)，`page` 从 1 起。
pub fn search_by_kind(
    kind: SearchKind,
    keyword: &str,
    page: u32,
) -> Result<(Vec<CategorySearchItem>, u64), String> {
    let service = Service::get();
    service.block_on(async {
        match kind {
            SearchKind::Video => {
                let params = SearchVideoParams::new(keyword)
                    .map_err(|e| e.to_string())?
                    .with_page(page)
                    .map_err(|e| e.to_string())?;
                let data = service
                    .client()
                    .search()
                    .video(params)
                    .await
                    .map_err(|e| e.to_string())?;
                let total = data.num_results.max(0) as u64;
                let items = data
                    .result
                    .unwrap_or_default()
                    .into_iter()
                    .map(|v| CategorySearchItem {
                        kind: SearchKind::Video,
                        title: crate::model::strip_html(&v.title),
                        cover: v.pic,
                        desc: String::new(),
                        bvid: Some(v.bvid),
                        mid: Some(v.mid as i64),
                        room_id: None,
                        up_name: v.author,
                        duration_secs: crate::model::parse_duration_clock(&v.duration),
                        view: v.play,
                        danmaku: v.danmaku,
                        pubdate_secs: v.pubdate,
                        score: None,
                        areas: String::new(),
                        styles: String::new(),
                        badge: String::new(),
                        online: 0,
                        fans: 0,
                        videos_count: 0,
                        live_status: 0,
                        like: 0,
                        reply: 0,
                    })
                    .collect();
                Ok((items, total))
            }
            SearchKind::Bangumi => {
                let params = SearchBangumiParams::new(keyword)
                    .map_err(|e| e.to_string())?
                    .with_page(page)
                    .map_err(|e| e.to_string())?;
                let data = service
                    .client()
                    .search()
                    .bangumi(params)
                    .await
                    .map_err(|e| e.to_string())?;
                let total = data.num_results.max(0) as u64;
                let items = data
                    .result
                    .unwrap_or_default()
                    .into_iter()
                    .map(|b| CategorySearchItem {
                        kind: SearchKind::Bangumi,
                        title: crate::model::strip_html(&b.title),
                        cover: b.cover,
                        desc: b.desc,
                        bvid: None,
                        mid: None,
                        room_id: None,
                        up_name: b.staff,
                        duration_secs: 0,
                        view: 0,
                        danmaku: 0,
                        pubdate_secs: b.pubtime.max(0) as u64,
                        score: Some(b.media_score.score),
                        areas: b.areas,
                        styles: b.styles,
                        badge: b.index_show,
                        online: 0,
                        fans: 0,
                        videos_count: 0,
                        live_status: 0,
                        like: 0,
                        reply: 0,
                    })
                    .collect();
                Ok((items, total))
            }
            SearchKind::Movie => {
                let params = SearchMovieParams::new(keyword)
                    .map_err(|e| e.to_string())?
                    .with_page(page)
                    .map_err(|e| e.to_string())?;
                let data = service
                    .client()
                    .search()
                    .movie(params)
                    .await
                    .map_err(|e| e.to_string())?;
                let total = data.num_results.max(0) as u64;
                let items = data
                    .result
                    .unwrap_or_default()
                    .into_iter()
                    .map(|m| CategorySearchItem {
                        kind: SearchKind::Movie,
                        title: crate::model::strip_html(&m.title),
                        cover: m.cover,
                        desc: m.desc,
                        bvid: None,
                        mid: None,
                        room_id: None,
                        up_name: m.staff,
                        duration_secs: 0,
                        view: 0,
                        danmaku: 0,
                        pubdate_secs: m.pubtime.max(0) as u64,
                        score: Some(m.media_score.score),
                        areas: m.areas,
                        styles: m.styles,
                        badge: m.index_show,
                        online: 0,
                        fans: 0,
                        videos_count: 0,
                        live_status: 0,
                        like: 0,
                        reply: 0,
                    })
                    .collect();
                Ok((items, total))
            }
            SearchKind::Live => {
                let params = SearchLiveRoomParams::new(keyword)
                    .map_err(|e| e.to_string())?
                    .with_page(page)
                    .map_err(|e| e.to_string())?;
                let data = service
                    .client()
                    .search()
                    .live_room(params)
                    .await
                    .map_err(|e| e.to_string())?;
                let total = data.num_results.max(0) as u64;
                let items = data
                    .result
                    .unwrap_or_default()
                    .into_iter()
                    .map(|r| CategorySearchItem {
                        kind: SearchKind::Live,
                        title: crate::model::strip_html(&r.title),
                        cover: r.cover,
                        desc: r.cate_name.clone(),
                        bvid: None,
                        mid: Some(r.uid),
                        room_id: Some(r.roomid.max(0) as u64),
                        up_name: r.uname,
                        duration_secs: 0,
                        view: 0,
                        danmaku: 0,
                        pubdate_secs: 0,
                        score: None,
                        areas: r.cate_name,
                        styles: String::new(),
                        badge: String::new(),
                        online: r.online,
                        fans: r.attentions,
                        videos_count: 0,
                        live_status: r.live_status,
                        like: 0,
                        reply: 0,
                    })
                    .collect();
                Ok((items, total))
            }
            SearchKind::User => {
                let params = SearchBiliUserParams::new(keyword)
                    .map_err(|e| e.to_string())?
                    .with_page(page)
                    .map_err(|e| e.to_string())?;
                let data = service
                    .client()
                    .search()
                    .bili_user(params)
                    .await
                    .map_err(|e| e.to_string())?;
                let total = data.num_results.max(0) as u64;
                let items = data
                    .result
                    .unwrap_or_default()
                    .into_iter()
                    .map(|u| CategorySearchItem {
                        kind: SearchKind::User,
                        title: crate::model::strip_html(&u.uname),
                        cover: u.upic,
                        desc: u.usign,
                        bvid: None,
                        mid: Some(u.mid),
                        room_id: Some(u.room_id.max(0) as u64),
                        up_name: String::new(),
                        duration_secs: 0,
                        view: 0,
                        danmaku: 0,
                        pubdate_secs: 0,
                        score: None,
                        areas: String::new(),
                        styles: String::new(),
                        badge: String::new(),
                        online: 0,
                        fans: u.fans,
                        videos_count: u.videos,
                        live_status: u.is_live,
                        like: 0,
                        reply: 0,
                    })
                    .collect();
                Ok((items, total))
            }
            SearchKind::Article => {
                let params = SearchArticleParams::new(keyword)
                    .map_err(|e| e.to_string())?
                    .with_page(page)
                    .map_err(|e| e.to_string())?;
                let data = service
                    .client()
                    .search()
                    .article(params)
                    .await
                    .map_err(|e| e.to_string())?;
                let total = data.num_results.max(0) as u64;
                let items = data
                    .result
                    .unwrap_or_default()
                    .into_iter()
                    .map(|a| CategorySearchItem {
                        kind: SearchKind::Article,
                        title: crate::model::strip_html(&a.title),
                        cover: a.image_urls.into_iter().next().unwrap_or_default(),
                        desc: a.desc,
                        bvid: None,
                        mid: Some(a.mid),
                        room_id: None,
                        up_name: String::new(),
                        duration_secs: 0,
                        view: 0,
                        danmaku: 0,
                        pubdate_secs: a.pub_time.max(0) as u64,
                        score: None,
                        areas: String::new(),
                        styles: String::new(),
                        badge: a.category_name,
                        online: 0,
                        fans: 0,
                        videos_count: 0,
                        live_status: 0,
                        like: a.like,
                        reply: a.reply,
                    })
                    .collect();
                Ok((items, total))
            }
        }
    })
}

/// 搜索建议（输入时联想）：返回建议词列表。
pub fn search_suggest(term: &str) -> Result<Vec<String>, String> {
    let service = Service::get();
    service.block_on(async {
        let params = SearchSuggestParams::new(term).map_err(|e| e.to_string())?;
        let data = service
            .client()
            .search()
            .suggest(params)
            .await
            .map_err(|e| e.to_string())?;
        Ok(data
            .tag
            .unwrap_or_default()
            .into_iter()
            .filter_map(|s| s.value.or(s.name))
            .collect())
    })
}

/// 热搜词榜：返回 (热搜词, 热度) 列表。
pub fn search_hotwords() -> Result<Vec<(String, u64)>, String> {
    let service = Service::get();
    service.block_on(async {
        let data = service
            .client()
            .search()
            .hotwords()
            .await
            .map_err(|e| e.to_string())?;
        Ok(data
            .list
            .into_iter()
            .map(|h| (h.show_name, h.heat_score))
            .collect())
    })
}

/// 拉取视频详情（标题/UP主/统计/分P/简介/相关视频/播放地址）
pub fn video_detail(bvid: &str) -> Result<VideoDetailModel, String> {
    let service = Service::get();
    service.block_on(async {
        let bvid: Bvid = bvid.parse().map_err(|e: bpi_rs::BpiError| e.to_string())?;
        let view = service
            .client()
            .video()
            .view(VideoViewParams::from_bvid(bvid.clone()))
            .await
            .map_err(|e| e.to_string())?;

        let aid = view.aid;
        let cid = view.cid;
        let desc = service
            .client()
            .video()
            .desc(VideoDescParams::from_aid(aid))
            .await
            .unwrap_or_default();

        let related = service
            .client()
            .video()
            .related_videos(VideoRelatedParams::from_aid(aid))
            .await
            .map(|list| {
                list.into_iter()
                    .map(|r| RelatedItem {
                        aid: r.aid,
                        bvid: r.bvid,
                        title: r.title,
                        cover: r.pic,
                        duration_secs: r.duration,
                        up_name: r.owner.name,
                        view: r.stat.view,
                        danmaku: r.stat.danmaku,
                    })
                    .collect()
            })
            .unwrap_or_default();

        let pages = view
            .pages
            .iter()
            .map(|p| PageModel {
                cid: p.cid.get(),
                index: p.page,
                title: p.part.clone(),
                duration_secs: p.duration,
            })
            .collect::<Vec<_>>();

        // 播放地址（第一 P，DASH 双流优先 + MP4 兜底）。
        // 请求 4K 档（qn=120 + fourk）：服务端按视频源与账号权限自动降级，
        // actual_qn 即该视频实际最高可用画质（4K→120、1080P→80、720P→64），
        // qualities 列表完整返回，画质选择器默认选中最高档而非固定 1080P。
        let (play_stream, qualities) = if let Some(first) = pages.first() {
            fetch_play_stream(service, &bvid, first.cid, 120).await
        } else {
            Default::default()
        };

        // 实时在线观看人数（x/player/online/total，匿名接口）。在线人数是
        // 展示锦上添花，接口失败静默降级为 0，不阻塞视频详情。
        let online = service
            .client()
            .video()
            .online_total(VideoOnlineTotalParams::from_bvid(bvid.clone(), cid.clone()))
            .await
            .map(|d| d.total.parse::<u64>().unwrap_or(0))
            .unwrap_or(0);

        Ok(VideoDetailModel {
            bvid: view.bvid.as_str().to_string(),
            aid: aid.get(),
            cid: cid.get(),
            current_cid: cid.get(),
            title: view.title,
            cover: view.pic,
            desc,
            up_name: view.owner.name,
            up_mid: view.owner.mid.get(),
            up_face: view.owner.face,
            view: view.stat.view,
            danmaku: view.stat.danmaku,
            like: view.stat.like,
            coin: view.stat.coin,
            favorite: view.stat.favorite.unwrap_or(0),
            share: view.stat.share,
            pubdate: view.pubdate,
            online,
            pages,
            related,
            dash_video_url: play_stream.dash_video,
            dash_audio_url: play_stream.dash_audio,
            play_url: play_stream.mp4,
            raw_play_url: play_stream.raw_mp4,
            qualities,
            current_qn: play_stream.actual_qn,
            play_error: play_stream.error,
        })
    })
}

/// 字幕轨道项统一抽象（player_info_v2 与 dm_view 两个来源结构一致）
trait SubtitleTrackLike {
    fn id(&self) -> u64;
    fn lan(&self) -> &str;
    fn lan_doc(&self) -> &str;
    fn url(&self) -> &str;
    /// type==1 即 AI 字幕（lan 形如 ai-zh/ai-en）
    fn is_ai(&self) -> bool;
}

impl SubtitleTrackLike for bpi_rs::video::player::SubtitleItem {
    fn id(&self) -> u64 {
        self.id
    }
    fn lan(&self) -> &str {
        &self.lan
    }
    fn lan_doc(&self) -> &str {
        &self.lan_doc
    }
    fn url(&self) -> &str {
        &self.subtitle_url
    }
    fn is_ai(&self) -> bool {
        self.subtitle_type == 1
    }
}

impl SubtitleTrackLike for bpi_rs::danmaku::DanmakuViewSubtitleItem {
    fn id(&self) -> u64 {
        self.id
    }
    fn lan(&self) -> &str {
        &self.lan
    }
    fn lan_doc(&self) -> &str {
        &self.lan_doc
    }
    fn url(&self) -> &str {
        &self.subtitle_url
    }
    fn is_ai(&self) -> bool {
        self.subtitle_type == 1
    }
}

/// 拉取字幕轨道列表（PiliPlus 式：登录走播放信息接口，未登录回退弹幕 dmView）。
///
/// AI 字幕没有独立接口——它就是字幕列表里 `type==1` 的普通条目（与 CC/普通
/// 字幕同列表返回），`lan_doc` 追加"（AI）"标记区分。
pub fn subtitle_tracks(bvid: &str, cid: u64) -> Result<Vec<SubtitleTrackModel>, String> {
    let service = Service::get();
    service.block_on(async {
        let bvid: Bvid = bvid.parse().map_err(|e: bpi_rs::BpiError| e.to_string())?;
        let cid = Cid::new(cid).map_err(|e| e.to_string())?;
        // 优先播放信息接口（登录时 subtitle.subtitles 完整）
        if let Ok(info) = service
            .client()
            .video()
            .player_info_v2(VideoPlayerInfoParams::from_bvid(bvid.clone(), cid.clone()))
            .await
        {
            if let Some(sub) = info.subtitle
                && !sub.subtitles.is_empty()
            {
                return Ok(sub.subtitles.iter().map(to_track).collect());
            }
        }
        // 未登录回退：弹幕 dmView 的 subtitle 轨道
        let view = service
            .client()
            .danmaku()
            .dm_view(DanmakuViewParams::new(1, cid.get()).map_err(|e| e.to_string())?)
            .await
            .map_err(|e| e.to_string())?;
        Ok(view
            .subtitle
            .map(|sub| sub.subtitles.iter().map(to_track).collect())
            .unwrap_or_default())
    })
}

/// 轨道项 → UI 模型（type==1 即 AI 字幕，lan_doc 追加"（AI）"标记）
fn to_track<T: SubtitleTrackLike>(s: &T) -> SubtitleTrackModel {
    let is_ai = s.is_ai();
    SubtitleTrackModel {
        id: s.id(),
        lan: s.lan().to_string(),
        lan_doc: if is_ai {
            format!("{}（AI）", s.lan_doc())
        } else {
            s.lan_doc().to_string()
        },
        url: s.url().to_string(),
        is_ai,
    }
}

/// 下载字幕正文并渲染为 WEBVTT 文本（调用方写临时 .vtt 文件供 Erika 加载）
pub fn subtitle_vtt(url: &str) -> Result<String, String> {
    let service = Service::get();
    service.block_on(async {
        let content = service
            .client()
            .video()
            .subtitle(SubtitleParams::new(url).map_err(|e| e.to_string())?)
            .await
            .map_err(|e| e.to_string())?;
        Ok(content.render_vtt())
    })
}

/// 拉取弹幕时间线（bpi-rs XML 弹幕 → Erika DanmakuTimeline）。
///
/// 弹幕数据量大（万级条目）时一次全量解析耗时数秒，在后台线程执行
/// （Service::block_on），完成后喂给 Erika 的 set_danmaku_timeline。
pub fn danmaku_timeline(cid: u64) -> Result<DanmakuTimeline, String> {
    let service = Service::get();
    service.block_on(async {
        let cid = Cid::new(cid).map_err(|e| e.to_string())?;
        let data = service
            .client()
            .danmaku()
            .xml_list(DanmakuXmlListParams::new(cid))
            .await
            .map_err(|e| e.to_string())?;
        let items = data
            .danmakus
            .into_iter()
            .filter_map(|d| {
                let meta = d.meta?;
                // B站颜色为十进制 RGB888（如 16777215 = 白色）
                let rgb = meta.color.max(0);
                Some(DanmakuItem {
                    id: meta.dmid as u64,
                    pts: std::time::Duration::from_secs_f32(meta.time.max(0.0)),
                    text: d.content,
                    mode: DanmakuMode::from_bilibili_mode(meta.danmaku_type as u32),
                    font_size: meta.font_size as f32,
                    color: DanmakuColor::rgb_u8(
                        ((rgb >> 16) & 0xFF) as u8,
                        ((rgb >> 8) & 0xFF) as u8,
                        (rgb & 0xFF) as u8,
                    ),
                    opacity: 1.0,
                    is_self: false,
                })
            })
            .collect();
        DanmakuTimeline::new(items).map_err(|e| e.to_string())
    })
}

/// 把拉流错误转成对用户友好的中文原因，并写入诊断日志。
///
/// 语义优先分级：登录 → 大会员 → 风控 → 权限 → 网络，末位兜底业务码。
/// 区分这些场景才能给用户可操作的提示（如"切换网络"或"登录后播放"）。
fn friendly_play_error(e: &bpi_rs::BpiError, prefix: &str) -> String {
    let detail = match e.semantic_error() {
        Some("requires_login") => "需要登录后播放",
        Some("requires_vip") => "该画质/视频需要大会员",
        Some("risk_control") => "触发风控限流，请稍后重试或切换网络",
        Some("permission_denied") => "无权播放该视频",
        Some(sem) => return format!("{prefix}：{sem} (code={})", e.code().unwrap_or_default()),
        None => {
            if e.category() == ErrorCategory::Network {
                "网络异常，请检查网络连接"
            } else {
                return format!("{prefix}：接口错误 (code={})", e.code().unwrap_or_default());
            }
        }
    };
    crate::diag(format!(
        "[play_url] {prefix} {} (code={})",
        detail,
        e.code().unwrap_or_default()
    ));
    format!("{prefix}：{detail}")
}

/// MP4 直链请求：返回 (CDN替换URL, 原始URL, 实际 qn, 失败原因)。
///
/// DASH 双流任一缺失（无 DASH/音频流）时的单文件兜底。
/// 服务端按账号权限对 qn 降级，返回的 `quality` 即实际生效画质。
///
/// 失败时按 80 → 64 → 32 降级重试（高画质可能因权限/风控被拒，低档
/// 更稳），全部失败返回 (None, None, 0, Some(原因))，原因供 UI 提示。
async fn fetch_mp4_url(
    service: &Service,
    bvid: &Bvid,
    cid: u64,
    qn: u64,
) -> (Option<String>, Option<String>, u64, Option<String>) {
    let cid = match Cid::new(cid) {
        Ok(c) => c,
        Err(e) => return (None, None, 0, Some(format!("cid 非法: {e}"))),
    };
    // fourk 解锁 4K 请求位；qn 超限时服务端自动降级到可用档位。
    // fnval=1 强制返回 durl（MP4 直链）——不设 fnval 时 B 站可能返回
    // DASH 结构（durl 为空），MP4 兜底会拿到空地址。
    let mut last_err: Option<String> = None;
    for q in [qn, 80, 64, 32] {
        let params = VideoPlayUrlParams::from_bvid(bvid.clone(), cid.clone())
            .quality(q)
            .format_flags(1)
            .fourk(true);
        match service.client().video().play_url(params).await {
            Ok(data) => {
                let raw = data.durl.and_then(|mut d| {
                    if d.is_empty() {
                        None
                    } else {
                        Some(d.remove(0).url)
                    }
                });
                if let Some(raw) = raw {
                    return (Some(apply_cdn(&raw)), Some(raw), data.quality, None);
                }
                let msg = format!("MP4 兜底无 durl（fnval=1 未返回直链 qn={q}）");
                crate::diag(format!(
                    "[play_url] {msg} bvid={} cid={}",
                    bvid.as_str(),
                    cid.get()
                ));
                last_err = Some(msg);
            }
            Err(e) => {
                let msg = friendly_play_error(&e, "MP4 直链获取失败");
                crate::diag(format!(
                    "[play_url] MP4 兜底失败 bvid={} cid={} qn={q}: {e}",
                    bvid.as_str(),
                    cid.get()
                ));
                last_err = Some(msg);
            }
        }
    }
    (None, None, 0, last_err)
}

/// 按 qn 拉取可播放流：一次 DASH 请求（fnval=16+fourk）取流与完整画质
/// 列表，一次 MP4 请求兜底。
///
/// DASH 视频流选择 avc1（H.264）：按服务端实际生效画质就近取档
/// （登录=1080P，游客=720P），音频取首个 mp4a 流；两者都套用 CDN host
/// 替换 + 去 bw 限速。画质列表只在 DASH 模式才返回完整档位
/// （4K/1080P60/1080P/720P/480P/360P），MP4 模式永远只给两档。
async fn fetch_play_stream(
    service: &Service,
    bvid: &Bvid,
    cid: u64,
    qn: u64,
) -> (PlayStream, Vec<(u64, String)>) {
    let cid = match Cid::new(cid) {
        Ok(c) => c,
        Err(_) => return Default::default(),
    };
    let mut stream = PlayStream::default();
    let mut qualities = Vec::new();
    let params = VideoPlayUrlParams::from_bvid(bvid.clone(), cid.clone())
        .quality(qn)
        .format_flags(16)
        .fourk(true);
    match service.client().video().play_url(params).await {
        Ok(data) => {
            stream.actual_qn = data.quality;
            qualities = data
                .accept_quality
                .into_iter()
                .zip(data.accept_description)
                .collect();
            if let Some(dash) = data.dash {
                // 视频流：avc1 优先，按实际生效画质就近取档。B 站会把流的
            // base_url 指向 mcdn 节点（/v1/resource/ 直链 403 不可用），但其
            // backup_url 是普通 upos 直链（可播）。故对每个流优先取非 mcdn
            // 地址（base_url 或第一个非 mcdn backup_url），再按
            // (avc1 且画质≤实际生效) > avc1 > 画质最高 择优；全部 mcdn 且
            // 无可用 backup 时兜底取首条 base_url。
            let video_url = dash
                .video
                .iter()
                .filter(|s| !s.base_url.is_empty())
                .filter_map(|s| {
                    let url = if !s.base_url.contains("/v1/resource/") {
                        Some(s.base_url.clone())
                    } else {
                        s.backup_url
                            .iter()
                            .find(|u| !u.contains("/v1/resource/"))
                            .cloned()
                    };
                    url.map(|u| (s, u))
                })
                .max_by_key(|(s, _)| {
                    (
                        s.codecs.starts_with("avc1") && s.id <= stream.actual_qn,
                        s.codecs.starts_with("avc1"),
                        s.id,
                    )
                })
                .map(|(_, url)| url)
                .or_else(|| {
                    dash.video
                        .iter()
                        .find(|s| !s.base_url.is_empty())
                        .map(|s| s.base_url.clone())
                });
            if let Some(url) = video_url {
                stream.dash_video = Some(apply_cdn(&url));
            }
            // 音频流：音质最高优先。B 站把最高音质流（如 30280）的 base_url
            // 指向 mcdn 节点（/v1/resource/ 直链 404/403 不可用），但其
            // backup_url 是官方普通 upos 直链（可播）。故对每个流优先用非
            // mcdn 的 base_url，否则用第一个非 mcdn 的 backup_url，取音质
            // 最高者。音频走官方直链，不应用 CDN host 替换。
            let audio_url = dash
                .audio
                .iter()
                .filter(|s| !s.base_url.is_empty())
                .filter_map(|s| {
                    if !s.base_url.contains("/v1/resource/") {
                        Some((s.id, s.base_url.clone()))
                    } else {
                        s.backup_url
                            .iter()
                            .find(|u| !u.contains("/v1/resource/"))
                            .map(|u| (s.id, u.clone()))
                    }
                })
                .max_by_key(|(id, _)| *id)
                .map(|(_, url)| url)
                .or_else(|| {
                    dash.audio
                        .iter()
                        .find(|s| !s.base_url.is_empty())
                        .map(|s| s.base_url.clone())
                });
            if let Some(url) = audio_url {
                stream.dash_audio = Some(url);
            }
            // DASH 双流任一缺失：记录原因，供 MP4 兜底仍失败时提示用户
            if stream.dash_video.is_none() || stream.dash_audio.is_none() {
                let missing = match (stream.dash_video.is_none(), stream.dash_audio.is_none()) {
                    (true, true) => "视频/音频流均缺失",
                    (true, false) => "视频流缺失",
                    (false, true) => "音频流缺失",
                    (false, false) => unreachable!("guard 已排除双流齐全"),
                };
                crate::diag(format!(
                    "[play_url] DASH 不完整 bvid={} cid={} qn={qn}: {missing}",
                    bvid.as_str(),
                    cid.get()
                ));
                stream.error = Some(missing.to_string());
            }
            } else {
                crate::diag(format!(
                    "[play_url] DASH 无流数据 bvid={} cid={} qn={qn}",
                    bvid.as_str(),
                    cid.get()
                ));
                stream.error = Some("DASH 未返回流数据".to_string());
            }
        }
        Err(e) => {
            let msg = friendly_play_error(&e, "DASH 拉流失败");
            crate::diag(format!(
                "[play_url] DASH 拉流失败 bvid={} cid={} qn={qn}: {e}",
                bvid.as_str(),
                cid.get()
            ));
            stream.error = Some(msg);
        }
    }
    // MP4 兜底：DASH 双流任一缺失（无 DASH/音频流）时提供单文件直链
    let (mp4, raw_mp4, mp4_qn, mp4_err) = fetch_mp4_url(service, bvid, cid.get(), qn).await;
    stream.mp4 = mp4;
    stream.raw_mp4 = raw_mp4;
    if stream.actual_qn == 0 {
        stream.actual_qn = mp4_qn;
    }
    // 双路（DASH + MP4）全无 → 汇总原因，UI 据此展示可操作提示
    if stream.dash_video.is_none() && stream.dash_audio.is_none() && stream.mp4.is_none() {
        let reason = match (stream.error.take(), mp4_err) {
            (Some(dash), Some(mp4)) => format!("{dash}；{mp4}"),
            (Some(dash), None) => dash,
            (None, Some(mp4)) => mp4,
            (None, None) => "未获取到任何播放地址".to_string(),
        };
        crate::diag(format!(
            "[play_url] 最终无播放地址 bvid={} cid={} qn={qn}: {reason}",
            bvid.as_str(),
            cid.get()
        ));
        stream.error = Some(reason);
    }
    (stream, qualities)
}

/// 切换画质：重新拉取指定 qn 的可播放流（DASH 优先，MP4 兜底）。
/// 服务端按权限降级，返回的 actual_qn 即生效画质。
pub fn play_stream_for_qn(bvid: &str, cid: u64, qn: u64) -> Result<PlayStream, String> {
    let service = Service::get();
    service.block_on(async {
        let bvid: Bvid = bvid.parse().map_err(|e: bpi_rs::BpiError| e.to_string())?;
        Ok(fetch_play_stream(service, &bvid, cid, qn).await.0)
    })
}

/// 探测客户端全局复用：open 视频时对 dash 双流/MP4/镜像/原始地址连续 HEAD 探测，
/// 每次新建 Client = 每次重建连接池（丢 TCP 复用 + 重复 TLS 握手），连续探测同一
/// CDN 多个地址时明显更慢。全局单例 + 请求级 3s 超时。
static URL_PROBE_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

/// 播放 URL 预探测（HEAD，后台执行）：可连接性快速验证，
/// 避免 Erika open 时网络卡死 UI 线程。3s 超时快速判定，
/// 缩短"点击播放 → 开始播放"的等待
pub fn probe_url(url: &str) -> Result<(), String> {
    let service = Service::get();
    service.block_on(async {
        let client = URL_PROBE_CLIENT.get_or_init(|| {
            reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(3))
                .timeout(Duration::from_secs(3))
                .build()
                .expect("build probe client")
        });
        let resp = client
            .head(url)
            .header("Referer", "https://www.bilibili.com")
            .header(
                "User-Agent",
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36",
            )
            .send()
            .await
            .map_err(|e| format!("连接失败: {e}"))?;
        let status = resp.status().as_u16();
        // 2xx 或 403（CDN 拒绝 HEAD 但 GET 可用）视为可连接
        if status == 403 || (200..300).contains(&status) {
            Ok(())
        } else {
            Err(format!("HTTP {status}"))
        }
    })
}

/// 应用所选 CDN：把 B站直链 host 替换为 mirror 域名（default/backup 不替换）。
///
/// 可替换范围：所有 `/upgcxcode/` 直链——**包括 mcdn 节点**
/// （`edge.mountaintoys.cn` 等）。实测验证：mirror 域名（如
/// upos-sz-mirrorali.bilivideo.com）对 mcdn 下发的 upgcxcode 路径同样返回
/// 200 + video/mp4 + Accept-Ranges（签名只覆盖 uparams 白名单，不绑定 host）。
/// 不替换 mcdn 会导致：切 CDN 形同虚设，永远播官方 mcdn 节点（连接慢、
/// open 卡数秒、周期性饥饿）。
///
/// 同时：清掉原 URL 的非标端口（mcdn 用 :4483，mirror 域名走标准 443），
/// 并删除 `bw` 带宽限速参数（不在签名校验列表；默认 ~1.1Mbps 限速，
/// 高画质下周期性饥饿）。
pub fn apply_cdn(url: &str) -> String {
    let cdn = cdn::current();
    if cdn.host.is_empty() {
        return strip_bw(url);
    }
    if !url.contains("/upgcxcode/") {
        return strip_bw(url);
    }
    match url::Url::parse(url) {
        Ok(mut u) => {
            if u.set_host(Some(cdn.host)).is_ok() {
                // mirror 域名标准 443；原 mcdn URL 的 :4483 端口必须清掉
                let _ = u.set_port(None);
                strip_bw(u.as_str())
            } else {
                strip_bw(url)
            }
        }
        Err(_) => strip_bw(url),
    }
}

/// 删除 bw 带宽限速查询参数（保留其余参数——签名校验只覆盖 uparams 白名单）
fn strip_bw(url: &str) -> String {
    if !url.contains("bw=") {
        return url.to_string();
    }
    match url::Url::parse(url) {
        Ok(mut u) => {
            let filtered: Vec<(String, String)> = u
                .query_pairs()
                .filter(|(k, _)| k != "bw")
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect();
            u.query_pairs_mut().clear().extend_pairs(filtered);
            u.to_string()
        }
        Err(_) => url.to_string(),
    }
}

/// 查询当前账号对视频的互动状态（点赞/投币/收藏；账号联动，未登录报错）。
///
/// 对应 PiliPlus `VideoHttp.videoRelation`：一次请求返回 like/coin/favorite，
/// 播放页进入/换视频时查询，用于点赞/收藏按钮的状态显示（灰→亮）与取消点赞。
pub fn video_relation(bvid: &str) -> Result<bpi_rs::video::VideoRelationStatus, String> {
    let service = Service::get();
    service.block_on(async {
        let bvid: Bvid = bvid.parse().map_err(|e: bpi_rs::BpiError| e.to_string())?;
        let params = VideoRelationParams::new(VideoId::Bvid(bvid));
        service
            .client()
            .video()
            .relation(params)
            .await
            .map_err(|e| e.to_string())
    })
}

/// 点赞 / 取消点赞（账号联动；未登录返回错误）
pub fn like_video(bvid: &str, like: bool) -> Result<(), String> {
    let service = Service::get();
    service.block_on(async {
        // bpi-rs 语义：1=点赞、2=取消（内部映射 APP 0/1）。传 0 会被
        // validate_like_action 拒绝（"value must be 1 or 2"）→ 取消赞必然失败。
        let val = if like { 1 } else { 2 };
        let params = VideoLikeParams::from_bvid(bvid, val).map_err(|e| e.to_string())?;
        service
            .client()
            .video()
            .like(params)
            .await
            .map_err(|e| e.to_string())?;
        Ok(())
    })
}

/// 投币（投 1 币；账号联动）
pub fn coin_video(bvid: &str) -> Result<(), String> {
    let service = Service::get();
    service.block_on(async {
        let params = VideoCoinParams::from_bvid(bvid, 1).map_err(|e| e.to_string())?;
        service
            .client()
            .video()
            .coin(params)
            .await
            .map_err(|e| e.to_string())?;
        Ok(())
    })
}

/// 发送弹幕（账号联动；需登录，csrf 校验失败即未登录）。
/// `progress_ms` 为弹幕在视频中的时间点（毫秒）。
pub fn send_danmaku(bvid: &str, cid: u64, msg: &str, progress_ms: u32) -> Result<(), String> {
    let service = Service::get();
    service.block_on(async {
        let cid = Cid::new(cid).map_err(|e| e.to_string())?;
        let bvid: Bvid = bvid.parse().map_err(|e: bpi_rs::BpiError| e.to_string())?;
        let params = bpi_rs::danmaku::DanmakuSendParams::new(cid, msg)
            .map_err(|e| e.to_string())?
            .bvid(bvid)
            .progress(progress_ms);
        service
            .client()
            .danmaku()
            .send(params)
            .await
            .map_err(|e| e.to_string())?;
        Ok(())
    })
}

/// 收藏视频到指定收藏夹（账号联动；需登录）。
/// `aid` 为视频 aid，`media_id` 为目标收藏夹 id。
pub fn favorite_video(aid: u64, media_id: u64) -> Result<(), String> {
    let service = Service::get();
    service.block_on(async {
        let params = VideoFavoriteParams::new(aid, [media_id.to_string()], Vec::<String>::new())
            .map_err(|e| e.to_string())?;
        service
            .client()
            .video()
            .favorite(params)
            .await
            .map_err(|e| e.to_string())?;
        Ok(())
    })
}

/// 关注/取关 UP 主（账号联动；需登录）。`fid` 为目标 UP 主 mid。
pub fn follow_up(fid: u64, follow: bool) -> Result<(), String> {
    let service = Service::get();
    service.block_on(async {
        let action = if follow {
            bpi_rs::user::RelationAction::Follow
        } else {
            bpi_rs::user::RelationAction::Unfollow
        };
        let params = bpi_rs::user::UserModifyRelationParams::new(fid, action)
            .map_err(|e| e.to_string())?
            // 来源：视频页（B站会按来源统计，页面右上角关注按钮即此来源）
            .source(bpi_rs::user::RelationSource::Video);
        service
            .client()
            .user()
            .modify_relation(params)
            .await
            .map_err(|e| e.to_string())?;
        Ok(())
    })
}

/// 查询当前账号与 UP 主的关注关系（是否已关注）。
/// `/x/relation` 返回 relation.attribute：1=已关注。未登录/失败返回 Err。
pub fn up_followed(fid: u64) -> Result<bool, String> {
    let service = Service::get();
    service.block_on(async {
        let mid = Mid::new(fid).map_err(|e| e.to_string())?;
        let params = bpi_rs::user::UserRelationQueryParams::new(mid);
        let detail = service
            .client()
            .user()
            .relation_detail(params)
            .await
            .map_err(|e| e.to_string())?;
        // relation 为 null（接口异常/未登录）时按未关注处理，不当作错误
        let followed = detail
            .relation
            .and_then(|v| v.get("attribute").and_then(|attr| attr.as_u64()))
            .map(|attr| attr == 1)
            .unwrap_or(false);
        Ok(followed)
    })
}

/// 对单个 CDN 测速：下载样本视频流（最多 8MB / 15s），返回 MB/s
/// 参考 PiliPlus：使用 DASH 视频流（dash baseUrl）测速——dash 走 CDN 优化节点，
/// 速度更能反映真实 CDN 带宽（MP4 durl 直链会被限速/防盗链影响）
pub fn cdn_speed_test(cdn: &Cdn) -> Result<f64, String> {
    let service = Service::get();
    service.block_on(async {
        // 1. 拉取样本播放地址（DASH 流，低画质）
        let bvid: Bvid = SPEED_TEST_BVID
            .parse()
            .map_err(|e: bpi_rs::BpiError| e.to_string())?;
        let cid = Cid::new(SPEED_TEST_CID).map_err(|e| e.to_string())?;
        // fnval=4048 请求 DASH（含 hdr/4k 标志位，dash 数据在响应里）
        let params = VideoPlayUrlParams::from_bvid(bvid, cid)
            .quality(32)
            .format_flags(4048);
        let data = service
            .client()
            .video()
            .play_url(params)
            .await
            .map_err(|e| e.to_string())?;
        let base_url = data
            .dash
            .and_then(|dash| {
                dash.video
                    .into_iter()
                    .filter(|s| !s.base_url.is_empty())
                    .map(|s| s.base_url)
                    .next()
            })
            .or_else(|| {
                data.durl.and_then(|mut d| {
                    if d.is_empty() {
                        None
                    } else {
                        Some(d.remove(0).url)
                    }
                })
            })
            .ok_or_else(|| "样本视频无播放地址".to_string())?;

        // 2. 应用 CDN host（default/backup 直接测原地址）+ 去掉 bw 带宽限速参数
        //    （bw 不在 uparams 签名校验列表，删除不破坏签名；否则测速被 B站限速）
        let mut test_url = base_url;
        if let Ok(mut u) = url::Url::parse(&test_url) {
            if !cdn.host.is_empty() {
                let _ = u.set_host(Some(cdn.host));
            }
            let filtered: Vec<(String, String)> = u
                .query_pairs()
                .filter(|(k, _)| k != "bw")
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect();
            u.query_pairs_mut().clear().extend_pairs(filtered);
            test_url = u.to_string();
        }

        // 3. 下载测速（Safari UA 对齐 PiliPlus，B站 CDN 对 Chrome UA 有限速）
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(12))
            .build()
            .map_err(|e| e.to_string())?;
        let mut resp = client
            .get(&test_url)
            .header("Referer", "https://www.bilibili.com")
            .header(
                "User-Agent",
                "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/15.2 Safari/605.1.15",
            )
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(format!("HTTP {status}"));
        }

        // 测速上限：3MB 足够评估带宽（配合并行测速，整体更快）
        const MAX_BYTES: u64 = 3 * 1024 * 1024;
        const MAX_DURATION: Duration = Duration::from_secs(8);
        let start = Instant::now();
        let mut downloaded: u64 = 0;
        while let Some(chunk) = resp.chunk().await.map_err(|e| e.to_string())? {
            downloaded += chunk.len() as u64;
            if downloaded >= MAX_BYTES || start.elapsed() >= MAX_DURATION {
                break;
            }
        }
        let secs = start.elapsed().as_secs_f64().max(0.1);
        Ok(downloaded as f64 / secs / 1024.0 / 1024.0)
    })
}
