//! 专栏文章详情：bpi-rs `/x/article/view` → UI 模型（含正文块解析）。
//!
//! 上游对照：PiliPlus 的专栏阅读页 `lib/pages/article/view.dart`（标题 / 作者行 /
//! 正文 / 底部操作栏数字）+ `widgets/html_render.dart`（正文渲染）。
//! 上游用 `flutter_html` 全量渲染 HTML；WinUI 没有等价控件、本仓库也不引
//! WebView 依赖，所以这里把正文**解析成块级模型**（[`ArticleBlock`]）由 UI 逐块
//! 渲染：段落 / 小标题 / 图片（带图注）/ 引用 / 列表 / 代码块 / 分隔线。
//! 行内样式（加粗、斜体、链接色）不保留 —— 这是有意的取舍，见
//! [`parse_article_html`] 的说明。
//!
//! B 站正文有两种形态，两种都必须支持（否则一半文章是空白页）：
//! * `type == 0`：`content` 是 HTML；
//! * `type == 3`：`content` 是 JSON（`opus.ops`），富文本操作序列。
//!
//! ⚠️ 调用纪律：`Service::block_on` 是同步阻塞，调用点必须在后台线程。

use bpi_rs::article::ArticleViewParams;
use bpi_rs::article::view::{ArticleViewData, OpusInsert, OpusOperation};

use super::{Service, friendly};
use crate::model::{ArticleBlock, ArticleDetailModel};

/// 拉取专栏文章详情（`/x/article/view?id=cvid`，bpi-rs 侧走 wbi 签名）。
pub fn article_detail(cvid: i64) -> Result<ArticleDetailModel, String> {
    if cvid <= 0 {
        return Err(format!("专栏阅读：cvid 无效（{cvid}）"));
    }
    let service = Service::get();
    crate::core::diag::diag(format!(
        "[article] 拉取详情 cvid={cvid}（/x/article/view）"
    ));
    let out = service.block_on(async {
        let params = ArticleViewParams::new(cvid).map_err(|e| e.to_string())?;
        let data = service
            .client()
            .article()
            .view(params)
            .await
            .map_err(|e| friendly(&e, "专栏加载失败"))?;
        Ok::<ArticleDetailModel, String>(map_view(&data))
    });
    match &out {
        Ok(m) => crate::core::diag::diag(format!(
            "[article] 详情完成 cvid={} title=\"{}\" 作者={} 发布={} 正文块={} 图片={} 字数={} 阅读={} 点赞={} 评论={}",
            m.cvid,
            m.title,
            m.author_name,
            m.publish_secs,
            m.blocks.len(),
            m.images.len(),
            m.words,
            m.view,
            m.like,
            m.reply,
        )),
        Err(e) => crate::core::diag::diag(format!("[article] 详情失败 cvid={cvid}: {e}")),
    }
    out
}

/// bpi-rs 的 `/x/article/view` 返回 → UI 模型（纯函数，无网络：单测直接喂 fixture）。
pub fn map_view(d: &ArticleViewData) -> ArticleDetailModel {
    let blocks = blocks_of(d);
    let images = extract_image_urls(&blocks);
    let category = if !d.category.name.trim().is_empty() {
        d.category.name.trim().to_string()
    } else {
        d.categories
            .last()
            .map(|c| c.name.trim().to_string())
            .unwrap_or_default()
    };
    ArticleDetailModel {
        cvid: d.id,
        title: d.title.trim().to_string(),
        summary: d.summary.trim().to_string(),
        banner: normalize_image_url(&d.banner_url),
        author_mid: d.author.mid.max(0) as u64,
        author_name: d.author.name.trim().to_string(),
        author_face: d.author.face.clone(),
        author_fans: d.author.fans.max(0) as u64,
        publish_secs: d.publish_time.max(0) as u64,
        words: d.words.max(0) as u64,
        category,
        view: d.stats.view.max(0) as u64,
        like: d.stats.like.max(0) as u64,
        reply: d.stats.reply.max(0) as u64,
        favorite: d.stats.favorite.max(0) as u64,
        coin: d.stats.coin.max(0) as u64,
        share: d.stats.share.max(0) as u64,
        blocks,
        images,
        tags: d
            .tags
            .iter()
            .map(|t| t.name.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
    }
}

/// 正文块：按"哪一路能拿到真正文"依次尝试。
///
/// 顺序与理由：
/// 1. **HTML**（`type != 3`）：B 站正文 HTML 自带图注、标题层级、列表结构，
///    是信息量最完整的一路（实测 `/x/article/view?id=2` 的 `content` 就是 HTML）；
/// 2. **顶层 `ops`**：少数响应把富文本操作序列放在 `data.ops`；
/// 3. **`type == 3` 且 `content` 本身就是操作序列 JSON**；
/// 4. **`opus.content.paragraphs`**：新版富文本段落树（`type == 3` 的正文真身，
///    实测 id=2 的响应里 109 个段落都在这里）；
/// 5. 兜底：把 `content` 当 HTML 再试一次（拿不到就是空正文，不编造）。
fn blocks_of(d: &ArticleViewData) -> Vec<ArticleBlock> {
    if d.r#type != 3 {
        let blocks = parse_article_html(&d.content);
        if !blocks.is_empty() {
            return blocks;
        }
    }
    if let Some(ops) = &d.ops
        && !ops.is_empty()
    {
        return parse_opus_ops(ops);
    }
    if d.r#type == 3
        && let Ok(ops) = serde_json::from_str::<Vec<OpusOperation>>(&d.content)
        && !ops.is_empty()
    {
        return parse_opus_ops(&ops);
    }
    if let Some(opus) = &d.opus {
        if let Some(content) = &opus.content {
            let blocks = parse_opus_paragraphs(content);
            if !blocks.is_empty() {
                return blocks;
            }
        }
        if !opus.ops.is_empty() {
            return parse_opus_ops(&opus.ops);
        }
    }
    parse_article_html(&d.content)
}

/// 正文里出现过的图片 URL（按顺序去重）。窗口用它兜底封面 + 交给图片缓存预取。
pub fn extract_image_urls(blocks: &[ArticleBlock]) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for b in blocks {
        if let ArticleBlock::Image { url, .. } = b
            && !url.is_empty()
            && seen.insert(url.clone())
        {
            out.push(url.clone());
        }
    }
    out
}

/// 图片 URL 归一化：`//i0.hdslb.com/...@1192w.webp` → `https://i0.hdslb.com/...`
///
/// 三件事，缺一不可：
/// 1. 补 `https:`（B 站正文用协议相对 URL，WinUI 的 `Image.UriSource` 直接给
///    `//…` 会 0x80070057 拒收，图片裂）；
/// 2. 砍掉 `@` 尺寸后缀 —— **正文大图要原图**，带上 `@1192w.webp` 等于让服务端
///    降采样（上游 `html_render.dart:32` 同样先 `split('@').first`）；
/// 3. 解码 HTML 实体（`&amp;` 出现在 URL 查询串里）。
pub fn normalize_image_url(raw: &str) -> String {
    let decoded = decode_html_entities(raw.trim());
    let base = decoded.split('@').next().unwrap_or("").trim().to_string();
    match base.strip_prefix("//") {
        Some(rest) => format!("https://{rest}"),
        None => base,
    }
}

// ===================== 块级解析 =====================

/// 当前累积文本要落成的块类型（`None` = 普通段落）
#[derive(Clone, Copy, PartialEq, Default)]
enum Open {
    #[default]
    None,
    Paragraph,
    Heading(u8),
    Quote,
    ListItem { ordered: bool, index: usize },
    Code,
}

/// 块累积器：HTML 扫描与 opus 遍历共用同一套"文本 → 块"的落地规则。
#[derive(Default)]
struct BlockBuilder {
    blocks: Vec<ArticleBlock>,
    text: String,
    open: Open,
    /// `figcaption` 内：文本落到**上一张图片**的图注上（B 站图注就长这样）
    in_caption: bool,
    /// 列表栈：(ordered, 已出现项数)
    list: Vec<(bool, usize)>,
}

impl BlockBuilder {
    fn push_text(&mut self, raw: &str) {
        self.text.push_str(raw);
    }

    fn set_open(&mut self, open: Open) {
        self.open = open;
    }

    /// 把累积文本落成一个块（空文本什么都不做，但仍重置当前容器）。
    fn flush(&mut self) {
        let normalized = normalize_text(&self.text);
        self.text.clear();
        // 容器状态**无条件**重置：留着上一段的容器会让"没有任何容器声明"的
        // 后续文本被误判成引用/列表项（`</blockquote>` 后紧跟游离文本就会这样）。
        let open = std::mem::replace(&mut self.open, Open::None);
        if normalized.is_empty() {
            self.in_caption = false;
            return;
        }
        if self.in_caption {
            self.in_caption = false;
            if let Some(ArticleBlock::Image { caption, .. }) = self.blocks.last_mut() {
                *caption = normalized;
                return;
            }
            self.blocks.push(ArticleBlock::Paragraph(normalized));
            return;
        }
        match open {
            Open::Heading(level) => self.blocks.push(ArticleBlock::Heading {
                level,
                text: normalized,
            }),
            Open::Quote => self.blocks.push(ArticleBlock::Quote(normalized)),
            Open::ListItem { ordered, index } => self.blocks.push(ArticleBlock::ListItem {
                ordered,
                index,
                text: normalized,
            }),
            Open::Code => self.blocks.push(ArticleBlock::Code(normalized)),
            // Paragraph 与 None 同义（`None` = 没声明容器，文本默认是段落）
            Open::None | Open::Paragraph => self.blocks.push(ArticleBlock::Paragraph(normalized)),
        }
    }

    fn finish(mut self) -> Vec<ArticleBlock> {
        self.flush();
        self.blocks
    }
}

/// 硬换行占位符（`<br>`）：与源码里的换行**必须区分开**。
///
/// HTML 源码里的换行/缩进是排版噪声（段落里每个换行都当换行显示，正文会散成
/// 一行一句），而 `<br>` 是作者真的要断行。两者都写进同一个 `String` 时就再也
/// 分不出来了，所以 `<br>` 用 U+2028（行分隔符，正文里不可能自然出现）占位，
/// 由 [`normalize_text`] 还原成 `\n`。
const HARD_BREAK: char = '\u{2028}';

/// 正文 HTML → 块级模型（纯函数）。
///
/// 手写扫描器而不是引 HTML crate：本仓库不新增依赖（Cargo.toml 被其它并行改动
/// 牵连），而这里需要的只是"块级切分 + 图片抽取"，不是通用 HTML 解析。
///
/// 支持：`p` / `h1..h6` / `div` / `section` / `article` / `blockquote` / `ul` /
/// `ol` / `li` / `pre` / `figure` / `figcaption` / `img` / `br` / `hr` / `table`
/// 单元格；`script` / `style` 内容整段丢弃。
///
/// **明确不保留行内样式**（`strong` / `em` / 链接色）：WinUI 的 `TextBlock`
/// 要用 `Inlines` 才能表达混合样式，而正文里加粗占比很低、代价是每个段落都要
/// 变成富文本树。块级结构（标题层级、列表、引用、代码、图注）全部保留——那是
/// 阅读时真正依赖的结构信息。
pub fn parse_article_html(html: &str) -> Vec<ArticleBlock> {
    let mut b = BlockBuilder::default();
    let mut skip: Option<String> = None;
    let mut i = 0;
    let len = html.len();
    while i < len {
        if html.as_bytes()[i] == b'<' {
            let Some(rel_end) = html[i..].find('>') else {
                break;
            };
            let tag = html[i + 1..i + rel_end].trim().to_string();
            i += rel_end + 1;
            if tag.is_empty() {
                continue;
            }
            let closing = tag.starts_with('/');
            let body = tag.trim_start_matches('/').trim();
            let name_end = body
                .find(|c: char| c.is_whitespace() || c == '/')
                .unwrap_or(body.len());
            let name = body[..name_end].to_ascii_lowercase();
            let attrs = &body[name_end..];

            // script / style：整段丢弃（里面的 "<" 不是标签）
            match &skip {
                Some(skipping) if closing && *skipping == name => {
                    skip = None;
                    continue;
                }
                Some(_) => continue,
                None if !closing && (name == "script" || name == "style") => {
                    skip = Some(name);
                    continue;
                }
                None => {}
            }

            if closing {
                match name.as_str() {                    "p" | "div" | "section" | "article" | "figure" | "body" | "table" | "tr"
                    | "td" | "th" | "span" => b.flush(),
                    "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => b.flush(),
                    "blockquote" => b.flush(),
                    "pre" => b.flush(),
                    "li" => b.flush(),
                    "ul" | "ol" => {
                        b.flush();
                        b.list.pop();
                    }
                    "figcaption" => b.flush(),
                    _ => {}
                }
                continue;
            }

            match name.as_str() {
                "br" => b.push_text(&HARD_BREAK.to_string()),
                "hr" => {
                    b.flush();
                    b.blocks.push(ArticleBlock::Divider);
                }
                "img" => {
                    b.flush();
                    if let Some(url) = image_src(attrs) {
                        b.blocks.push(ArticleBlock::Image {
                            url,
                            caption: String::new(),
                        });
                    }
                }
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                    b.flush();
                    let level = name[1..].parse::<u8>().unwrap_or(2);
                    b.set_open(Open::Heading(level));
                }
                // 段落：**已经在一个容器里就不覆盖**（`<blockquote><p>x</p>` 的
                // 引用块、`<li><p>x</p></li>` 的列表项都靠这条保住）
                "p" => {
                    if b.open == Open::None {
                        b.set_open(Open::Paragraph);
                    }
                }
                "div" | "section" | "article" => {
                    b.flush();
                    b.set_open(Open::None);
                }
                "blockquote" => {
                    b.flush();
                    b.set_open(Open::Quote);
                }
                "pre" => {
                    b.flush();
                    b.set_open(Open::Code);
                }
                "ul" | "ol" => {
                    b.flush();
                    b.list.push((name == "ol", 0));
                }
                "li" => {
                    b.flush();
                    if let Some((ordered, count)) = b.list.last_mut() {
                        *count += 1;
                        let index = *count;
                        let ordered = *ordered;
                        b.set_open(Open::ListItem { ordered, index });
                    } else {
                        // 没有 ul/ol 上下文（脏 HTML）→ 当普通段落处理
                        b.set_open(Open::Paragraph);
                    }
                }
                "figcaption" => {
                    b.flush();
                    b.in_caption = true;
                    b.set_open(Open::Paragraph);
                }
                "figure" => b.flush(),
                // 行内标签（a / strong / em / span / code…）与未知标签：只丢标签本身，
                // 文本照收（扫到下一个 '<' 时自然进入 push_text）
                _ => {}
            }
        } else {
            let next = html[i..].find('<').map(|r| i + r).unwrap_or(len);
            if skip.is_none() {
                b.push_text(&html[i..next]);
            }
            i = next;
        }
    }
    b.finish()
}

/// opus 操作序列 → 块级模型（纯函数）。`type == 3` 的富文本文章走这里。
///
/// 序列语义：`insert` 是文本片段（含 `\n` 换行），`attributes` 描述这一段的
/// 样式（`header` = 标题级别，`blockquote` = 引用，`list` = 列表）；
/// `insert` 是对象时表示图片 / 分割线 / 卡片等块级插入物。
pub fn parse_opus_ops(ops: &[OpusOperation]) -> Vec<ArticleBlock> {
    let mut b = BlockBuilder::default();
    let mut list_count = 0usize;
    for op in ops {
        let attr = op.attribute.as_ref();
        match &op.insert {
            OpusInsert::Text(s) => {
                if let Some(level) = attr.and_then(|a| a.header) {
                    b.flush();
                    let text = normalize_text(s);
                    if !text.is_empty() {
                        b.blocks.push(ArticleBlock::Heading {
                            level: level.clamp(1, 6) as u8,
                            text,
                        });
                    }
                    continue;
                }
                let open = if attr.and_then(|a| a.blockquote) == Some(true) {
                    Open::Quote
                } else if let Some(kind) = attr.and_then(|a| a.list.as_deref()) {
                    list_count += 1;
                    Open::ListItem {
                        ordered: kind == "ordered",
                        index: list_count,
                    }
                } else {
                    Open::None
                };
                if open != Open::None {
                    b.set_open(open);
                }
                // 逐字符：`\n` 是 opus 的段落边界（见模块头的说明）
                for ch in s.chars() {
                    if ch == '\n' {
                        b.flush();
                    } else {
                        b.text.push(ch);
                    }
                }
            }
            OpusInsert::Rich(rich) => {
                if let Some(img) = &rich.native_image {
                    b.flush();
                    let url = normalize_image_url(&img.url);
                    if !url.is_empty() {
                        b.blocks.push(ArticleBlock::Image {
                            url,
                            caption: decode_html_entities(img.alt.trim()),
                        });
                    }
                } else if rich.cut_off.is_some() {
                    b.flush();
                    b.blocks.push(ArticleBlock::Divider);
                } else {
                    // 视频 / 投票 / 直播 / 专栏卡片：没有可内嵌的控件，落一行引用
                    // 文本把"这里有东西"如实告诉读者（消失才是信息丢失）
                    b.flush();
                    let what = if rich.video_card.is_some() {
                        "视频"
                    } else if rich.vote_card.is_some() {
                        "投票"
                    } else if rich.live_card.is_some() {
                        "直播间"
                    } else if rich.article_card.is_some() {
                        "专栏卡片"
                    } else {
                        "嵌入内容"
                    };
                    b.blocks
                        .push(ArticleBlock::Quote(format!("［此处为{what}，请在网页端查看］")));
                }
            }
        }
    }
    b.finish()
}

/// 新版富文本段落树（`opus.content.paragraphs`）→ 块级模型（纯函数）。
///
/// 实测结构（`/x/article/view?id=2` 的 `data.opus.content.paragraphs`，109 段）：
/// * `para_type == 1`（文字段）：`text.nodes[]`，每个 node：
///   - `node_type == 1`：`word { words, font_size, style { bold } }`
///   - `node_type == 4`：`link { show_text }`（站内链接，正文里显示 show_text）
/// * `para_type == 2`（图片段）：`pic.pics[] { url, width, height, size }`
///
/// 小标题识别：整段都是加粗且字号 ≥ 20（B 站正文段落字号 17、标题 24）→
/// [`ArticleBlock::Heading`]。这正是 HTML 那一路靠 `<h1>/<h2>` 得到的结构信息，
/// 段落树里没有标签，只能靠字号 + 加粗还回来。
pub fn parse_opus_paragraphs(content: &serde_json::Value) -> Vec<ArticleBlock> {
    let Some(paras) = content.get("paragraphs").and_then(|p| p.as_array()) else {
        return Vec::new();
    };
    let mut blocks = Vec::new();
    for para in paras {
        let para_type = para
            .get("para_type")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(1);
        match para_type {
            1 => {
                let Some(nodes) = para
                    .pointer("/text/nodes")
                    .and_then(|n| n.as_array())
                else {
                    continue;
                };
                let mut text = String::new();
                let mut bold = true;
                let mut max_size = 0u64;
                let mut has_text = false;
                for node in nodes {
                    let node_type = node
                        .get("node_type")
                        .and_then(serde_json::Value::as_u64)
                        .unwrap_or(0);
                    match node_type {
                        1 => {
                            let Some(word) = node.get("word") else { continue };
                            if let Some(w) = word.get("words").and_then(|v| v.as_str())
                                && !w.is_empty()
                            {
                                text.push_str(w);
                                has_text = true;
                            }
                            let size = word
                                .get("font_size")
                                .and_then(serde_json::Value::as_u64)
                                .unwrap_or(0);
                            max_size = max_size.max(size);
                            if word.pointer("/style/bold").and_then(|v| v.as_bool()) != Some(true) {
                                bold = false;
                            }
                        }
                        4 => {
                            // 站内链接节点：正文里显示 show_text（链接本身不可点——
                            // 没有内嵌浏览器，色块文字反而更诚实）
                            if let Some(t) =
                                node.pointer("/link/show_text").and_then(|v| v.as_str())
                            {
                                text.push_str(t);
                                has_text = true;
                            }
                            bold = false;
                        }
                        _ => {
                            // 公式 / 表情 / 富文本等其它节点：尽力提取可见文字
                            salvage_text(node, &mut text, &mut has_text);
                            bold = false;
                        }
                    }
                }
                if has_text && bold && max_size >= 20 {
                    let heading = normalize_text(&text);
                    if !heading.is_empty() {
                        blocks.push(ArticleBlock::Heading {
                            level: if max_size >= 26 { 1 } else { 2 },
                            text: heading,
                        });
                        continue;
                    }
                }
                // `words` 里的 `\n` 是段落内的硬换行
                for line in text.split('\n') {
                    let line = normalize_text(line);
                    if !line.is_empty() {
                        blocks.push(ArticleBlock::Paragraph(line));
                    }
                }
            }
            2 => {
                let Some(pics) = para.pointer("/pic/pics").and_then(|p| p.as_array()) else {
                    continue;
                };
                for pic in pics {
                    let Some(url) = pic.get("url").and_then(|v| v.as_str()) else {
                        continue;
                    };
                    let url = normalize_image_url(url);
                    if !url.is_empty() {
                        blocks.push(ArticleBlock::Image {
                            url,
                            caption: String::new(),
                        });
                    }
                }
            }
            _ => {
                // 未知段落类型（公式 / 卡片 / 代码…）：尽力把可见文字捞出来，
                // **宁可多一行文字，也不让内容静默消失**
                let mut text = String::new();
                let mut has_text = false;
                salvage_text(para, &mut text, &mut has_text);
                let text = normalize_text(&text);
                if !text.is_empty() {
                    blocks.push(ArticleBlock::Paragraph(text));
                }
            }
        }
    }
    blocks
}

/// 从任意 JSON 节点里捞可见文本（未知节点类型的兜底）。
fn salvage_text(value: &serde_json::Value, out: &mut String, has_text: &mut bool) {
    match value {
        serde_json::Value::Object(map) => {
            for key in ["words", "show_text", "alt"] {
                if let Some(s) = map.get(key).and_then(|v| v.as_str())
                    && !s.is_empty()
                {
                    out.push_str(s);
                    *has_text = true;
                }
            }
            for (key, child) in map {
                if matches!(
                    child,
                    serde_json::Value::Object(_) | serde_json::Value::Array(_)
                ) && !matches!(key.as_str(), "words" | "show_text" | "alt")
                {
                    salvage_text(child, out, has_text);
                }
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                salvage_text(item, out, has_text);
            }
        }
        _ => {}
    }
}

/// 取块级累积文本：折叠源码空白 + 解码实体 + 还原 `<br>`。
///
/// 规则：连续空白折叠成一个空格；行首/行尾空白丢弃；[`HARD_BREAK`] 还原成 `\n`。
fn normalize_text(raw: &str) -> String {
    let decoded = decode_html_entities(raw);
    let mut out = String::with_capacity(decoded.len());
    let mut pending_space = false;
    for ch in decoded.chars() {
        if ch == HARD_BREAK {
            out.push('\n');
            pending_space = false;
            continue;
        }
        if ch.is_whitespace() {
            pending_space = true;
            continue;
        }
        if pending_space && !out.is_empty() && !out.ends_with('\n') {
            out.push(' ');
        }
        pending_space = false;
        out.push(ch);
    }
    out
}

/// 从标签属性串里取图片地址（`data-src` 优先于 `src`：B 站用前者做懒加载，
/// 后者常是占位图）。
fn image_src(attrs: &str) -> Option<String> {
    let raw = attr_value(attrs, "data-src")
        .or_else(|| attr_value(attrs, "src"))
        .or_else(|| attr_value(attrs, "data-original"))?;
    let url = normalize_image_url(&raw);
    if url.is_empty() { None } else { Some(url) }
}

/// 取标签属性值：`name="v"` / `name='v'` / `name=v` 三种写法。
///
/// 必须做**前边界**检查：`attr_value(attrs, "src")` 不能命中 `data-src="…"`
/// （否则永远取到懒加载前的占位图）。
fn attr_value(attrs: &str, name: &str) -> Option<String> {
    let bytes = attrs.as_bytes();
    let mut from = 0;
    while let Some(rel) = attrs[from..].find(name) {
        let at = from + rel;
        let prev_ok = at == 0 || bytes[at - 1].is_ascii_whitespace();
        let after = at + name.len();
        from = after;
        if !prev_ok {
            continue;
        }
        let mut j = after;
        while j < bytes.len() && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        if j >= bytes.len() || bytes[j] != b'=' {
            continue;
        }
        j += 1;
        while j < bytes.len() && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        if j >= bytes.len() {
            return None;
        }
        let quote = bytes[j];
        if quote == b'"' || quote == b'\'' {
            let start = j + 1;
            let end = attrs[start..].find(quote as char)?;
            return Some(attrs[start..start + end].to_string());
        }
        let start = j;
        let end = attrs[start..]
            .find(|c: char| c.is_ascii_whitespace() || c == '>')
            .map(|e| start + e)
            .unwrap_or(bytes.len());
        return Some(attrs[start..end].to_string());
    }
    None
}

/// HTML 实体解码：命名实体（常用集）+ 十进制/十六进制数字实体。
pub fn decode_html_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        // 实体最多这么长（`&#x1F600;`）；**先按 find 找分号再比长度**，
        // 不能先 `&tail[..12]` 再找 —— 那会切在多字节字符中间直接 panic。
        let semi = match tail.find(';') {
            Some(i) if i >= 1 && i <= 12 => i,
            _ => {
                out.push('&');
                rest = &tail[1..];
                continue;
            }
        };
        let entity = &tail[1..semi];
        match decode_entity(entity) {
            Some(ch) => {
                out.push(ch);
                rest = &tail[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn decode_entity(entity: &str) -> Option<char> {
    match entity {
        "amp" => return Some('&'),
        "lt" => return Some('<'),
        "gt" => return Some('>'),
        "quot" => return Some('"'),
        "apos" => return Some('\''),
        "nbsp" => return Some('\u{a0}'),
        "ldquo" => return Some('“'),
        "rdquo" => return Some('”'),
        "lsquo" => return Some('‘'),
        "rsquo" => return Some('’'),
        "hellip" => return Some('…'),
        "mdash" => return Some('—'),
        "ndash" => return Some('–'),
        "middot" => return Some('·'),
        "times" => return Some('×'),
        "laquo" => return Some('«'),
        "raquo" => return Some('»'),
        _ => {}
    }
    let num = entity.strip_prefix('#')?;
    let code = match num.strip_prefix(['x', 'X']) {
        Some(hex) => u32::from_str_radix(hex, 16).ok()?,
        None => num.parse::<u32>().ok()?,
    };
    char::from_u32(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_html_entities_handles_named_and_numeric() {
        assert_eq!(decode_html_entities("a &amp; b"), "a & b");
        assert_eq!(decode_html_entities("&lt;p&gt;"), "<p>");
        assert_eq!(decode_html_entities("&#65;&#x42;"), "AB");
        // 非法实体原样保留（不能让正文因为一个裸 & 少一段）
        assert_eq!(decode_html_entities("A&B 与 C&D"), "A&B 与 C&D");
        assert_eq!(decode_html_entities("100% &"), "100% &");
    }

    #[test]
    fn normalize_image_url_strips_size_suffix_and_adds_scheme() {
        assert_eq!(
            normalize_image_url("//i0.hdslb.com/bfs/article/a.jpg@1192w.webp"),
            "https://i0.hdslb.com/bfs/article/a.jpg"
        );
        assert_eq!(
            normalize_image_url("https://i0.hdslb.com/bfs/article/b.png"),
            "https://i0.hdslb.com/bfs/article/b.png"
        );
        assert_eq!(normalize_image_url("  "), "");
    }

    #[test]
    fn attr_value_ignores_data_src_when_asked_for_src() {
        let attrs = r#" class="img" data-src="//i0.hdslb.com/real.jpg" src="//i0.hdslb.com/placeholder.png""#;
        assert_eq!(
            attr_value(attrs, "src").as_deref(),
            Some("//i0.hdslb.com/placeholder.png")
        );
        assert_eq!(
            image_src(attrs).as_deref(),
            Some("https://i0.hdslb.com/real.jpg"),
            "data-src 优先（B 站懒加载真图）"
        );
    }

    #[test]
    fn attr_value_reads_single_quoted_and_bare_values() {
        assert_eq!(attr_value(" src='a.jpg'", "src").as_deref(), Some("a.jpg"));
        assert_eq!(attr_value(" src=a.jpg ", "src").as_deref(), Some("a.jpg"));
    }

    #[test]
    fn parse_html_splits_paragraphs_and_drops_script() {
        let html = r#"<p>第一段</p>
            <script>var x = "<p>不是段落</p>";</script>
            <p>第二段<br>换行</p>"#;
        let blocks = parse_article_html(html);

        assert_eq!(
            blocks,
            vec![
                ArticleBlock::Paragraph("第一段".to_string()),
                ArticleBlock::Paragraph("第二段\n换行".to_string()),
            ]
        );
    }

    #[test]
    fn parse_html_keeps_headings_quotes_lists_and_rules() {
        let html = r#"<h2>小标题</h2><blockquote><p>引用一句</p></blockquote>
            <ul><li>第一项</li><li>第二项</li></ul>
            <ol><li>有序一</li></ol><hr>"#;
        let blocks = parse_article_html(html);

        assert_eq!(
            blocks,
            vec![
                ArticleBlock::Heading {
                    level: 2,
                    text: "小标题".to_string()
                },
                ArticleBlock::Quote("引用一句".to_string()),
                ArticleBlock::ListItem {
                    ordered: false,
                    index: 1,
                    text: "第一项".to_string()
                },
                ArticleBlock::ListItem {
                    ordered: false,
                    index: 2,
                    text: "第二项".to_string()
                },
                ArticleBlock::ListItem {
                    ordered: true,
                    index: 1,
                    text: "有序一".to_string()
                },
                ArticleBlock::Divider,
            ]
        );
    }

    #[test]
    fn parse_html_attaches_figcaption_to_previous_image() {
        let html = r#"<figure><img data-src="//i0.hdslb.com/a.jpg@1192w.webp" src="//i0.hdslb.com/p.png"><figcaption>图注在这里</figcaption></figure><p>后一段</p>"#;
        let blocks = parse_article_html(html);

        assert_eq!(
            blocks,
            vec![
                ArticleBlock::Image {
                    url: "https://i0.hdslb.com/a.jpg".to_string(),
                    caption: "图注在这里".to_string()
                },
                ArticleBlock::Paragraph("后一段".to_string()),
            ]
        );
    }

    #[test]
    fn parse_html_collapses_source_whitespace_but_keeps_br() {
        let html = "<p>\n   第一句\n   第二句<br>第三句\n</p>";
        let blocks = parse_article_html(html);

        assert_eq!(
            blocks,
            vec![ArticleBlock::Paragraph("第一句 第二句\n第三句".to_string())]
        );
    }

    #[test]
    fn parse_html_keeps_blank_line_from_double_br() {
        let blocks = parse_article_html("<p>上<br><br>下</p>");

        assert_eq!(
            blocks,
            vec![ArticleBlock::Paragraph("上\n\n下".to_string())]
        );
    }

    #[test]
    fn parse_html_handles_unclosed_tags_without_losing_text() {
        // 脏 HTML（B 站老文章常见）：不闭环也要把文本吐出来
        let html = "<p>开头<div>中间<b>加粗";
        let blocks = parse_article_html(html);

        assert_eq!(
            blocks,
            vec![
                ArticleBlock::Paragraph("开头".to_string()),
                ArticleBlock::Paragraph("中间加粗".to_string()),
            ]
        );
    }

    #[test]
    fn parse_opus_ops_builds_headings_images_and_paragraphs() {
        let json = r#"[
            {"insert":"第一段文字"},
            {"insert":"\n"},
            {"insert":{"native_image":{"alt":"图注","url":"//i0.hdslb.com/a.jpg@100w.webp","width":100,"height":50,"size":1,"status":"done"}}},
            {"insert":"\n"},
            {"attributes":{"header":2},"insert":"小标题"},
            {"attributes":{"blockquote":true},"insert":"引用内容"},
            {"insert":"\n"}
        ]"#;
        let ops: Vec<OpusOperation> = serde_json::from_str(json).unwrap();
        let blocks = parse_opus_ops(&ops);

        assert_eq!(
            blocks,
            vec![
                ArticleBlock::Paragraph("第一段文字".to_string()),
                ArticleBlock::Image {
                    url: "https://i0.hdslb.com/a.jpg".to_string(),
                    caption: "图注".to_string()
                },
                ArticleBlock::Heading {
                    level: 2,
                    text: "小标题".to_string()
                },
                ArticleBlock::Quote("引用内容".to_string()),
            ]
        );
    }

    #[test]
    fn parse_opus_ops_marks_unsupported_cards_instead_of_dropping_them() {
        let json = r#"[{"insert":{"video_card":{"alt":"","height":1,"id":"BV1","status":"done","tid":1.0,"url":"//i0.hdslb.com/v.jpg","width":1}}}]"#;
        let ops: Vec<OpusOperation> = serde_json::from_str(json).unwrap();
        let blocks = parse_opus_ops(&ops);

        assert_eq!(blocks.len(), 1, "不能静默丢掉嵌入卡片");
        assert!(matches!(blocks[0], ArticleBlock::Quote(_)));
    }

    #[test]
    fn extract_image_urls_dedups_in_order() {
        let blocks = vec![
            ArticleBlock::Paragraph("a".into()),
            ArticleBlock::Image {
                url: "u1".into(),
                caption: String::new(),
            },
            ArticleBlock::Image {
                url: "u1".into(),
                caption: String::new(),
            },
            ArticleBlock::Image {
                url: "u2".into(),
                caption: String::new(),
            },
        ];

        assert_eq!(
            extract_image_urls(&blocks),
            vec!["u1".to_string(), "u2".to_string()]
        );
    }

    #[test]
    fn parse_opus_paragraphs_reads_text_image_and_link_nodes() {
        // 形状取自 `/x/article/view?id=2` 的真实段落树
        let json = serde_json::json!({
            "paragraphs": [
                {"para_type": 1, "text": {"nodes": [
                    {"node_type": 1, "word": {"font_size": 24, "style": {"bold": true}, "words": "\n"}},
                    {"node_type": 1, "word": {"font_size": 24, "style": {"bold": true}, "words": "严令禁止条例"}}
                ]}},
                {"para_type": 1, "text": {"nodes": [
                    {"node_type": 1, "word": {"font_size": 17, "style": {}, "words": "正文第一句"}},
                    {"node_type": 1, "word": {"font_size": 17, "style": {}, "words": "，第二句"}}
                ]}},
                {"para_type": 2, "pic": {"pics": [
                    {"url": "https://i0.hdslb.com/bfs/article/a.png@100w.webp", "width": 96, "height": 45, "size": 1.0}
                ], "style": 1}},
                {"para_type": 1, "text": {"nodes": [
                    {"node_type": 4, "link": {"link": "https://www.bilibili.com/read/cv2425181", "link_type": 16, "show_text": "（关于原创标识）", "style": {}}}
                ]}},
                {"para_type": 1, "text": {"nodes": [
                    {"node_type": 1, "word": {"font_size": 17, "style": {}, "words": "\n"}}
                ]}}
            ]
        });
        let blocks = parse_opus_paragraphs(&json);

        assert_eq!(
            blocks,
            vec![
                ArticleBlock::Heading {
                    level: 2,
                    text: "严令禁止条例".to_string()
                },
                ArticleBlock::Paragraph("正文第一句，第二句".to_string()),
                ArticleBlock::Image {
                    // 正文图片取原图：@100w.webp 后缀必须剥掉
                    url: "https://i0.hdslb.com/bfs/article/a.png".to_string(),
                    caption: String::new()
                },
                ArticleBlock::Paragraph("（关于原创标识）".to_string()),
            ]
        );
    }

    #[test]
    fn parse_opus_paragraphs_salvages_unknown_paragraph_types() {
        let json = serde_json::json!({
            "paragraphs": [
                {"para_type": 9, "code": {"content": "println!(\"hi\");", "words": "代码块里的字"}}
            ]
        });
        let blocks = parse_opus_paragraphs(&json);

        assert_eq!(blocks.len(), 1, "未知段落类型不能整段消失");
        assert!(matches!(blocks[0], ArticleBlock::Paragraph(_)));
    }

    /// 真实响应 fixture（bpi-rs 仓库里录制的 `/x/article/view?id=2`）走一遍
    /// 完整映射：这条测试守的是"我们的模型假设与真实接口一致"。
    #[test]
    fn map_view_reads_real_response_fixture() {
        let raw = include_str!(
            "../../../bpi-rs/tests/contracts/article/view/responses/normal.success.json"
        );
        let data = bpi_rs::ApiEnvelope::<ArticleViewData>::from_slice(raw.as_bytes())
            .expect("信封解析")
            .into_payload()
            .expect("payload 解析");
        let m = map_view(&data);

        assert_eq!(m.cvid, 2);
        assert_eq!(m.title, "专栏行为准则");
        assert!(m.author_mid > 0);
        assert!(!m.author_name.is_empty());
        assert!(m.view > 0, "阅读数必须来自接口（不能被写成 0）");
        assert!(m.words > 0);
        assert!(!m.blocks.is_empty(), "正文块不能为空");
        assert!(
            m.blocks.iter().any(|b| matches!(b, ArticleBlock::Paragraph(_))),
            "正文至少要有段落"
        );
    }
}
