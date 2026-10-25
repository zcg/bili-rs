//! UI 领域模型（从 bpi-rs 类型映射，服务层与 UI 层之间传递）

/// 滚动观察结果（DIP）：垂直偏移 / 内容总高 / 视口高。
///
/// 原先由界面库直接提供（`windows_reactor::ScrollOffsets`）。界面库大版本升级后
/// 该类型连同"滚动位置观察"能力一起被移除，本 crate 自持一份数据结构，供虚拟
/// 窗口与触底判定的既有代码继续使用（见 `Root::feed_scroll` 等处）。
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ScrollOffsets {
    /// 垂直滚动偏移（DIP）
    pub vertical: f64,
    /// 内容总高（DIP）
    pub extent_height: f64,
    /// 可见视口高（DIP）
    pub viewport_height: f64,
}

use bpi_rs::video::recommend::RcmdItem;
use jiff::{Span, SpanRound, Unit};
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

/// 首页推荐流卡片（UI 层模型）
#[derive(Debug, Clone, PartialEq)]
pub struct FeedItem {
    pub bvid: String,
    pub title: String,
    pub cover: String,
    pub duration_secs: u64,
    pub up_name: String,
    pub view: u64,
    pub danmaku: u64,
    /// 推荐理由（如"高热度"），无分区字段时的标签替代
    pub reason: Option<String>,
    /// **预格式化的展示字符串**（`"12:34"` 时长角标 / `"12.3万播放"` 播放量）。
    ///
    /// 为什么放在模型里而不是渲染时算（2026-10-24 性能专项）：这两个字符串只依赖
    /// 数据、与渲染无关，而卡片渲染是**每次重渲染都跑**（hover 一张卡、每秒 tick、
    /// 窗口 resize 都会触发整树重建）。旧实现在 `feed_card` 里每次 `format!` +
    /// `fmt_count()` 各一次 —— 一屏 40 张可见卡就是每帧 80 次 `String` 分配，
    /// 而这些值一个字节都不会变。改到构造时算一次，渲染路径只剩一次 `&str` 借用。
    ///
    /// 代价：每个 FeedItem 常驻两个小 String（约 30 字节 × 2）。首页上限
    /// `FEED_PAGE_CAP` 条，量级是几十 KB，用"每帧几十次分配"换它非常划算。
    pub duration_text: String,
    pub view_text: String,
}

/// APP 推荐流卡片 → FeedItem。app 接口只给 aid（param），本地转 bvid；
/// 播放量接口不直接给数字，取 0（首页卡显示"0播放"不可接受 → 用
/// cover_left_text1 文本回填到 reason 位展示）。
/// 实现在 `api::video::app_feed_items`（含 aid→bvid 转换）——此处仅留
/// 说明，避免再出现两份解析/转换副本各自漂移（d755288/1ac1d76 教训）。

impl FeedItem {
    /// 用**裸数据**构造并顺手算好两个展示字符串。
    ///
    /// 各 API 模块（popular / zone / video）都走这里，保证 `duration_text` /
    /// `view_text` 与 `duration_secs` / `view` 永远同源——否则三处各写一遍
    /// `format!`，改一处漏两处就是"某个页面的播放量格式跟别处不一样"。
    ///
    /// 渲染路径因此只剩 `&str` 借用，不再每次重渲染都分配。
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        bvid: String,
        title: String,
        cover: String,
        duration_secs: u64,
        up_name: String,
        view: u64,
        danmaku: u64,
        reason: Option<String>,
    ) -> Self {
        Self {
            duration_text: fmt_duration(duration_secs),
            view_text: format!("{}播放", fmt_count(view)),
            bvid,
            title,
            cover,
            duration_secs,
            up_name,
            view,
            danmaku,
            reason,
        }
    }
}

impl From<RcmdItem> for FeedItem {
    fn from(item: RcmdItem) -> Self {
        let view = item.stat.as_ref().map(|s| s.view).unwrap_or(0);
        Self::new(
            item.bvid,
            item.title,
            item.pic,
            item.duration,
            item.owner.name,
            view,
            item.stat.as_ref().map(|s| s.danmaku).unwrap_or(0),
            item.rcmd_reason.and_then(|r| r.content),
        )
    }
}

/// 可播放流：DASH 双流（video/audio m4s）。本客户端只走 DASH 播放，
/// 无 MP4 直链兜底（用户明确要求不使用 MP4）。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PlayStream {
    /// DASH 视频流（avc1 m4s，已应用 CDN）
    pub dash_video: Option<String>,
    /// DASH 音频流（m4s，已应用 CDN）
    pub dash_audio: Option<String>,
    /// 备用视频流（官方 backup_url 直链，不替换 host）——自愈换源第二跳
    pub alt_video_url: Option<String>,
    /// 备用音频流（官方 backup_url 直链）——自愈换源第二跳
    pub alt_audio_url: Option<String>,
    /// 服务端实际生效画质
    pub actual_qn: u64,
    /// **实际选中的视频编码**（`None` = 服务端没给可识别的 codec）。
    ///
    /// 为什么必须记：请求的 `qn` 只说明"要了哪一档画质"，**完全不能推出拿到的是
    /// 哪种编码** —— 同一档位下 AVC / HEVC / AV1 三条流都由服务端下发，选哪条
    /// 是**客户端**决定的（见 [`Codec`]）。而"这条流到底是 HEVC 还是 AVC"除了
    /// 这个字段之外无处可查：URL 里没有、内核也不回报。
    pub codec: Option<Codec>,
    /// 服务端下发的 `codecs` 原文（如 `"avc1.640032"`）——诊断窗显示用，
    /// 比 [`Self::codec`] 的三档枚举信息量大（能看出 profile / level）。
    pub codec_name: String,
    /// 该流声明的码率（bps，取自 `dash.video[].bandwidth`）。
    ///
    /// **这是"声明值"不是实测值** —— 同一档位下 HEVC 的声明码率通常只有 AVC 的
    /// 一半。实测吞吐看诊断窗的 `net` 行（内核 `est_bps`），两者别混。
    pub video_bandwidth: Option<u64>,
    /// **视频时长（秒，来自 playurl 的 `timelength`）**。
    ///
    /// 为什么必须从 API 拿、而不能用内核的 `Player::duration()`：内核那个探针
    /// **极不可靠**，实测同一份日志里出现三种模式（2026-10-04）：
    ///
    /// ```text
    /// A  Opening dur=48.87  → Playing 全程 dur=0.00      真实值一辈子只出现 1 次
    /// B  Opening dur=0.00   → Playing 2.5s 后 170.50     真值迟到，但之后稳定
    /// C  Opening dur=524.17 → Playing 全程 dur=0.00
    /// ```
    ///
    /// 也就是说内核**大多数时候报 0**，且真值出现与否**不可预测**。曾经靠
    /// "连续 3 个 tick 报同一个值才承认"的稳定判据来兜，遇上模式 A/C 永远凑不满，
    /// 于是进度条永远停在"时长未知"（用户截图：`0:30 / --:--`，滑块死在最左）。
    ///
    /// `timelength` 是 B 站服务端自己算的、**跟着 cid 走**的权威值（分 P 切换后
    /// 也会跟着变），而且这个请求本来就是播放前必做的 —— 所以拿它当唯一真源，
    /// 内核值只作为"API 没给"时的兜底。
    ///
    /// `None` = 服务端没给（`timelength` 缺失），此时播放器退回内核观察。
    pub duration_secs: Option<f64>,
    /// 拉流失败原因（DASH 双流缺失/失败时填充，供诊断面板/提示用）
    pub error: Option<String>,
}

/// 字幕轨道（控制条字幕菜单项；B站播放接口 `subtitle.subtitles`，type==1 即 AI）
#[derive(Debug, Clone, PartialEq)]
pub struct SubtitleTrackModel {
    pub id: u64,
    pub lan: String,
    pub lan_doc: String,
    pub url: String,
    /// type==1 即 AI 字幕（lan 形如 ai-zh/ai-en）
    pub is_ai: bool,
}

/// 视频详情（UI 层模型）
#[derive(Debug, Clone, PartialEq)]
pub struct VideoDetailModel {
    pub bvid: String,
    pub aid: u64,
    pub cid: u64,
    pub title: String,
    pub cover: String,
    pub desc: String,
    pub up_name: String,
    pub up_mid: u64,
    pub up_face: String,
    pub view: u64,
    pub danmaku: u64,
    pub like: u64,
    pub coin: u64,
    pub favorite: u64,
    pub share: u64,
    /// 发布时间（unix 秒）
    pub pubdate: i64,
    /// 实时在线观看人数（x/player/online/total，匿名接口）
    pub online: u64,
    /// 评论总数（`stat.reply`）。**与 `x/v2/reply` 的 `total` 是两个口径**：
    /// 这里取的是视频详情自带的计数，页面刚打开就有了 → 可以直接填在 tab 标签上，
    /// 不用等用户点进评论区再拉一次（那是 `comment::list` 的 `CommentPage::total`）。
    pub reply: u64,
    /// UP 主公开名片（`x/web-interface/card`）：粉丝数 / 投稿数。
    /// 官方客户端在 UP 名下显示「1370粉丝 33视频」。取不到时为 `None`（整段不渲染）。
    pub up_card: Option<UpCardModel>,
    /// 视频标签（`x/web-interface/view/detail/tag`）。官方客户端在信息区下方
    /// 渲染成一排 chip：`#话题` / `🎵BGM《…》` / 普通标签。
    ///
    /// 单独一次请求（详情主接口 `view` 不返回标签列表），失败时留空——标签是
    /// 锦上添花，不能因为它把整个详情页拖挂。
    pub tags: Vec<VideoTagModel>,
    pub pages: Vec<PageModel>,
    /// 相关视频
    pub related: Vec<RelatedItem>,
    /// 服务端进度（B站历史接口的「看到一半」秒数；未登录/无记录 = None）。
    /// 续播位置 = max(本地进度, 此值)——跨设备续播。
    pub server_progress_secs: Option<u64>,
    /// 所属合集（仅当视频在合集内时存在；播放页展示合集标题并支持合集内切换）
    pub collection: Option<VideoCollectionModel>,
    /// DASH 视频流地址（avc1 m4s）
    pub dash_video_url: Option<String>,
    /// DASH 音频流地址（m4s）
    pub dash_audio_url: Option<String>,
    /// 备用视频流（官方直链，主源自愈换源第二跳）
    pub alt_video_url: Option<String>,
    /// 备用音频流（官方直链，自愈换源第二跳）
    pub alt_audio_url: Option<String>,
    /// 可用画质档位 (qn, 描述)，如 (80, "1080P")
    pub qualities: Vec<(u64, String)>,
    /// 当前生效画质 qn
    pub current_qn: u64,
    /// **当前实际选中的视频编码**（`None` = 服务端没给可识别的 codec）。
    ///
    /// 与 [`PlayStream::codec`] 同源，装到详情模型上是为了让 UI（控制栏编码
    /// 按钮、诊断窗）能在**渲染期**只读 `self.detail` 就拿到答案，不必另存一份。
    pub current_codec: Option<Codec>,
    /// 服务端下发的 `codecs` 原文（如 `"avc1.640032"`）——诊断窗显示用。
    pub current_codec_name: String,
    /// 当前流的**声明**码率（bps）。注意是声明值，不是实测吞吐（见诊断窗）。
    pub current_bandwidth: Option<u64>,
    /// 当前账号对该视频（当前分P）的最高可用画质。详情页首次拉流请求最高档
    /// （qn=120+fourk），服务端按账号权限降级 → actual_qn 即本账号上限：
    /// 会员 4K 视频非会员=80，免费 4K 视频=120。`qn > max_available_qn` 的档位
    /// 即为会员专属 → 画质菜单置灰不可点（免费 4K 不受影响）。
    pub max_available_qn: u64,
    /// 当前播放分P 的 cid（分P 切换后更新）
    pub current_cid: u64,
    /// 播放地址获取失败的具体原因（无地址时展示，区分网络/风控/权限/登录）
    pub play_error: Option<String>,
    /// **权威时长（秒，来自 playurl 的 `timelength`）** —— 见 [`PlayStream::duration_secs`]
    /// 的长文档（为什么内核 `Player::duration()` 不能当主源）。
    ///
    /// # 为什么详情模型要带这个字段
    ///
    /// 首次加载（以及每次换片）的 playurl 是**在详情聚合里**拉的，那里的
    /// `play_stream.dash_video` / `qualities` / `current_qn` 全都搬进了本结构，
    /// 唯独当年漏了 `duration_secs` —— 于是播放器侧 `PlayerWindow::api_duration`
    /// 在**首次加载 / 换片**这两条最常见的路径上永远是 `None`，只有**换画质**和
    /// **换分P**（那两条单独调 `play_stream_for_qn` 并派发 `StreamReady`）才会被填。
    ///
    /// 后果不是"少一个显示值"，而是**进度条彻底失效**：内核探针处于实测模式
    /// A/C 时 `duration()` 全程报 0，两条来源同时为空 → `maximum = 0` → 滑块死在
    /// 最左、拖拽被夹回 0、时长显示 `--:--`（用户 2026-10-05 实测）。
    ///
    /// `None` = 服务端没给（`timelength` 缺失或被合理性闸门挡掉），此时退回内核观测。
    pub play_duration_secs: Option<f64>,
}

/// 分P
#[derive(Debug, Clone, PartialEq)]
pub struct PageModel {
    pub cid: u64,
    pub index: u32,
    pub title: String,
    pub duration_secs: u64,
}

/// 视频合集（UI 层模型，来自 view 接口 `ugc_season`）。播放页展示合集标题
/// 与合集内全部视频（含当前视频），可点击切换到合集内其他视频。
#[derive(Debug, Clone, PartialEq)]
pub struct VideoCollectionModel {
    pub id: u64,
    pub title: String,
    pub cover: String,
    /// 合集内全部视频（按合集顺序，含当前播放的）
    pub videos: Vec<CollectionVideoModel>,
}

/// 合集内的单个视频
#[derive(Debug, Clone, PartialEq)]
pub struct CollectionVideoModel {
    pub bvid: String,
    pub title: String,
    pub cover: String,
    pub duration_secs: u64,
}

/// 相关视频项
#[derive(Debug, Clone, PartialEq)]
pub struct RelatedItem {
    pub aid: u64,
    pub bvid: String,
    pub title: String,
    pub cover: String,
    pub duration_secs: u64,
    pub up_name: String,
    pub view: u64,
    pub danmaku: u64,
}

/// 评论条目（UI 层模型，评论区楼中楼）
#[derive(Debug, Clone, PartialEq)]
pub struct CommentItem {
    /// 评论 rpid
    pub rpid: i64,
    /// 根评论 rpid（一级评论为 0）
    pub root: i64,
    /// 发送者昵称
    pub uname: String,
    /// 发送者头像 URL
    pub avatar: String,
    /// 评论内容
    pub message: String,
    /// 获赞数
    pub like: i64,
    /// **当前账号是否已赞过这条**（`action == 1`；2=已点踩）。
    /// 没有这个字段就没法做"再点一下取消赞"的 toggle——只能单向加赞。
    pub liked: bool,
    /// 发送时间戳（秒）
    pub ctime: i64,
    /// 回复数（一级评论）
    pub reply_count: i64,
    /// 发送者 B 站等级（`member.level_info.current_level`）。
    /// 官方客户端在昵称右侧渲染彩色 `LV{n}` 药丸；0 = 接口未提供（不渲染）。
    pub level: i64,
    /// 评论者的 IP 属地（`reply_control.location`，如「浙江」）。
    /// 空串 = 接口未提供（国内实名限制下部分评论确实没有）。
    pub location: String,
    /// 评论者 mid（`member.mid`，接口里是字符串，这里解析成数字）。
    /// 0 = 解析失败。用于和 `VideoDetailModel::up_mid` 比对判定「UP」徽章。
    pub mid: u64,
    /// 附图（图片评论；`content.pictures`）。空 = 纯文字评论。
    ///
    /// 只带渲染要用的两个数：URL 与**原始宽高**。宽高不是冗余——接口给的是原图
    /// 尺寸（动辄 2000×1500），要按它算缩放后的显示尺寸，否则要么撑破列宽、
    /// 要么被压成横着的细条。
    pub pictures: Vec<CommentPicture>,
    /// 表情包（`content.emote`）。
    ///
    /// 官方把它们**内联在正文里**（正文里是转义串如 `[doge]`，旁边挂一张图）。
    /// reactor 的 [`RichTextInline`](windows_reactor::RichTextInline) 只支持
    /// `Run` / `Hyperlink` / `LineBreak`，**没有 InlineUIElement**，行内塞不进
    /// 控件，所以改成"正文剥掉转义串 + 下方一条表情图带"的降级形态。
    /// `token` 就是正文里那个转义串，渲染层据此从正文删掉它。
    pub emotes: Vec<CommentEmote>,
}

/// 评论附图（`content.pictures[]`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommentPicture {
    /// 图 URL（未归一化，由渲染层过 `image_cache::display_uri`）
    pub url: String,
    /// 原图宽（像素；接口未给时 0 = 未知）
    pub width: u64,
    /// 原图高（像素；接口未给时 0 = 未知）
    pub height: u64,
}

/// 评论表情（`content.emote[]`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommentEmote {
    /// 正文里出现的转义串（`emote.text`，如 `[doge]`）。
    /// 渲染层用它把正文里的占位符换成图。
    pub token: String,
    /// 表情图 URL
    pub url: String,
    /// 表情名（`emote.jump_title`；缺省则用 `token`）
    pub title: String,
}

// ---- 搜索页模型（PiliPlus 式分类搜索）----

/// 视频标签。`kind` 直接来自接口的 `tag_type`：`bgm` / `topic` / 其他（普通标签）。
/// 渲染层按它决定 chip 前缀（`#` / 音乐符 / 无），不做二次猜测。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoTagModel {
    pub name: String,
    pub kind: String,
}

/// UP 主公开名片计数（`x/web-interface/card`）。
///
/// 只取渲染要用到的两个数，**整模型不 clone**：`UserCardProfile` 里还有等级、
/// 签名、荣誉等一大片字段，整份搬进详情模型是纯浪费。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpCardModel {
    pub follower: u64,
    pub archive_count: u64,
}


/// 搜索分类 tab
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchKind {
    Video,
    Bangumi,
    Movie,
    Live,
    User,
    Article,
}

impl SearchKind {
    /// 全部 tab（UI 顺序）
    pub const ALL: [SearchKind; 6] = [
        SearchKind::Video,
        SearchKind::Bangumi,
        SearchKind::Movie,
        SearchKind::Live,
        SearchKind::User,
        SearchKind::Article,
    ];

    pub fn label(&self) -> &'static str {
        match self {
            SearchKind::Video => "视频",
            SearchKind::Bangumi => "番剧",
            SearchKind::Movie => "影视",
            SearchKind::Live => "直播",
            SearchKind::User => "用户",
            SearchKind::Article => "专栏",
        }
    }

    /// 结果空态提示（"没有找到相关视频/番剧…"）
    pub fn empty_tip(&self) -> &'static str {
        match self {
            SearchKind::Video => "视频",
            SearchKind::Bangumi => "番剧",
            SearchKind::Movie => "影视",
            SearchKind::Live => "直播间",
            SearchKind::User => "用户",
            SearchKind::Article => "专栏文章",
        }
    }
}

/// 分类搜索结果项：各搜索分类统一到一个模型，UI 按 `kind` 取对应字段渲染。
/// （视频/番剧/影视/直播/用户/专栏字段并集，未命中分类的字段保持默认值）
#[derive(Debug, Clone, PartialEq)]
pub struct CategorySearchItem {
    pub kind: SearchKind,
    pub title: String,
    pub cover: String,
    pub desc: String,
    /// 视频：bvid（点击打开播放窗口）
    pub bvid: Option<String>,
    /// 用户 mid
    pub mid: Option<i64>,
    /// 直播 room_id（点击打开直播间）
    pub room_id: Option<u64>,
    /// 番剧 / 影视：season_id（点击打开 PGC 详情窗口，`/pgc/view/web/season`）。
    /// 搜索结果给的是 season_id 而不是 media_id：详情接口 `pgc/view/web/season`
    /// 吃 season_id，media_id 只能进 `/pgc/review/user`（拿不到剧集表）。
    pub season_id: Option<u64>,
    /// 专栏：cvid（点击打开专栏阅读窗口，`/x/article/view`）。
    /// bpi-rs 的 `search::result::Article` 把这个字段叫 `id`，语义就是 cvid。
    pub cvid: Option<i64>,
    pub up_name: String,
    /// 视频时长（秒）
    pub duration_secs: u64,
    pub view: u64,
    pub danmaku: u64,
    /// 发布时间戳（秒）
    pub pubdate_secs: u64,
    /// 番剧/影视评分（如 9.5）
    pub score: Option<f32>,
    /// 番剧/影视：地区、类型标签
    pub areas: String,
    pub styles: String,
    /// 番剧/影视角标（"完结"/"连载"/"会员"等）
    pub badge: String,
    /// 直播在线人数
    pub online: i64,
    /// 用户粉丝数
    pub fans: i64,
    /// 用户投稿视频数
    pub videos_count: i64,
    /// 用户/直播：是否直播中
    pub live_status: i64,
    /// 专栏点赞 / 评论
    pub like: i64,
    pub reply: i64,
}

// ---- 番剧 / 影视详情（PGC，`/pgc/view/web/season`）----

/// PGC 单话（番剧一话 / 影视正片 / 花絮）
#[derive(Debug, Clone, PartialEq)]
pub struct PgcEpisodeModel {
    /// ep 号（`/pgc/player/web/playurl?ep_id=`）
    pub ep_id: u64,
    /// 该话对应的 UGC 稿件号 —— **播放入口的唯一入口**（播放窗口只吃 bvid）。
    /// 空串 = 这一话没有独立稿件（预告/花絮偶发），此时不可播放。
    pub bvid: String,
    pub cid: u64,
    /// 话号（接口 `title`，如 "1"）
    pub title: String,
    /// 该话副标题（接口 `long_title`，如 "废部！"）
    pub long_title: String,
    pub duration_secs: u64,
    /// 角标："会员" / "限免" / "预告" / ""（空 = 无角标）
    pub badge: String,
    pub cover: String,
    /// 该话上线时间（unix 秒）
    pub pub_time: u64,
}

impl PgcEpisodeModel {
    /// 可播放：有 bvid 才开得了播放窗口（`open_player_window` 只收 bvid）
    pub fn playable(&self) -> bool {
        !self.bvid.is_empty()
    }
}

/// PGC 分组（花絮 / PV / OVA / 特典；接口 `section`）
#[derive(Debug, Clone, PartialEq)]
pub struct PgcSectionModel {
    pub title: String,
    pub episodes: Vec<PgcEpisodeModel>,
}

/// 关联季 / 剧场版（接口 `seasons`，用于"相关系列"跳转）
#[derive(Debug, Clone, PartialEq)]
pub struct PgcSeasonBrief {
    pub season_id: u64,
    pub title: String,
    pub cover: String,
    pub badge: String,
    pub season_type: u32,
}

/// 番剧 / 影视详情（UI 层模型，来自 `/pgc/view/web/season`）
#[derive(Debug, Clone, PartialEq)]
pub struct PgcDetailModel {
    pub season_id: u64,
    pub media_id: u64,
    /// 主标题（如"轻音少女 第一季"）
    pub title: String,
    /// 竖版封面
    pub cover: String,
    /// 横版背景图（接口 `bkg_cover`，空则回落 `cover`）
    pub bkg_cover: String,
    /// 评分（接口无评分时为 None —— 不编造 0.0 分）
    pub score: Option<f64>,
    /// 评分人数
    pub score_count: u64,
    /// 简介
    pub evaluate: String,
    /// 类型标签（"音乐" / "日常" …）
    pub styles: Vec<String>,
    /// 地区（"日本" …）
    pub areas: Vec<String>,
    /// 开播信息（"2009年4月2日"）
    pub pub_time_show: String,
    /// 是否完结
    pub is_finish: bool,
    /// 更新状态（接口 `new_ep.desc`，如"全14话" / "更新至第10话"）
    pub new_ep_desc: String,
    pub views: u64,
    pub danmakus: u64,
    /// 追番/追剧人数
    pub follow_count: u64,
    /// 演职人员（接口 `actors`）
    pub actors: String,
    /// 制作人员（接口 `staff`）
    pub staff: String,
    /// 正片剧集（接口 `episodes`）
    pub episodes: Vec<PgcEpisodeModel>,
    /// 花絮 / PV / OVA 等分组（接口 `section`）
    pub sections: Vec<PgcSectionModel>,
    /// 相关联的季 / 剧场版（接口 `seasons`，含自己之外的）
    pub seasons: Vec<PgcSeasonBrief>,
    /// 当前账号是否已追番/追剧（未登录 = None，不猜）
    pub followed: Option<bool>,
    /// `season_type`：1 番剧 / 2 电影 / 3 纪录片 / 4 国创 / 5 电视剧
    pub season_type: u32,
}

impl PgcDetailModel {
    /// 正片 + 全部分组的剧集总数（界面"共 N 话"用真实计数，不是 ep_size 的估算）
    pub fn total_episodes(&self) -> usize {
        self.episodes.len()
            + self
                .sections
                .iter()
                .map(|s| s.episodes.len())
                .sum::<usize>()
    }

    /// 第一个可播放的话：优先正片第一话，正片没有可播的再退到分组
    /// （花絮/OVA 也常常是正片之外的唯一可播内容）。
    pub fn first_playable(&self) -> Option<&PgcEpisodeModel> {
        self.episodes.iter().find(|e| e.playable()).or_else(|| {
            self.sections
            .iter()
                .flat_map(|s| s.episodes.iter())
            .find(|e| e.playable())
        })
    }

    /// 追番 / 追剧按钮文案（`season_type` 1/4 = 番剧系，其余按影视算）
    pub fn follow_label(&self) -> &'static str {
        follow_label_for_season_type(self.season_type)
    }
}

/// 追番 / 追剧文案：B 站 `season_type` 1（番剧）/ 4（国创）= 追番，其余 = 追剧。
/// 与上游 PiliPlus `PgcIntroController.pgcType` 的判据一致
///（`lib/pages/video/introduction/pgc/controller.dart:41`）。
pub fn follow_label_for_season_type(season_type: u32) -> &'static str {
    match season_type {
        1 | 4 => "追番",
        _ => "追剧",
    }
}

/// 剧集卡片的两行标题 → (主标题, 副标题)。
///
/// 主标题规则（上游 `pgc_panel.dart` 只显示接口的 `title`，这里做"更可读"的一档，
/// 因为接口给正片话号的是裸数字 "1"）：
/// * `title` 是纯数字 → "第N话"（番剧用户读的是"第几话"，不是"1"）；
/// * `title` 非空非数字（"OVA1" / "PV" / "特别篇"）→ 原样；
/// * `title` 为空 → 用序号兜底 "第N话"（1 起）。
/// 副标题原样返回 `long_title`（空串 = 不显示第二行）。
pub fn episode_labels(index: usize, title: &str, long_title: &str) -> (String, String) {
    let t = title.trim();
    let main = if t.is_empty() {
        format!("第{}话", index + 1)
    } else if !t.is_empty() && t.chars().all(|c| c.is_ascii_digit()) {
        format!("第{t}话")
    } else {
        t.to_string()
    };
    (main, long_title.trim().to_string())
}

// ---- 专栏文章（阅读窗口，`/x/article/view`）----

/// 专栏正文块：B 站正文是 HTML（`<p>` / `<figure><img>` / `<h2>` / `<blockquote>`…），
/// 解析成块级元素后由 UI 逐块渲染（WinUI 没有 HTML 控件，也没有 WebView 依赖）。
#[derive(Debug, Clone, PartialEq)]
pub enum ArticleBlock {
    /// 小标题（h1~h6，level 1~6）
    Heading { level: u8, text: String },
    /// 正文段落
    Paragraph(String),
    /// 图片（含可选图注）
    Image { url: String, caption: String },
    /// 引用块
    Quote(String),
    /// 列表项（ordered = 有序列表，index 从 1 起；无序列表 index 恒为 0）
    ListItem {
        ordered: bool,
        index: usize,
        text: String,
    },
    /// 代码块
    Code(String),
    /// 分隔线
    Divider,
}

/// 专栏文章详情（UI 层模型，来自 `/x/article/view`）
#[derive(Debug, Clone, PartialEq)]
pub struct ArticleDetailModel {
    pub cvid: i64,
    pub title: String,
    /// 开头摘要（接口 `summary`，正文为空时兜底显示）
    pub summary: String,
    /// 头图（接口 `banner_url`，空则回落正文首图）
    pub banner: String,
    pub author_mid: u64,
    pub author_name: String,
    pub author_face: String,
    pub author_fans: u64,
    /// 发布时间（unix 秒）
    pub publish_secs: u64,
    /// 正文字数（接口 `words`）
    pub words: u64,
    /// 专栏分类（"动画" 等，取 categories 末级）
    pub category: String,
    pub view: u64,
    pub like: u64,
    pub reply: u64,
    pub favorite: u64,
    pub coin: u64,
    pub share: u64,
    /// 正文块（已解析）
    pub blocks: Vec<ArticleBlock>,
    /// 正文图片 URL（按出现顺序去重）—— 阅读窗口用它做封面兜底与本地缓存
    pub images: Vec<String>,
    /// 文章标签
    pub tags: Vec<String>,
}

impl ArticleDetailModel {
    /// 阅读窗口顶部展示的封面：头图 → 正文首图 → 空
    pub fn cover(&self) -> &str {
        if !self.banner.is_empty() {
            &self.banner
        } else {
            self.images.first().map(String::as_str).unwrap_or("")
        }
    }
}

/// 剥离 HTML 标签（搜索结果标题的 `<em class="keyword">` 等）
pub(crate) fn strip_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '<' {
            for c2 in chars.by_ref() {
                if c2 == '>' {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// 解析 "mm:ss" / "h:mm:ss" 时钟格式 → 秒
pub(crate) fn parse_duration_clock(s: &str) -> u64 {
    let parts: Vec<&str> = s.split(':').collect();
    match parts.len() {
        3 => {
            parts[0].parse::<u64>().unwrap_or(0) * 3600
                + parts[1].parse::<u64>().unwrap_or(0) * 60
                + parts[2].parse::<u64>().unwrap_or(0)
        }
        2 => parts[0].parse::<u64>().unwrap_or(0) * 60 + parts[1].parse::<u64>().unwrap_or(0),
        _ => 0,
    }
}

/// 把时长归一化为 时分/时:分:秒 三段（jiff 处理进位，避免手写单位换算出错）
fn fmt_duration_parts(ms: u64) -> String {
    // jiff 归一化到「最大单位=小时」：>0 小时 → "1:02:03"，否则 "02:03"
    let span = Span::new()
        .milliseconds(ms as i64)
        .round(SpanRound::new().largest(Unit::Hour))
        .unwrap_or_default();
    let h = span.get_hours();
    let m = span.get_minutes();
    let s = span.get_seconds();
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// 视频编码（同一清晰度下 B 站通常同时下发三条流）。
///
/// # 三者怎么选
///
/// | 编码 | 兼容性 | 同画质码率 | 硬解 |
/// |---|---|---|---|
/// | [`Codec::Avc`]（H.264 / avc1） | **最好**，老设备/老解码器都能播 | **最高** | 普遍支持 |
/// | [`Codec::Hevc`]（H.265 / hvc1·hev1） | 一般，近十年的设备都行 | **最低**（BiliDesk 实测同档省 37~50%） | Win11 核显基本都支持 |
/// | [`Codec::Av01`]（AV1 / av01） | **最差**，需要较新的硬解 | 低 | 覆盖最窄 |
///
/// 参考：BiliDesk `Services/ApiClient.cs:1083-1093` 的实测表（4K 上 hevc 比
/// avc 省 44% 码率，1080P 省 50%）。
///
/// **选 HEVC 的收益在本项目里比通用场景更实在**：省码率 = 同样的画质下**少传
/// 一半数据**，在带宽受限或被 CDN 限速时直接换成流畅度。
///
/// ⚠️ 早期这里写的理由是「Erika 每 256KB 一个 Range 请求，省码率 = 请求数等比
/// 减少，收益被放大数倍」—— **那是旧状态，写错了**。Erika 现在是**顺序长读**
/// （单条持续读的长连接，生产默认，见 `erika/src/source.rs` 的 `n stream`），
/// 旧的分段路径只作兜底（`ERIKA_HTTP_*=0` 才走）。所以现在的收益就是朴素的
/// 「省一半带宽」，不再有请求数放大这层。
///
/// 代价：Hevc/Av01 的硬解覆盖面窄一些。所以默认给 [`Codec::Avc`]（稳），
/// 想省码率的用户自己切。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Codec {
    /// H.264（`avc1`）—— 兼容性最好，默认选它。
    #[default]
    Avc,
    /// H.265（`hvc1` / `hev1`）—— 同画质码率最低。
    Hevc,
    /// AV1（`av01`）—— 码率低但硬解覆盖最窄。
    Av01,
}

impl Codec {
    pub const ALL: [Self; 3] = [Self::Avc, Self::Hevc, Self::Av01];

    pub fn label(self) -> &'static str {
        match self {
            Self::Avc => "AVC (H.264)",
            Self::Hevc => "HEVC (H.265)",
            Self::Av01 => "AV1",
        }
    }

    /// 设置页下拉里的短标签（控制栏按钮与诊断窗用这个，太长会挤）。
    pub fn short_label(self) -> &'static str {
        match self {
            Self::Avc => "AVC",
            Self::Hevc => "HEVC",
            Self::Av01 => "AV1",
        }
    }

    /// 菜单项的**稳定 key**（`MenuItem::item` 的第一个参数）。
    ///
    /// 只需同一菜单内唯一、且跨渲染不变。用 `&'static str` 而不是
    /// `format!("codec:{}")`：控制栏每秒至少重建 5 拍，3 个编码每拍 3 次
    /// `String` 分配纯属浪费（key 只在 reconciler 内部用于复用控件，
    /// UI 上不显示它）。
    pub fn menu_key(self) -> &'static str {
        match self {
            Self::Avc => "codec:avc",
            Self::Hevc => "codec:hevc",
            Self::Av01 => "codec:av01",
        }
    }

    /// 从 B 站 `codecs` 字段（如 `"avc1.640032"` / `"hvc1.1.6.L150.90"` /
    /// `"av01.0.08M.08"`）识别编码。识别不出返回 `None`（调用方跳过该流）。
    pub fn from_codecs(codecs: &str) -> Option<Self> {
        let c = codecs.trim();
        if c.starts_with("avc1") {
            Some(Self::Avc)
        } else if c.starts_with("hvc1") || c.starts_with("hev1") {
            Some(Self::Hevc)
        } else if c.starts_with("av01") {
            Some(Self::Av01)
        } else {
            None
        }
    }

    /// 该编码在**同清晰度**下的偏好序（数值大者优先）。
    ///
    /// 默认偏好 [`Codec::Avc`] 时，这个序只在**同 id 的多条流之间**起作用；
    /// 用户显式选了别的编码，则该编码优先（见 [`Self::rank_with`]）。
    fn base_rank(self) -> u8 {
        match self {
            // AVC 兼容最好 → 默认排第一
            Self::Avc => 3,
            Self::Hevc => 2,
            Self::Av01 => 1,
        }
    }

    /// 选流排序键：`true` 表示命中用户偏好。
    ///
    /// `prefer` 是用户的编码偏好。**只有同清晰度的流之间才由编码决定胜负**
    /// ——清晰度永远优先于编码（用户要的是"先要 1080P 再要省码率"，不是反过来）。
    pub fn rank_with(codecs: &str, prefer: Self) -> bool {
        match Codec::from_codecs(codecs) {
            Some(c) => c == prefer,
            None => false,
        }
    }

    /// 兜底排序（用户偏好不命中时用）：兼容优先。
    pub fn fallback_rank(codecs: &str) -> u8 {
        Codec::from_codecs(codecs).map(|c| c.base_rank()).unwrap_or(0)
    }
}

/// 秒数 → "12:34" / "1:02:03"
pub fn fmt_duration(secs: u64) -> String {
    fmt_duration_parts(secs.saturating_mul(1000))
}

/// 毫秒数 → "12:34" / "1:02:03"（进度条 tooltip 等毫秒级时刻）
pub fn fmt_duration_ms(ms: u64) -> String {
    fmt_duration_parts(ms)
}

/// 数量 → "12.3万"
pub fn fmt_count(n: u64) -> String {
    if n >= 100_000_000 {
        format!("{:.1}亿", n as f64 / 100_000_000.0)
    } else if n >= 10_000 {
        format!("{:.1}万", n as f64 / 10_000.0)
    } else {
        n.to_string()
    }
}

// ---- 我的页数据模型（收藏 / 历史 / 稍后再看）----

/// 收藏夹（来自 fav created_list）
#[derive(Clone)]
pub struct FavFolderModel {
    pub id: u64,
    pub title: String,
    pub media_count: u32,
}

/// 收藏夹内视频（来自 fav list_detail）
#[derive(Clone)]
pub struct FavVideoModel {
    pub bvid: String,
    pub title: String,
    pub cover: String,
    pub up_name: String,
    pub duration_secs: u32,
    pub view: u64,
}

/// 云历史记录项（来自 historytoview history_list）
#[derive(Clone)]
pub struct HistoryItemModel {
    pub bvid: String,
    pub title: String,
    pub cover: String,
    pub up_name: String,
    /// 观看时间戳（秒）
    pub view_at: u64,
    /// 已观看进度（秒）
    pub progress_secs: u32,
    pub duration_secs: u32,
}

/// 稍后再看视频（来自 historytoview toview_list）
#[derive(Clone)]
pub struct ToViewItemModel {
    pub bvid: String,
    pub title: String,
    pub cover: String,
    pub up_name: String,
    pub duration_secs: u32,
    pub view: u64,
    /// 已观看进度（秒；0 = 未开始）
    pub progress_secs: u32,
}

/// 时间戳 → 相对时间（"今天" / "x天前" / "x个月前" / "x年前"）
pub fn fmt_relative(secs: u64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = now.saturating_sub(secs) / 86_400;
    if days == 0 {
        "今天".to_string()
    } else if days < 30 {
        format!("{days}天前")
    } else if days < 365 {
        format!("{}个月前", days / 30)
    } else {
        format!("{}年前", days / 365)
    }
}

// ---- 直播页数据模型 ----

/// 直播父分区 tab（UI 层模型，来自 web Area/getList）
#[derive(Debug, Clone, PartialEq)]
pub struct LiveAreaTab {
    pub id: i32,
    pub name: String,
}

/// 直播推荐列表项（UI 层模型）
#[derive(Debug, Clone, PartialEq)]
pub struct LiveRoomItem {
    pub room_id: u64,
    pub title: String,
    pub cover: String,
    pub up_name: String,
    pub face: String,
    pub online: u64,
    pub area: String,
}

/// 直播间详情（UI 层模型）
#[derive(Debug, Clone, PartialEq)]
pub struct LiveRoomDetail {
    pub room_id: u64,
    pub title: String,
    pub cover: String,
    pub up_name: String,
    pub face: String,
    pub uid: u64,
    pub online: i64,
    pub area: String,
    /// 直播状态：1 = 直播中
    pub live_status: i32,
    /// 关注数
    pub attention: i64,
    /// 粉丝数
    pub follower_num: i64,
    /// 主播签名
    pub sign: String,
    /// 房间简介
    pub description: String,
    /// 直播流地址（Erika 当前 ffmpeg 构建无网络/flv demuxer，暂不能播放）
    pub stream_url: Option<String>,
    /// 最近历史弹幕
    pub danmaku: Vec<LiveDanmakuLine>,
}

/// 直播间历史弹幕
#[derive(Debug, Clone, PartialEq)]
pub struct LiveDanmakuLine {
    pub uname: String,
    pub message: String,
    /// 发送时间文本（"HH:MM:SS"）
    pub time: String,
}

#[cfg(test)]
mod codec_tests {
    use super::Codec;

    /// B 站 `codecs` 字段的**真实形态**（取自实测响应）都要认出来。
    ///
    /// 认错的后果不是"选错流"而是**语义错**：`av01` 被当成未知编码会让它在
    /// 同清晰度里排到最后（这还对）；但 `hev1` 被当成未知就会让 HEVC 在
    /// 用户偏好 HEVC 时仍然排最后 —— 用户选了 HEVC 却拿到 AVC，且**按钮上
    /// 显示 AVC**（因为显示的是实际选中的），看起来像"切换没生效"。
    #[test]
    fn recognizes_real_world_codecs_strings() {
        for (raw, want) in [
            ("avc1.640032", Codec::Avc),
            ("avc1.640028", Codec::Avc),
            ("avc1", Codec::Avc),
            // `hev1` 与 `hvc1` 是同一编码的两种 sample entry type，B 站都用
            ("hvc1.1.6.L150.90", Codec::Hevc),
            ("hev1.1.6.L120.90", Codec::Hevc),
            ("av01.0.08M.08", Codec::Av01),
            // 前后空白（B 站不下发，但字段是自由文本）
            ("  avc1.640032  ", Codec::Avc),
        ] {
            assert_eq!(Codec::from_codecs(raw), Some(want), "「{raw}」识别错");
        }
    }

    /// 认不出的编码返回 `None`，**不猜**。
    ///
    /// 宁可当"未知"（兜底序最低）也不要猜错 —— 猜错会让用户选的编码被静默
    /// 忽略，而 `None` 时取流逻辑仍能按兼容序给出确定结果。
    #[test]
    fn unknown_codecs_return_none() {
        for raw in ["vp09.00.51.08", "", "   ", "avc", "hvc", "theora"] {
            assert_eq!(Codec::from_codecs(raw), None, "「{raw}」不该被认出来");
        }
    }

    /// 兼容序：AVC > HEVC > AV1。**默认偏好不是这个序**（默认偏好是 AVC，
    /// 这个序只在同清晰度内用户偏好没命中时兜底）。
    #[test]
    fn fallback_rank_orders_by_compatibility() {
        let avc = Codec::fallback_rank("avc1.640032");
        let hevc = Codec::fallback_rank("hvc1.1.6.L150.90");
        let av01 = Codec::fallback_rank("av01.0.08M.08");
        assert!(avc > hevc && hevc > av01, "{avc} / {hevc} / {av01}");
        assert_eq!(Codec::fallback_rank("vp09.00.51.08"), 0, "未知编码最低");
    }

    /// `rank_with` 只认**精确匹配**的那个编码，不会"近似命中"。
    #[test]
    fn rank_with_matches_exactly_one_codec() {
        assert!(Codec::rank_with("avc1.640032", Codec::Avc));
        assert!(!Codec::rank_with("avc1.640032", Codec::Hevc));
        assert!(Codec::rank_with("hvc1.1.6.L150.90", Codec::Hevc));
        assert!(!Codec::rank_with("hvc1.1.6.L150.90", Codec::Av01));
        assert!(Codec::rank_with("av01.0.08M.08", Codec::Av01));
        // 未知编码对任何偏好都不命中
        assert!(!Codec::rank_with("vp09.00.51.08", Codec::Avc));
    }

    /// 默认就是 AVC（兼容最好）—— 这是产品决定，改它要有意识地改这里。
    #[test]
    fn default_preference_is_avc() {
        assert_eq!(Codec::default(), Codec::Avc);
    }

    /// 短标签互不为前缀（菜单回调靠 `starts_with` 反查编码，前缀关系会歧义）。
    #[test]
    fn short_labels_are_not_prefixes_of_each_other() {
        for a in Codec::ALL {
            for b in Codec::ALL {
                if a != b {
                    assert!(
                        !b.short_label().starts_with(a.short_label()),
                        "「{}」是「{}」的前缀，菜单反查会歧义",
                        a.short_label(),
                        b.short_label()
                    );
                }
            }
        }
    }
}
