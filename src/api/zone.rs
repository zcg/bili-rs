//! 分区排行榜的客户端调用层：`bpi-rs::video_ranking::ranking_list` →
//! [`crate::model::FeedItem`]。
//!
//! **为什么这层只做"调库 + 映射"，不自己发 HTTP**：分区端点的存活状态、字段
//! 定义、rid 号表全在 bpi-rs 里（见 `video_ranking/mod.rs` 的端点存活表）。
//! 客户端只负责把库的结构体转成本项目的 UI 模型，两边职责不混。
//!
//! ⚠️ **调用纪律**：`Service::block_on` 同步阻塞，调用点必须在后台线程
//! （窗口组件里走 `cx.spawn_background`）。

use bpi_rs::video_ranking::VideoRankingListParams;
use bpi_rs::video_ranking::params::VideoRankingType;
use bpi_rs::video_ranking::ranking::RankingVideoItem;

use super::Service;
use crate::core::diag::diag;
use crate::model::FeedItem;

/// B站新版一级分区（`ranking/v2` 的 `rid`）——转发自 bpi-rs 的
/// [`bpi_rs::video_ranking::ZONES`]，客户端不另存一份（见模块文档里
/// "两套 rid 不能混"的说明）。
pub use bpi_rs::video_ranking::{RankingZone, ZONES};

/// 分区名（未知 rid 返回 `"分区"`）。转发 [`RankingZone::name_of`]。
///
/// ⚠️ **`rid = 0` 特判成「全站」**：实测 `/x/web-interface/ranking/v2?rid=0`
/// 有效（返回 100 条），它是侧栏第一项。但 `ZONES` 表里没有这一格（它不是
/// "某个分区"），所以 `name_of(0)` 会落到兜底返回 `"分区"`——那会让「全站」
/// 的错误文案显示成"分区「分区」加载失败"。
pub fn zone_name(rid: u32) -> &'static str {
    if rid == 0 {
        return "全站";
    }
    RankingZone::name_of(rid)
}

/// ❌ **已删除的旧分区表**（`api::video::{REGIONS, region_feed, region_name}`）
///
/// 保留在这里只为记录"我们曾经踩过什么"，**不要照抄**。2026-10-07 从
/// `api::video.rs` 删除，原因就是它不能按分区取内容（见模块文档）。
///
/// 旧表长这样（`rid` 是 B站**投稿**的旧 tid，与 [`ZONES`] 的新版号不是一套）：
///
/// ```text
/// rid=0 全部分区   rid=1 动画      rid=3 音乐      rid=4 游戏
/// rid=5 娱乐       rid=36 科技     rid=13 番剧     rid=188 国创相关
/// rid=167 纪录片   rid=23 电影     rid=11 电视剧   rid=202 资讯
/// rid=119 鬼畜     rid=155 时尚    rid=160 日常    rid=211 动物圈
/// rid=217 养殖     rid=76 运动     rid=75 汽车     rid=224 家居
/// rid=231 DIY      rid=192 绘画    rid=171 摄影    rid=136 影视
/// rid=19 MUGEN
/// ```
///
/// 实测（`newlist?rid=`，带真实登录态）：
///
/// | rid | 结果 |
/// |---|---|
/// | 0 | ✅ 正常，`page.count` ≈ 636 万 |
/// | 13 | 返回的 `tname` 是「官方延伸/资讯」= 番剧的**二级**分区，`page.count=0` |
/// | 36 | 返回「人文历史/社科·法律·心理」= 科技的二级分区，`page.count=0` |
/// | 119 | 返回「鬼畜剧场/鬼畜调教」= 鬼畜的二级分区，`page.count=0` |
/// | 1 | ❌ 返回「特摄/综合/同人·手书」——**不是**动画的子区 |
/// | 217 / 76 / 224 | ❌ `archives` 空数组 |
///
/// 另外，社区文档证实 `76 饮食制作`、`224 汽车文化`、`75 动物圈` 等早已
/// 「已下线 / 重定向」——B站迁到二级分区体系后这批 rid 就废了。
///
/// **结论**：`rid=0` 那条路还能用（所以端点还留在 bpi-rs 里），但它不是分区
/// 浏览。分区浏览一律走 [`zone_feed`]。

/// 拉一个分区的排行榜（100 条，实测恒定），映射成首页卡片。
///
/// **匿名可用、不需要 WBI 签名**，实测 2026-10-07：14 个 rid 全部 `code=0`
/// / 100 条（带 Cookie、无 Referer 也一样）。
///
/// ⚠️ **没有分页参数**：一次就是 100 条（约 5~6 屏）。再调一次拿到的还是同一批
/// —— 榜单是固定的 100 名，不是时间序。所以调用点（`app.rs::spawn_feed`）
/// **不参与触底分页**，否则会滚到底就无限重拉同一批（每次一次网络 + 100 次
/// 封面解码）。
///
/// 失败返回可直接展示的中文原因。
pub fn zone_feed(rid: u32) -> Result<Vec<FeedItem>, String> {
    let service = Service::get();
    let params = VideoRankingListParams::new()
        .with_rid(rid)
        .map_err(|e| format!("分区「{}」参数无效：{e}", zone_name(rid)))?
        .with_type(VideoRankingType::All);
    let out = service.block_on(async {
        service
            .client()
            .video_ranking()
            .ranking_list(params)
            .await
    });
    match out {
        Ok(data) => {
            let items: Vec<FeedItem> = data.list.iter().filter_map(feed_item).collect();
            diag(format!(
                "[zone] 分区「{}」(rid={rid}) 取回 {}/{} 条",
                zone_name(rid),
                items.len(),
                data.list.len()
            ));
            Ok(items)
        }
        Err(e) => {
            diag(format!("[zone] 分区「{}」(rid={rid}) 失败：{e}", zone_name(rid)));
            Err(super::friendly(&e, &format!("分区「{}」加载失败", zone_name(rid))))
        }
    }
}

/// `ranking/v2` 的一条 → [`FeedItem`]。
///
/// **不复用 `From<RcmdItem>`**：那是首页推荐专用的（`reason` 来自
/// `rcmd_reason.content`，本接口没有这个字段）。两处混用会出现"改推荐流解析
/// 顺手弄坏分区页"，这是 `feed_item_from_newlist` 文档里已经踩过的坑。
///
/// `title` 里的 `<em class="keyword">` 高亮标签在这里剥掉：B站搜索/排行接口
/// 会把命中的关键词包成标签，直接显示会让标题里冒出字面量 HTML。
pub(crate) fn feed_item(item: &RankingVideoItem) -> Option<FeedItem> {
    let bvid = item.bvid.trim();
    if bvid.is_empty() {
        return None;
    }
    Some(FeedItem {
        bvid: bvid.to_string(),
        title: strip_keyword_tags(&item.title),
        cover: item.pic.clone(),
        duration_secs: item.duration.max(0) as u64,
        up_name: item.owner.name.clone(),
        view: item.stat.view.max(0) as u64,
        danmaku: item.stat.danmaku.max(0) as u64,
        // 排行榜没有"推荐理由"，用二级分区名当角标——比留空更有信息量
        // （用户截图里 PiliNara 的分区页也没这层，但我们的卡片本来就有
        // `reason` 这个位置，空着反而像缺了东西）。
        reason: Some(item.tnamev2.clone().or(Some(item.tname.clone())).unwrap_or_default()),
    })
}

/// 剥掉标题里的高亮标签（`<em class="keyword">词</em>` → `词`）。
///
/// **为什么需要**：本库用到的排行/搜索接口都对关键词做了高亮包装。原实现直接
/// 塞进 `kit::text_block`，WinUI 会把 `<em ...>` 当字面量文本显示出来 ——
/// 用户看到的是「【春物语】<em class="keyword">我的婚后生活</em>果然有问题」。
///
/// 顺带把 `&amp;` / `&lt;` 这类实体反转义：B站有时会转义标题里的尖括号，
/// 不处理的话「C++ 指针 & 引用」这类标题会显示成 `C++ 指针 &amp; 引用`。
///
/// ⚠️ 这是**针对 B站已知输出形态**的定向处理，不是通用 HTML 解析器：
/// 只认 `<em class="keyword">` 与 `</em>`，其余标签一律保留（宁可多显示几个
/// 尖括号，也不要把用户标题里的 `<3` 这种表情/用法吃掉）。
pub(crate) fn strip_keyword_tags(title: &str) -> String {
    const OPEN: &str = "<em class=\"keyword\">";
    const CLOSE: &str = "</em>";
    // 早退条件必须**同时**看尖括号与 `&`：只有 `<` 时实体不可能存在（没有
    // `&` 就无从转义），但只有 `&` 时可能有 —— 服务端会把标题里的 `&` 转义成
    // `&amp;`，那种标题一个尖括号都没有。原先只判 `contains('<')`，
    // 于是「C++ &amp; 引用」直接原样返回，用户看到字面量 `&amp;`。
    if !title.contains('<') && !title.contains('&') {
        return title.to_string();
    }
    let mut out = String::with_capacity(title.len());
    let mut rest = title;
    // 反复剥离：一条标题里可能出现多个高亮片段
    while let Some(start) = rest.find(OPEN) {
        out.push_str(&rest[..start]);
        rest = &rest[start + OPEN.len()..];
        match rest.find(CLOSE) {
            Some(end) => {
                out.push_str(&rest[..end]);
                rest = &rest[end + CLOSE.len()..];
            }
            None => {
                // 只有开标签没有闭标签（服务端截断）：剩余部分原样保留后收工，
                // 不能把标签自己吐出去让用户看到 `<em class="keyword">`
                out.push_str(rest);
                rest = "";
                break;
            }
        }
    }
    out.push_str(rest);
    // 实体反转义：只处理这四个高频的，其余（`&nbsp;` 之类）留着，
    // 免得把纯文本里的 `&` 误伤成 `&amp;` 的反向。
    out.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 高亮标签必须被剥掉，且**不能**误伤标题里的普通尖括号。
    #[test]
    fn strips_keyword_highlight_only() {
        assert_eq!(
            strip_keyword_tags("<em class=\"keyword\">我的婚后生活</em>果然有问题"),
            "我的婚后生活果然有问题"
        );
        // 一条标题里多个高亮片段
        assert_eq!(
            strip_keyword_tags("a<em class=\"keyword\">b</em>c<em class=\"keyword\">d</em>e"),
            "abcde"
        );
        // 没有标签时原样返回（不能让每个标题都过一遍分配）
        assert_eq!(strip_keyword_tags("普通标题"), "普通标题");
        // **非高亮的尖括号必须保留**：`C++ 的 <T>` 与颜文字 `<3` 都很常见，
        // 一个"看到尖括号就剥"的实现会把它们吃掉
        assert_eq!(strip_keyword_tags("<T> 与 <3"), "<T> 与 <3");
    }

    /// 截断的高亮（只有开标签）不能把标签本身吐给用户看。
    #[test]
    fn unterminated_highlight_does_not_leak_the_tag() {
        let got = strip_keyword_tags("前缀<em class=\"keyword\">被截断");
        assert!(!got.contains("<em"), "开标签泄漏到用户可见文本：{got}");
        assert!(got.contains("被截断"));
    }

    /// 实体反转义：只处理四个高频的，`&` 本身不能被误伤。
    #[test]
    fn unescapes_only_frequent_entities() {
        assert_eq!(strip_keyword_tags("C++ &amp; 引用"), "C++ & 引用");
        assert_eq!(strip_keyword_tags("&lt;tag&gt;"), "<tag>");
        // 已经是裸 & 的（没被服务端转义）不能变成 &amp;
        assert_eq!(strip_keyword_tags("AT&T 与 X&Y"), "AT&T 与 X&Y");
    }
}