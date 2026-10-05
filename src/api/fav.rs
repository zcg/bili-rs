//! 收藏 / 云历史 / 稍后再看服务（bpi-rs fav + historytoview）
//!
//! 这些接口需要登录（BpiClient 已注入持久化 cookie）。未登录时 B站
//! 返回 412/-101 → 经 [`super::friendly`] 转写成中文提示（"需要登录后重试"），
//! 页面据此提示"需要登录"。
//!
//! 为什么统一走 `friendly` 而不是 `e.to_string()`：bpi-rs 的 `Display` 是开发者
//! 视角的（`API错误 [xxx]: ...`），透传给用户既看不懂、又丢掉了"该去登录"这类
//! 可操作信息——而本模块的注释一直承诺"未登录 → 页面提示需要登录"，旧代码里
//! 却连 412 / `requires_login()` 判定都没有，承诺一直是空的。

use bpi_rs::fav::{FavCreatedListParams, FavListDetailParams, FavResourceIdsParams};
use bpi_rs::historytoview::{HistoryListParams, ToViewAddParams};
use bpi_rs::ids::{Bvid, MediaId, Mid};

use crate::model::{FavFolderModel, FavVideoModel, HistoryItemModel, ToViewItemModel};
use super::Service;

/// 当前用户创建的收藏夹列表（未登录报错）
pub fn fav_folders(mid: u64) -> Result<Vec<FavFolderModel>, String> {
    let service = Service::get();
    service.block_on(async {
        let mid = Mid::new(mid).map_err(|e| super::friendly(&e, "收藏夹列表加载失败"))?;
        let params = FavCreatedListParams::new(mid);
        let data = service
            .client()
            .fav()
            .created_list(params)
            .await
            .map_err(|e| super::friendly(&e, "收藏夹列表加载失败"))?;
        Ok(data
            .list
            .into_iter()
            .map(|f| FavFolderModel {
                id: f.id,
                title: f.title,
                media_count: f.media_count,
            })
            .collect())
    })
}

/// **反查某个稿件被收藏在哪些收藏夹里**（返回命中的 media_id 列表）。
///
/// 为什么需要（用户反馈的交互问题）："已经收藏了，再点收藏按钮应该直接取消收藏，
/// 而不是又弹收藏夹面板让我选一个"。而取消收藏的接口 `delete_resources` 必须传
/// `media_id`（从**哪个**收藏夹移除），B 站的 relation 查询只给"是否已收藏"这个
/// 布尔值、不给位置 —— 没有这条反查就**无法**在按钮上直接取消。
///
/// ⚠️ 代价是**每个收藏夹一次请求**（`fav.resource_ids` 按 media_id 查，方向是
/// "这个夹里有什么"，不能反着问）。所以只在**已收藏**时调用一次、后台并发不了
/// 只能串行，收藏夹多时会有几秒延迟 —— 但它只影响"取消收藏"这一个动作，
/// 且期间按钮仍可点（拿不到就退回面板，见调用侧）。
///
/// 单个收藏夹查失败**不中断**整体：只记 diag 继续下一个 —— 一个夹无权访问不该
/// 让"这个视频在哪些夹里"整个查不出来。
pub fn folders_containing_aid(aid: u64, folder_ids: &[u64]) -> FavProbe {
    let service = Service::get();
    service.block_on(async {
        let mut hits = Vec::new();
        let mut failed = 0usize;
        for &mid in folder_ids {
            let Ok(media_id) = MediaId::new(mid) else {
                continue;
            };
            let params = FavResourceIdsParams::new(media_id);
            match service.client().fav().resource_ids(params).await {
                Ok(items) => {
                    // `FavResourceIdItem.id` 是**稿件 aid**、`type` 是资源类型
                    // （视频 = 2）。只认视频类型：同一个 aid 在"收藏的番剧"里也会
                    // 出现，但那不是本播放窗的收藏位置。
                    if items
                        .iter()
                        .any(|it| it.id == aid && it.type_name == 2)
                    {
                        hits.push(mid);
                    }
                }
                Err(e) => {
                    failed += 1;
                    crate::core::diag::diag(format!(
                        "[fav] 反查收藏夹 {mid} 失败，跳过: {e}"
                    ));
                }
            }
        }
        FavProbe { hits, failed }
    })
}

/// 反查收藏位置的结果。
///
/// 为什么不是 `Result<Vec<u64>, String>`：**函数体里没有任何返回 `Err` 的出口**
/// （单个夹失败只打点、继续下一个），所以旧签名那个错误通道从不触发。调用方
/// （`window/player.rs`）拿到 `Ok(vec![])` 时无法区分两种截然不同的局面：
///
/// - 查了 8 个夹，都没命中 → "这个视频不在收藏里"（正确结论）
/// - 8 个夹**全查失败**（风控 / 断网 / 登录态过期）→ 同样显示"不在收藏里"，
///   而真正的病因散在 8 行日志里、无法汇总
///
/// 后者会让"收藏按钮显示未收藏"这种**状态错误**被当成事实。带上 `failed` 计数
/// 后调用方至少能判断可信度（全失败时不该改用户的收藏状态）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FavProbe {
    /// 命中的收藏夹 id（顺序与入参一致）。
    pub hits: Vec<u64>,
    /// 查询失败的收藏夹数量。
    pub failed: usize,
}

impl FavProbe {
    /// 这次反查**是否可信**：至少成功查了一个夹。
    ///
    /// 夹列表为空（用户一个收藏夹都没有）也算可信 —— 那"未收藏"是真的。
    pub fn is_reliable(&self) -> bool {
        self.failed == 0 || !self.hits.is_empty()
    }
}

/// 收藏夹内视频列表（默认每页 20）
///
/// **注意**：本函数会**丢弃**没有 bvid 的收藏项（约 [52] 行的 `?` 短路）。
/// 收藏夹里可以放番剧/课程/直播回放等非稿件内容，它们没有 bvid、无法进
/// 视频播放页，所以只能跳过；最终**返回条数可能少于 `media_count`**。
/// 旧实现是彻底静默的（用户只会觉得"收藏夹少了几条"却毫无线索），现在
/// 每次丢弃都写一行 diag（见下面的 dropped 计数）。
pub fn fav_folder_videos(media_id: u64) -> Result<Vec<FavVideoModel>, String> {
    let service = Service::get();
    service.block_on(async {
        let media_id = MediaId::new(media_id)
            .map_err(|e| super::friendly(&e, "收藏夹内容加载失败"))?;
        let params = FavListDetailParams::new(media_id);
        let data = service
            .client()
            .fav()
            .list_detail(params)
            .await
            .map_err(|e| super::friendly(&e, "收藏夹内容加载失败"))?;
        let raw_len = data.medias.len();
        let items: Vec<FavVideoModel> = data
            .medias
            .into_iter()
            .filter_map(|m| {
                let bvid = m.bvid.clone().or(m.bv_id.clone())?;
                Some(FavVideoModel {
                    bvid,
                    title: m.title,
                    cover: m.cover,
                    up_name: m.upper.name,
                    duration_secs: m.duration,
                    view: m.cnt_info.play,
                })
            })
            .collect();
        // 接口返回 N 条、转换出 M 条（M<N）= 有非稿件内容被跳过。
        // 不改调用方签名（`Vec<FavVideoModel>` 是多处共用的契约），
        // 所以只落诊断——排查"收藏数对不上"时至少有一条线索。
        let dropped = raw_len.saturating_sub(items.len());
        if dropped > 0 {
            crate::core::diag::diag(format!(
                "[fav] 收藏夹 media_id={media_id} 返回 {raw_len} 条，其中 {dropped} 条无 bvid（番剧/课程等非稿件内容）已跳过"
            ));
        }
        Ok(items)
    })
}

/// 历史分页游标。
///
/// # 为什么是三元组而不是一个 `max`（实测故障的根因）
///
/// B 站 `x/web-interface/history/cursor` 的游标由响应里的 `cursor` 对象给出，
/// 它有**三个**字段，而下一页请求必须**把它们一起带回去**：
///
/// | 字段 | 含义 |
/// |---|---|
/// | `max` | 最后一项目标 id |
/// | `view_at` | 最后一项时间节点（时间戳） |
/// | `business` | 最后一项业务类型 |
///
/// 旧实现只回传 `max`（`history_list(max: Option<u64>)`），结果**服务端认不出
/// 有效游标，每次都返回第一页**。症状极其隐蔽：
///
/// ```text
/// [me-history] 请求加载更多：已有 18 条 游标=Some(117371926741945)
/// [me-history] 已发出请求，游标=Some(117371926741945)
/// [me-history] 追加完成：本页 18 条，加载后共 18 条，新游标=Some(117371926741945)
/// ```
///
/// 请求成功、无报错、返回满页、去重后一条不剩、游标原地不动 —— 于是**永远卡在
/// 第一页**，而界面上「加载更多」按钮照常显示，点了就是"加载一下没反应"。
/// （用户 2026-10-04 反馈："即便点了加载更多，它也是加载一下，没反应"。）
///
/// 一开始怀疑过三种别的原因，全部被日志排除：不是 `ME_HISTORY_CAP`（上限 3000，
/// 当时只有 18 条）、不是 `diag_trusted`（那是缓冲前沿的事，与此无关）、不是
/// `me_loading` 卡住（每次都正常回来）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HistoryCursor {
    /// 最后一项目标 id（对应请求参数 `max`）。
    pub max: u64,
    /// 最后一项时间节点（对应请求参数 `view_at`）。
    pub view_at: u64,
    /// 最后一项业务类型（对应请求参数 `business`）。留空表示不筛业务类型。
    pub business: String,
}

/// 客户端请求的历史页大小。**同时**用于"满页"判定 —— 见 [`HISTORY_PAGE_SIZE`]。
const HISTORY_PAGE_SIZE: u32 = 20;

/// `archive` = UGC 稿件（普通视频）。历史接口的 `business` 取值之一。
const BUSINESS_ARCHIVE: &str = "archive";

/// 云历史记录（只看 UGC 稿件：`business == "archive"` 且带 bvid）。
///
/// `cursor` 为上一页返回的游标（三个字段**必须一起传**，见 [`HistoryCursor`] 的
/// 文档）；第一页传 `None`。返回 `(条目列表, 下一页游标)`——`next` 为 `None`
/// 表示已到末尾。接口是游标分页（非页码），请求页大小 [`HISTORY_PAGE_SIZE`]。
pub fn history_list(cursor: Option<HistoryCursor>) -> Result<(Vec<HistoryItemModel>, Option<HistoryCursor>), String> {
    let service = Service::get();
    service.block_on(async {
        let mut params = HistoryListParams::new();
        // 游标按值取字段（`with_max` 收 `u64` 不是引用），所以先把"请求时的游标"
        // 留一份副本，供下面的"是否推进"比较用。
        let requested = cursor.as_ref().map(|c| (c.max, c.view_at, c.business.clone()));
        if let Some(c) = cursor {
            params = params.with_max(c.max).with_view_at(c.view_at);
            // `business` 在协议里是**过滤参数**（`bpi-rs` 的
            // `HistoryListParams::query_pairs` 把它拼成 `&business=`），而游标里
            // 这一项是"本页最后一条的类型"。两者语义不同，把游标字段直接当过滤
            // 用，等于给第 2 页起加了个类型过滤器：
            //
            // - 第 1 页最后一条是直播 → 第 2 页带 `business=live` → 服务端只回直播
            //   → 本地 archive 过滤后 0 条 → "一直加载但没有新内容"。
            //
            // 客户端要的**只有** archive（见函数文档），所以只有游标里确实是
            // archive 时才带——等于把既有筛选显式写进请求，行为与本地过滤一致，
            // 且不会把请求拐到别的业务类型上。非 archive 一律不带，让服务端继续
            // 返回混合页，游标才能跨类型推进。
            if c.business.trim() == BUSINESS_ARCHIVE {
                params = params
                    .with_raw_business(c.business.clone())
                    .map_err(|e| super::friendly(&e, "历史记录加载失败"))?;
            }
        }
        params = params
            .with_page_size(HISTORY_PAGE_SIZE)
            .map_err(|e| super::friendly(&e, "历史记录加载失败"))?;
        let data = service
            .client()
            .historytoview()
            .history_list(params)
            .await
            .map_err(|e| super::friendly(&e, "历史记录加载失败"))?;
        // 先取原始列表长度再消费：下一页判断必须基于**原始页**是否满页，
        // 而非 archive 过滤后的 items——某页全是直播/番剧历史时过滤结果为空，
        // 按 items 判空会把后续真正的视频历史误判成"已到末尾"。
        let raw_len = data.list.len();
        // 满页判据用**服务端回包里的 `cursor.ps`**（`bpi-rs` 已把它解析出来），
        // 而不是我们请求时写的 `HISTORY_PAGE_SIZE`。服务端一旦调整页大小，
        // 写死请求值会静默失真：调小 → 提前判"已到底"（少翻一页且无提示）；
        // 调大 → 永远判满页（空转到底）。`ps` 为 0 时退回请求值。
        let page_size = if data.cursor.ps > 0 {
            data.cursor.ps
        } else {
            HISTORY_PAGE_SIZE
        };
        let full_page = raw_len >= page_size as usize;
        let items: Vec<HistoryItemModel> = data
            .list
            .into_iter()
            .filter(|h| h.history.business == BUSINESS_ARCHIVE)
            .filter_map(|h| {
                let bvid = h.history.bvid.clone()?;
                Some(HistoryItemModel {
                    bvid,
                    title: h.title,
                    cover: h.cover.unwrap_or_default(),
                    up_name: h.author_name.unwrap_or_default(),
                    view_at: h.view_at,
                    progress_secs: h.progress.max(0) as u32,
                    duration_secs: h.duration.unwrap_or(0),
                })
            })
            .collect();
        // 下一页游标：把服务端回的 `cursor` **三个字段整个带走**（只带 `max` 会让
        // 服务端每页都返回第一页，见 [`HistoryCursor`] 的故障记录）。满页才有下一页。
        let returned = HistoryCursor {
            max: data.cursor.max,
            view_at: data.cursor.view_at,
            business: data.cursor.business.clone(),
        };
        let next = if full_page {
            // **游标必须真的推进**，否则一律视同到底。
            //
            // 为什么这条闸门是必需的：`full_page` 只说明"服务端给了满页数据"，不
            // 说明它给的是**新的**一页。服务端在游标失效/参数被纠正等情况下会重
            // 新返回第一页，而那同样是满 20 条 —— 于是 `next` 照常交出、界面照常
            // 请求下一页、拿回同一页。去重后列表长度不增长，触发底观察会**无限
            // 重复请求同一页**；两个调用方的上限守卫（按列表长度判）也兜不住，
            // 因为长度根本不长。
            //
            // 判据用整个三元组而不是只比 `max`：只比一个字段时，理论上还存在
            // `max` 相同而 `view_at`/`business` 不同的情况，那种页虽然是新的，
            // 却会被误判成"没推进"而提前停止。
            match requested.as_ref() {
                Some((max, view_at, business))
                    if *max == returned.max
                        && *view_at == returned.view_at
                        && *business == returned.business =>
                {
                    crate::core::diag::diag(format!(
                        "[fav] history_list：游标未推进（max={} view_at={} business={:?}），视同到底",
                        returned.max, returned.view_at, returned.business
                    ));
                    None
                }
                _ => Some(returned),
            }
        } else {
            None
        };
        // 打点：游标三元组是这个接口唯一的状态，而"游标没推进"在界面上完全看不出来
        // （请求成功、无报错、按钮照常可点）。打出三条就能立刻分辨"翻页正常推进"
        // 与"又拿到同一页"。
        crate::core::diag::diag(format!(
            "[fav] history_list：原始 {raw_len} 条 → archive {} 条 满页={full_page} \
             游标 max={} view_at={} business={:?}",
            items.len(),
            data.cursor.max,
            data.cursor.view_at,
            data.cursor.business
        ));
        Ok((items, next))
    })
}

/// 稍后再看列表
pub fn toview_list() -> Result<Vec<ToViewItemModel>, String> {
    let service = Service::get();
    service.block_on(async {
        let data = service
            .client()
            .historytoview()
            .toview_list()
            .await
            .map_err(|e| super::friendly(&e, "稍后再看加载失败"))?;
        Ok(data
            .list
            .into_iter()
            .map(|v| ToViewItemModel {
                bvid: v.bvid,
                title: v.title,
                cover: v.pic,
                up_name: v.owner.name,
                duration_secs: v.duration,
                view: v.stat.view,
                progress_secs: v.progress.max(0) as u32,
            })
            .collect())
    })
}

/// 添加视频到稍后再看（播放页控制栏入口）
pub fn add_toview(bvid: &str) -> Result<(), String> {
    let service = Service::get();
    service.block_on(async {
        let bvid: Bvid = bvid
            .parse()
            .map_err(|e: bpi_rs::BpiError| super::friendly(&e, "稍后再看添加失败"))?;
        let params = ToViewAddParams::new(None, Some(bvid.as_str().to_string()))
            .map_err(|e| super::friendly(&e, "稍后再看添加失败"))?;
        service
            .client()
            .historytoview()
            .add_toview(params)
            .await
            .map_err(|e| super::friendly(&e, "稍后再看添加失败"))?;
        Ok(())
    })
}
