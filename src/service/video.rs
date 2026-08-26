//! 视频服务：首页推荐流分页 + 视频详情

use std::sync::{OnceLock, Mutex};
use std::time::{Duration, Instant};

use bpi_rs::danmaku::danmaku_xml::DanmakuXmlListParams;
use bpi_rs::danmaku::DanmakuViewParams;
use bpi_rs::err::error::ErrorCategory;
use bpi_rs::search::{
    SearchArticleParams, SearchBangumiParams, SearchBiliUserParams, SearchLiveRoomParams,
    SearchMovieParams, SearchVideoParams,
};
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
    SubtitleTrackModel, VideoDetailModel,
};
use super::Service;

/// 测速样本视频（固定 BVID/cid，参考 PiliPlus）
const SPEED_TEST_BVID: &str = "BV1fK4y1t7hj";
const SPEED_TEST_CID: u64 = 196_018_899;

/// 拉取首页推荐流一页。
///
/// 分页约定（bpi-rs）：`fresh_idx` 每次 +12（与 page_size 相同），
/// `fetch_row` 每次 +1。首页 fresh_idx=1, fetch_row=1。
pub fn feed_page(fresh_idx: u32, fetch_row: u32, is_refresh: bool) -> Result<Vec<FeedItem>, String> {
    // 推荐模式：app 接口走独立通道
    if crate::feed_mode::mode_u8() == 1 {
        // APP 接口：pull=true 拉新内容；idx 用时间戳（毫秒）保证每次不同
        let idx = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let payload = feed_index_app_raw(idx, is_refresh)?;
        let items = app_feed_items(&payload);
        if items.is_empty() {
            return Err("APP 推荐流为空".to_string());
        }
        return Ok(items);
    }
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

/// 获取 APP 端首页推荐流（返回原始 JSON；调用方解析为 FeedItem）。
pub fn feed_index_app_raw(idx: u64, pull: bool) -> Result<serde_json::Value, String> {
    let service = Service::get();
    service.block_on(async move {
        let result = service
            .client()
            .video()
            .feed_index_app(bpi_rs::video::VideoFeedIndexAppParams::new(idx, pull))
            .await;
        match &result {
            Ok(v) => crate::diag(format!(
                "[app-feed] OK keys={:?} items={}",
                v.as_object().map(|o| o.keys().cloned().collect::<Vec<_>>()).unwrap_or_default(),
                v["items"].as_array().map(|a| a.len()).unwrap_or(0),
            )),
            Err(e) => crate::diag(format!("[app-feed] ERR: {e}")),
        }
        result.map_err(|e| e.to_string())
    })
}

/// APP 推荐流卡片 → FeedItem。app 接口只给 aid（param），本地转 bvid；
/// 播放量/弹幕是文本格式（"7.8万"/"545"），放 reason 展示。
pub fn app_feed_items(payload: &serde_json::Value) -> Vec<FeedItem> {
    let mut out = Vec::new();
    let Some(items) = payload["items"].as_array() else {
        crate::diag("[sb-app] items 不存在");
        return out;
    };
    crate::diag(format!("[sb-app] APP 推荐流返回 {} 条", items.len()));
    for it in items {
        if it["goto"].as_str() != Some("av") {
            continue;
        }
        let Some(aid) = it["param"].as_str().and_then(|s| s.parse::<u64>().ok()) else {
            continue;
        };
        let player_args = &it["player_args"];
        out.push(FeedItem {
            bvid: aid_to_bvid(aid),
            title: player_args["title"]
                .as_str()
                .or_else(|| it["title"].as_str())
                .unwrap_or_default()
                .to_string(),
            cover: it["cover"]
                .as_str()
                .or_else(|| player_args["pic"].as_str())
                .unwrap_or_default()
                .replacen("http://", "https://", 1),
            duration_secs: player_args["duration"].as_u64().unwrap_or(0),
            up_name: it["args"]["up_name"]
                .as_str()
                .or_else(|| it["desc"].as_str())
                .unwrap_or_default()
                .to_string(),
            view: 0,
            danmaku: 0,
            // APP 接口字段名是 cover_left_text_1（播放量文本）
            reason: it["cover_left_text_1"]
                .as_str()
                .map(|s| format!("APP·{s}播放")),
        });
    }
    crate::diag(format!("[sb-app] 解析出 {} 个视频卡片", out.len()));
    out
}

/// aid → BV 号（bilibili-API-collect 标准算法）
fn aid_to_bvid(mut aid: u64) -> String {
    // ⚠️ OR 用 MAX_AID（2^51，单 bit）不是 MASK_CODE（2^51-1，全 1）——
    // 全 1 OR 任何值 = 全 1 → 所有 aid 生成同一个 bvid → 所有卡片同 key
    // → reconciler 混乱 → hover 全粘 + 虚拟化完全失效
    const XOR_CODE: u64 = 23442827791579;
    const MAX_AID: u64 = 2251799813685248; // 1 << 51
    const BASE: u64 = 58;
    const ALPHABET: &[u8; 58] = b"fZodR9XQDSUm21yCkr6zBqiveYah8bt4xsWpHnJE7jL5VG3guMTKNPAwcF";
    const POSITIONS: [usize; 6] = [9, 8, 1, 6, 2, 4];
    let mut bytes = *b"BV1  4 1 7  ";
    aid = (MAX_AID | aid) ^ XOR_CODE;
    for (i, pos) in POSITIONS.iter().enumerate() {
        bytes[*pos] = ALPHABET[(aid / BASE.pow(i as u32) % BASE) as usize];
    }
    String::from_utf8_lossy(&bytes).into_owned()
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
/// 视频详情（含按偏好画质请求播放地址）。
///
/// `prefer_qn`：偏好画质代号（playback_pref）。PiliPlus `defaultVideoQa`
/// 同款策略——playurl **直接按偏好档请求**（服务端按账号权限/片源自动降级，
/// 返回 actual_qn 即实际生效档），一次选定不做二次切换。
pub fn video_detail(bvid: &str, prefer_qn: u64) -> Result<VideoDetailModel, String> {
    let service = Service::get();
    // **整体超时兜底**（用户反馈：打开播放页黑屏卡很久很久）：
    // 某一路接口挂起（DNS/连接/CDN 异常）时，detail 不再无限等待——
    // 最多 12s 出结果（成功或"加载失败"提示），绝不"永远黑屏"。
    let result = service.block_on(async {
        tokio::time::timeout(Duration::from_secs(12), async {
            video_detail_inner(service, bvid, prefer_qn).await
        })
        .await
    });
    match result {
        // 成功
        Ok(Ok(model)) => Ok(model),
        // 接口失败（网络/风控等）——此前错误路径无日志，"卡住"与"失败"无法区分
        Ok(Err(e)) => {
            crate::diag(format!("[detail] 失败 bvid={bvid}: {e}"));
            Err(e)
        }
        // 整体超时
        Err(_) => {
            crate::diag(format!("[detail] 整体超时 bvid={bvid}（12s）"));
            Err("视频信息获取超时，请检查网络后重试".to_string())
        }
    }
}

async fn video_detail_inner(
    service: &Service,
    bvid: &str,
    prefer_qn: u64,
) -> Result<VideoDetailModel, String> {
        let bvid: Bvid = bvid.parse().map_err(|e: bpi_rs::BpiError| e.to_string())?;
        crate::diag(format!("[detail] view 开始 bvid={}", bvid.as_str()));
        let view = service
            .client()
            .video()
            .view(VideoViewParams::from_bvid(bvid.clone()))
            .await
            .map_err(|e| e.to_string())?;
        crate::diag(format!(
            "[detail] view 完成 bvid={} aid={} cid={}",
            bvid.as_str(),
            view.aid,
            view.cid
        ));

        let aid = view.aid;
        let cid = view.cid;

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

        // 并行拉取剩余四路（简介/相关/播放地址/在线人数）：view 已就绪，
        // 四者互不依赖。原实现 5 接口全串行——网络差时总耗时 = 各接口之和
        //（可达数十秒），播放页"正在加载视频"全屏转圈等很久的根因。改为
        // view 先行 + 其余并发，总耗时 ≈ view + 最慢单接口。open 依赖 detail
        // 的 play_url，detail 尽快就绪即尽快 open（预载/播放）。
        let bvid_ps = bvid.clone();
        let bvid_ol = bvid.clone();
        let cid_ol = cid;
        crate::diag("[detail] 四路并发开始（desc/related/play_url/online）");
        let (desc, related, (play_stream, qualities), online) = tokio::join!(
            // 视频简介（锦上添花，失败空串）
            async {
                service
                    .client()
                    .video()
                    .desc(VideoDescParams::from_aid(aid))
                    .await
                    .unwrap_or_default()
            },
            // 相关视频（失败空列表）
            async {
                service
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
                    .unwrap_or_default()
            },
            // 播放地址（第一 P，DASH 双流优先 + MP4 兜底）。
            // **按偏好画质请求**（PiliPlus defaultVideoQa 策略）：服务端按
            // 权限/片源自动降级，actual_qn 即实际生效档——一次选定，不做
            // "先拉最高档再降"的二次切换（每次切档 = 重开流 = 跳回开头）。
            // qualities 列表完整返回，画质选择器仍可手动换档。
            async {
                if let Some(first) = pages.first() {
                    fetch_play_stream(service, &bvid_ps, first.cid, prefer_qn.max(16)).await
                } else {
                    Default::default()
                }
            },
            // 实时在线观看人数（x/player/online/total，匿名接口）。在线人数是
            // 展示锦上添花，接口失败静默降级为 0，不阻塞视频详情。
            async {
                service
                    .client()
                    .video()
                    .online_total(VideoOnlineTotalParams::from_bvid(bvid_ol, cid_ol))
                    .await
                    .map(|d| d.total.parse::<u64>().unwrap_or(0))
                    .unwrap_or(0)
            },
        );
        crate::diag(format!(
            "[detail] 四路并发完成 bvid={} play_error={:?} dash_v={} dash_a={}",
            bvid.as_str(),
            play_stream.error,
            play_stream.dash_video.is_some(),
            play_stream.dash_audio.is_some()
        ));

        // 账号最高可用画质：accept_quality 首项（服务端按权限过滤后的
        // 全量档位列表，高→低）。**不能再用 actual_qn**——按偏好请求后
        // actual=偏好档而非账号上限，画质菜单靠它屏蔽会员专属档位。
        let max_available_qn = qualities
            .first()
            .map(|(q, _)| *q)
            .unwrap_or(play_stream.actual_qn);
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
            collection: view.ugc_season.map(|s| crate::model::VideoCollectionModel {
                id: s.id,
                title: s.title,
                cover: s.cover,
                videos: s
                    .sections
                    .iter()
                    .flat_map(|sec| sec.episodes.iter())
                    .map(|e| crate::model::CollectionVideoModel {
                        bvid: e.bvid.as_str().to_string(),
                        title: e.arc.as_ref().map(|a| a.title.clone()).unwrap_or_else(|| e.title.clone()),
                        cover: e.arc.as_ref().map(|a| a.pic.clone()).unwrap_or_default(),
                        duration_secs: e.arc.as_ref().map(|a| a.duration).unwrap_or(0),
                    })
                    .collect(),
            }),
            dash_video_url: play_stream.dash_video,
            dash_audio_url: play_stream.dash_audio,
            alt_video_url: play_stream.alt_video_url,
            alt_audio_url: play_stream.alt_audio_url,
            qualities,
            current_qn: play_stream.actual_qn,
            max_available_qn,
            play_error: play_stream.error,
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
            .player_info_v2(VideoPlayerInfoParams::from_bvid(bvid.clone(), cid))
            .await
            && let Some(sub) = info.subtitle
                && !sub.subtitles.is_empty()
            {
                return Ok(sub.subtitles.iter().map(to_track).collect());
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
/// 按 qn 拉取可播放流：一次 DASH 请求（fnval=16+fourk）取流与完整画质
/// 列表。**无 MP4 兜底**——本客户端只走 DASH 播放（用户明确要求不使用
/// MP4 直链）。DASH 双流任一缺失或请求失败时，`stream.error` 已记录原因
/// （缺失/失败），UI 据此展示提示。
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
    let params = VideoPlayUrlParams::from_bvid(bvid.clone(), cid)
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
                // ===================== 源选择策略（用户定义） =====================
                // 主源优先级：
                //   1. 设置选了具体镜像（ali/hw/cos…）→ base_url host 替换为镜像
                //   2. "default"（B站自动分配）→ 官方 base_url 直链
                //   3. "backup" → 官方 backup_url 作主源
                // 自愈链：主源失败 → 备用（alt = 与主源不同的官方直链/备用）。
                // B 站会把部分流的 base_url 指向 mcdn 节点（直链 403 不可播），
                // 此时该流必须用其 backup_url——择优时一并规避。
                let prefer_backup = cdn::current_name() == "backup";
                let video_pick = dash
                    .video
                    .iter()
                    .filter(|s| !s.base_url.is_empty())
                    .filter_map(|s| {
                        let base = (!s.base_url.contains("/v1/resource/"))
                            .then(|| s.base_url.clone());
                        let backup = s
                            .backup_url
                            .iter()
                            .find(|u| !u.contains("/v1/resource/"))
                            .cloned();
                        // 该流至少有一个可播地址才参与择优；全 mcdn 流由下方兜底处理
                        (base.is_some() || backup.is_some()).then_some((s, base, backup))
                    })
                    .max_by_key(|(s, _, _)| {
                        (
                            s.codecs.starts_with("avc1") && s.id <= stream.actual_qn,
                            s.codecs.starts_with("avc1"),
                            s.id,
                        )
                    });
                if let Some((_, base, backup)) = video_pick {
                    let official = base.as_ref().map(|u| strip_bw(u));
                    let backup_u = backup.map(|u| strip_bw(&u));
                    // 主源按模式三选一；备用链取与主源不同的那个（官方↔备用互备）
                    let primary = if prefer_backup {
                        backup_u.clone().or_else(|| official.clone())
                    } else {
                        official
                            .clone()
                            .map(|u| apply_cdn(&u))
                            .or_else(|| backup_u.clone())
                    };
                    stream.dash_video = primary;
                    stream.alt_video_url = if prefer_backup {
                        official.clone().filter(|u| Some(u.as_str()) != stream.dash_video.as_deref())
                    } else {
                        backup_u
                            .clone()
                            .filter(|u| Some(u.as_str()) != stream.dash_video.as_deref())
                            .or_else(|| {
                                official.filter(|u| {
                                    Some(u.as_str()) != stream.dash_video.as_deref()
                                })
                            })
                    };
                }
                // 全 mcdn 且无可用 backup：兜底取首条 base_url 原样（自愈会重试）
                if stream.dash_video.is_none()
                    && let Some(s) = dash.video.iter().find(|s| !s.base_url.is_empty())
                {
                    stream.dash_video = Some(apply_cdn(&s.base_url));
                }
            // 音频流：音质最高优先。URL 选择移植 PiliPlus `VideoUtils.getCdnUrl`：
            // 候选 = base_url + 全部 backup_url，按"正常 mirror > mcdn upgcxcode
            // > mcdn TF"择优（pick_audio_url）——避开 mcdn 边缘节点（如
            // `*.edge.mountaintoys.cn:4483`：HEAD 200 但并发 Range 支持差、偶发
            // 数据异常导致 avformat 解析失败）；音频沿用"官方直链、不替换 CDN
            // host"策略（与 PiliPlus 音频 disableAudioCDN 一致）。
            let audio_url = dash
                .audio
                .iter()
                .filter(|s| !s.base_url.is_empty())
                .filter_map(|s| {
                    let mut candidates = Vec::with_capacity(1 + s.backup_url.len());
                    candidates.push(s.base_url.clone());
                    candidates.extend(s.backup_url.iter().cloned());
                    pick_audio_url(&candidates).map(|u| (s.id, u))
                })
                .max_by_key(|(id, _)| *id)
                .map(|(_, url)| url)
                .or_else(|| {
                    dash.audio
                        .iter()
                        .find(|s| !s.base_url.is_empty())
                        .map(|s| strip_bw(&s.base_url))
                });
            if let Some(url) = audio_url {
                stream.dash_audio = Some(url);
            }
            // 音频备用链：与主音频不同源的首个 backup 直链（自愈第二跳用）。
            let audio_primary = stream.dash_audio.clone();
            stream.alt_audio_url = dash
                .audio
                .iter()
                .filter(|s| !s.base_url.is_empty())
                .flat_map(|s| s.backup_url.iter().cloned())
                .map(|u| strip_bw(&u))
                .find(|u| Some(u.as_str()) != audio_primary.as_deref());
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
    // 无 MP4 兜底（本客户端只走 DASH 播放，用户明确要求不使用 MP4 直链）。
    // DASH 双流任一缺失/拉流失败时 `stream.error` 已在上方记录原因，
    // UI 据此展示可操作提示；不再串行降级重试拖慢 detail 加载。
    (stream, qualities)
}

/// 切换画质：重新拉取指定 qn 的可播放流（DASH，无 MP4 兜底）。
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

/// 从候选 URL 列表选择可播地址（移植 PiliPlus `VideoUtils.getCdnUrl` 规则，
/// 音频版：不替换 CDN host，仅避开 mcdn 边缘节点）：
/// 1. **正常 mirror**（upos-*/tf-* 的 bilivideo/akamaized 域名 + /upgcxcode/
///    路径 + 非 os=mcdn、非 302 节点）→ 立即返回（B站直链，Range 支持好）；
/// 2. **mcdn upgcxcode 节点**（mcdn 边缘域名/302/bcache + upgcxcode 路径，
///    如 `*.edge.mountaintoys.cn:4483`）→ 次选兜底（HEAD 200 但并发 Range
///    支持差、偶发数据异常）；
/// 3. **mcdn TF 节点**（/v\d/resource 或 mcdn.bilivideo 域名）→ 最差兜底；
/// 4. 全无 → 最后一个候选。
///
/// 统一 strip_bw（B站下发 URL 默认带 bw 带宽限速参数，如 bw=84445≈84KB/s）。
///
/// PiliPlus 原文（video_utils.dart `getCdnUrl`）：遍历 playUrls 按
/// `_mirrorRegex`（正常 mirror）/`_mCdnTfRegex`（mcdn TF）/upgcxcode 分类，
/// 正常 mirror 立即返回，mcdn 仅兜底；音频（disableAudioCDN）不换 host。
fn pick_audio_url(candidates: &[String]) -> Option<String> {
    let mut mcdn_upgcxcode: Option<String> = None;
    let mut mcdn_tf: Option<String> = None;
    let mut last: Option<String> = None;
    for url in candidates {
        last = Some(url.clone());
        let parsed = url::Url::parse(url).ok();
        let host = parsed.as_ref().and_then(|u| u.host_str()).unwrap_or("");
        let is_mcdn_os = parsed.as_ref().is_some_and(|u| {
            u.query_pairs().any(|(k, v)| k == "os" && v == "mcdn")
        });
        let is_upgcxcode = url.contains("/upgcxcode/");
        // 正常 mirror：upos-*/tf-* + bilivideo/akamaized + /upgcxcode/ + 非 302
        //（PiliPlus `_mirrorRegex`：upos-\w+-(?!302)\w+|(?:upos|proxy)-tf-）
        let is_mirror = is_upgcxcode
            && (host.starts_with("upos-") || host.starts_with("proxy-"))
            && (host.contains(".bilivideo.") || host.contains(".akamaized."))
            && !host.contains("302");
        if is_mirror && !is_mcdn_os {
            return Some(strip_bw(url));
        }
        // mcdn TF：IP 或 mcdn.bilivideo 域名 + /v\d/resource（PiliPlus `_mCdnTfRegex`）
        if url.contains("/v1/resource/")
            || (host.contains("mcdn") && host.contains("bilivideo"))
        {
            if mcdn_tf.is_none() {
                mcdn_tf = Some(strip_bw(url));
            }
            continue;
        }
        // 其他 upgcxcode 节点（mcdn 边缘/302/bcache）→ 次级兜底
        if is_upgcxcode && mcdn_upgcxcode.is_none() {
            mcdn_upgcxcode = Some(strip_bw(url));
            continue;
        }
    }
    mcdn_upgcxcode.or(mcdn_tf).or(last).map(|u| strip_bw(&u))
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

/// 上报视频观看进度到 B 站云端（`x/v2/history/report`）。
///
/// B 站历史记录是**账号云同步**的：客户端播放时不调用本接口上报，账号的
/// 历史记录里就不会出现这些视频 → 我的页"历史记录"永远看不到本客户端看过的
/// 内容。播放轮询每 15s 调用一次（播放中 + 位置 > 1s）。
///
/// 后台线程执行（fire-and-forget），失败静默——上报失败不影响播放，也不应
/// 阻塞 UI 线程（网络差时 block_on 会卡界面）。未登录跳过（接口需要 csrf）。
pub fn report_watch_progress(aid: u64, cid: u64, progress_secs: u64) {
    if aid == 0 || cid == 0 {
        return;
    }
    if !crate::service::auth::is_logged_in() {
        return;
    }
    std::thread::spawn(move || {
        let service = Service::get();
        let _ = service.block_on(async {
            let params = bpi_rs::video::VideoWatchProgressParams::new(aid, cid)
                .map_err(|e| e.to_string())?
                .progress(progress_secs);
            service
                .client()
                .video()
                .report_watch_progress(params)
                .await
                .map_err(|e| e.to_string())?;
            Ok::<(), String>(())
        });
    });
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
            // B 站 attribute：0=未关注 1=悄悄关注 2=已关注 6=互相关注
            .map(|attr| attr >= 2)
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
