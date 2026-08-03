//! 视频服务：首页推荐流分页 + 视频详情

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use bpi_rs::danmaku::danmaku_xml::DanmakuXmlListParams;
use bpi_rs::search::SearchVideoParams;
use bpi_rs::video::params::{
    VideoDescParams, VideoHomepageRecommendationsParams, VideoPlayUrlParams,
    VideoRelatedParams, VideoViewParams, VideoId,
};
use bpi_rs::video::{VideoCoinParams, VideoFavoriteParams, VideoLikeParams, VideoRelationParams};
use bpi_rs::ids::{Bvid, Cid, Mid};
use erika::danmaku::{DanmakuColor, DanmakuItem, DanmakuMode, DanmakuTimeline};

use crate::cdn::{self, Cdn};
use crate::model::{FeedItem, PageModel, PlayStream, RelatedItem, SearchResultItem, VideoDetailModel};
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
            pages,
            related,
            dash_video_url: play_stream.dash_video,
            dash_audio_url: play_stream.dash_audio,
            play_url: play_stream.mp4,
            raw_play_url: play_stream.raw_mp4,
            qualities,
            current_qn: play_stream.actual_qn,
        })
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

/// MP4 直链请求：返回 (CDN替换URL, 原始URL, 实际 qn)。
///
/// DASH 双流任一缺失（无 DASH/音频流）时的单文件兜底。
/// 服务端按账号权限对 qn 降级，返回的 `quality` 即实际生效画质。
async fn fetch_mp4_url(
    service: &Service,
    bvid: &Bvid,
    cid: u64,
    qn: u64,
) -> (Option<String>, Option<String>, u64) {
    let cid = match Cid::new(cid) {
        Ok(c) => c,
        Err(_) => return (None, None, 0),
    };
    // fourk 解锁 4K 请求位；qn 超限时服务端自动降级到可用档位。
    // fnval=1 强制返回 durl（MP4 直链）——不设 fnval 时 B 站可能返回
    // DASH 结构（durl 为空），MP4 兜底会拿到空地址。
    let params = VideoPlayUrlParams::from_bvid(bvid.clone(), cid)
        .quality(qn)
        .format_flags(1)
        .fourk(true);
    match service.client().video().play_url(params).await {
        Ok(data) => {
            let raw = data.durl.and_then(|mut d| {
                if d.is_empty() {
                    eprintln!(
                        "[play_url] MP4 兜底无 durl bvid={} cid={} qn={qn}",
                        bvid.as_str(),
                        cid.get()
                    );
                    None
                } else {
                    Some(d.remove(0).url)
                }
            });
            let url = raw.as_deref().map(apply_cdn);
            (url, raw, data.quality)
        }
        Err(e) => {
            eprintln!(
                "[play_url] MP4 兜底失败 bvid={} cid={} qn={qn}: {e}",
                bvid.as_str(),
                cid.get()
            );
            (None, None, 0)
        }
    }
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
            } else {
                eprintln!(
                    "[play_url] DASH 无流数据 bvid={} cid={} qn={qn}",
                    bvid.as_str(),
                    cid.get()
                );
            }
        }
        Err(e) => {
            eprintln!(
                "[play_url] DASH 拉流失败 bvid={} cid={} qn={qn}: {e}",
                bvid.as_str(),
                cid.get()
            );
        }
    }
    // MP4 兜底：DASH 双流任一缺失（无 DASH/音频流）时提供单文件直链
    let (mp4, raw_mp4, mp4_qn) = fetch_mp4_url(service, bvid, cid.get(), qn).await;
    stream.mp4 = mp4;
    stream.raw_mp4 = raw_mp4;
    if stream.actual_qn == 0 {
        stream.actual_qn = mp4_qn;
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
        let params = VideoLikeParams::from_bvid(bvid, if like { 1 } else { 0 })
            .map_err(|e| e.to_string())?;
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
