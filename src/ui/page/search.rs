//! 搜索页：分类 tab（视频/番剧/影视/直播/用户/专栏）+ 统一结果列表 + 热搜条
//!
//! 数据流在 app.rs（hooks 固定序列），本模块为纯渲染函数。
//! 点击行为（六类结果**全部**可点开，没有"点了没反应"的 tab）：
//! 视频 → 播放窗口；直播（`live_status == 1`）→ 直播间窗口；
//! 用户 → UP 主空间窗口（`window::up::open_up_window`）；
//! 番剧 / 影视 → PGC 详情窗口（`window::pgc::open_pgc_window`，剧集表可点播）；
//! 专栏 → 阅读窗口（`window::article::open_article_window`，正文含图片）。
//! 热搜词点击直接发起搜索。

use std::cell::Cell;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows_reactor::*;

use crate::model::{
    CategorySearchItem, SearchKind, fmt_count, fmt_duration, fmt_relative,
};
// hover 上浮量与「我的」页 / 直播页卡片同源（见 `ui/card.rs` 的常量说明）。
use crate::ui::card::CARD_HOVER_LIFT_DIP;
use crate::ui::kit;
use crate::core::diag::diag;
use crate::core::image_cache::display_uri;
use std::iter::repeat_n;
use std::rc::Rc;

// 品牌色 / 文字 / 卡片色走 `crate::ui::kit` 的调色板真源（跟随系统明暗的函数）。
// 本文件此前自带一份拷贝，浅色主题下就是白底白字——不要再复制回来。
/// 纯白（封面时长角标文字等）
const WHITE: Color = Color {
    a: 255,
    r: 0xFF,
    g: 0xFF,
    b: 0xFF,
};
/// 搜索页渲染
///
/// 纯渲染函数：无任何 hooks（hover 状态由 app.rs 固定 hook 序列持有）。
#[allow(clippy::too_many_arguments)]
pub fn search_ui(
    keyword: String,
    input: String,
    on_input: impl Fn(String) + Clone + 'static,
    on_submit: impl Fn(String) + Clone + 'static,
    kind: SearchKind,
    items: &[CategorySearchItem],
    total: u64,
    page: u32,
    error: Option<String>,
    is_loading: bool,
    // ⚠️ 死参数已删（2026-10-24）：这里原是结果列表 ScrollViewer 的
    // `&ElementRef<ScrollViewer>`，供 `use_effect` 注册 `observe_scroll_offsets`
    // 做触底自动加载。界面库已**移除**该 API 且无等价替代（本版 `ScrollViewer`
    // 既不支持 `element_ref` 也不暴露滚动事件），`Root::view` 里对应的 effect
    // 也早已不存在——参数没有任何读取方。同 `app.rs` 里那条"首页滚动观察已移除"
    // 的记录：**触底分页目前没有触发源**，等库恢复滚动观察后再按原设计接回。
    // 加载中共享状态：显式「加载更多」按钮回调同步跑在 UI 线程，动态读 Arc 防连发
    is_loading_shared: Arc<Mutex<bool>>,
    // 热搜/搜索历史（空关键词搜索首页展示；点击即搜）。调用方（app.rs
    // 渲染路径）持锁借用后传切片——搜索页每次重渲染都不再克隆这两张表
    hotwords: &[(String, u64)],
    history: &[String],
    // 搜索历史区折叠状态 + 操作回调（折叠/全部清除/删除单条）
    history_collapsed: bool,
    on_toggle_history: impl Fn() + Clone + 'static,
    on_clear_history: impl Fn() + Clone + 'static,
    on_remove_history: impl Fn(usize) + Clone + 'static,
    on_select_kind: impl Fn(SearchKind) + Clone + 'static,
    on_open_bvid: impl Fn(String) + Clone + 'static,
    on_open_live: impl Fn(u64) + Clone + 'static,
    // 用户 tab 的结果行点击 → 打开该 UP 主的**空间窗口**
    // （`window::up::open_up_window`，与「我的」页/视频作者入口同一个实现）。
    // 搜索页只给得出一张头像 + 粉丝数，点进去才是能用的界面（投稿 / 动态 / 直播）。
    on_open_up: impl Fn(u64) + Clone + 'static,
    // 番剧 / 影视 tab 的结果行点击 → 打开 PGC 详情窗口（剧集表 / 评分 / 简介 /
    // 追番，见 `window::pgc::open_pgc_window`）。参数 season_id。
    on_open_pgc: impl Fn(u64) + Clone + 'static,
    // 专栏 tab 的结果行点击 → 打开阅读窗口（标题 / 作者 / 正文 / 图片 /
    // 阅读点赞数，见 `window::article::open_article_window`）。参数 cvid。
    on_open_article: impl Fn(i64) + Clone + 'static,
    on_search_word: impl Fn(String) + Clone + 'static,
    load_more: impl Fn() + Clone + 'static,
    // 分页条跳页：reactor 的 `PipsPager` 圆点 → 本回调 → app.rs 用
    // `search_replace = true` 做**整页替换**加载（与触底追加的 extend 相反）。
    on_goto_page: impl Fn(u32) + Clone + 'static,
    hover: Option<usize>,
    set_hover: impl Fn(Option<usize>) + Clone + 'static,
) -> View {
    // 所有提交路径（搜索按钮 / 热词 / 历史词条）都先把词写回 pending。
    //
    // 输入框是受控的：声明值来自 pending，而 `SetText` 只在提交路径上发生
    // （值确实变了），输入过程本身不会触发任何写回 —— 这正是非受控的手感，
    // 又不会让控件内容被框架拨回。见 `pending_input` 上的说明。
    let on_submit = {
        let inner = on_submit;
        move |word: String| {
            set_pending_input(&word);
            inner(word)
        }
    };
    let on_search_word = {
        let inner = on_search_word;
        move |word: String| {
            set_pending_input(&word);
            inner(word)
        }
    };
    // 搜索栏（输入框 + 搜索按钮 + 分类 tab）常驻顶部：AutoSuggestBox（WinUI3
    // Gallery 同款）中文输入正常，提交（按钮）才触发网络搜索。输入过程只写
    // pending cell 不触发 mutation → 不会像早期版本每字符重渲染打断 IME 合成。
    let bar = search_bar_ui(
        input,
        on_input.clone(),
        on_submit.clone(),
        kind,
        on_select_kind.clone(),
    );
    // 空关键词 = 搜索首页：最近搜索（chips 可折叠/清除）+ 热搜榜。
    if keyword.is_empty() {
        return search_home_page(
            bar,
            &hotwords,
            &history,
            history_collapsed,
            on_toggle_history,
            on_clear_history,
            on_remove_history,
            on_search_word,
        );
    }
    // [诊断] 热搜条 hot_bar 暂移除（二分：submit 后首次呈现崩溃源候选）

    // 总页数（页眉 + 固定分页栏共用）：bpi-rs 搜索每页 PAGE_SIZE 条
    let total_pages = (total.max(1) as usize).div_ceil(PAGE_SIZE);

    // footer「有没有更多」必须对齐**数据侧**：app.rs `RootMsg::SearchScroll` 的
    // 真实判据是 `page < total_pages && loaded < SEARCH_MAX_ITEMS`（loaded =
    // 已加载条数 = items.len()，追加到上限后数据侧不再请求）。旧写法只看
    // `page < total_pages`，两个后果：
    //  · total 虚高（B 站常见）时到 300 条上限后按钮仍在 → 每次点击发一次真实
    //    网络请求 + 封面预下载，却毫无变化（上限这一半照抄数据侧即可修好）；
    //  · total == 0（接口没给出总条数）时 `total.max(1)` 把 total_pages 钉成 1
    //    → 首页 20 条后 footer 只剩"没有更多了"，而滚动通道吃同一个判据 →
    //    列表彻底拉不动。total 不可信时就不该由它决定 footer：只要没到上限就
    //    保留入口（点击真的会拉下一页 —— 按钮走 set_page，不经过数据侧那个
    //    has_more 守卫）。代价是这类分类按钮不会自动消失，点到空页只多一次请求，
    //    由 300 条上限兜底；要彻底精确需要 app.rs 把 `has_more` 作为形参传进来。
    let has_more = (total == 0 || page < total_pages as u32) && items.len() < SEARCH_ITEMS_CAP;

    // 结果区四态：加载中 / 失败 / 列表 / 无结果。
    // 旧首分支判据是 `items.is_empty() && error.is_none()`，**不看 is_loading**：
    // spawn_search 成功时会清空 error 而 list 可以是空的 → 搜到 0 条时永远显示
    // "正在搜索…"；而"没有找到相关 X"那一分支被前两个分支穷尽了 error 的两个
    // 取值 → 是死代码。现在首分支带上加载态判据，"无结果"落到链表末尾真正的兜底
    // else；列表分支带 `!items.is_empty()` 守卫（有结果 + 有错误时仍展示结果，
    // 错误不会把结果吞掉）。
    let result_area: View = if items.is_empty() && error.is_none() && is_loading {
        Border::new()
            .padding(12.0)
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .content(
                StackPanel::new()
                    .spacing(12.0)
                    .horizontal_alignment(HorizontalAlignment::Center)
                    .vertical_alignment(VerticalAlignment::Center)
                    .children((
                        ProgressRing::new()
                            .is_active(true)
                            .is_indeterminate(true)
                            .width(48.0)
                            .height(48.0),
                        kit::text_block("正在搜索…").foreground(kit::text_secondary()),
                    )),
            ).into()
    } else if items.is_empty() && let Some(err) = &error {
        Border::new()
            .padding(12.0)
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .content(
                StackPanel::new()
                    .spacing(12.0)
                    .horizontal_alignment(HorizontalAlignment::Center)
                    .vertical_alignment(VerticalAlignment::Center)
                    .children((
                        kit::text_block("搜索失败")
                            .font_size(18.0)
                            .font_weight(FontWeight::BOLD),
                        kit::text_block(err).foreground(kit::text_secondary()),
                        Button::new()
                            .on_click({
                                let load_more = load_more.clone();
                                move || load_more()
                            })
                            .content("重新搜索"),
                    )),
            ).into()
    } else if !items.is_empty() {
        // 结果头部：只讲"共多少条、已经加载出多少条"。
        //
        // 这里原先跟着分页栏一起显示「第 X / Y 页」。分页栏删掉之后这行没跟着改，
        // 于是页面一边触底自动追加、一边写着"第 2 / 50 页"——既没有翻页控件可点，
        // 又把"追加"说成"换页"，用户以为还有上一页/下一页。行数语义才是当前行为的
        // 正确描述：`items.len()` 就是列表里真正存在的条数（追加式加载，永不回退）。
        let summary = if total == 0 {
            // `total == 0` = 接口没给总条数（B 站常见），别编造一个数字
            format!("已加载 {} 条", items.len())
        } else {
            format!("共 {} 条结果 · 已加载 {} 条", fmt_count(total), items.len())
        };
        let header = StackPanel::new().spacing(4.0).children((
            kit::text_block(format!("“{keyword}” 的{}搜索结果", kind.label()))
                .font_size(20.0)
                .font_weight(FontWeight::BOLD)
                .foreground(kit::text_primary()),
            kit::text_block(summary)
                .font_size(12.0)
                .foreground(kit::text_secondary()),
        ));

        // 结果卡片：视频 = 首页式竖版卡片网格（4 列随窗口等比缩放，点卡进播放页）；
        // 其余分类（番剧/影视/直播/用户/专栏）= 横版信息列表。
        let cards: View = if kind == SearchKind::Video {
            video_cards_grid(items, hover, on_open_bvid.clone(), set_hover.clone())
        } else {
            let rows = items.iter().enumerate().map(|(i, item)| {
                KeyedView::new(
                    // key 必须唯一：B 站搜索结果里 bvid 可能重复、也可能为空串，
                    // 直接拿它当 key 会触发 reactor 的 `DuplicateKey` fault（进程
                    // 直接终止）。空值回落索引，非空也带上索引前缀兜底。
                    match item.bvid.as_deref() {
                        Some(b) if !b.is_empty() => format!("{b}-{i}"),
                        _ => format!("idx-{i}"),
                    },
                    category_row(
                        item,
                        hover == Some(i),
                        on_open_bvid.clone(),
                        on_open_live.clone(),
                        on_open_up.clone(),
                        on_open_pgc.clone(),
                        on_open_article.clone(),
                        {
                            let set = set_hover.clone();
                            move || set(Some(i))
                        },
                        {
                            let set = set_hover.clone();
                            move || set(None)
                        },
                    ),
                )
            });
            StackPanel::new()
                .spacing(10.0)
                .keyed_children(rows).into()
        };

        // 底部（滚动区内）：加载中 / 加载更多 / 无更多提示。分页栏固定在滚动区外（见函数末）
        let footer: View = if is_loading {
            Border::new()
                .padding(12.0)
                .horizontal_alignment(HorizontalAlignment::Center)
                .content(
                    StackPanel::new()
                        .spacing(8.0)
                        .horizontal_alignment(HorizontalAlignment::Center)
                        .children((
                            ProgressRing::new()
                                .is_active(true)
                                .is_indeterminate(true)
                                .width(24.0)
                                .height(24.0),
                            kit::text_block("正在加载…")
                                .font_size(12.0)
                                .foreground(kit::text_secondary()),
                        )),
                ).into()
        } else if has_more {
            // 列表底部的"加载更多"兜底按钮：滚动触底会自动加载（`viewer` 的滚动
            // 观察在 app.rs 侧注册），但用户可能停在底部而观察回调未再触发（例如
            // 结果只有一屏、没有滚动事件），此时按钮是确定能用的手动入口。
            // 判据用 `has_more`（对齐数据侧，见函数上方说明）。
            //
            // 防连发是 TOCTOU：真正忙位是 app.rs 的 `search_busy`，而传进来的
            // `is_loading_shared` 只是它在每次渲染时被覆写的**镜像**（app.rs 的
            // `Route::Search` 分支开头 `*search_loading = *search_busy`）→ 渲染期
            // 解引用的 bool 会漏掉"同帧内滚动通道刚占坑"的情况。渲染层能做的只有
            // ①回调内重新读这个共享 Arc（比渲染期快照新），②时间窗节流兜住连点。
            // 根因在 app.rs 的 `load_more` 闭包：它用**渲染期捕获**的
            // `set_page.call(search_page + 1)`，既不置忙也不读实时页码；滚动通道
            // 则是"本周期占坑 + `self.search_page += 1`"。两条路径叠加时按钮会用
            // 陈旧页码回写 → 页码倒退 / 重复拉同一页。渲染层拿不到实时页码（只有
            // 渲染快照 `page`），根治要么让 app.rs 的 load_more 先占坑再读共享页码，
            // 要么把 `has_more` / 页码共享槽直接作为形参传进来。
            let loading = is_loading_shared.clone();
            let load_more = load_more.clone();
            Border::new()
                .padding(12.0)
                .horizontal_alignment(HorizontalAlignment::Center)
                .content(
                    Button::new()
                        .on_click(move || {
                            // ① 忙则丢弃：**回调内**重新读共享忙槽，不用渲染期
                            //    解引用的 bool（那是更旧的一帧）。
                            if *loading.lock().unwrap() {
                                return;
                            }
                            // ② 节流兜底：一次点击后 LOAD_MORE_THROTTLE 内的重复
                            //    点击直接丢弃，挡住与滚动通道叠加导致的同帧双发。
                            let now = Instant::now();
                            let too_soon = LOAD_MORE_LAST_AT.with(|at| {
                                let too_soon = at.get().is_some_and(|prev| {
                                    now.duration_since(prev) < LOAD_MORE_THROTTLE
                                });
                                if !too_soon {
                                    at.set(Some(now));
                                }
                                too_soon
                            });
                            if too_soon {
                                return;
                            }
                            load_more();
                        })
                        .content("加载更多"),
                ).into()
        } else {
            Border::new()
                .padding(12.0)
                .horizontal_alignment(HorizontalAlignment::Center)
                .content(
                    kit::text_block("没有更多了")
                        .font_size(12.0)
                        .foreground(kit::text_secondary()),
                ).into()
        };

        StackPanel::new()
            .spacing(16.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .children((header, cards, footer)).into()
    } else {
        // 无结果：搜索已结束（非加载中、无错误）但一条都没拿到 —— 真正的兜底分支
        Border::new()
            .padding(12.0)
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .content(
                StackPanel::new()
                    .spacing(12.0)
                    .horizontal_alignment(HorizontalAlignment::Center)
                    .vertical_alignment(VerticalAlignment::Center)
                    .children((
                        kit::text_block(format!("没有找到相关{}", kind.empty_tip()))
                            .font_size(18.0)
                            .font_weight(FontWeight::BOLD),
                        kit::text_block(format!("换个关键词试试“{keyword}”"))
                            .foreground(kit::text_secondary()),
                    )),
            ).into()
    };

    // 内容区：结果区滚动。
    let content = StackPanel::new().spacing(14.0).children((result_area,));

    // 分页条（滚动区**外**的固定行）：reactor 的 `PipsPager` —— 就是 Windows UI
    // 库自带的那个分页控件（`Microsoft.UI.Xaml.Controls.PipsPager`；
    // `crates/tools/reactor/src/winui.toml` 里已绑定 `NumberOfPages` /
    // `SelectedPageIndex` / `MaxVisiblePips` 三个属性与 `SelectedIndexChanged` 事件，
    // reactor 侧 builder 见 `generated.rs` 的 `impl PipsPager`）。
    //
    // 它承担两件事：① 显示"结果一共几页、当前在第几页"；② 点圆点**直接跳页**。
    // 顺序浏览仍是触底自动加载（无限滚动，PiliPlus 上游同款）——两者共用同一条
    // `on_goto_page` 通道：跳页 = 整页替换（app.rs 侧 `search_replace = true`），
    // 触底追加 = extend（`search_replace = false`）。
    //
    // 只在 `total` 可信且真的多于一页时出现：B 站搜索的 `total` 常虚高、也可能为
    // 0（见上方 `has_more` 的说明），拿它画页码会造出一条"点不完又跳不动"的横条。
    let total_pages_i = total_pages.max(1);
    let pager: View = if items.is_empty() || total == 0 || total_pages_i <= 1 {
        StackPanel::new().into()
    } else {
        StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(12.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Center)
            .children((
                PipsPager::new()
                    .number_of_pages(total_pages_i as i32)
                    // ⚠️ 迁移（2026-10-24 合并后）：`selected_page_index` 回到**裸 `i32`**，
                    // 而 `on_selected_index_changed` 收的是 `IntoUnitCallback` ——
                    // **零参数**回调（库侧把事件载荷固定成 `EventValue::Unit`，见
                    // `generated_declarations.rs` 的 `EventId::SelectedIndexChanged`），
                    // 且 `PipsPager` 没有任何"读回当前页"的入口。
                    //
                    // **能力缺口 + 补救**：库这版收走了事件载荷 → 圆点跳页做不了。
                    // 但"跳到上一页/下一页"的意图不需要对手指点的那个点建索引，
                    // 用当前页就能算出来，所以这里补一对**上一页 / 下一页按钮**
                    // 把能力接回（仍走同一条 `on_goto_page` 整页替换通道）。
                    // 圆点保留为**纯进度指示**（下方文字照旧写"第 X / Y 页"），
                    // 顺序浏览的主力仍是一直就有的"触底自动加载"。
                    // 待库侧恢复事件载荷（或提供读值口径）后，可再补"点圆点直达"。
                    .selected_page_index(page.max(1) as i32 - 1)
                    .max_visible_pips(PIPS_MAX_VISIBLE),
                {
                    let cur = page.max(1);
                    let prev = on_goto_page.clone();
                    let next = on_goto_page.clone();
                    StackPanel::new()
                        .orientation(Orientation::Horizontal)
                        .spacing(8.0)
                        .vertical_alignment(VerticalAlignment::Center)
                        .children((
                            Button::new()
                                .content("上一页")
                                .is_enabled(cur > 1)
                                .on_click(move || prev(cur.saturating_sub(1))),
                            Button::new()
                                .content("下一页")
                                .is_enabled((cur as usize) < total_pages_i)
                                .on_click(move || next(cur + 1)),
                        ))
                },
                kit::text_block(format!(
                    "第 {} / {} 页 · 可翻页，向下滚动继续加载",
                    page.max(1),
                    total_pages_i
                ))
                .font_size(12.0)
                .foreground(kit::text_secondary()),
            ))
            .into()
    };

    // ⚠️ 页面根必须是 **Grid（Auto / STAR）**，不能是垂直 `StackPanel`：
    // 垂直 StackPanel 沿主轴给子元素**无限高度约束**，包着 ScrollViewer 的 Border
    // 因此拿到 Infinity → ScrollViewer 把自身高度撑到内容高度
    // （extent == viewport → 滚动范围 0），滚轮与滚动条一起失效：用户只能看到首屏
    // 那几张卡，往下既滚不动、也永远触发不了触底加载。这正是"只能显示一屏的卡片，
    // 不能显示更多，也不能上下滚动"的成因。
    // 同一条依据在本仓库已付过两次代价：首页 `home.rs`（`.grid_row(1)` 那段：
    // "Auto 行测量时给子元素的高度约束是无限的 → ScrollViewer 认为空间用不完、
    // 不产生滚动范围"）与 app.rs 顶层（"必须用 grid 双行（Auto/STAR）而非 vstack"）。
    // 行 0 = 搜索栏、行 1 = 结果滚动区（STAR，唯一有有限高约束的行）、行 2 = 分页条。
    let scroll_area = Border::new()
        .padding(20.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        // ⚠️ `grid_row` 必须在 `.content()` **之前**调用：`content()` 返回的是
        // `View`，而 `grid_row` 只实现在 `LayoutControl` 上（`View` 不在其实现
        // 列表里）——`history_chip` 里那条同款说明说的就是这件事。
        .grid_row(1)
        .content(
            ScrollViewer::new()
                .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible)
                // 滚动观察锚点（触底自动加载下一页）。
                // 空态 / 加载 / 失败 / 结果态**共用同一个** ScrollViewer：旧实现只在
                // 结果态挂 `.element_ref(viewer)`，从空态切到结果态时引用要等一次
                // 重新绑定，首次触底回调因此可能落在"还没有数据"的那一拍。
            // ⚠️ 新版 `ScrollViewer` 不支持 `element_ref`（滚动观察已移除）。
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .vertical_alignment(VerticalAlignment::Stretch)
                .content(content),
        );

    Grid::new()
        .columns([GridLength::STAR])
        .rows([GridLength::Auto, GridLength::STAR, GridLength::Auto])
        .children((
            // `bar` 是 `View`（`StackPanel` 的产物）：`View` 挂不了 grid 位置
            // （`grid_row` 在 `LayoutControl` 上，`View` 不在其实现列表里 ——
            // 见 `history_chip` 的同款说明），包一层 Border 只负责定位。
            Border::new()
                .padding(Thickness::new(0.0, 0.0, 0.0, 6.0))
                .grid_row(0)
                .content(bar),
            scroll_area,
            Border::new()
                .padding(Thickness::new(20.0, 0.0, 20.0, 12.0))
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .grid_row(2)
                .content(pager),
        )).into()
}

/// 每页结果数（bpi-rs 搜索接口 page_size 默认值）
const PAGE_SIZE: usize = 20;

/// 搜索结果列表保留上限：**必须与 app.rs 的 `SEARCH_MAX_ITEMS` 保持一致**。
/// footer 的"有没有更多"要复现数据侧判据 `loaded < SEARCH_MAX_ITEMS`，而渲染层
/// 拿不到对方的常量，只能镜像一份（本批次不动 app.rs）。根治办法是 app.rs 把
/// `has_more` 作为形参直接传进来。
const SEARCH_ITEMS_CAP: usize = 300;

/// 「加载更多」按钮的节流窗口（见列表 footer 处的说明）。
const LOAD_MORE_THROTTLE: Duration = Duration::from_millis(250);

/// 分页条（`PipsPager`）同时显示的最大圆点数：超出时官方控件自动在两端折成
/// "…"（点省略号会滚动圆点条），页数再多也不会把这一行撑成一条横线。
/// 7 是 WinUI Gallery 里 `PipsPager` 示例的常用档位。
const PIPS_MAX_VISIBLE: i32 = 7;

thread_local! {
    /// 「加载更多」按钮的上次点击时刻：点击回调同步跑在 UI 线程（与渲染同线程），
    /// thread_local + Cell 够用；跨渲染保留 → 同一串连点只有第一下生效。
    static LOAD_MORE_LAST_AT: Cell<Option<Instant>> = Cell::new(None);
}

/// 搜索输入的 pending 缓冲区：AutoSuggestBox 的 `TextChanged` 只写这里，
/// 提交按钮读它。搜索框**完全非受控**（回写控件 value 会打断 IME 组合）。
static SEARCH_INPUT_PENDING: Mutex<String> = Mutex::new(String::new());

thread_local! {
    /// `TextChanged` 的稳定 Callback：thread_local 持有，跨渲染复用同一个 Arc，
    /// 避免 reconciler 反复 detach/attach 打断 TSF 组合上下文（微信输入法崩溃诱因）。
    // ⚠️ 迁移：新版 `on_text_changed` 的载荷是 `Rc<str>`（旧版是 `String`）。
    static ON_SEARCH_TEXT_CHANGED: Callback<Rc<str>> = Callback::new(|s: Rc<str>| {
        *SEARCH_INPUT_PENDING.lock().unwrap() = s.to_string();
    });
}

/// 搜索框里用户此刻的真实输入。
///
/// 这是 `AutoSuggestBox.Text` 的**声明值来源**。`Text` 是受控属性
/// （`feedback_contract = "synchronous_exact"`）：框架拿控件里的实际文字和每帧
/// 声明的值比对，不一致就立刻把控件拨回声明值。声明值如果恒为空串，用户每敲一个
/// 字都会在下一拍被清掉；若那一刻正好在 IME 组合，`SetText` 还会打断 TSF 会话把
/// 进程带崩（WER 88000fa8，msctf.dll / textinputframework.dll）。
/// 所以声明值必须始终等于控件此刻的内容。
pub fn pending_input() -> String {
    SEARCH_INPUT_PENDING.lock().unwrap().clone()
}

/// 写回 pending（同步，不触发重渲染）。
///
/// 提交路径（搜索按钮 / 热词 / 历史词条）写它之后，下一次渲染的声明值就是这个词，
/// 受控比对判定一致 —— 输入框跟着显示被提交的词，而不是被拨回旧内容。
pub fn set_pending_input(text: &str) {
    *SEARCH_INPUT_PENDING.lock().unwrap() = text.to_string();
}

/// 内容区顶部常驻搜索栏（PiliPlus 式）：一行 = 搜索输入框（AutoSuggestBox，中文
/// IME 正常）+ 搜索按钮；下一行 = 分类 tab。提交（右侧按钮 / 回车加速键）走
/// **同一个** on_submit，输入过程仅更新全局 pending cell，不触发网络请求
/// → 不打断 IME 合成。
/// 用 AutoSuggestBox 而非 TextBox 是 WinUI 3 Gallery 同款搜索控件（对微信输入法
/// 候选框集成更完整）；TextChanged 经 thread_local 稳定 Callback 只写 pending，
/// 避免 reconciler 反复 detach/attach 打断 TSF 组合上下文。
/// 首页与搜索页共用：首页输入提交即跳搜索页，tab 切换也进对应分类。
///
/// 搜索框**完全非受控**：只在首次挂载时经 `.text(input)` 设初值，后续渲染绝不
/// 回写（回写会打断 IME 组合 → 中文无法上屏/崩溃）。新版同样只在构造时写 text。
pub fn search_bar_ui(
    input: String,
    _on_input: impl Fn(String) + Clone + 'static,
    on_submit: impl Fn(String) + Clone + 'static,
    kind: SearchKind,
    on_select_kind: impl Fn(SearchKind) + Clone + 'static,
) -> View {
    // 输入过程仅更新全局 pending cell（不发请求、不重渲染）。
    // 用 Grid [STAR, Auto] 而非 hstack：横向 StackPanel 里子元素主轴不参与
    // Stretch（宽度取内容 → 搜索框又短又小），Grid STAR 列才让输入框真正占满。
    // 提交当前输入：右侧「搜索」按钮与下面的回车加速键**共用这一个闭包**，
    // 保证只有一条提交路径（读 pending 的当前文本 → 调用本函数收到的 `on_submit`，
    // 真源在 app.rs）。写两份就是第二套提交逻辑了。
    let submit_current = {
        let on_submit = on_submit.clone();
        move || {
            let cur = SEARCH_INPUT_PENDING.lock().unwrap().trim().to_string();
            on_submit(cur)
        }
    };
    // 回车 = 搜索：**用控件自己的 `QuerySubmitted` 事件**，不再用挂在外层 Grid 上的
    // 加速键，也不再让 `<用户标识>` 之类的未知量留在链路上。
    let on_query_submitted = {
        let submit = submit_current.clone();
        // ⚠️ 迁移：新版载荷是 `Rc<str>`。
        move |_query: Rc<str>| submit()
    };
    let row = Grid::new()
        .columns([GridLength::STAR, GridLength::Auto])
        .column_spacing(8.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        // 旧方案是把 Enter 加速键挂在承载搜索框的这层 Grid 上（加速键在"持有焦点的
        // 元素的祖先链"上被查找）。它留下了一个**静态层面无法排除**的疑点，旧注释
        // 原文就是："AutoSuggestBox 内部（它的 TextBox）按 Enter 时若把按键路由事件
        // 标记为已处理，加速键就不会触发……若确认被吞，备选是给 reactor 补
        // `AutoSuggestBox::QuerySubmitted` 绑定。"
        //
        // 那条备选已经落地：windows-reactor 补上了 `AutoSuggestBox::on_query_submitted`
        // （`winui.toml` 里 `[[control.event]] name = "QuerySubmitted"`，payload 取官方
        // 事件参数 `AutoSuggestBoxQuerySubmittedEventArgs.QueryText`）。官方文档原话：
        // "While focus is in the text box, press Enter or click the query icon."
        //
        // **有意不再挂加速键**：两条路径并存时，同一次回车会不会既走加速键又走本事件，
        // 恰恰取决于"按键有没有被吞"这个本地无法验证的未知量；只留控件自己的事件，
        // 就在结构上排除了重复提交的可能，不必再赌。
        // 选候选词时该事件同样会触发（此时 `ChosenSuggestion` 非 null）——对搜索框
        // 来说语义相同（都是"拿这段文本去搜"），所以不额外区分，也不重复接
        // `on_suggestion_chosen`。
        .children((
            AutoSuggestBox::new()
                .placeholder_text("搜索视频 / UP主 / 分区……")
                .on_text_changed(ON_SEARCH_TEXT_CHANGED.with(|cb| cb.clone()))
                // 回车 = 搜索（也覆盖"点查询图标"与"选中候选词"）：**控件自己的事件**，
                // 不再靠挂在外层 Grid 上的 Enter 加速键。理由见下方注释。
                .on_query_submitted(on_query_submitted)
                // PiliPlus AppBar 大搜索框：44 高 + 15px 字号，配大按钮。
                // 注意：TextChanged 只写 pending cell，绝不在此处回写 value 或触发
                // mutation —— AutoSuggestBox 的 SetText 会打断进行中的 IME 组合。
                .text(input)
                .height(44.0)
                .grid_column(0),
            Button::new()
                .on_click(submit_current.clone())
                .height(44.0)
                .grid_column(1)
                .content("搜索"),
        ));
    let tabs = tab_bar(kind, on_select_kind);
    StackPanel::new().spacing(10.0).children((row, tabs)).into()
}

/// 分类 tab 条（视频/番剧/影视/直播/用户/专栏，当前选中高亮）
///
/// 胶囊本体走 `kit::chip`（真按钮：hover / 按下 / 焦点 / 键盘激活），本函数只负责
/// 横向排布与 key。原先这里手拼 `Border + on_tapped`，鼠标移上去毫无反馈、Tab 键
/// 也走不到，与材质档那批胶囊又是另一套视觉。
fn tab_bar(kind: SearchKind, on_select: impl Fn(SearchKind) + Clone + 'static) -> View {
    let tabs = SearchKind::ALL.iter().map(|&k| {
        KeyedView::new(
            k.label().to_string(),
            kit::chip(k.label(), k == kind, {
                let os = on_select.clone();
                move || os(k)
            }),
        )
    });
    StackPanel::new()
        .orientation(Orientation::Horizontal)
        .spacing(8.0)
        .keyed_children(tabs).into()
}

/// 热搜条（前 10 个热搜词胶囊，点击即搜）
// 热搜条：[诊断] 暂从 search_home_page 移除（二分 submit 后首次呈现崩溃源候选），
// 修复后重新接线——保留实现避免回退时重写。
#[allow(dead_code)]
fn hot_bar(words: &[(String, u64)], on_search: impl Fn(String) + Clone + 'static) -> View {
    if words.is_empty() {
        return StackPanel::new().into();
    }
    let chips = words.iter().take(10).enumerate().map(|(i, (w, _heat))| {
        let rank_color = if i < 3 {
            kit::accent()
        } else {
            kit::text_secondary()
        };
        KeyedView::new(
            // ⚠️ key 必须唯一：之前直接用热搜词当 key，而热搜榜会返回**重复词**
            // （以及偶发的空串）→ reactor 抛 `DuplicateKey(Key(String("")))` 并
            // **直接终止进程**（用户点击热搜词条时闪退的根因）。前缀排名索引保证唯一。
            format!("hot-{i}-{w}"),
            Border::new()
                .corner_radius(12.0)
                .background(kit::card_bg())
                .border_brush(kit::card_border())
                .border_thickness(Thickness::uniform(1.0))
                .padding(8.0)
                .on_tapped({
                    let w = w.clone();
                    let on_search = on_search.clone();
                    move || on_search(w.clone())
                })
                .content(
                    StackPanel::new()
                        .orientation(Orientation::Horizontal)
                        .spacing(6.0)
                        .children((
                            kit::text_block(format!("{}", i + 1))
                                .font_size(12.0)
                                .font_weight(FontWeight::BOLD)
                                .foreground(rank_color),
                            kit::text_block(w).font_size(12.0).foreground(kit::text_secondary()),
                        )),
                ),
        )
    });
    StackPanel::new()
        .orientation(Orientation::Horizontal)
        .spacing(12.0)
        .children((
            kit::text_block("🔥 热搜")
                .font_size(12.0)
                .font_weight(FontWeight::BOLD)
                .foreground(kit::text_secondary()),
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(8.0)
                .keyed_children(chips),
        )).into()
}

/// 搜索视频结果：首页式竖版卡片网格（4 列 STAR 随窗口等比缩放）。
/// 卡片复刻首页 feed_card 视觉：灰底封面 + 时长角标 + hover 播放浮层 + 播放量/标题/UP名，
/// 点击卡片 → on_open_bvid 进播放窗口。标题 max_lines(2) 截断 → 卡片等高，网格行整齐。
const SEARCH_COVER_H: f64 = 140.0;
const SEARCH_TEXT_H: f64 = 86.0;

fn video_cards_grid(
    items: &[CategorySearchItem],
    hover: Option<usize>,
    on_open_bvid: impl Fn(String) + Clone + 'static,
    set_hover: impl Fn(Option<usize>) + Clone + 'static,
) -> View {
    const COLS: usize = 4;
    let cards: Vec<(String, View)> = items
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let on_open_bvid = on_open_bvid.clone();
            let set_hover = set_hover.clone();
            let hovered = hover == Some(i);
            let tapped = {
                let bvid = item.bvid.clone().unwrap_or_default();
                move || on_open_bvid(bvid.clone())
            };
            let entered = {
                let set = set_hover.clone();
                move |_info: PointerEventInfo| set(Some(i))
            };
            let exited = {
                let set = set_hover.clone();
                move || set(None)
            };
            (
                // 稳定 key（bvid + 索引）：单用 bvid 会在 B 站返回重复条目/空 bvid
                // 时触发 reactor 的 `DuplicateKey` fault（进程直接终止）。
                match item.bvid.as_deref() {
                    Some(b) if !b.is_empty() => format!("{b}-{i}"),
                    _ => format!("idx-{i}"),
                },
                search_video_card(item, hovered, tapped, entered, exited),
            )
        })
        .collect();
    // ⚠️ reactor 的 grid 不自动放置子元素——必须显式 grid_row/grid_column，
    // 否则所有卡片都叠在 (0,0)：搜索结果"只显示一张卡片 / 文字全重叠"的根因
    // （同首页重影）。4 列 → 第 i 张卡放 row=i/4、col=i%4。
    let placed = cards.into_iter().enumerate().map(|(i, (key, c))| {
        // 卡片是 View（if-else 产物）：包 border 获得 grid 位置修饰
        KeyedView::new(
            key,
            Border::new()
                .grid_row((i / COLS) as i32)
                .grid_column((i % COLS) as i32)
                .content(c),
        )
    });
    // ⚠️ 行高必须显式 rows(Auto×行数)：WinUI Grid 的 RowDefinitions 为空时
    // 不会为 grid_row 越界索引隐式建行（那是 WPF 行为）→ 20 张卡全部挤进
    // row 0（4 列 × 5 层重叠，视觉上"4 个卡片 + 标签文字重叠"）。显式声明
    // 行数，第 2+ 行才有布局空间正常排布。
    let row_count = items.len().div_ceil(COLS);
    Grid::new()
        .columns(repeat_n(GridLength::STAR, COLS))
        .rows(repeat_n(GridLength::Auto, row_count))
        .column_spacing(16.0)
        .row_spacing(16.0)
        .keyed_children(placed).into()
}

/// 单张视频结果卡片（竖版，复刻首页 feed_card 结构）
fn search_video_card(
    item: &CategorySearchItem,
    hovered: bool,
    tapped: impl Fn() + Clone + 'static,
    entered: impl Fn(PointerEventInfo) + Clone + 'static,
    exited: impl Fn() + Clone + 'static,
) -> View {
    let duration = fmt_duration(item.duration_secs);
    let cover_uri = display_uri(&item.cover);
    // 封面（grid 叠放：灰底占位 + 图片 + 时长角标 + hover 播放浮层）
    let cover: View = Grid::new()
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .children((
            Border::new()
                .background(Color {
                    a: 255,
                    r: 0x1F,
                    g: 0x1F,
                    b: 0x24,
                })
                .height(SEARCH_COVER_H).horizontal_alignment(HorizontalAlignment::Stretch).content(kit::text_block("")),
            Image::new()
                .source(cover_uri)
                .unwrap_or_else(|_| Image::new())
                .stretch(Stretch::UniformToFill)
                .height(SEARCH_COVER_H)
                .horizontal_alignment(HorizontalAlignment::Stretch),
            // 时长角标：Border 无 margin → 外层 Border 用 padding(6) 顶出同样的内缩
            Border::new()
                .padding(6.0)
                .horizontal_alignment(HorizontalAlignment::Right)
                .vertical_alignment(VerticalAlignment::Bottom)
                .content(
                    Border::new()
                        .background(Color {
                            a: 150,
                            r: 0,
                            g: 0,
                            b: 0,
                        })
                        .corner_radius(4.0)
                        .padding(4.0)
                        .content(kit::text_block(&duration).font_size(11.0).foreground(WHITE)),
                ),
            Border::new()
                .background(Color {
                    a: 110,
                    r: 0xFB,
                    g: 0x72,
                    b: 0x99,
                })
                .border_brush(kit::accent())
                .border_thickness(Thickness::uniform(2.0))
                .corner_radius(24.0)
                .width(48.0)
                .height(48.0)
                .opacity(if hovered { 1.0 } else { 0.0 })
                // hover 播放浮层的淡入淡出。此前这里的注释写着"新版 Border 无
                // with_opacity_transition"——**该说法已过时**：reactor 现在对 Border
                // 暴露了 `UIElement.OpacityTransition`（`Border::opacity_transition`，
                // 见 windows-rs `native/winui/generated.rs` 的 `BorderOpacityTransition`
                // 分支），所以浮层可以由 0↔1 补间出来，不必瞬时闪现。
                // 搜索页的结果列表**没有虚拟化**（一次全量渲染），所以可以用 opacity
                // 表达 hover 态；首页 / 直播页那两处虚拟化瀑布流不行，原因见
                // `ui/page/home.rs::feed_card` 里"所有卡都显示 hover 态"的说明。
                // ⚠️ 迁移：新版 `*_transition` 收裸 `Duration`（不再收 `Option`），
                // 而 `kit::motion` 在"关闭动画"档返回 `None` —— 用零时长等价表达。
                .opacity_transition(
                    kit::motion(kit::MotionRole::Hover).unwrap_or(std::time::Duration::ZERO),
                )
                .horizontal_alignment(HorizontalAlignment::Center)
                .vertical_alignment(VerticalAlignment::Center)
                .content(
                    kit::text_block("▶")
                        .font_size(16.0)
                        .foreground(WHITE)
                        .horizontal_alignment(HorizontalAlignment::Center)
                        .vertical_alignment(VerticalAlignment::Center),
                ),
        )).into();
    let cover = Border::new().corner_radius(8.0).content(cover);

    Border::new()
        .corner_radius(8.0)
        .background(kit::card_bg())
        .border_brush(if hovered { kit::accent() } else { kit::card_border() })
        .border_thickness(Thickness::uniform(1.0))
        // hover 上浮：与 `ui/card.rs::video_card` 同一套做法（上浮量同源，仍走
        // `card::CARD_HOVER_LIFT_DIP`）。位移是纯组合层属性——不参与布局、不会让
        // 网格重排，也不会像改 margin 那样把相邻卡片挤走。
        // `translation` 与 `translation_transition` 每拍都声明（未 hover 给 0.0），
        // 不用 `None` 清除：清除路径会连过渡属性一起摘掉，鼠标离开那一刻位移会
        // 瞬间跳回去。时长走动画档位真源，档位设「关闭」时返回 `None`（无补间）。
        // ⚠️ 迁移（2026-10-24）：`translation` 回到 `(x, y)` 两参形态。
        .translation(0.0, if hovered {
            -CARD_HOVER_LIFT_DIP
        } else {
            0.0
        })
        .translation_transition(
            kit::motion(kit::MotionRole::Hover).unwrap_or(std::time::Duration::ZERO),
        )
        .on_tapped(move || tapped())
        .on_pointer_entered(entered)
        .on_pointer_exited(move |_info: PointerEventInfo| exited())
        .content(
            // StackPanel 无 padding → 套 Border 提供内边距
            Border::new().padding(12.0).content(
                StackPanel::new().spacing(10.0).children((
                    cover,
                    // 文本区固定高（标题 2 行截断 → 所有卡片等高，网格行对齐）
                    StackPanel::new()
                        .spacing(10.0)
                        .height(SEARCH_TEXT_H)
                        .vertical_alignment(VerticalAlignment::Top)
                        .children((
                            kit::text_block(format!("{}播放", fmt_count(item.view)))
                                .foreground(kit::text_secondary())
                                .font_size(12.0),
                            kit::text_block(&item.title)
                                .font_size(15.0)
                                .font_weight(FontWeight::BOLD)
                                .max_lines(2)
                                .text_trimming(TextTrimming::CharacterEllipsis)
                                .foreground(if hovered { kit::accent() } else { kit::text_primary() }),
                            kit::text_block(&item.up_name)
                                .font_size(13.0)
                                .foreground(kit::text_secondary()),
                        )),
                )),
            ),
        ).into()
}

/// 单条分类结果卡片：左封面/头像 + 右侧信息（按 kind 不同布局与可点性）
fn category_row(
    item: &CategorySearchItem,
    hovered: bool,
    on_open_bvid: impl Fn(String) + Clone + 'static,
    on_open_live: impl Fn(u64) + Clone + 'static,
    on_open_up: impl Fn(u64) + Clone + 'static,
    on_open_pgc: impl Fn(u64) + Clone + 'static,
    on_open_article: impl Fn(i64) + Clone + 'static,
    on_enter: impl Fn() + Clone + 'static,
    on_exit: impl Fn() + Clone + 'static,
) -> View {
    let (cover, info) = match item.kind {
        SearchKind::Video => (
            cover_block(
                &item.cover,
                168.0,
                96.0,
                Some(fmt_duration(item.duration_secs)),
            ),
            video_info(item, hovered),
        ),
        SearchKind::Live => (
            cover_block(&item.cover, 168.0, 96.0, None),
            live_info(item, hovered),
        ),
        SearchKind::Bangumi | SearchKind::Movie => (
            cover_block(&item.cover, 112.0, 150.0, None),
            pgc_info(item, hovered),
        ),
        SearchKind::User => (avatar_block(&item.cover, 72.0), user_info(item, hovered)),
        SearchKind::Article => (
            cover_block(&item.cover, 120.0, 80.0, None),
            article_info(item, hovered),
        ),
    };

    // 点击目标只捕获需要的字段（kind/bvid/room_id/live_status/season_id/cvid）：
    // 旧实现把整条 CategorySearchItem（title/desc/areas/styles 等七八个 String）
    // clone 进 tapped 闭包，列表每次重渲染 × 每行一次深拷贝纯属浪费。
    let tap_kind = item.kind;
    let tap_bvid = item.bvid.clone();
    let tap_room_id = item.room_id;
    let tap_mid = item.mid;
    let tap_live_status = item.live_status;
    let tap_season_id = item.season_id;
    let tap_cvid = item.cvid;
    // 失败日志要能指出"哪一条点不开"，但绝大多数 kind 用不到标题 → 只有
    // 番剧/影视/专栏这三类才共享一份标题（`Rc<str>`：每行一次分配，不是深拷贝）。
    let tap_title: Option<Rc<str>> = matches!(
        tap_kind,
        SearchKind::Bangumi | SearchKind::Movie | SearchKind::Article
    )
    .then(|| Rc::from(item.title.as_str()));
    Border::new()
        .corner_radius(10.0)
        .background(kit::card_bg())
        .border_brush(if hovered { kit::accent() } else { kit::card_border() })
        .border_thickness(Thickness::uniform(1.0))
        // hover 上浮：与上面 `search_video_card`、以及 `ui/card.rs::video_card`
        // 完全同一套（上浮量同源、时长同源）。分类结果行与竖版结果卡在同一页里
        // 混用，hover 行为必须一致——一处浮一处不浮比两处都不浮更怪。
        // ⚠️ 迁移（2026-10-24）：`translation` 回到 `(x, y)` 两参形态。
        .translation(0.0, if hovered {
            -CARD_HOVER_LIFT_DIP
        } else {
            0.0
        })
        .translation_transition(
            kit::motion(kit::MotionRole::Hover).unwrap_or(std::time::Duration::ZERO),
        )
        .on_pointer_entered(move |_info: PointerEventInfo| on_enter())
        .on_pointer_exited(move |_info: PointerEventInfo| on_exit())
        .on_tapped(move || {
            match tap_kind {
                SearchKind::Video => {
                    if let Some(bvid) = &tap_bvid {
                        on_open_bvid(bvid.clone());
                    }
                }
                SearchKind::Live => {
                    if tap_live_status == 1 && let Some(rid) = tap_room_id {
                        on_open_live(rid);
                    }
                }
                SearchKind::User => {
                    // UP 主空间窗口（投稿 / 动态 / 直播都在里面）。复用「我的」页与
                    // 视频页作者入口的同一个实现，不另起一套。
                    if let Some(mid) = tap_mid
                        && mid > 0
                    {
                        on_open_up(mid as u64);
                    }
                }
                // 番剧 / 影视：PGC 详情窗口（封面+评分 / 剧集表可点播 / 简介 /
                // 演职人员 / 追番）。详情数据来自 `/pgc/view/web/season`，
                // 窗口见 `window::pgc`。
                SearchKind::Bangumi | SearchKind::Movie => {
                    if let Some(season_id) = tap_season_id
                        && season_id > 0
                    {
                        on_open_pgc(season_id);
                    } else {
                        // 接口没给 season_id（老数据/异常返回）：点不开就留一行日志，
                        // 不静默失败——用户反馈"点了没反应"时至少能查
                        diag(format!(
                            "[search] PGC 结果缺少 season_id，无法打开详情: {}",
                            tap_title.as_deref().unwrap_or("")
                        ));
                    }
                }
                // 专栏：阅读窗口（标题 / 作者 / 正文含图片 / 阅读点赞数），
                // 正文 HTML 或 opus 富文本两种形态都在 `api::article` 里解析。
                SearchKind::Article => {
                    if let Some(cvid) = tap_cvid
                        && cvid > 0
                    {
                        on_open_article(cvid);
                    } else {
                        diag(format!(
                            "[search] 专栏结果缺少 cvid，无法打开阅读窗口: {}",
                            tap_title.as_deref().unwrap_or("")
                        ));
                    }
                }
            }
        })
        // StackPanel 无 padding → 套 Border 提供内边距
        .content(
            Border::new().padding(10.0).content(
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(14.0)
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .children((cover, info)),
            ),
        ).into()
}

/// 横版封面（可带右下角时长角标）
fn cover_block(uri: &str, w: f64, h: f64, duration: Option<String>) -> View {
    let cover_uri = display_uri(uri);
    let img = Image::new()
        .source(cover_uri)
        .unwrap_or_else(|_| Image::new())
        .stretch(Stretch::UniformToFill)
        .width(w)
        .height(h)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch);
    let content: View = match duration {
        Some(d) => Grid::new().width(w).height(h).children((
            img,
            // Border 无 margin → 外层 Border 用 padding(6) 顶出同样的内缩
            Border::new()
                .padding(6.0)
                .horizontal_alignment(HorizontalAlignment::Right)
                .vertical_alignment(VerticalAlignment::Bottom)
                .content(
                    Border::new()
                        .background(Color {
                            a: 150,
                            r: 0,
                            g: 0,
                            b: 0,
                        })
                        .corner_radius(4.0)
                        .padding(4.0)
                        .content(kit::text_block(&d).font_size(11.0).foreground(WHITE)),
                ),
        )).into(),
        None => img.into(),
    };
    Border::new().corner_radius(6.0).content(content).into()
}

/// 圆形头像（用户）
fn avatar_block(uri: &str, size: f64) -> View {
    let cover_uri = display_uri(uri);
    Border::new()
        .corner_radius(size / 2.0)
        .border_brush(kit::card_border())
        .border_thickness(Thickness::uniform(1.0))
        .content(
            Image::new()
                .source(cover_uri)
                .unwrap_or_else(|_| Image::new())
                .stretch(Stretch::UniformToFill)
                .width(size)
                .height(size),
        ).into()
}

/// 视频信息：标题 + UP主·播放·弹幕·时间
fn video_info(item: &CategorySearchItem, hovered: bool) -> View {
    let meta = format!(
        "{} · {}播放 · {}弹幕 · {}",
        item.up_name,
        fmt_count(item.view),
        fmt_count(item.danmaku),
        fmt_relative(item.pubdate_secs),
    );
    StackPanel::new()
        .spacing(6.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .children((
            kit::text_block(&item.title)
                .font_size(15.0)
                .font_weight(FontWeight::BOLD)
                .foreground(if hovered { kit::accent() } else { kit::text_primary() }),
            kit::text_block(&meta).font_size(12.0).foreground(kit::text_secondary()),
        )).into()
}

/// 直播信息：标题 + 直播中/未开播 · UP主 · 在线人数 · 分区
fn live_info(item: &CategorySearchItem, hovered: bool) -> View {
    let mut title_elems: Vec<(String, View)> = vec![(
        "title".to_string(),
        kit::text_block(&item.title)
            .font_size(15.0)
            .font_weight(FontWeight::BOLD)
            .foreground(if hovered { kit::accent() } else { kit::text_primary() })
            .into(),
    )];
    if item.live_status == 1 {
        title_elems.push((
            "badge".to_string(),
            Border::new()
                .background(kit::accent())
                .corner_radius(3.0)
                .padding(3.0)
                .content(
                    kit::text_block("直播中")
                        .font_size(10.0)
                        .foreground(WHITE)
                        .font_weight(FontWeight::BOLD),
                ).into(),
        ));
    }
    let meta = format!(
        "{} · {}人观看{}",
        item.up_name,
        fmt_count(item.online.max(0) as u64),
        if item.areas.is_empty() {
            String::new()
        } else {
            format!(" · {}", item.areas)
        },
    );
    StackPanel::new()
        .spacing(6.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .children((
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(8.0)
                .keyed_children(
                    title_elems.into_iter().map(|(k, v)| KeyedView::new(k, v)),
                ),
            kit::text_block(&meta).font_size(12.0).foreground(kit::text_secondary()),
        )).into()
}

/// 番剧/影视信息：标题 + 角标 + ★评分 · 地区 · 类型 + 简介
fn pgc_info(item: &CategorySearchItem, hovered: bool) -> View {
    let mut title_elems: Vec<(String, View)> = vec![(
        "title".to_string(),
        kit::text_block(&item.title)
            .font_size(15.0)
            .font_weight(FontWeight::BOLD)
            .foreground(if hovered { kit::accent() } else { kit::text_primary() })
            .into(),
    )];
    if !item.badge.is_empty() {
        title_elems.push((
            "badge".to_string(),
            Border::new()
                .border_brush(kit::accent())
                .border_thickness(Thickness::uniform(1.0))
                .corner_radius(3.0)
                .padding(2.0)
                .content(
                    kit::text_block(&item.badge)
                        .font_size(10.0)
                        .foreground(kit::accent()),
                ).into(),
        ));
    }
    let mut meta_parts: Vec<String> = Vec::new();
    if let Some(s) = item.score
        && s > 0.0
    {
            meta_parts.push(format!("★ {s:.1}"));
        }
    if !item.areas.is_empty() {
        meta_parts.push(item.areas.clone());
    }
    if !item.styles.is_empty() {
        meta_parts.push(item.styles.clone());
    }
    let mut lines: Vec<(String, View)> = vec![
        (
            "title-row".to_string(),
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(8.0)
                .keyed_children(
                    title_elems.into_iter().map(|(k, v)| KeyedView::new(k, v)),
                ).into(),
        ),
        (
            "meta".to_string(),
            kit::text_block(meta_parts.join(" · "))
                .font_size(12.0)
                .foreground(kit::text_secondary())
                .into(),
        ),
    ];
    if !item.desc.is_empty() {
        lines.push((
            "desc".to_string(),
            kit::text_block(clip(&item.desc, 80))
                .font_size(12.0)
                .foreground(kit::text_secondary())
                .into(),
        ));
    }
    StackPanel::new()
        .spacing(6.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .keyed_children(
            lines.into_iter().map(|(k, v)| KeyedView::new(k, v)),
        ).into()
}

/// 用户信息：用户名 + 粉丝·视频数 + 简介（+ 直播中标记）
fn user_info(item: &CategorySearchItem, hovered: bool) -> View {
    let meta = format!(
        "{}粉丝 · {}视频{}",
        fmt_count(item.fans.max(0) as u64),
        item.videos_count.max(0),
        if item.live_status == 1 { " · 🔴 直播中" } else { "" },
    );
    let mut lines: Vec<(String, View)> = vec![
        (
            "title".to_string(),
            kit::text_block(&item.title)
                .font_size(15.0)
                .font_weight(FontWeight::BOLD)
                .foreground(if hovered { kit::accent() } else { kit::text_primary() })
                .into(),
        ),
        (
            "meta".to_string(),
            kit::text_block(&meta).font_size(12.0).foreground(kit::text_secondary()).into(),
        ),
    ];
    if !item.desc.is_empty() {
        lines.push((
            "desc".to_string(),
            kit::text_block(clip(&item.desc, 80))
                .font_size(12.0)
                .foreground(kit::text_secondary())
                .into(),
        ));
    }
    StackPanel::new()
        .spacing(6.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .keyed_children(
            lines.into_iter().map(|(k, v)| KeyedView::new(k, v)),
        ).into()
}

/// 专栏信息：标题 + 分类角标 + 点赞·评论·时间 + 摘要
fn article_info(item: &CategorySearchItem, hovered: bool) -> View {
    let mut title_elems: Vec<(String, View)> = vec![(
        "title".to_string(),
        kit::text_block(&item.title)
            .font_size(15.0)
            .font_weight(FontWeight::BOLD)
            .foreground(if hovered { kit::accent() } else { kit::text_primary() })
            .into(),
    )];
    if !item.badge.is_empty() {
        title_elems.push((
            "badge".to_string(),
            Border::new()
                .border_brush(kit::accent())
                .border_thickness(Thickness::uniform(1.0))
                .corner_radius(3.0)
                .padding(2.0)
                .content(
                    kit::text_block(&item.badge)
                        .font_size(10.0)
                        .foreground(kit::accent()),
                ).into(),
        ));
    }
    let meta = format!(
        "{}点赞 · {}评论 · {}",
        fmt_count(item.like.max(0) as u64),
        fmt_count(item.reply.max(0) as u64),
        fmt_relative(item.pubdate_secs),
    );
    let mut lines: Vec<(String, View)> = vec![
        (
            "title-row".to_string(),
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(8.0)
                .keyed_children(
                    title_elems.into_iter().map(|(k, v)| KeyedView::new(k, v)),
                ).into(),
        ),
        (
            "meta".to_string(),
            kit::text_block(&meta).font_size(12.0).foreground(kit::text_secondary()).into(),
        ),
    ];
    if !item.desc.is_empty() {
        lines.push((
            "desc".to_string(),
            kit::text_block(clip(&item.desc, 60))
                .font_size(12.0)
                .foreground(kit::text_secondary())
                .into(),
        ));
    }
    StackPanel::new()
        .spacing(6.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .keyed_children(
            lines.into_iter().map(|(k, v)| KeyedView::new(k, v)),
        ).into()
}

/// 截断到 `max_chars` 字符（UTF-8 安全），超出加省略号
fn clip(s: &str, max_chars: usize) -> String {
    // **短路，不把整条文本收成 `Vec<char>`**：原实现先 `s.chars().collect()`
    // （4 字节/字，一条 500 字简介 = 2KB 分配），再判断要不要截。这条函数在
    // 分类结果列表里**每行每次渲染**都调（列表无虚拟化，条目可达几百），
    // 于是"绝大多数根本不超长"的文本也被整条收一遍。
    //
    // `char_indices().nth(max_chars)` 直接给出第 `max_chars` 个字符的字节下标，
    // 命中即说明超长；不命中（`None`）说明不足，逐字输出完全一致。
    match s.char_indices().nth(max_chars) {
        Some((byte_idx, _)) => format!("{}…", &s[..byte_idx]),
        None => s.to_string(),
    }
}

// ---- 空关键词搜索首页 ----

/// 搜索首页：搜索栏（含 tab）+ 最近搜索（chips，可折叠/清除）+ 热搜榜。
/// 空关键词进入搜索页时渲染（输入框未提交 / 导航"搜索"入口），
/// 让分类 tab 与热搜在无搜索时也常驻可见。
#[allow(clippy::too_many_arguments)]
fn search_home_page(
    bar: View,
    hotwords: &[(String, u64)],
    history: &[String],
    history_collapsed: bool,
    on_toggle_history: impl Fn() + Clone + 'static,
    on_clear_history: impl Fn() + Clone + 'static,
    on_remove_history: impl Fn(usize) + Clone + 'static,
    on_search_word: impl Fn(String) + Clone + 'static,
) -> View {
    let mut blocks: Vec<(String, View)> = Vec::new();
    if !history.is_empty() {
        blocks.push((
            "history".to_string(),
            history_block(
                history,
                history_collapsed,
                on_toggle_history,
                on_clear_history,
                on_remove_history,
                on_search_word.clone(),
            ),
        ));
    }
    if !hotwords.is_empty() {
        blocks.push((
            "hot".to_string(),
            hot_board(hotwords, on_search_word.clone()),
        ));
    }
    let content = StackPanel::new()
        .spacing(16.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .keyed_children(
            blocks.into_iter().map(|(k, v)| KeyedView::new(k, v)),
        );
    // ⚠️ 与结果页同一条依据（见 `search_ui` 末尾那段完整说明）：页面根必须是
    // **Grid（Auto / STAR）**，不能是垂直 StackPanel —— 后者沿主轴给子元素无限高
    // 约束，ScrollViewer 于是把自身撑到内容高度、滚动范围归零，滚轮和滚动条一起
    // 失效。搜索首页同样会超过一屏（热搜榜 20 行 + 历史 4 列多行）。
    //
    // 顺带把搜索栏从滚动区里挪出来钉在顶部（两态结构一致）：空态与结果态的
    // `AutoSuggestBox` 落在同一个位置、同一层包装里，reconcile 时不会被重建 ——
    // 这个控件的 `SetText`/重建都会打断 TSF 组合（见 `pending_input` 的说明），
    // 少一次重建就少一次踩它的机会。
    Grid::new()
        .columns([GridLength::STAR])
        .rows([GridLength::Auto, GridLength::STAR])
        .children((
            Border::new()
                .padding(Thickness::new(20.0, 20.0, 20.0, 6.0))
                .grid_row(0)
                .content(bar),
            Border::new()
                .padding(Thickness::new(20.0, 0.0, 20.0, 20.0))
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .vertical_alignment(VerticalAlignment::Stretch)
                .grid_row(1)
                .content(
                    ScrollViewer::new()
                        .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible)
                        .horizontal_alignment(HorizontalAlignment::Stretch)
                        .vertical_alignment(VerticalAlignment::Stretch)
                        .content(content),
                ),
        )).into()
}

/// 历史条目 → 网格位置（行、列）：`cols` 列流式排布，第 `index` 条落在
/// `(index / cols, index % cols)`。
///
/// 抽成纯函数是为了让"两条历史不得落在同一格"这条不变量可被测试锁住
/// （`tests::history_grid_places_every_entry_in_its_own_cell`）——
/// 原先这个 `(i / 4, i % 4)` 直接算在渲染代码里，改错/漏传没有编译期或
/// 测试期信号，只能等用户截图看到"字全叠在一起"。位置算错是**可见的**
/// 布局缺陷（见 `history_block` 里 `.rows(..)` 那段），所以它值得一条测试。
fn history_cell_pos(index: usize, cols: usize) -> (i32, i32) {
    let cols = cols.max(1);
    ((index / cols) as i32, (index % cols) as i32)
}

/// 历史网格要声明的行数：`len` 条按 `cols` 列排布占几行（至少 1 行）。
///
/// 与 [`history_cell_pos`] 配对使用 —— 外层 Grid 的 `.rows(..)` 必须覆盖所有条目
/// 的行号，否则越出行号的那批 chip 会全部落回 row 0 互相重叠。这对函数放在一起，
/// 才能让"位置"与"容器容量"这条约束被同一条测试锁住
/// （`tests::history_grid_declares_a_row_for_every_entry`）。
fn history_row_count(len: usize, cols: usize) -> usize {
    let cols = cols.max(1);
    len.div_ceil(cols).max(1)
}

/// 最近搜索：标题行（折叠开关 + 全部清除）+ 4 列 chip 流式排布。
/// 每个 chip = 主体按钮（点击即搜）+ 右侧 × 按钮（删除该条）——两者是兄弟
/// 节点而非嵌套，避免 Tapped 冒泡导致「搜索+删除」同时触发。
fn history_block(
    history: &[String],
    collapsed: bool,
    on_toggle: impl Fn() + Clone + 'static,
    on_clear: impl Fn() + Clone + 'static,
    on_remove: impl Fn(usize) + Clone + 'static,
    on_search: impl Fn(String) + Clone + 'static,
) -> View {
    const COLS: usize = 4;
    let header = Grid::new()
        .columns([GridLength::STAR, GridLength::Auto, GridLength::Auto])
        .column_spacing(4.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .children((
            kit::text_block("最近搜索")
                .font_size(15.0)
                .font_weight(FontWeight::BOLD)
                .foreground(kit::text_primary())
                .grid_column(0),
            Button::new()
                .on_click(on_toggle)
                // 上下内边距清零：模板默认 Padding 是 11,5,11,6（同 history_chip
                // 里那段依据），28px 硬高度下内容区只剩 17px，而 14px 字号单行
                // 约 19px —— 字形贴着上下边框、有被裁的风险。左右保留 11px，
                // 宽度本来就是内容自适应，横向手感不变。
                .padding(Thickness::new(11.0, 0.0, 11.0, 0.0))
                .height(28.0)
                .grid_column(1)
                .content(if collapsed { "▸" } else { "▾" }),
            Button::new()
                .on_click(on_clear)
                // 同上：28px 硬高度下必须把模板的上下内边距让出来给字形。
                .padding(Thickness::new(11.0, 0.0, 11.0, 0.0))
                .height(28.0)
                .grid_column(2)
                .content("全部清除"),
        ));

    let chips: View = if collapsed {
        StackPanel::new().into()
    } else {
        let cells = history.iter().enumerate().map(|(i, w)| {
            // ⚠️ 位置必须由外层 Grid 读取：`grid_row`/`grid_column` 是附加属性，
            // 它们是**父 Grid 读取子元素**（`Grid.GetRow(child)`），所以设在内层
            // 那个 `history_chip` 的根 Grid 上是对的 —— `KeyedView` 不插入包装
            // 元素层（reactor 的 `ViewKind::Children` 直接 `InsertChild` 到父节点，
            // 见 `core/pump/planner/view.rs` 的 mount 分支），内层 Grid 就是外层
            // Grid 的直接子元素。
            let (row, col) = history_cell_pos(i, COLS);
            KeyedView::new(
                // key 必须唯一：历史是从磁盘文件（`data_dir/search_history.txt`）
                // 读回的，写入路径虽然去重（app.rs `search_history_push`），但外部
                // 编辑文件可以留下重复行 → 拿词本身当 key 会撞 reactor 的唯一约束
                // （`DuplicateKey`：关掉整个窗口 / 退出 UI 线程，不是"丢一帧"）。
                // 序号保证唯一；空行虽在
                // `search_history_load` 已过滤，序号顺带也把空串 key 一并消掉。
                format!("hist-{i}"),
                history_chip(w, i, row, col, on_search.clone(), on_remove.clone()),
            )
        });
        // ⚠️ 行数必须显式声明（与 `video_cards_grid` 同一条依据，勿删）：
        // WinUI 的 `Grid` 在 `RowDefinitions` 为空时只有一行，**不会**为
        // `Grid.Row = N` 的越界索引隐式建行（隐式建行是 WPF 的行为）。缺了这行
        // `.rows(..)` 时，所有 chip 都落在 row 0：4 列各叠一摞、每摞 `history.len()/4`
        // 层 —— 用户看到的就是"搜索历史那一栏字全叠在一起、标签乱成一团"。
        // 附带：`row_spacing` 也只有在存在第 2+ 行时才有效。
        // 行数与位置同源（`history_row_count` / `history_cell_pos`），两者的关系由
        // `tests::history_grid_declares_a_row_for_every_entry` 锁住。
        let row_count = history_row_count(history.len(), COLS);
        Grid::new()
            .columns(vec![GridLength::STAR; COLS])
            .rows(repeat_n(GridLength::Auto, row_count))
            .row_spacing(8.0)
            .column_spacing(8.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .keyed_children(cells).into()
    };

    Border::new()
        .corner_radius(12.0)
        .background(kit::card_bg())
        .border_brush(kit::card_border())
        .border_thickness(Thickness::uniform(1.0))
        .padding(16.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .content(StackPanel::new().spacing(12.0).children((header, chips))).into()
}

/// 单个历史 chip：主体胶囊（点击即搜）+ × 按钮（删除该条）。
/// 主体与 × 按钮为兄弟节点而非嵌套——Tapped 是路由事件，嵌套会让「搜索」与「删除」
/// 一起触发。
///
/// 主体走 `kit::chip`（真按钮：hover / 按下 / 焦点 / 回车空格激活）。原先那段注释
/// 说"`Button` 没有 `corner_radius` 样式 API"是**过时的**：reactor 的 `Button` 有
/// `corner_radius`（见 `generated.rs` 的 `Button` builders），只是没有
/// `border_thickness`。为了一个描边放弃整个交互态不划算——圆角统一到 8px 之后，
/// 历史 chip 与它周边其它胶囊也终于同一形制了。
fn history_chip(
    word: &str,
    index: usize,
    row: i32,
    col: i32,
    on_search: impl Fn(String) + Clone + 'static,
    on_remove: impl Fn(usize) + Clone + 'static,
) -> View {
    let w = word.to_string();
    // `View` 挂不了 grid 位置（`grid_column` 在 `LayoutControl` 上，`View` 不在其
    // 实现列表里）→ 外面包一层 `Border` 承载网格位置，`kit::chip` 的返回值放进
    // `content`。内边距交给按钮自己，这层 Border 只负责定位。
    let body = Border::new()
        .grid_column(0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .content(kit::chip(w.clone(), false, {
            let os = on_search.clone();
            move || os(w.clone())
        }));
    Grid::new()
        .columns([GridLength::STAR, GridLength::Auto])
        .column_spacing(4.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .grid_row(row)
        .grid_column(col)
        .children((
            body,
            Button::new()
                .on_click({
                    let or = on_remove.clone();
                    move || or(index)
                })
                // ⚠️ 必须显式清零模板内边距，否则字形会被 ContentPresenter 裁掉。
                // 依据（WindowsAppSDK 的 `Themes/Generic.xaml`，此处引用本机
                // 2.3.6 的副本，1.8.x/2.x 各版本该行同值）：
                //   `DefaultButtonStyle` 里 `<Setter Property="Padding"
                //   Value="{StaticResource ButtonPadding}"/>`，而
                //   `<Thickness x:Key="ButtonPadding">11,5,11,6</Thickness>`
                // （reactor 侧对应 `generated.rs` 的 `BUTTON_PROPERTIES`：
                //   `ButtonPadding` 默认是 `Property::Inherited` = 不声明，交给
                //   控件原生默认值 → 就是上面这 11px）。28px 外框减掉左右各 11px
                // 只剩 6px 内容区，远小于 14px 字号下 "✕" 的字形宽度（约 13–14px）
                // → 字形被裁（用户看到的就是右侧那个"缺了一半的 ✕"）。
                // 清零后内容区 = 外框，✕ 完整可见。
                .padding(Thickness::uniform(0.0))
                // 32×32：点击热区不小于 32px（原 28px 偏小），内容区仍然放得下 ✕。
                .width(32.0)
                .height(32.0)
                // 8px 与全站卡片/胶囊同一档圆角（模板默认是 ControlCornerRadius = 4）。
                .corner_radius(8.0)
                .grid_column(1)
                .content("✕"),
        )).into()
}

/// 热搜榜（前 20，双列：排名 + 词 + 热度，前三高亮，点击即搜）

// 热搜行三态底色走 `kit::panel_bg*` 真源（实底面板色阶，跟随系统明暗）。
//
// 三个都必须**不透明**：热搜行原本靠"有背景"来保证命中测试（裸 StackPanel 的
// 空白处点击会穿透），半透明底虽然也参与命中测试，但行与行之间会透出材质、
// 读起来发虚；保持不透明也与它原来在视觉上的"实心行"定位一致。浅色主题下是
// 近白面板 + 压暗一档的悬停/按下，而不是"深色行压深色字"。

fn hot_board(words: &[(String, u64)], on_search: impl Fn(String) + Clone + 'static) -> View {
    if words.is_empty() {
        return StackPanel::new().into();
    }
    let ranked: Vec<(usize, &(String, u64))> = words.iter().take(20).enumerate().collect();
    let mid = ranked.len().div_ceil(2);
    let (left, right) = ranked.split_at(mid);
    let col = |rows: &[(usize, &(String, u64))], column: i32| -> View {
        let items = rows.iter().map(|(rank, (w, heat))| {
            let rank_color = if *rank < 3 { kit::accent() } else { kit::text_secondary() };
            KeyedView::new(
                // ⚠️ key 必须唯一：热搜榜会返回**重复词**（以及偶发的空串），
                // 直接拿词本身当 key 会撞 keyed 集合的唯一约束 → reactor 抛
                // `DuplicateKey`，用户点热搜词条时闪退。前缀排名索引保证唯一。
                // （这条教训原本只写在已废弃的 `hot_bar` 里，而真正渲染的是
                // 本函数 → 修复落空过一次，勿再改回。）
                format!("hot-{rank}-{w}"),
                // 真 `Button`，不是 `Border + on_tapped`：本行是"点击即搜"的主入口
                // （整块都能点、点完就换结果页），旧写法既没有 hover、也没有按下反馈，
                // 键盘 Tab 完全到不了它——鼠标用户要试探着点，纯键盘用户根本用不了。
                //
                // 外观仍然是原来那块深色行（`#2E3036` / 悬停提亮 / 按下压暗），但不再
                // 直接设 `background`：按钮模板在 PointerOver / Pressed 两个视觉状态下
                // 会用**动画**把 ContentPresenter.Background 换成
                // `ButtonBackgroundPointerOver` / `ButtonBackgroundPressed`
                // （动画优先级高于本地值），直接设 background 只会在鼠标移入的瞬间被
                // 换回模板默认的浅灰。所以颜色统一走 `resource_overrides` 覆写这几个
                // 主题资源键——模板查的就是它们，覆写后三态各自正确。
                // （`core/pump/tests/resource_overrides.rs` 用的正是 `ButtonBackground`
                // 这个键，这条路径是 reactor 自己测过的。）
                Button::new()
                    .on_click({
                        let w = w.clone();
                        let os = on_search.clone();
                        move || os(w.clone())
                    })
                    .corner_radius(6.0)
                    .padding(8.0)
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .horizontal_content_alignment(HorizontalAlignment::Left)
                    .resource_overrides(
                        ResourceOverrides::new()
                            .set("ButtonBackground", kit::panel_bg())
                            .set("ButtonBackgroundPointerOver", kit::panel_bg_hover())
                            .set("ButtonBackgroundPressed", kit::panel_bg_pressed()),
                    )
                    .content(
                        StackPanel::new()
                            .orientation(Orientation::Horizontal)
                            .spacing(8.0)
                            .children((
                                kit::text_block(format!("{}", rank + 1))
                                    .font_size(13.0)
                                    .font_weight(FontWeight::BOLD)
                                    .foreground(rank_color),
                                kit::text_block(w).font_size(13.0).foreground(kit::text_primary()),
                                kit::text_block(fmt_count(*heat))
                                    .font_size(12.0)
                                    .foreground(kit::text_secondary()),
                            )),
                    ),
            )
        });
        StackPanel::new()
            .spacing(6.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .grid_column(column)
            .keyed_children(items).into()
    };
    Border::new()
        .corner_radius(12.0)
        .background(kit::card_bg())
        .border_brush(kit::card_border())
        .border_thickness(Thickness::uniform(1.0))
        .padding(16.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .content(
            StackPanel::new().spacing(10.0).children((
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(8.0)
                    .children((
                        kit::text_block("🔥 热搜榜")
                            .font_size(15.0)
                            .font_weight(FontWeight::BOLD)
                            .foreground(kit::text_primary()),
                        kit::text_block("点击即搜").font_size(12.0).foreground(kit::text_secondary()),
                    )),
                Grid::new()
                    .columns([GridLength::STAR, GridLength::STAR])
                    .children((col(left, 0), col(right, 1))),
            )),
        ).into()
}

#[cfg(test)]
mod tests {
    use super::{history_cell_pos, history_row_count};
    use std::collections::HashSet;

    /// 历史网格：4 列流式，第 i 条 = `(i / 4, i % 4)`，且**任意两条不得落进同一格**。
    ///
    /// 这条测试锁的是用户可见的缺陷：位置算错（或外层 Grid 缺 `rows` 声明）时，
    /// 多个 chip 会占据 `Grid.Row = 0` 的同一格而互相重叠 —— 屏幕上表现为
    /// "搜索历史那一栏的字全叠在一起"。覆盖到跨行（第 2 行起）与末行不满 4 条。
    #[test]
    fn history_grid_places_every_entry_in_its_own_cell() {
        const COLS: usize = 4;
        // 37 = 9 行 + 末行 1 条：覆盖整除边界（4/8/12…）与不满行。
        let mut seen: HashSet<(i32, i32)> = HashSet::new();
        for i in 0..37usize {
            let (row, col) = history_cell_pos(i, COLS);
            assert_eq!(
                (row, col),
                ((i / COLS) as i32, (i % COLS) as i32),
                "第 {i} 条历史的行列位置算错"
            );
            assert!(
                (0..COLS as i32).contains(&col),
                "第 {i} 条历史的列 {col} 越出 {COLS} 列网格"
            );
            assert!(
                seen.insert((row, col)),
                "第 {i} 条历史与之前的条目落在同一格 ({row}, {col}) —— 这正是「历史标签全重叠」的成因"
            );
        }
        assert_eq!(seen.len(), 37, "37 条历史应占据 37 个不同的格子");
    }

    /// `cols = 0` 不得 panic（除零），并按 1 列退化处理。
    #[test]
    fn history_cell_pos_survives_zero_columns() {
        assert_eq!(history_cell_pos(0, 0), (0, 0));
        assert_eq!(history_cell_pos(3, 0), (3, 0));
    }

    /// 声明的行数必须**覆盖每一条历史落到的行**。
    ///
    /// 这条锁的是问题①的直接根因：外层 Grid 少了 `.rows(..)`（或行数算少）时，
    /// WinUI 的 Grid 只有一行，`Grid.Row = N` 的越界索引**不会**隐式建行 → 越出
    /// 的那些 chip 全落回 row 0 互相压在一起。所以"位置表"与"容器行数"必须同源，
    /// 且 `max(row) < rows` 恒成立 —— 这条断言一旦失败，就意味着又回到了重叠布局。
    #[test]
    fn history_grid_declares_a_row_for_every_entry() {
        const COLS: usize = 4;
        for len in [1usize, 3, 4, 5, 20, 37, 100] {
            let rows = history_row_count(len, COLS);
            assert!(
                rows >= 1,
                "{len} 条历史算出的行数 {rows} 不合法（Grid 至少要 1 行）"
            );
            for i in 0..len {
                let (row, _) = history_cell_pos(i, COLS);
                assert!(
                    (row as usize) < rows,
                    "第 {i} 条历史落在第 {row} 行，但外层 Grid 只声明了 {rows} 行 —— \
                     越界的 chip 会挤回 row 0 与别的条目重叠"
                );
            }
            // 行数不能多算：末行只要有一条就该被声明，不该多出一整行空行
            assert_eq!(
                rows,
                len.div_ceil(COLS).max(1),
                "{len} 条历史的行数应恰为 ceil(len / {COLS})"
            );
        }
    }
}
