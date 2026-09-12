//! 视频服务：首页推荐流分页 + 视频详情

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use bpi_rs::danmaku::danmaku_xml::DanmakuXmlListParams;
use bpi_rs::danmaku::DanmakuViewParams;
use bpi_rs::search::{
    SearchArticleParams, SearchBangumiParams, SearchBiliUserParams, SearchLiveRoomParams,
    SearchMovieParams, SearchVideoParams,
};
use bpi_rs::video::params::{
    VideoDescParams, VideoHomepageRecommendationsParams, VideoOnlineTotalParams,
    VideoPlayerInfoParams, VideoPlayUrlParams, VideoRelatedParams, VideoViewParams, VideoId,
};
use bpi_rs::historytoview::HistoryListParams;
use bpi_rs::video::{SubtitleParams, VideoCoinParams, VideoFavoriteParams, VideoLikeParams, VideoRelationParams};
use bpi_rs::ids::{Bvid, Cid, Mid};
use erika::danmaku::{DanmakuColor, DanmakuItem, DanmakuMode, DanmakuTimeline};

use crate::api::cdn::{self, Cdn};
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
    if crate::prefs::feed_mode::mode_u8() == 1 {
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
            Ok(v) => crate::core::diag::diag(format!(
                "[app-feed] OK keys={:?} items={}",
                v.as_object().map(|o| o.keys().cloned().collect::<Vec<_>>()).unwrap_or_default(),
                v["items"].as_array().map(|a| a.len()).unwrap_or(0),
            )),
            Err(e) => crate::core::diag::diag(format!("[app-feed] ERR: {e}")),
        }
        result.map_err(|e| e.to_string())
    })
}

/// APP 推荐流卡片 → FeedItem。app 接口只给 aid（param），本地转 bvid；
/// 播放量/弹幕是文本格式（"7.8万"/"545"），放 reason 展示。
pub fn app_feed_items(payload: &serde_json::Value) -> Vec<FeedItem> {
    let mut out = Vec::new();
    let Some(items) = payload["items"].as_array() else {
        crate::core::diag::diag("[sb-app] items 不存在");
        return out;
    };
    crate::core::diag::diag(format!("[sb-app] APP 推荐流返回 {} 条", items.len()));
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
    crate::core::diag::diag(format!("[sb-app] 解析出 {} 个视频卡片", out.len()));
    out
}

/// aid → BV 号（PiliPlus `IdUtils.av2bv` 忠实移植）。
///
/// 2023-07 起的新算法：`(MAX_AID|aid) ^ XOR_CODE` 后按 base58 **从低位到
/// 高位自右向左**填充模板，再做 swap(3,9)、swap(4,7) 位置置换。三要素
/// 缺一不可——旧实现（老版字母表 fZodR… + 手写乱序 POSITIONS）生成的
/// 字符串不是合法 bvid（非 BV1 开头、含空格），view 接口根本不会发出，
/// APP 推荐卡片点开即黑屏。
fn aid_to_bvid(aid: u64) -> String {
    const XOR_CODE: u64 = 23442827791579;
    const MAX_AID: u64 = 1 << 51;
    const BASE: u64 = 58;
    // 新版字母表（2023-07 与 XOR_CODE 同步更换；老版 fZodR… 已失效）
    const ALPHABET: &[u8; 58] = b"FcwAPNKTMug3GV5Lj7EJnHpWsx4tb8haYeviqBz6rkCy12mUSDQX9RdoZf";
    let mut bytes = *b"BV1000000000"; // B,V,1 + 9 个数字位 = 12 字符
    let mut tmp = (MAX_AID | aid) ^ XOR_CODE;
    let mut i = bytes.len() - 1;
    while tmp > 0 {
        bytes[i] = ALPHABET[(tmp % BASE) as usize];
        i -= 1;
        tmp /= BASE;
    }
    bytes.swap(3, 9);
    bytes.swap(4, 7);
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aid_to_bvid_matches_real_pairs() {
        // 真实对照：aid=2 是 B 站现存最早的视频之一，bvid 经 B 站页面核验
        assert_eq!(aid_to_bvid(2), "BV1xx411c7mD");
        // 另一对真实视频（bvid 页面 200 核验 + bv2av 反算一致）
        assert_eq!(aid_to_bvid(80_433_022), "BV1GJ411x7h7");
    }

    #[test]
    fn pcdn_host_detection() {
        // 官方 mirror → Mirror；区域节点（cn-*）→ Official 非 PCDN
        assert_eq!(
            classify_source("https://upos-sz-mirrorali.bilivideo.com/upgcxcode/00/xx/v.m4s?e=1"),
            SourceClass::Mirror
        );
        assert_eq!(
            classify_source("https://cn-sh-fx-017-012.bilivideo.com/upgcxcode/00/xx/v.m4s"),
            SourceClass::Official
        );
        // 油猴「屏蔽视频pcdn地址」明确屏蔽的两类：mcdn / edge.* 杂牌域名
        assert_eq!(
            classify_source(
                "https://xy221x191x8x123.mcdn.bilivideo.com:4483/upgcxcode/00/xx/v.m4s"
            ),
            SourceClass::Pcdn
        );
        assert_eq!(
            classify_source(
                "https://b-baaa1fw9am30r3c4bcjn1j3j7sxb.edge.mountaintoys.cn:4483/upgcxcode/00/xx/v.m4s"
            ),
            SourceClass::Pcdn
        );
        // 扩充特征：p2p 节点 / 非标端口 / os=mcdn 参数
        assert_eq!(
            classify_source("https://upos-sz-p2pfast.bilivideo.com/upgcxcode/00/xx/v.m4s"),
            SourceClass::Pcdn
        );
        assert_eq!(
            classify_source("https://182.44.11.5:4483/upgcxcode/00/xx/v.m4s"),
            SourceClass::Pcdn
        );
        assert_eq!(
            classify_source(
                "https://upos-sz-mirrorali.bilivideo.com/upgcxcode/00/xx/v.m4s?os=mcdn&e=1"
            ),
            SourceClass::Pcdn
        );
        // bilibili-accelerator 黑名单：裸 P2P 厂商子域（无 edge. 前缀、标准端口）
        assert_eq!(
            classify_source(
                "https://b-9f3k2.mountaintoys.cn/upgcxcode/00/xx/v.m4s"
            ),
            SourceClass::Pcdn
        );
        assert_eq!(
            classify_source("https://cdn7.szbdyd.com/upgcxcode/00/xx/v.m4s"),
            SourceClass::Pcdn
        );
        // 伪装官方 mirror 的 P2P host（bilibili.com 域名但实为 P2P）
        assert_eq!(
            classify_source("https://upos-sz-mirror14b.bilivideo.com/upgcxcode/00/xx/v.m4s"),
            SourceClass::Pcdn
        );
        // 302 家宽 P2P 跳转节点
        assert_eq!(
            classify_source("https://upos-sz-mirror302b.bilivideo.com/upgcxcode/00/xx/v.m4s"),
            SourceClass::Pcdn
        );
        // 裸 IP host（mcdn 调度，标准端口无端口标注）
        assert_eq!(
            classify_source("https://182.44.11.5/upgcxcode/00/xx/v.m4s"),
            SourceClass::Pcdn
        );
        // 正常官方 mirror 不被误伤（域名含 b/数字组合不受 302/后缀规则影响）
        assert_eq!(
            classify_source("https://upos-sz-mirror08h.bilivideo.com/upgcxcode/00/xx/v.m4s"),
            SourceClass::Mirror
        );
    }

    #[test]
    fn tf_direct_uses_official_proxy() {
        // TF 直链（/v1/resource/）：镜像域名不服务该路径 → 任何模式都走
        // 官方代理转发（PiliPlus _proxyTf 同款）
        let tf = "https://182.44.11.5:4483/v1/resource/xx?e=1";
        let out = finish_video_url_with(tf, Some("upos-sz-mirror08h.bilivideo.com"));
        assert!(out.starts_with("https://proxy-tf-all-ws.bilivideo.com/?url="));
        assert!(out.contains("%2Fv1%2Fresource%2F"));
        // 音频同样走代理
        let out = finish_audio_url(tf);
        assert!(out.starts_with("https://proxy-tf-all-ws.bilivideo.com/?url="));
    }

    #[test]
    fn replace_mirror_host_rewrites_upgcxcode_and_clears_port() {
        let out = replace_mirror_host(
            "https://b-xxx.edge.mountaintoys.cn:4483/upgcxcode/00/xx/v.m4s?e=1&bw=84445",
            PCDN_FALLBACK_MIRROR,
        );
        assert!(out.starts_with(&format!("https://{PCDN_FALLBACK_MIRROR}/upgcxcode/")));
        assert!(!out.contains(":4483"));
        assert!(!out.contains("bw="));
        // TF 直链（/v1/resource/）不可替换：镜像域名不服务该路径，原样返回
        let tf = "https://182.44.11.5:4483/v1/resource/xx";
        assert_eq!(replace_mirror_host(tf, PCDN_FALLBACK_MIRROR), strip_bw(tf));
    }

    #[test]
    fn pick_audio_url_avoids_pcdn() {
        // 全候选皆 PCDN：兜底强制替换镜像 host（绝不 PCDN）
        let all_pcdn = vec![
            "https://b-xxx.edge.mountaintoys.cn:4483/upgcxcode/00/xx/a.m4s?e=1".to_string(),
        ];
        let out = pick_audio_url(&all_pcdn).unwrap();
        assert!(out.starts_with(&format!("https://{PCDN_FALLBACK_MIRROR}/")));
        // 有官方 mirror 候选时优先 mirror，且原样保留（音频不走镜像替换）
        let mixed = vec![
            "https://b-xxx.edge.mountaintoys.cn:4483/upgcxcode/00/xx/a.m4s".to_string(),
            "https://upos-sz-mirrorzos.bilivideo.com/upgcxcode/00/xx/a.m4s".to_string(),
        ];
        let out = pick_audio_url(&mixed).unwrap();
        assert!(out.starts_with("https://upos-sz-mirrorzos.bilivideo.com/"));
    }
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

/// `video_detail_inner` 返回的 `String` 错误是否值得重试。
///
/// 为什么需要这个判定：旧实现对 `Ok(Err(_))` **无条件**重试 3 次，每次 12s
/// 超时 + 1s backoff。对**永久性**错误（视频不存在 -404、无权限 -403、
/// 等级不足 -650、风控 -412/-352）来说，重试不可能成功，用户却要干等
/// 最坏 12×3+1×2 ≈ 38 秒才拿到"视频不存在"——比直接报错糟糕得多。
///
/// 内层错误已经被转成中文串（`video_detail_inner` 内部 `map_err` 掉了
/// `BpiError` 的具体类型），所以这里按**转写措辞**回判。措辞由
/// [`super::friendly`] 单点产生，判据集中在本函数，两处一起改才不会漂。
///
/// 反过来的口径也要守住：**未识别**的错误一律**不重试**。宁可少重试（用户
/// 立刻看到原因、可以手动再点一次），也不要多等 38 秒才看到同一个错误。
fn is_retryable_detail_error(msg: &str) -> bool {
    // 只有"这次不行、下次可能行"的种类：
    //   · 网络异常 —— ErrorCategory::Network / transport 层失败（DNS 抖动、
    //     握手失败），正是注释里说的那个场景；
    //   · 整体超时 —— 12s 没返回，多半是链路慢，重试有意义。
    //
    // **刻意不包含"请求失败 (code=N)"**（未识别错误的兜底措辞）：那个码很可能
    // 本身就是永久错误，只是 bpi-rs 没归类。分不清就不重试——用户立刻拿到
    // 具体错误码，比干等 38 秒好。
    const RETRYABLE: [&str; 2] = ["网络异常", "视频信息获取超时"];
    RETRYABLE.iter().any(|m| msg.contains(m))
}

/// 拉取视频详情（标题/UP主/统计/分P/简介/相关视频/播放地址）
/// 视频详情（含按偏好画质请求播放地址）。
///
/// `prefer_qn`：偏好画质代号（playback_pref）。PiliPlus `defaultVideoQa`
/// 同款策略——playurl **直接按偏好档请求**（服务端按账号权限/片源自动降级，
/// 返回 actual_qn 即实际生效档），一次选定不做二次切换。
pub fn video_detail(bvid: &str, prefer_qn: u64) -> Result<VideoDetailModel, String> {
    let service = Service::get();
    // **整体超时兜底 + 传输层失败自动重试**（2026-09-01：用户实测 DNS 抖动
    // / TCP 握手失败常是临时性的，单次直接"加载失败"误报多——bpi-rs 的
    // reqwest 客户端默认无超时无重试）。最多 3 次尝试，每次 12s 超时。
    // 只有可重试的错误才继续下一轮（见 is_retryable_detail_error）。
    const MAX_ATTEMPTS: u32 = 3;
    const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(12);
    const RETRY_BACKOFF: Duration = Duration::from_secs(1);
    for attempt in 1..=MAX_ATTEMPTS {
        let result = service.block_on(async {
            tokio::time::timeout(ATTEMPT_TIMEOUT, async {
                video_detail_inner(service, bvid, prefer_qn).await
            })
            .await
        });
        match result {
            Ok(Ok(model)) => return Ok(model),
            Ok(Err(e)) => {
                crate::core::diag::diag(format!(
                    "[detail] 失败 第{}次 bvid={bvid}: {e}",
                    attempt
                ));
                // 永久性错误（不存在/无权限/需登录/风控）：立刻返回，不重试
                if !is_retryable_detail_error(&e) {
                    crate::core::diag::diag(format!(
                        "[detail] 判定为不可重试错误，跳过剩余 {attempt}/{MAX_ATTEMPTS} 次尝试: bvid={bvid}"
                    ));
                    return Err(e);
                }
                if attempt < MAX_ATTEMPTS {
                    // 用 `tokio::time::sleep` 在共享 runtime 上睡，**不占调用
                    // 线程**。旧的 `std::thread::sleep` 会把调用线程按住 1s：
                    // 用户此时已经退出播放页/切走视频，这条重试链照样从头跑完
                    // （没人能取消它），白白占着一个工作线程。
                    service.block_on(tokio::time::sleep(RETRY_BACKOFF));
                    continue;
                }
                return Err(e);
            }
            Err(_) => {
                crate::core::diag::diag(format!(
                    "[detail] 整体超时 第{}次 bvid={bvid}（12s）",
                    attempt
                ));
                if attempt < MAX_ATTEMPTS {
                    service.block_on(tokio::time::sleep(RETRY_BACKOFF));
                    continue;
                }
                return Err("视频信息获取超时，请检查网络后重试".to_string());
            }
        }
    }
    unreachable!()
}

async fn video_detail_inner(
    service: &Service,
    bvid: &str,
    prefer_qn: u64,
) -> Result<VideoDetailModel, String> {
        let bvid: Bvid = bvid.parse().map_err(|e: bpi_rs::BpiError| e.to_string())?;
        crate::core::diag::diag(format!("[detail] view 开始 bvid={}", bvid.as_str()));
        let view = service
            .client()
            .video()
            .view(VideoViewParams::from_bvid(bvid.clone()))
            .await
            // 必须走 friendly，不能 `e.to_string()`：外层重试判定
            // （is_retryable_detail_error）是按**转写措辞**匹配的，
            // 透传的 `API错误 [-404]: ...` 既匹配不上"网络异常"，也会把
            // 网络抖动误判成不可重试。同时用户看到的也是中文原因而非技术串。
            .map_err(|e| super::friendly(&e, "视频详情加载失败"))?;
        crate::core::diag::diag(format!(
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
        crate::core::diag::diag("[detail] 四路并发开始（desc/related/play_url/online）");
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
                    fetch_play_stream(
                        service,
                        &bvid_ps,
                        first.cid,
                        crate::prefs::playback::resolve_request_qn(prefer_qn).max(16),
                        None,
                    )
                    .await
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
        crate::core::diag::diag(format!(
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
        // 服务端进度（B站「看到一半」，跨设备续播）：历史接口查本 bvid 的
        // 最近进度（未登录/无记录/进度 ≤10s → None）。+1 次轻量请求换
        // 跨设备续播；本地进度与此值取 max 后作为续播位置。
        //
        // **未登录直接跳过**：`history_list` 需要 SESSDATA/csrf，未登录时这次
        // 请求 100% 失败（`.ok()?` 把错误吞掉），却要先付一个完整 RTT + 解析
        // 20 条历史的代价——而且它在外层重试循环里，最坏白付 3 次。
        // 游客是这个客户端最常见的状态（不登录也能看视频），所以这条"必败
        // 请求"的命中率很高，值得在发请求之前就判掉。
        let server_progress_secs = async {
            if !crate::api::auth::is_logged_in() {
                return None;
            }
            let params = HistoryListParams::new().with_page_size(20).ok()?;
            let data = service
                .client()
                .historytoview()
                .history_list(params)
                .await
                .ok()?;
            data.list
                .into_iter()
                .find(|i| {
                    i.history.bvid.as_deref() == Some(view.bvid.as_str()) && i.progress > 10
                })
                .map(|i| i.progress as u64)
        }
        .await;
        Ok(VideoDetailModel {
            server_progress_secs,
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
///
/// 判定链已抽到 [`super::friendly`]（fav / up / comment / live 共用同一套
/// 口径，避免"播放错误讲人话、收藏错误透传技术串"的双标）。本函数只保留
/// **对外行为契约**：签名 `fn(&BpiError, &str) -> String` 与输出格式
/// `"{prefix}：{中文原因}"` 不变（`window/player.rs` 直接消费）。
fn friendly_play_error(e: &bpi_rs::BpiError, prefix: &str) -> String {
    super::friendly(e, prefix)
}

/// MP4 直链请求：返回 (CDN替换URL, 原始URL, 实际 qn, 失败原因)。
///
/// 按 qn 拉取可播放流：一次 DASH 请求（fnval=16+fourk）取流与完整画质
/// 列表。**无 MP4 兜底**——本客户端只走 DASH 播放（用户明确要求不使用
/// MP4 直链）。DASH 双流任一缺失或请求失败时，`stream.error` 已记录原因
/// （缺失/失败），UI 据此展示提示。
///
/// DASH 视频流选择 avc1（H.264）：按服务端实际生效画质就近取档
/// （登录=1080P，游客=720P），音频取首个 mp4a 流；视频套用 CDN host
/// 替换 + 去 bw 限速，音频走官方直链（PCDN/MCDN 候选强制替换镜像 host，
/// 绝不 PCDN），同样去 bw。画质列表只在 DASH 模式才返回完整档位
/// （4K/1080P60/1080P/720P/480P/360P），MP4 模式永远只给两档。
/// `cdn_override`：镜像自动降级用——Some("default") 时忽略用户镜像偏好按
/// B站自动分配选路，仅影响本次拉取（None = 用户设置）。
async fn fetch_play_stream(
    service: &Service,
    bvid: &Bvid,
    cid: u64,
    qn: u64,
    cdn_override: Option<&str>,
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
                // ===================== 源选择策略（绝不 PCDN/MCDN） =====================
                // 候选 = base_url + 全部 backup_url（剔除 TF 直链 /v1/resource/），
                // 按源质量分级排序（合并油猴「屏蔽视频pcdn地址」「CDN 优选」
                // 「bilibili-accelerator」「CDN Switcher」四脚本与 PiliPlus
                // getCdnUrl 的规则；CDN Switcher 为全量替换型，其镜像替换
                // 语义已由镜像模式 + PCDN 兜底覆盖）：
                //   官方 mirror（upos-*/proxy-* + bilivideo/akamaized）>
                //   官方直链（cn- 区域节点等非 mirror 但非 PCDN）>
                //   PCDN/MCDN（mcdn / *.edge.* / p2p / 非标端口）——绝不直接使用。
                // 主源：
                //   1. 镜像模式（设置选了 ali/hw/08h…）→ host 统一替换为所选镜像；
                //   2. default / backup 模式 → 保持官方直链；候选全是 PCDN 时才
                //      强制替换为兜底镜像 host（upgcxcode 路径签名不绑 host，
                //      mirror 域名对 mcdn 路径同样 200，见 apply_cdn 文档）。
                // 自愈链：主源失败 → alt（次优候选，同样做绝不 PCDN 后处理）。
                let active_cdn = cdn_override
                    .map(cdn::find)
                    .unwrap_or_else(|| cdn::current());
                // 镜像熔断（会话级）：所选镜像 host 本会话已在换源中被跳过
                // ≥3 次（实测 08h 对部分视频/网络持续 Error）→ 本视频改用
                // 官方选路，不再每个视频都先撞一次死镜像。
                // **阈值取 3 而非 2**：2 次误杀率偏高——一次瞬时网络抖动 + 一次
                // seek 后的 open 失败就足以让用户"明明选了镜像却走官方直链"，
                // 用户会以为镜像设置失效。3 次仍远小于"每个视频都撞一次死镜像"
                // 的成本。仅本次拉取生效，设置页偏好不变；换源链仍会把该镜像
                // 排在健康源之后重试（熔断不等于永久拉黑）。
                let mirror_dead = !active_cdn.host.is_empty()
                    && host_errors_cell()
                        .lock()
                        .unwrap()
                        .get(active_cdn.host)
                        .copied()
                        .unwrap_or(0)
                        >= 3;
                if mirror_dead {
                    crate::core::diag::diag(format!(
                        "[play_url] 镜像 {} 本会话已失败多次 → 本视频改用官方选路",
                        active_cdn.host
                    ));
                }
                // 用户/降级指定的具体镜像（default/backup 时为 None → 走
                // "官方直链优先 + PCDN 兜底替换" 路径）
                let mirror_override: Option<&'static str> = (!active_cdn.host.is_empty()
                    && !mirror_dead)
                    .then_some(active_cdn.host);
                let prefer_backup = active_cdn.name == "backup" && cdn_override.is_none();
                let video_pick = dash
                    .video
                    .iter()
                    .filter(|s| !s.base_url.is_empty())
                    .filter_map(|s| {
                        let mut cands: Vec<String> = Vec::new();
                        if !s.base_url.contains("/v1/resource/") {
                            cands.push(s.base_url.clone());
                        }
                        cands.extend(
                            s.backup_url
                                .iter()
                                .filter(|u| !u.contains("/v1/resource/"))
                                .cloned(),
                        );
                        // 去重 + 截断：B 站对部分视频下发 5~10 条 backup_url，
                        // 其中不少与 base_url 或彼此完全相同。不去重的后果是
                        // ranked[1]（自愈备用）可能就等于 ranked[0]（主源），
                        // 随后被 `filter(|a| a != primary)` 丢掉 → 自愈链塌缩成
                        // 只剩一跳，主源一挂就"无源可换"（表现为暂停/停止播放）。
                        // 截断到 4 条：排序只取前 2，再多候选纯属浪费。
                        let mut seen = std::collections::HashSet::new();
                        cands.retain(|u| seen.insert(u.clone()));
                        cands.truncate(4);
                        // 该流至少有一个可播地址才参与择优；全 TF 流由下方兜底处理
                        (!cands.is_empty()).then_some((s, cands))
                    })
                    .max_by_key(|(s, _)| {
                        (
                            s.codecs.starts_with("avc1") && s.id <= stream.actual_qn,
                            s.codecs.starts_with("avc1"),
                            s.id,
                        )
                    });
                if let Some((_, cands)) = video_pick {
                    // 稳定排序：同类内保持 base 在 backup 前（backup 模式反之），
                    // backup 之间保持 API 下发顺序（idx 仅用于诊断判定）
                    let mut ranked: Vec<(SourceClass, u8, usize, String)> = cands
                        .iter()
                        .enumerate()
                        .map(|(i, u)| {
                            let mut rank = if i == 0 { 0u8 } else { 1u8 };
                            if prefer_backup {
                                rank = 1 - rank;
                            }
                            (classify_source(u), rank, i, u.clone())
                        })
                        .collect();
                    // 第三级排序键 = 会话级 host 失败分：与播放窗口候选链排序
                    // （`player_window` 构建 retry_sources 时同样用 host_error_score）
                    // 保持一致。此前两处口径不同——本处选主源时完全不看失败分，
                    // 于是"本会话刚失败过一次（未达熔断阈值）的镜像"仍会被选成主源，
                    // 用户需要再撞一次才知道它不可用。失败分一律为 0 时行为不变。
                    // **失败分必须先于 base/backup rank（2026-09-02）**：旧键序
                    // (class, rank, score) 下 base_url（rank 0）无论死过多少次都
                    // 压过健康 backup（rank 1）——镜像熔断后"改用官方选路"仍选中
                    // 同一死 host 作主源，Toast 宣称换源而实际没换（用户反馈
                    // "提示换了官方源还是播不出"的直接根源）。score 提前 → 本会话
                    // 死过的 host 在同类内沉到健康候选之后，主源真正避开它。
                    ranked.sort_by_key(|(class, rank, _, u)| {
                        (*class, host_error_score(u), *rank)
                    });
                    let (primary_class, _, primary_idx, primary_raw) = &ranked[0];
                    if *primary_class == SourceClass::Pcdn {
                        crate::core::diag::diag(
                            "[play_url] 全部候选均为 PCDN/MCDN → 主源强制替换镜像 host",
                        );
                    } else if *primary_idx != 0 {
                        crate::core::diag::diag(
                            "[play_url] base_url 为 PCDN/MCDN 节点 → 主源改用官方 backup 直链",
                        );
                    }
                    let primary = finish_video_url_with(primary_raw, mirror_override);
                    stream.dash_video = Some(primary.clone());
                    // 落盘时**只留 host + 路径前缀，去掉 query**。
                    //
                    // 排查镜像 QoS/签名失效类问题时确实需要知道"主源是谁"，所以
                    // 这条日志要保留；但完整直链的 query 里带着 B 站的播放签名
                    // （`deadline` 有效期内可被任何持有者复用），而
                    // `%TEMP%\bili-rs-diag.log` 同机任意进程都能读——等于把一段
                    // 短期凭据平铺在磁盘上。host + 路径足以回答"走的是镜像还是
                    // 官方、是不是 mcdn/PCDN 路径"，签名字段对排查没有增量。
                    crate::core::diag::diag(format!(
                        "[play_url] 主源: {}",
                        redact_url_for_log(&primary)
                    ));
                    // 自愈备用：次优候选**原样**（仅 strip_bw，不做镜像重写）。
                    // 镜像模式下主源已是用户镜像重写，备用再重写等于同一镜像
                    // 换参数——毫无多样性；B站原配直链才是真正的异源退路。
                    // 原样 PCDN 候选由播放窗口候选链的"PCDN 垫底"排序兜住。
                    stream.alt_video_url = ranked
                        .get(1)
                        .map(|(_, _, _, u)| strip_bw(u))
                        .filter(|a| a.as_str() != primary.as_str());
                    if let Some(alt) = stream.alt_video_url.clone() {
                        crate::core::diag::diag(format!(
                            "[play_url] 备用: {}",
                            redact_url_for_log(&alt)
                        ));
                    }
                }
                // 全 TF 直链流（/v1/resource/，镜像域名不服务该路径）或候选全被
                // 剔除：兜底取首条 base_url（PCDN 检测会替换镜像 host，TF 直链
                // 经官方代理转发；播放失败由自愈换源兜底）
                if stream.dash_video.is_none()
                    && let Some(s) = dash.video.iter().find(|s| !s.base_url.is_empty())
                {
                    stream.dash_video = Some(finish_video_url(&s.base_url));
                }
            // 音频流：音质最高优先。URL 选择移植 PiliPlus `VideoUtils.getCdnUrl`：
            // 候选 = base_url + 全部 backup_url，按"正常 mirror > 官方直链 >
            // PCDN/MCDN"择优（pick_audio_url）——避开 mcdn 边缘节点（如
            // `*.edge.mountaintoys.cn:4483`：HEAD 200 但并发 Range 支持差、偶发
            // 数据异常导致 avformat 解析失败）；音频沿用"官方直链、不替换 CDN
            // host"策略（与 PiliPlus 音频 disableAudioCDN 一致），仅当兜底也
            // 命中 PCDN 时强制替换镜像 host（绝不 PCDN，见 finish_audio_url）。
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
                        .map(|s| finish_audio_url(&s.base_url))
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
                .map(|u| finish_audio_url(&u))
                .find(|u| Some(u.as_str()) != audio_primary.as_deref());
            // DASH 双流任一缺失：记录原因，供 MP4 兜底仍失败时提示用户
            if stream.dash_video.is_none() || stream.dash_audio.is_none() {
                let missing = match (stream.dash_video.is_none(), stream.dash_audio.is_none()) {
                    (true, true) => "视频/音频流均缺失",
                    (true, false) => "视频流缺失",
                    (false, true) => "音频流缺失",
                    (false, false) => unreachable!("guard 已排除双流齐全"),
                };
                crate::core::diag::diag(format!(
                    "[play_url] DASH 不完整 bvid={} cid={} qn={qn}: {missing}",
                    bvid.as_str(),
                    cid.get()
                ));
                stream.error = Some(missing.to_string());
            }
            } else {
                crate::core::diag::diag(format!(
                    "[play_url] DASH 无流数据 bvid={} cid={} qn={qn}",
                    bvid.as_str(),
                    cid.get()
                ));
                stream.error = Some("DASH 未返回流数据".to_string());
            }
        }
        Err(e) => {
            let msg = friendly_play_error(&e, "DASH 拉流失败");
            crate::core::diag::diag(format!(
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
    play_stream_for_qn_with_cdn(bvid, cid, qn, None)
}

/// 指定 CDN 重拉播放流（镜像自动降级用）：cdn_override=Some("default") 时
/// 忽略用户镜像偏好按 B站自动分配选路。仅影响本次拉取，不改持久化设置。
pub fn play_stream_for_qn_with_cdn(
    bvid: &str,
    cid: u64,
    qn: u64,
    cdn_override: Option<&str>,
) -> Result<PlayStream, String> {
    let service = Service::get();
    service.block_on(async {
        let bvid: Bvid = bvid.parse().map_err(|e: bpi_rs::BpiError| e.to_string())?;
        Ok(fetch_play_stream(service, &bvid, cid, qn, cdn_override).await.0)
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

/// PCDN/MCDN 兜底镜像：default/backup 模式下候选全是 PCDN 时强制替换的
/// 目标 host。选 ali——「屏蔽PCDN/CDN 优选」两油猴脚本均以阿里云为默认/
/// 推荐，「CDN Switcher」中文环境默认同为 ali，实测普遍最快；且 mirror
/// 域名对 mcdn 的 upgcxcode 路径同样可用。海外用户手动选 aliov/alib
/// （已在 cdn::CDN_LIST），不按系统地区自动切——兜底仅在极端场景生效，
/// 不值得为此引入地区检测 API。
const PCDN_FALLBACK_MIRROR: &str = "upos-sz-mirrorali.bilivideo.com";

/// mcdn TF 直链官方代理（PiliPlus 同款策略）：`/v1/resource/` 直链仅
/// TF 节点提供、镜像域名不服务该路径，直接 GET 常 403；B站自家代理以
/// `?url=` 转发，是 TF-only 视频唯一可靠的播放通道。
const MCDN_TF_PROXY: &str = "proxy-tf-all-ws.bilivideo.com";

/// TF 直链判定（/v1/resource/ 路径，host 为 IP 或 mcdn 域名）
fn is_tf_direct(url: &str) -> bool {
    url.contains("/v1/resource/")
}

/// 把 TF 直链包装为官方代理转发地址（PiliPlus `_proxyTf` 同款）
fn wrap_tf_proxy(url: &str) -> String {
    let encoded = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("url", url)
        .finish();
    format!("https://{MCDN_TF_PROXY}/?{encoded}")
}

/// 候选源质量分级（绝不 PCDN 选源策略的核心，见 fetch_play_stream）。
/// Ord 序即优先级：Mirror > Official > Pcdn。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum SourceClass {
    /// 官方 mirror 域名：upos-*/proxy-* + bilivideo/akamaized + /upgcxcode/
    /// + 非 302（PiliPlus `_mirrorRegex`；Range 支持好、速度稳）
    Mirror,
    /// 官方直链：非 mirror 但也非 PCDN（区域节点 cn-*、bcache、302 跳转等）
    Official,
    /// PCDN/MCDN 边缘节点——**绝不直接使用**：连接慢、并发 Range 支持差、
    /// 周期性饥饿；仅替换镜像 host 后可用
    Pcdn,
}

/// 候选 URL 分级（参考油猴「屏蔽视频pcdn地址」PCDN_REGEX
/// `mcdn\.bilivideo|edge\.mountaintoys\.cn` + bilibili-accelerator 的
/// P2P 后缀/302/裸IP 黑名单 + PiliPlus mirror 正则，并按实测扩充）。
fn classify_source(url: &str) -> SourceClass {
    let parsed = url::Url::parse(url).ok();
    let host = parsed
        .as_ref()
        .and_then(|u| u.host_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if is_pcdn_host(parsed.as_ref(), &host) {
        return SourceClass::Pcdn;
    }
    let is_upgcxcode = url.contains("/upgcxcode/");
    // 正常 mirror：upos-*/proxy-* + bilivideo/akamaized + /upgcxcode/ + 非 302
    let is_mirror = is_upgcxcode
        && (host.starts_with("upos-") || host.starts_with("proxy-"))
        && (host.contains(".bilivideo.") || host.contains(".akamaized."))
        && !host.contains("302");
    if is_mirror {
        SourceClass::Mirror
    } else {
        SourceClass::Official
    }
}

/// 已知 P2P/PCDN 域名后缀（油猴 bilibili-accelerator 实测清单）。按后缀
/// 匹配——同一 PCDN 厂商会给每个会话发随机子域（`b-xxx.mountaintoys.cn`），
/// 不能只盯 `edge.` 前缀。
const PCDN_HOST_SUFFIXES: &[&str] = &[
    ".szbdyd.com",      // B站 P2P 调度域名
    ".mountaintoys.cn", // PCDN 边缘（edge.mountaintoys.cn 及裸子域）
    ".nexusedgeio.com", // PCDN 边缘
    ".ahdohpiechei.com", // PCDN 边缘
];
/// 伪装成官方 mirror 的 P2P host：域名是 bilivideo.com 但实为 P2P 节点
/// （bilibili-accelerator 实测；按 host 规则会被误判成正常 Mirror）。
const PCDN_HOST_EXACT: &[&str] = &["upos-sz-mirror14b.bilivideo.com"];

/// 裸 IP host（mcdn 调度下发的直链常用；upgcxcode 路径可换镜像域名）。
fn is_bare_ip_host(host: &str) -> bool {
    let mut parts = host.split('.');
    parts.clone().count() == 4
        && parts.all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

/// PCDN/MCDN host 判定（合并三脚本规则：屏蔽PCDN + CDN优选 +
/// bilibili-accelerator，并按实测扩充）。误伤面已核对：官方 mirror 全部
/// 走标准 443，域名无 mcdn/edge/p2p/302 字样、不落在 P2P 厂商后缀内。
/// 1. `mcdn`：B站 P2P 缓存节点（`xy-*.mcdn.bilivideo.com/.cn`、`cache.mcdn`）；
/// 2. `.edge.` / `edge.` 前缀：PCDN 边缘域名（实测 `*.edge.mountaintoys.cn`）；
/// 3. 已知 P2P 厂商后缀 + 伪装 mirror 的 P2P host（见上方两个清单）；
/// 4. `p2p`：P2P 加速节点（`upos-sz-p2pfast.bilivideo.com`）；
/// 5. `upos-*` 第一段 DNS label 含 `302`：302 跳转到家宽 P2P 节点
///    （bilibili-accelerator；PiliPlus mirror 正则同样排除 302）；
/// 6. 裸 IP host、非标端口（PCDN 常用 `:4483`）、`os=mcdn` 参数
///    （mcdn 调度直链，host 可能伪装成 IP/普通域名）。
fn is_pcdn_host(parsed: Option<&url::Url>, host: &str) -> bool {
    if host.contains("mcdn")
        || host.contains(".edge.")
        || host.starts_with("edge.")
        || host.contains("p2p")
    {
        return true;
    }
    if PCDN_HOST_SUFFIXES.iter().any(|s| host.ends_with(s))
        || PCDN_HOST_EXACT.contains(&host)
    {
        return true;
    }
    if host.starts_with("upos-")
        && host.split('.').next().is_some_and(|label| label.contains("302"))
    {
        return true;
    }
    if is_bare_ip_host(host) {
        return true;
    }
    if parsed.is_some_and(|u| u.query_pairs().any(|(k, v)| k == "os" && v == "mcdn")) {
        return true;
    }
    parsed.is_some_and(|u| u.port().is_some_and(|p| p != 80 && p != 443))
}

/// 候选 URL 是否为原始 PCDN/MCDN（未被镜像重写）。pub：播放窗口构建自愈
/// 候选链时据此把原始 PCDN 候选排到末位垫底。
/// 会话级 host 失败计分：自愈换源跳过某源（state=Error）时记一次。
/// 用途有二：① 候选链排序——错误多的 host 垫底（用户镜像死了 → 自动先试
/// 官方/兜底镜像，不再每个视频都先撞一次死源）；② 镜像熔断——用户所选
/// 镜像本会话失败 ≥2 次 → 该视频改用官方选路（见 fetch_play_stream）。
/// 进程级（不持久化）——下次启动给镜像"改过自新"的机会。
fn host_errors_cell() -> &'static std::sync::Mutex<std::collections::HashMap<String, u32>> {
    use std::sync::OnceLock;
    static CELL: OnceLock<std::sync::Mutex<std::collections::HashMap<String, u32>>> =
        OnceLock::new();
    CELL.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// 失败计分表的 key 上限。
///
/// 为什么需要：值早就有 99 的封顶，key 却**只增不减**。而按本文件
/// `PCDN_HOST_SUFFIXES` 的注释，PCDN 厂商"会给每个会话发随机子域"
/// （`b-xxx.mountaintoys.cn`）——长时间播放（一次几小时、边看边换视频）会
/// 持续把新 host 塞进这张表，进程常驻内存里堆一串**永远不会再被查一次**的
/// 死 key。
///
/// 为什么是"满时淘汰"而不是"按主域归并"：归并（`xxx.bilivideo.com` →
/// `bilivideo.com`）会把**不同镜像**的失败分混在一起（mirrorali 死过 2 次
/// 会让 mirrorhw 一起垫底），直接破坏这个计分表的用途——它要排的是"哪一个
/// host 不可用"，粒度必须是 host。淘汰则只损失"很久以前失败过的 host 少了
/// 一点权重"，不影响当下排序。
///
/// 淘汰策略说明：`HashMap` 没有顺序，这里不做 LRU（要额外维护一张时序表），
/// 用"满了就整体清空"——表本来就是**短窗口经验**，清空后几条新失败会迅速把
/// 当下真正有问题的 host 重新顶上去（而真正死了的镜像走的是独立的熔断计数，
/// 不在这张表里）。256 个 host ≈ 一整个会话见过的所有镜像/PCDN 子域量级。
const HOST_ERRORS_CAP: usize = 256;

/// 记一次 host 失败（url 取 host 计数；进程内累加，封顶防溢出）
pub fn note_host_error(url: &str) {
    let host = url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_default();
    if host.is_empty() {
        return;
    }
    let mut map = host_errors_cell().lock().unwrap();
    if map.len() >= HOST_ERRORS_CAP && !map.contains_key(&host) {
        // 见 HOST_ERRORS_CAP：满表整体清空，保住"当下有问题的 host"的排序质量
        crate::core::diag::diag(format!(
            "[play_url] host 失败计分表达到上限 {HOST_ERRORS_CAP}，清空重新累计"
        ));
        map.clear();
    }
    let e = map.entry(host).or_insert(0);
    *e = e.saturating_add(1).min(99);
}

/// 候选 URL 的 host 失败分（无记录 = 0）
pub fn host_error_score(url: &str) -> u32 {
    let host = url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_default();
    host_errors_cell().lock().unwrap().get(&host).copied().unwrap_or(0)
}

/// 把播放直链压成"可安全落盘的排查串"：保留 scheme + host + **路径前缀**，
/// 丢掉整个 query（签名/时效/token 参数全在那里）。
///
/// 路径前缀取到第三个 `/` 之后（如在 PCDN 无关的普通路径上退化为整条路径）：
/// `https://upos-sz-mirrorali.bilivideo.com/upgcxcode/12/34/` —— 这已经足够
/// 回答排查需要的全部问题（走的哪个 host、是不是 `/upgcxcode/`、
/// 是不是 `/v1/resource/` TF 直链），而签名再也没了。
///
/// 解析失败（罕见）时连 host 都给不出来，返回固定的占位串而不是原样输出——
/// 宁可少一条排查线索，也不把带签名的串写进磁盘。
fn redact_url_for_log(url: &str) -> String {
    let Ok(parsed) = url::Url::parse(url) else {
        return "<无法解析的 URL，已省略>".to_string();
    };
    let host = parsed.host_str().unwrap_or("?");
    let path = parsed.path();
    // 取路径前 3 段：/upgcxcode/12/34/xxxx.m4s → /upgcxcode/12/34/
    let mut prefix = String::new();
    let mut count = 0;
    for seg in path.split('/').filter(|s| !s.is_empty()) {
        prefix.push('/');
        prefix.push_str(seg);
        count += 1;
        if count >= 3 {
            break;
        }
    }
    if prefix.is_empty() {
        prefix.push('/');
    }
    format!("{host}{prefix}/…（已去除签名参数）")
}

pub fn is_pcdn_url(url: &str) -> bool {
    matches!(classify_source(url), SourceClass::Pcdn)
}

/// 把 `/upgcxcode/` 直链的 host 替换为指定 mirror 域名（清非标端口 + 去 bw）。
/// 非 upgcxcode 路径原样返回——mirror 域名只服务 upgcxcode 路径（TF 直链
/// `/v1/resource/` 不可替换）。
pub(crate) fn replace_mirror_host(url: &str, mirror_host: &str) -> String {
    if !url.contains("/upgcxcode/") {
        return strip_bw(url);
    }
    match url::Url::parse(url) {
        Ok(mut u) => {
            if u.set_host(Some(mirror_host)).is_ok() {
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

/// 应用所选 CDN：把 B站直链 host 替换为 mirror 域名（default/backup 不替换）。
///
/// 可替换范围：所有 `/upgcxcode/` 直链——**包括 mcdn 节点**
/// （`edge.mountaintoys.cn` 等）。实测验证：mirror 域名（如
/// upos-sz-mirrorali.bilivideo.com）对 mcdn 下发的 upgcxcode 路径同样返回
/// 200 + video/mp4 + Accept-Ranges（签名只覆盖 uparams 白名单，不绑定 host）。
/// 不替换 mcdn 会导致：切 CDN 形同虚设，永远播官方 mcdn 节点（连接慢、
/// open 卡数秒、周期性饥饿）。
pub fn apply_cdn(url: &str) -> String {
    let cdn = cdn::current();
    if cdn.host.is_empty() {
        return strip_bw(url);
    }
    replace_mirror_host(url, cdn.host)
}

/// 视频 URL 绝不 PCDN 后处理（主源/TF 兜底共用，读全局用户设置）：
/// - 镜像模式：host 统一替换为用户所选镜像（apply_cdn）；
/// - default/backup 模式：保持官方直链；仅当候选本身是 PCDN/MCDN 时强制
///   替换为兜底镜像（签名不绑 host，见 apply_cdn 文档）——油猴「CDN 优选」
///   脚本对 mcdn 同样是替换镜像域名，而非使用代理。
fn finish_video_url(url: &str) -> String {
    finish_video_url_with(url, None)
}

/// 带镜像覆盖的版本（镜像自动降级/指定镜像重拉时用）：mirror_host 为
/// Some 时忽略全局设置，强制替换为该镜像 host。TF 直链任何模式下都走
/// 官方代理转发（镜像域名不服务 /v1/resource/ 路径）。
fn finish_video_url_with(url: &str, mirror_host: Option<&str>) -> String {
    if is_tf_direct(url) {
        return wrap_tf_proxy(url);
    }
    if let Some(host) = mirror_host {
        return replace_mirror_host(url, host);
    }
    let cdn = cdn::current();
    if !cdn.host.is_empty() {
        return apply_cdn(url);
    }
    if is_pcdn_url(url) {
        return replace_mirror_host(url, PCDN_FALLBACK_MIRROR);
    }
    strip_bw(url)
}

/// 按所选 CDN 生成多源候选 URL：mirror 域名替换 host（保留 path+签名），
/// default/backup（host 为空）保持 B站原直链。供 player 构建无缝换 host
/// 候选列表（与 `apply_cdn` 共用同一替换逻辑，保证字节一致）。
pub(crate) fn cdn_candidate_url(base: &str, cdn_name: &str) -> String {
    let cdn = crate::api::cdn::find(cdn_name);
    if cdn.host.is_empty() {
        return base.to_string();
    }
    replace_mirror_host(base, cdn.host)
}

/// 音频 URL 绝不 PCDN 后处理：音频不走用户镜像（官方直链策略），仅当
/// 候选本身是 PCDN/MCDN 时强制替换为兜底镜像；TF 直链走官方代理转发。
fn finish_audio_url(url: &str) -> String {
    if is_tf_direct(url) {
        return wrap_tf_proxy(url);
    }
    if is_pcdn_url(url) {
        replace_mirror_host(url, PCDN_FALLBACK_MIRROR)
    } else {
        strip_bw(url)
    }
}

/// 自愈第三跳候选：把 upgcxcode 直链 host 换成 PCDN 兜底镜像。仅当重写后
/// 与原 URL 不同（原 host 不是兜底镜像、且路径可替换）才返回 Some——
/// 镜像模式下主源=用户镜像、备用=原始直链，这条提供真正异源的最后一跳
/// （用户所选镜像整体抽风时仍能落到可用节点）。
pub fn fallback_mirror_url(url: &str) -> Option<String> {
    let rewritten = replace_mirror_host(url, PCDN_FALLBACK_MIRROR);
    (rewritten != strip_bw(url)).then_some(rewritten)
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
/// 3. **mcdn TF 节点**（/v\d/resource 或 mcdn.bilivideo 域名）→ 最差兜底
///    （经官方代理 proxy-tf-all-ws 转发，直链常 403）；
/// 4. 全无 → 最后一个候选。
///
/// 绝不 PCDN：第 2-4 档命中 PCDN/MCDN（classify_source）时强制替换镜像
/// host（finish_audio_url）；区域节点 cn-* 等官方直链原样保留。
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
    mcdn_upgcxcode
        .or(mcdn_tf)
        .or(last)
        .map(|u| finish_audio_url(&u))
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
            // 未登录时这个接口返回 -101 / 412：转成"需要登录后重试"，
            // 播放页据此提示而不是把技术串塞给用户
            .map_err(|e| super::friendly(&e, "互动状态查询失败"))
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
            .map_err(|e| super::friendly(&e, "点赞失败"))?;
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
            .map_err(|e| super::friendly(&e, "投币失败"))?;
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
            .map_err(|e| super::friendly(&e, "弹幕发送失败"))?;
        Ok(())
    })
}

/// 上报视频观看进度到 B 站云端（`x/v2/history/report`）。
///
/// B 站历史记录是**账号云同步**的：客户端播放时不调用本接口上报，账号的
/// 历史记录里就不会出现这些视频 → 我的页"历史记录"永远看不到本客户端看过的
/// 内容。播放轮询每 15s 调用一次（播放中 + 位置 > 1s）。
///
/// 后台执行（fire-and-forget），失败静默——上报失败不影响播放，也不应
/// 阻塞 UI 线程（网络差时同步封装会把界面卡住）。未登录跳过（接口需要 csrf）。
///
/// **为什么用 `api::spawn_background` 而不是 `std::thread::spawn`**：
/// 本函数每 15s 被调用一次，1 小时就是 240 次；每次 `thread::spawn` 都要向
/// 内核申请一个线程（默认 1MB 栈 + 一次完整创建/退出），只为跑一个请求然后
/// 立刻死掉。共享 runtime 的 2 个工作线程本来就是为此存在的——直接 `spawn`
/// 一个 task 复用它们，零线程创建。
///
/// 注意 task 内部**直接 `await`，绝不能套 `block_on`**：`spawn` 出来的 task
/// 就跑在 runtime 工作线程上，在那里调 `block_on` 正是 [`Service`] 文档里
/// 禁止的嵌套（现在有兜底 runtime 不至于 panic，但会白白再起一个 runtime，
/// 而且异步函数里本来就能 `await`）。
pub fn report_watch_progress(aid: u64, cid: u64, progress_secs: u64) {
    if aid == 0 || cid == 0 {
        return;
    }
    if !crate::api::auth::is_logged_in() {
        return;
    }
    crate::api::spawn_background(async move {
        let service = Service::get();
        let Ok(params) = bpi_rs::video::VideoWatchProgressParams::new(aid, cid) else {
            return;
        };
        let params = params.progress(progress_secs);
        // 失败静默：进度上报是尽力而为，用户不需要知道某一次没上报成功
        let _ = service
            .client()
            .video()
            .report_watch_progress(params)
            .await;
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
            .map_err(|e| super::friendly(&e, "收藏失败"))?;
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
            .map_err(|e| super::friendly(&e, "关注操作失败"))?;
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
            .map_err(|e| super::friendly(&e, "关注状态查询失败"))?;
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

/// 测速专用 HTTP client（进程内复用）。
///
/// 测速对多个 CDN 串行执行，此前每个 CDN 都新建一个 client——等于每次都
/// 重建连接池，握手开销（TCP + TLS 各一次 RTT）被算进被测带宽里，低速
/// CDN 的排名因此失真，整体测速也更慢。复用单例后同 host 的连接可续用。
static SPEED_TEST_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

fn speed_test_client() -> &'static reqwest::Client {
    SPEED_TEST_CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(12))
            // 池化：测速虽然串行，但同一 host 的后续请求（重测、同 CDN
            // 多流）可复用连接，握手不再计入测量窗口。
            .pool_max_idle_per_host(4)
            .pool_idle_timeout(Duration::from_secs(90))
            .build()
            .expect("build speed test client")
    })
}

/// 对单个 CDN 测速：下载样本视频流（最多 8MB / 15s），返回 MB/s
/// 参考 PiliPlus：使用 DASH 视频流（dash baseUrl）测速——dash 走 CDN 优化节点，
/// 速度更能反映真实 CDN 带宽（MP4 durl 直链会被限速/防盗链影响）
/// CDN 测速结果：视频流 + 音频流各自的实际下载速度（MB/s）。
/// 音频流同样是播放关键路径（音频下载停滞 → 音频队列空 → 整个播放等待），
/// 故必须单独测，不能只看视频流——「视频快但音频被限速」的源同样不可用。
pub struct CdnSpeedTest {
    pub video_mbs: f64,
    pub audio_mbs: f64,
}

pub fn cdn_speed_test(cdn: &Cdn) -> Result<CdnSpeedTest, String> {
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
        let dash = data.dash.ok_or_else(|| "样本视频无 DASH 地址".to_string())?;
        let video_base = dash
            .video
            .into_iter()
            .filter(|s| !s.base_url.is_empty())
            .map(|s| s.base_url)
            .next();
        let audio_base = dash
            .audio
            .into_iter()
            .filter(|s| !s.base_url.is_empty())
            .map(|s| s.base_url)
            .next();

        // 2. 应用 CDN host（default/backup 直接测原地址）+ 去掉 bw 带宽限速参数
        //    （bw 不在 uparams 签名校验列表，删除不破坏签名；否则测速被 B站限速）
        let apply_cdn = |base: &str| -> String {
            let mut test_url = base.to_string();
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
            test_url
        };
        let video_url = video_base.as_deref().map(&apply_cdn);
        let audio_url = audio_base.as_deref().map(&apply_cdn);

        // 3. 视频流 + 音频流并行测速（音频也是关键路径，不能只看视频）
        let (video_mbs, audio_mbs) = tokio::join!(
            async {
                match &video_url {
                    Some(u) => measure_speed(u).await.unwrap_or(0.0),
                    None => 0.0,
                }
            },
            async {
                match &audio_url {
                    Some(u) => measure_speed(u).await.unwrap_or(0.0),
                    None => 0.0,
                }
            },
        );
        Ok(CdnSpeedTest { video_mbs, audio_mbs })
    })
}

/// 下载测速（Safari UA 对齐 PiliPlus，B站 CDN 对 Chrome UA 有限速）。
async fn measure_speed(test_url: &str) -> Result<f64, String> {
    let mut resp = speed_test_client()
        .get(test_url)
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

    // 测速上限：3MB 足够评估带宽（音频流本身小，配合并行测速整体可控）
    const MAX_BYTES: u64 = 3 * 1024 * 1024;
    const MAX_DURATION: Duration = Duration::from_secs(6);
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
}
