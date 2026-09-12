//! 搜索页：分类 tab（视频/番剧/影视/直播/用户/专栏）+ 统一结果列表 + 热搜条
//!
//! 数据流在 app.rs（hooks 固定序列），本模块为纯渲染函数。
//! 视频/直播结果可点击（播放窗口/直播间），其余分类（番剧/影视/用户/专栏）
//! 暂无可播页面，仅展示信息。热搜词点击直接发起搜索。

use std::cell::Cell;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows_reactor::*;

use crate::model::{
    CategorySearchItem, SearchKind, fmt_count, fmt_duration, fmt_relative,
};
use crate::ui::kit;

/// B站品牌粉
#[allow(non_snake_case)]
fn BILI_PINK() -> Color {
    crate::prefs::theme::accent()
}
/// 卡片文字（浮在深色亚克力背景上 → 浅色）
const TEXT_PRIMARY: Color = Color {
    a: 255,
    r: 0xEF,
    g: 0xEF,
    b: 0xF3,
};
const TEXT_SECONDARY: Color = Color {
    a: 255,
    r: 0xA2,
    g: 0xA7,
    b: 0xB0,
};
/// 纯白（封面时长角标文字等）
const WHITE: Color = Color {
    a: 255,
    r: 0xFF,
    g: 0xFF,
    b: 0xFF,
};
/// 列表项背景：全透明（材质透出），靠描边界定
const CARD_BG: Color = Color {
    a: 0,
    r: 0xF6,
    g: 0xF7,
    b: 0xFB,
};
/// 描边（半透明白）
const CARD_BORDER: Color = Color {
    a: 0x80,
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
    // 结果列表 ScrollViewer 的引用：`Root::view` 的 `use_effect` 用它注册
    // `observe_scroll_offsets`，滚动到接近底部时自动加载下一页（无需手动点
    // 底部的"加载更多"）。
    viewer: &ElementRef<ScrollViewer>,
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
    on_search_word: impl Fn(String) + Clone + 'static,
    load_more: impl Fn() + Clone + 'static,
    // 页码式分页已移除（改触底自动加载），保留形参只为不动 app.rs 的调用点。_ 前缀消警告。
    _on_goto_page: impl Fn(u32) + Clone + 'static,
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
    let bar = search_bar_ui(input, on_input.clone(), on_submit.clone(), kind, on_select_kind.clone());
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
                        kit::text_block("正在搜索…").foreground(TEXT_SECONDARY),
                    )),
            )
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
                        kit::text_block(err).foreground(TEXT_SECONDARY),
                        Button::new()
                            .on_click({
                                let load_more = load_more.clone();
                                move || load_more()
                            })
                            .content("重新搜索"),
                    )),
            )
    } else if !items.is_empty() {
        // 结果头部（显示总条数 + 当前页/总页数；total_pages 为函数级）
        let header = StackPanel::new().spacing(4.0).children((
            kit::text_block(format!("“{keyword}” 的{}搜索结果", kind.label()))
                .font_size(20.0)
                .font_weight(FontWeight::BOLD)
                .foreground(TEXT_PRIMARY),
            kit::text_block(format!(
                "共 {} 条结果 · 第 {} / {} 页",
                fmt_count(total),
                page,
                total_pages
            ))
            .font_size(12.0)
            .foreground(TEXT_SECONDARY),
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
                .children((View::keyed_fragment(rows),))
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
                                .foreground(TEXT_SECONDARY),
                        )),
                )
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
                )
        } else {
            Border::new()
                .padding(12.0)
                .horizontal_alignment(HorizontalAlignment::Center)
                .content(
                    kit::text_block("没有更多了")
                        .font_size(12.0)
                        .foreground(TEXT_SECONDARY),
                )
        };

        StackPanel::new()
            .spacing(16.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .children((header, cards, footer))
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
                            .foreground(TEXT_SECONDARY),
                    )),
            )
    };

    // 内容区（仅结果）：搜索栏与分页栏固定在滚动区外，结果区滚动。
    let content = StackPanel::new().spacing(14.0).children((result_area,));

    if items.is_empty() {
        // 加载 / 失败 / 空态：搜索栏 + 滚动区
        StackPanel::new().spacing(14.0).children((
            bar,
            // ScrollViewer 无 padding → 套 Border 提供内边距
            Border::new().padding(20.0).content(
                ScrollViewer::new()
                    .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible)
                    .content(content),
            ),
        ))
    } else {
        // 结果列表：**不分页栏**——滚动到接近底部自动加载下一页（`viewer` 的滚动
        // 观察在 app.rs 侧注册），列表末尾的三态行（加载中 / 加载更多 / 没有更多）
        // 是手动兜底。旧实现在滚动区上方钉了一条"上一页 / 页码 / 下一页"工具栏，
        // 用户反馈"分页做得比较垃圾"——已删除，判据改成触底即取下一页。
        StackPanel::new().spacing(14.0).children((
            bar,
            Border::new().padding(20.0).content(
                ScrollViewer::new()
                    .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible)
                    // 滚动观察锚点（触底自动加载下一页）
                    .element_ref(viewer)
                    .content(content),
            ),
        ))
    }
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
    static ON_SEARCH_TEXT_CHANGED: Callback<String> = Callback::new(|s: String| {
        *SEARCH_INPUT_PENDING.lock().unwrap() = s;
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
/// IME 正常）+ 搜索按钮；下一行 = 分类 tab。提交走 on_submit（按钮），输入
/// 过程仅更新全局 pending cell，不触发网络请求 → 不打断 IME 合成。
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
    // 提交走 on_submit（按钮），输入过程仅更新全局 pending cell。
    // 用 Grid [STAR, Auto] 而非 hstack：横向 StackPanel 里子元素主轴不参与
    // Stretch（宽度取内容 → 搜索框又短又小），Grid STAR 列才让输入框真正占满。
    let row = Grid::new()
        .columns([GridLength::STAR, GridLength::Auto])
        .column_spacing(8.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .children((
            AutoSuggestBox::new()
                .placeholder_text("搜索视频 / UP主 / 分区……")
                .on_text_changed(ON_SEARCH_TEXT_CHANGED.with(|cb| cb.clone()))
                // PiliPlus AppBar 大搜索框：44 高 + 15px 字号，配大按钮。
                // 注意：TextChanged 只写 pending cell，绝不在此处回写 value 或触发
                // mutation —— AutoSuggestBox 的 SetText 会打断进行中的 IME 组合。
                .text(input)
                .height(44.0)
                .grid_column(0),
            Button::new()
                .on_click({
                    let on_submit = on_submit.clone();
                    move || {
                        let cur = SEARCH_INPUT_PENDING.lock().unwrap().trim().to_string();
                        on_submit(cur)
                    }
                })
                .height(44.0)
                .grid_column(1)
                .content("搜索"),
        ));
    let tabs = tab_bar(kind, on_select_kind);
    StackPanel::new().spacing(10.0).children((row, tabs))
}

/// 分类 tab 条（视频/番剧/影视/直播/用户/专栏，当前选中高亮）
fn tab_bar(kind: SearchKind, on_select: impl Fn(SearchKind) + Clone + 'static) -> View {
    let tabs = SearchKind::ALL.iter().map(|&k| {
        let selected = k == kind;
        KeyedView::new(
            k.label().to_string(),
            Border::new()
                .corner_radius(16.0)
                .background(if selected {
                    Color {
                        a: 40,
                        r: 0xFB,
                        g: 0x72,
                        b: 0x99,
                    }
                } else {
                    Color {
                        a: 0,
                        r: 0,
                        g: 0,
                        b: 0,
                    }
                })
                .border_brush(if selected { BILI_PINK() } else { CARD_BORDER })
                .border_thickness(Thickness::uniform(1.0))
                .padding(10.0)
                .on_tapped({
                    let os = on_select.clone();
                    move || os(k)
                })
                .content(
                    kit::text_block(k.label())
                        .font_size(14.0)
                        .font_weight(FontWeight::BOLD)
                        .foreground(if selected { BILI_PINK() } else { TEXT_SECONDARY }),
                ),
        )
    });
    let _ = 0;
    StackPanel::new()
        .orientation(Orientation::Horizontal)
        .spacing(8.0)
        .children((View::keyed_fragment(tabs),))
}

/// 热搜条（前 10 个热搜词胶囊，点击即搜）
// 热搜条：[诊断] 暂从 search_home_page 移除（二分 submit 后首次呈现崩溃源候选），
// 修复后重新接线——保留实现避免回退时重写。
#[allow(dead_code)]
fn hot_bar(
    words: &[(String, u64)],
    on_search: impl Fn(String) + Clone + 'static,
) -> View {
    if words.is_empty() {
        return StackPanel::new().into();
    }
    let chips = words.iter().take(10).enumerate().map(|(i, (w, _heat))| {
        let rank_color = if i < 3 { BILI_PINK() } else { TEXT_SECONDARY };
        KeyedView::new(
            // ⚠️ key 必须唯一：之前直接用热搜词当 key，而热搜榜会返回**重复词**
            // （以及偶发的空串）→ reactor 抛 `DuplicateKey(Key(String("")))` 并
            // **直接终止进程**（用户点击热搜词条时闪退的根因）。前缀排名索引保证唯一。
            format!("hot-{i}-{w}"),
            Border::new()
                .corner_radius(12.0)
                .background(CARD_BG)
                .border_brush(CARD_BORDER)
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
                            kit::text_block(w).font_size(12.0).foreground(TEXT_SECONDARY),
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
                .foreground(TEXT_SECONDARY),
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(8.0)
                .children((View::keyed_fragment(chips),)),
        ))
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
        .columns(std::iter::repeat_n(GridLength::STAR, COLS))
        .rows(std::iter::repeat_n(GridLength::Auto, row_count))
        .column_spacing(16.0)
        .row_spacing(16.0)
        .keyed_children(placed)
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
    let cover_uri = crate::core::image_cache::display_uri(&item.cover);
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
                .border_brush(BILI_PINK())
                .border_thickness(Thickness::uniform(2.0))
                .corner_radius(24.0)
                .width(48.0)
                .height(48.0)
                .opacity(if hovered { 1.0 } else { 0.0 })
                // 新版 Border 无 with_opacity_transition → hover 浮层改为瞬时切换
                .horizontal_alignment(HorizontalAlignment::Center)
                .vertical_alignment(VerticalAlignment::Center)
                .content(
                    kit::text_block("▶")
                        .font_size(16.0)
                        .foreground(WHITE)
                        .horizontal_alignment(HorizontalAlignment::Center)
                        .vertical_alignment(VerticalAlignment::Center),
                ),
        ));
    let cover = Border::new().corner_radius(8.0).content(cover);

    Border::new()
        .corner_radius(8.0)
        .background(CARD_BG)
        .border_brush(if hovered { BILI_PINK() } else { CARD_BORDER })
        .border_thickness(Thickness::uniform(1.0))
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
                                .foreground(TEXT_SECONDARY)
                                .font_size(12.0),
                            kit::text_block(&item.title)
                                .font_size(15.0)
                                .font_weight(FontWeight::BOLD)
                                .max_lines(2)
                                .text_trimming(TextTrimming::CharacterEllipsis)
                                .foreground(if hovered { BILI_PINK() } else { TEXT_PRIMARY }),
                            kit::text_block(&item.up_name)
                                .font_size(13.0)
                                .foreground(TEXT_SECONDARY),
                        )),
                )),
            ),
        )
}

/// 单条分类结果卡片：左封面/头像 + 右侧信息（按 kind 不同布局与可点性）
fn category_row(
    item: &CategorySearchItem,
    hovered: bool,
    on_open_bvid: impl Fn(String) + Clone + 'static,
    on_open_live: impl Fn(u64) + Clone + 'static,
    on_enter: impl Fn() + Clone + 'static,
    on_exit: impl Fn() + Clone + 'static,
) -> View {
    let (cover, info) = match item.kind {
        SearchKind::Video => (
            cover_block(&item.cover, 168.0, 96.0, Some(fmt_duration(item.duration_secs))),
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

    // 点击目标只捕获需要的字段（kind/bvid/room_id/live_status）：旧实现把
    // 整条 CategorySearchItem（title/desc/areas/styles 等七八个 String）clone
    // 进 tapped 闭包，列表每次重渲染 × 每行一次深拷贝纯属浪费。
    let tap_kind = item.kind;
    let tap_bvid = item.bvid.clone();
    let tap_room_id = item.room_id;
    let tap_live_status = item.live_status;
    Border::new()
        .corner_radius(10.0)
        .background(CARD_BG)
        .border_brush(if hovered { BILI_PINK() } else { CARD_BORDER })
        .border_thickness(Thickness::uniform(1.0))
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
                _ => {} // 番剧/影视/用户/专栏暂无可播页面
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
        )
}

/// 横版封面（可带右下角时长角标）
fn cover_block(uri: &str, w: f64, h: f64, duration: Option<String>) -> View {
    let cover_uri = crate::core::image_cache::display_uri(uri);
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
        )),
        None => img.into(),
    };
    Border::new().corner_radius(6.0).content(content)
}

/// 圆形头像（用户）
fn avatar_block(uri: &str, size: f64) -> View {
    let cover_uri = crate::core::image_cache::display_uri(uri);
    Border::new()
        .corner_radius(size / 2.0)
        .border_brush(CARD_BORDER)
        .border_thickness(Thickness::uniform(1.0))
        .content(
            Image::new()
                .source(cover_uri)
                .unwrap_or_else(|_| Image::new())
                .stretch(Stretch::UniformToFill)
                .width(size)
                .height(size),
        )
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
                .foreground(if hovered { BILI_PINK() } else { TEXT_PRIMARY }),
            kit::text_block(&meta).font_size(12.0).foreground(TEXT_SECONDARY),
        ))
}

/// 直播信息：标题 + 直播中/未开播 · UP主 · 在线人数 · 分区
fn live_info(item: &CategorySearchItem, hovered: bool) -> View {
    let mut title_elems: Vec<(String, View)> = vec![(
        "title".to_string(),
        kit::text_block(&item.title)
            .font_size(15.0)
            .font_weight(FontWeight::BOLD)
            .foreground(if hovered { BILI_PINK() } else { TEXT_PRIMARY })
            .into(),
    )];
    if item.live_status == 1 {
        title_elems.push((
            "badge".to_string(),
            Border::new()
                .background(BILI_PINK())
                .corner_radius(3.0)
                .padding(3.0)
                .content(
                    kit::text_block("直播中")
                        .font_size(10.0)
                        .foreground(WHITE)
                        .font_weight(FontWeight::BOLD),
                ),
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
                .children((View::keyed_fragment(
                    title_elems.into_iter().map(|(k, v)| KeyedView::new(k, v)),
                ),)),
            kit::text_block(&meta).font_size(12.0).foreground(TEXT_SECONDARY),
        ))
}

/// 番剧/影视信息：标题 + 角标 + ★评分 · 地区 · 类型 + 简介
fn pgc_info(item: &CategorySearchItem, hovered: bool) -> View {
    let mut title_elems: Vec<(String, View)> = vec![(
        "title".to_string(),
        kit::text_block(&item.title)
            .font_size(15.0)
            .font_weight(FontWeight::BOLD)
            .foreground(if hovered { BILI_PINK() } else { TEXT_PRIMARY })
            .into(),
    )];
    if !item.badge.is_empty() {
        title_elems.push((
            "badge".to_string(),
            Border::new()
                .border_brush(BILI_PINK())
                .border_thickness(Thickness::uniform(1.0))
                .corner_radius(3.0)
                .padding(2.0)
                .content(kit::text_block(&item.badge).font_size(10.0).foreground(BILI_PINK())),
        ));
    }
    let mut meta_parts: Vec<String> = Vec::new();
    if let Some(s) = item.score
        && s > 0.0 {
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
                .children((View::keyed_fragment(
                    title_elems.into_iter().map(|(k, v)| KeyedView::new(k, v)),
                ),)),
        ),
        (
            "meta".to_string(),
            kit::text_block(meta_parts.join(" · "))
                .font_size(12.0)
                .foreground(TEXT_SECONDARY)
                .into(),
        ),
    ];
    if !item.desc.is_empty() {
        lines.push((
            "desc".to_string(),
            kit::text_block(clip(&item.desc, 80))
                .font_size(12.0)
                .foreground(TEXT_SECONDARY)
                .into(),
        ));
    }
    StackPanel::new()
        .spacing(6.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .children((View::keyed_fragment(
            lines.into_iter().map(|(k, v)| KeyedView::new(k, v)),
        ),))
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
                .foreground(if hovered { BILI_PINK() } else { TEXT_PRIMARY })
                .into(),
        ),
        (
            "meta".to_string(),
            kit::text_block(&meta).font_size(12.0).foreground(TEXT_SECONDARY).into(),
        ),
    ];
    if !item.desc.is_empty() {
        lines.push((
            "desc".to_string(),
            kit::text_block(clip(&item.desc, 80))
                .font_size(12.0)
                .foreground(TEXT_SECONDARY)
                .into(),
        ));
    }
    StackPanel::new()
        .spacing(6.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .children((View::keyed_fragment(
            lines.into_iter().map(|(k, v)| KeyedView::new(k, v)),
        ),))
}

/// 专栏信息：标题 + 分类角标 + 点赞·评论·时间 + 摘要
fn article_info(item: &CategorySearchItem, hovered: bool) -> View {
    let mut title_elems: Vec<(String, View)> = vec![(
        "title".to_string(),
        kit::text_block(&item.title)
            .font_size(15.0)
            .font_weight(FontWeight::BOLD)
            .foreground(if hovered { BILI_PINK() } else { TEXT_PRIMARY })
            .into(),
    )];
    if !item.badge.is_empty() {
        title_elems.push((
            "badge".to_string(),
            Border::new()
                .border_brush(BILI_PINK())
                .border_thickness(Thickness::uniform(1.0))
                .corner_radius(3.0)
                .padding(2.0)
                .content(kit::text_block(&item.badge).font_size(10.0).foreground(BILI_PINK())),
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
                .children((View::keyed_fragment(
                    title_elems.into_iter().map(|(k, v)| KeyedView::new(k, v)),
                ),)),
        ),
        (
            "meta".to_string(),
            kit::text_block(&meta).font_size(12.0).foreground(TEXT_SECONDARY).into(),
        ),
    ];
    if !item.desc.is_empty() {
        lines.push((
            "desc".to_string(),
            kit::text_block(clip(&item.desc, 60))
                .font_size(12.0)
                .foreground(TEXT_SECONDARY)
                .into(),
        ));
    }
    StackPanel::new()
        .spacing(6.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .children((View::keyed_fragment(
            lines.into_iter().map(|(k, v)| KeyedView::new(k, v)),
        ),))
}

/// 截断到 `max_chars` 字符（UTF-8 安全），超出加省略号
fn clip(s: &str, max_chars: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max_chars {
        s.to_string()
    } else {
        let head: String = chars[..max_chars].iter().collect();
        format!("{head}…")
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
        .spacing(14.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .children((
            bar,
            StackPanel::new().spacing(16.0).children((View::keyed_fragment(
                blocks.into_iter().map(|(k, v)| KeyedView::new(k, v)),
            ),)),
        ));
    // ScrollViewer 无 padding → 套 Border 提供内边距
    Border::new().padding(20.0).content(
        ScrollViewer::new()
            .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible)
            .content(content),
    )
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
                .foreground(TEXT_PRIMARY)
                .grid_column(0),
            Button::new()
                .on_click(on_toggle)
                .height(28.0)
                .grid_column(1)
                .content(if collapsed { "▸" } else { "▾" }),
            Button::new()
                .on_click(on_clear)
                .height(28.0)
                .grid_column(2)
                .content("全部清除"),
        ));

    let chips: View = if collapsed {
        StackPanel::new().into()
    } else {
        let cells = history.iter().enumerate().map(|(i, w)| {
            KeyedView::new(
                // key 必须唯一：历史是从磁盘文件（`data_dir/search_history.txt`）
                // 读回的，写入路径虽然去重（app.rs `search_history_push`），但外部
                // 编辑文件可以留下重复行 → 拿词本身当 key 会撞 reactor 的唯一约束
                // （`DuplicateKey`，整帧渲染命令被丢弃）。序号保证唯一；空行虽在
                // `search_history_load` 已过滤，序号顺带也把空串 key 一并消掉。
                format!("hist-{i}"),
                history_chip(
                    w,
                    i,
                    (i / COLS) as i32,
                    (i % COLS) as i32,
                    on_search.clone(),
                    on_remove.clone(),
                ),
            )
        });
        Grid::new()
            .columns(vec![GridLength::STAR; COLS])
            .row_spacing(8.0)
            .column_spacing(8.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .keyed_children(cells)
    };

    Border::new()
        .corner_radius(12.0)
        .background(CARD_BG)
        .border_brush(CARD_BORDER)
        .border_thickness(Thickness::uniform(1.0))
        .padding(16.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .content(StackPanel::new().spacing(12.0).children((header, chips)))
}

/// 单个历史 chip：主体胶囊（点击即搜）+ × 按钮（删除该条）。
/// 主体是 `Border`（`Button` 没有 `corner_radius` / `border_thickness` 样式 API），
/// 与 × 按钮为兄弟节点而非嵌套——Tapped 是路由事件，嵌套会让「搜索」与「删除」
/// 一起触发。
fn history_chip(
    word: &str,
    index: usize,
    row: i32,
    col: i32,
    on_search: impl Fn(String) + Clone + 'static,
    on_remove: impl Fn(usize) + Clone + 'static,
) -> View {
    let w = word.to_string();
    let body = Border::new()
        .corner_radius(14.0)
        .background(Color {
            a: 255,
            r: 0x2E,
            g: 0x30,
            b: 0x36,
        })
        .padding(Thickness::new(10.0, 5.0, 10.0, 5.0))
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .on_tapped({
            let w = w.clone();
            let os = on_search.clone();
            move || os(w.clone())
        })
        .grid_column(0)
        .content(
            kit::text_block(w)
                .font_size(13.0)
                .foreground(TEXT_PRIMARY)
                .horizontal_alignment(HorizontalAlignment::Center),
        );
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
                .width(28.0)
                .height(28.0)
                .grid_column(1)
                .content("✕"),
        ))
}

/// 热搜榜（前 20，双列：排名 + 词 + 热度，前三高亮，点击即搜）
fn hot_board(words: &[(String, u64)], on_search: impl Fn(String) + Clone + 'static) -> View {
    if words.is_empty() {
        return StackPanel::new().into();
    }
    let ranked: Vec<(usize, &(String, u64))> = words.iter().take(20).enumerate().collect();
    let mid = ranked.len().div_ceil(2);
    let (left, right) = ranked.split_at(mid);
    let col = |rows: &[(usize, &(String, u64))], column: i32| -> View {
        let items = rows.iter().map(|(rank, (w, heat))| {
            let rank_color = if *rank < 3 { BILI_PINK() } else { TEXT_SECONDARY };
            // 带背景行 → hit test 命中可点（裸 hstack 空白处点击穿透）
            KeyedView::new(
                // ⚠️ key 必须唯一：热搜榜会返回**重复词**（以及偶发的空串），
                // 直接拿词本身当 key 会撞 keyed 集合的唯一约束 → reactor 抛
                // `DuplicateKey`，用户点热搜词条时闪退。前缀排名索引保证唯一。
                // （这条教训原本只写在已废弃的 `hot_bar` 里，而真正渲染的是
                // 本函数 → 修复落空过一次，勿再改回。）
                format!("hot-{rank}-{w}"),
                Border::new()
                    .corner_radius(6.0)
                    .background(Color {
                        a: 255,
                        r: 0x2E,
                        g: 0x30,
                        b: 0x36,
                    })
                    .padding(8.0)
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .on_tapped({
                        let w = w.clone();
                        let os = on_search.clone();
                        move || os(w.clone())
                    })
                    .content(
                        StackPanel::new()
                            .orientation(Orientation::Horizontal)
                            .spacing(8.0)
                            .children((
                                kit::text_block(format!("{}", rank + 1))
                                    .font_size(13.0)
                                    .font_weight(FontWeight::BOLD)
                                    .foreground(rank_color),
                                kit::text_block(w).font_size(13.0).foreground(TEXT_PRIMARY),
                                kit::text_block(fmt_count(*heat))
                                    .font_size(12.0)
                                    .foreground(TEXT_SECONDARY),
                            )),
                    ),
            )
        });
        StackPanel::new()
            .spacing(6.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .grid_column(column)
            .children((View::keyed_fragment(items),))
    };
    Border::new()
        .corner_radius(12.0)
        .background(CARD_BG)
        .border_brush(CARD_BORDER)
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
                            .foreground(TEXT_PRIMARY),
                        kit::text_block("点击即搜").font_size(12.0).foreground(TEXT_SECONDARY),
                    )),
                Grid::new()
                    .columns([GridLength::STAR, GridLength::STAR])
                    .children((col(left, 0), col(right, 1))),
            )),
        )
}
