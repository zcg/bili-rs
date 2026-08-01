//! 视频服务：首页推荐流分页 + 视频详情

use std::time::{Duration, Instant};

use bpi_rs::danmaku::danmaku_xml::DanmakuXmlListParams;
use bpi_rs::video::params::{
    VideoDescParams, VideoHomepageRecommendationsParams, VideoPlayUrlParams,
    VideoRelatedParams, VideoViewParams,
};
use bpi_rs::ids::{Bvid, Cid};
use erika::danmaku::{DanmakuColor, DanmakuItem, DanmakuMode, DanmakuTimeline};

use crate::cdn::{self, CDN};
use crate::model::{FeedItem, PageModel, RelatedItem, VideoDetailModel};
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

        // 播放地址（第一 P，MP4 直链，优先请求 1080P）
        let (play_url, raw_play_url, qualities, current_qn) = if let Some(first) = pages.first() {
            fetch_play_url(service, &bvid, first.cid, 80).await
        } else {
            (None, None, Vec::new(), 0)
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
            play_url,
            raw_play_url,
            qualities,
            current_qn,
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

/// 按 qn 拉取播放地址，返回 (CDN替换URL, 原始URL, 可用画质列表, 实际 qn)
async fn fetch_play_url(
    service: &Service,
    bvid: &Bvid,
    cid: u64,
    qn: u64,
) -> (Option<String>, Option<String>, Vec<(u64, String)>, u64) {
    let cid = match Cid::new(cid) {
        Ok(c) => c,
        Err(_) => return (None, None, Vec::new(), 0),
    };
    let params = VideoPlayUrlParams::from_bvid(bvid.clone(), cid).quality(qn);
    match service
        .client()
        .video()
        .play_url(params)
        .await
    {
        Ok(data) => {
            let raw = data.durl.and_then(|mut d| {
                if d.is_empty() {
                    None
                } else {
                    Some(d.remove(0).url)
                }
            });
            let url = raw.as_deref().map(apply_cdn);
            let qualities = data
                .accept_quality
                .into_iter()
                .zip(data.accept_description)
                .collect();
            (url, raw, qualities, data.quality)
        }
        Err(_) => (None, None, Vec::new(), 0),
    }
}

/// 切换画质：重新拉取指定 qn 的播放地址
pub fn play_url_for_qn(
    bvid: &str,
    cid: u64,
    qn: u64,
) -> Result<(Option<String>, Option<String>, u64), String> {
    let service = Service::get();
    service.block_on(async {
        let bvid: Bvid = bvid.parse().map_err(|e: bpi_rs::BpiError| e.to_string())?;
        let (url, raw, _, actual) = fetch_play_url(service, &bvid, cid, qn).await;
        Ok((url, raw, actual))
    })
}

/// 构造非零 Cid（数值校验）
fn first_cid(cid: u64) -> Result<Cid, String> {
    Cid::new(cid).map_err(|e| e.to_string())
}

/// 播放 URL 预探测（HEAD，后台执行）：可连接性快速验证，
/// 避免 Erika open 时网络卡死 UI 线程。3s 超时快速判定，
/// 缩短"点击播放 → 开始播放"的等待
pub fn probe_url(url: &str) -> Result<(), String> {
    let service = Service::get();
    service.block_on(async {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(3))
            .build()
            .map_err(|e| e.to_string())?;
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
                strip_bw(&u.to_string())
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

/// 对单个 CDN 测速：下载样本视频流（最多 8MB / 15s），返回 MB/s
/// 参考 PiliPlus：使用 DASH 视频流（dash baseUrl）测速——dash 走 CDN 优化节点，
/// 速度更能反映真实 CDN 带宽（MP4 durl 直链会被限速/防盗链影响）
pub fn cdn_speed_test(cdn: &CDN) -> Result<f64, String> {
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
