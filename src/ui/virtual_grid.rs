//! 虚拟化网格：列分配 + 可见区间 + 占位 spacer 的**唯一**实现。
//!
//! 首页瀑布流（[`crate::ui::page::home`] 的 `virtual_masonry`：卡片高度随标题
//! 行数变化，各列底参差）与直播页规则网格（[`crate::ui::page::live`] 的
//! `virtual_live_grid`：卡片全等高，各列底对齐）此前是**逐行同构**的两份拷贝
//! ——列分配（`col_indices` / `col_cum` / `col_totals`）、可见区间二分、spacer
//! 生成顺序、窗口系数完全一致，`live.rs` 的注释甚至自认"与首页 `virtual_masonry`
//! 同构"。复制品的代价是改一处漏一处：历史上"滚动分页失效 / 触底判据算错"就出在
//! 这类复制上。
//!
//! 抽到这里之后，两个页面各自只提供两样东西：
//! * `estimate_height`：逐项估算卡片高（与卡片实际渲染同源，保证 spacer 零误差）；
//! * card builder：给定全局下标返回 `(稳定 key, 卡片 View)`。
//!
//! 本模块**不认识任何业务卡片类型**（`FeedItem` / `LiveRoomItem`），只做布局
//! 计算与占位元素构造。纯重构：这里的每一个系数、比较符、spacer 生成顺序都与
//! 搬迁前的两份实现逐字等价，行为必须完全不变（见 [`visible_bounds`] 的提醒）。

use windows_reactor::*;
use std::cmp::Ordering;

/// 列分配结果：每列挂哪些 item、每列的累积高度、列总高。
pub struct GridLayout {
    /// 每列的 item 索引（按列内顺序）
    pub col_indices: Vec<Vec<usize>>,
    /// col_cum[c][k] = 该列第 k 张卡**底边**的累积估算高度（含卡高 + 卡间
    /// spacing），严格单调递增 → 二分查找可见范围。
    pub col_cum: Vec<Vec<f64>>,
    /// 各列总高（估算，去掉末尾 spacing）
    pub col_totals: Vec<f64>,
    /// 整个网格区总高（估算 = max 列底）。瀑布流要用它给"旧内容"段的区顶定位
    /// （`home.rs` 的 break 标记之后那段）；等高网格不需要，但多算一次是纯计算、
    /// 不产生任何副作用，故对两种模式都提供。
    pub total: f64,
}

/// 计算列布局：每张卡插入当前"最矮"的列（估算高度），标题行数不同的卡使各列底部
/// 参差错落，形成上下瀑布效果（PiliPlus 规则网格 → 错落瀑布）。
///
/// `height(i)` 给第 i 张卡的估算高度（**不含**卡间 spacing；spacing 在累积时由
/// `spacing` 参数加上）。直播页等高卡片传常函数即可——此时"最矮列插入"恒等价于
/// 规则轮转 `i % cols`（`min_by` 在并列时取**第一个**），各列底对齐、无瀑布落差，
/// 与旧网格布局逐一对应；不要改成"按高度分档"之类的近似算法。
pub fn build_layout(
    cols: usize,
    spacing: f64,
    count: usize,
    height: impl Fn(usize) -> f64,
) -> GridLayout {
    let mut col_indices: Vec<Vec<usize>> = vec![Vec::new(); cols];
    // 各列当前底（估算卡片高度，找最矮列插入）
    let mut col_heights: Vec<f64> = vec![0.0; cols];
    let card_h: Vec<f64> = (0..count).map(height).collect();
    for (i, h) in card_h.iter().enumerate() {
        let col = col_heights
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| a.partial_cmp(b).unwrap_or(Ordering::Equal))
            .map(|(c, _)| c)
            .unwrap_or(0);
        col_indices[col].push(i);
        col_heights[col] += h + spacing;
    }
    let mut col_cum: Vec<Vec<f64>> = vec![Vec::new(); cols];
    for c in 0..cols {
        let mut cum = 0.0;
        for &i in &col_indices[c] {
            cum += card_h[i] + spacing;
            col_cum[c].push(cum);
        }
    }
    // 去掉末尾 spacing 得列总高
    let col_totals: Vec<f64> = (0..cols)
        .map(|c| col_cum[c].last().map_or(0.0, |x| *x - spacing))
        .collect();
    let total = col_totals.iter().cloned().fold(0.0, f64::max);
    GridLayout {
        col_indices,
        col_cum,
        col_totals,
        total,
    }
}

/// 可见窗口 `[top, bottom]`。
///
/// ⚠️ **界面库大版本升级后滚动位置不再可观察**：原 `observe_scroll_offsets`
/// 已从 `windows-reactor` 移除，且没有等价替代物（`ScrollViewer` 在这版里既没有
/// `element_ref` 也没有任何滚动事件）。窗口跟随因此失去输入源，这里退化为
/// **覆盖全部内容**：滚动不会出现空白，代价是失去"只挂载可见十几张卡"的裁剪
/// （每页 20 条量级、几十张卡时实测可接受）。
///
/// 原先的 0.25 屏 buffer 语义保留在注释里，待界面库恢复滚动观察后改回按
/// `offset` / `viewport_h` 计算：`top = (offset - 0.25*vp).max(0)`、`bottom = offset + 1.25*vp`。
pub fn visible_bounds(_offset: f64, _viewport_h: f64) -> (f64, f64) {
    (0.0, f64::INFINITY)
}

/// 该列可见卡片索引范围 `[start, end)`：cum 单调递增（卡底位置），
/// 底边 ≤ top 的卡在窗口上方、底边 > bottom 的卡在窗口下方，均不可见。
pub fn visible_range(cum: &[f64], top: f64, bottom: f64) -> (usize, usize) {
    let start = cum.partition_point(|&b| b <= top);
    let end = cum.partition_point(|&b| b <= bottom);
    (start, end)
}

/// 占位 spacer（虚拟化撑高用）：固定高度空白 Border，布局成本极低。
///
/// 虚拟化的核心假象：只挂载可见窗口内的卡片，窗口外上下用 spacer 撑到该列估算
/// 总高——ScrollViewer 内容总高不变、滚动条长度不变，但 WinUI 布局只碰可见的
/// 十几张卡（缩放斜角时不再 60-90 卡全量 Measure/Arrange）。
pub fn spacer(h: f64) -> View {
    Border::new()
        .height(h)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .content(StackPanel::new())
        .into()
}

/// 单列的 **repeater 虚拟化**（B 方案）：每列一个 [`ItemsRepeater`]，交给库去
/// 真正只构建可见项，宿主不再自算可见窗口。
///
/// ## 为什么是这个形状
///
/// `ItemsRepeater` 在这版库里的属性契约是空的（`generated.rs` 的
/// `ObjectType::ItemsRepeater => &[]`），**没有暴露 Layout**，也就是它固定用 WinUI
/// 默认的单列 `StackLayout`。瀑布流因此不能塞进一个 repeater，而是**每列一个**
/// ——`N` 个并排的单列虚拟列表：外观与原来的多列瀑布流完全一致（列宽 STAR、卡间距
/// 同源），但每列的构建量由库按视口裁剪，不再需要 `spacer` 撑高、不再需要
/// `observe_scroll_offsets`。
///
/// ## `key_revision` 的契约（别改坏）
///
/// reconcile 对 `VirtualItems::Lazy` 的快速路径是
/// 「`key_revision` 相同 **且** `len` 相同 → 复用上一帧的 keys」
/// （见 reactor 的 `reconcile.rs`）。所以这里的 `key_revision` 必须满足：
/// **同一批 key 就给同一个值**。踩错的表现是封面整列闪烁或
/// `DuplicateKey` 直接关窗。本函数把整表指纹（所有 key 一起 hash）当 revision，
/// 因此增删/换序/刷新都会改 revision，而纯重渲染（key 集合不变）不会。
///
/// `build` 给全局下标返回 `(稳定 key, 卡片 View)`；`count` 是该列的项数；
/// `revision` 是整表 key 指纹（跨列一致即可，用同一个值）。
///
/// ⚠️ **key 与 view 分开传**（不是"一个 builder 返回 `(key, view)`"）：reactor 的
/// `VirtualSource` 本来就是两个独立闭包，reconcile 的快速路径**只调 key 闭包**
/// （key 集合没变就直接复用）。若合成一个 builder，取 key 时会把整张卡片也构建
/// 一遍再丢掉——虚拟化的意义正好被抵消一半。
pub fn repeater_column(
    count: usize,
    revision: u64,
    key_of: impl Fn(usize) -> String + 'static,
    view_of: impl Fn(usize) -> View + 'static,
) -> View {
    let source = VirtualSource::new(
        revision,
        count,
        move |index| Key::from(key_of(index)),
        move |index| view_of(index),
    );
    ItemsRepeater::new().virtual_source(source).into()
}

/// 整表 key 指纹：喂给 [`repeater_column`] 的 `key_revision`。
///
/// 用 FNV-1a（与 `core::image_cache` 同一套，无依赖、够稳）：**顺序敏感**，
/// 所以插入/删除/换序都会改值；内容相同则稳定。空表也有确定值（`FNV_OFFSET`）。
pub fn key_revision<'a>(keys: impl IntoIterator<Item = &'a str>) -> u64 {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = FNV_OFFSET;
    for key in keys {
        for byte in key.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(FNV_PRIME);
        }
        // 分隔符：让 ["ab","c"] 与 ["a","bc"] 得到不同指纹（纯拼接会撞）。
        hash ^= 0xff;
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

/// 多列瀑布流 / 规则网格的**统一虚拟化入口**：每列一个 [`ItemsRepeater`]，
/// 由库按视口只构建可见项。
///
/// ## 为什么是这个形状（与库的能力边界对齐）
///
/// `ItemsRepeater` 在这版库里的属性契约是空的（`generated.rs` 的
/// `ObjectType::ItemsRepeater => &[]`）——**没有暴露 Layout**，固定用 WinUI 默认
/// 的单列 `StackLayout`。所以多列不能塞进一个 repeater，而是**每列一个**：
/// N 个并排的单列虚拟列表。外观与原来的多列网格逐像素一致（列宽 STAR、间距
/// 同源、列分配仍走 [`build_layout`]），但每列的构建量由库按视口裁剪 ——
/// 不再需要 `observe_scroll_offsets`（已被界面库移除且无替代）、也不再需要
/// spacer 撑高。
///
/// ## `key_revision` 的契约（改坏就是关窗）
///
/// reconcile 对 `VirtualItems::Lazy` 的快速路径是「`key_revision` 相同 **且**
/// `len` 相同 → 复用上一帧的 keys」（见 reactor `reconcile.rs`）。所以 revision
/// 必须满足"同一批 key 就给同一个值"：这里用整表 key 指纹（[`key_revision`]），
/// 增删/换序/刷新会变，纯重渲染不变。踩错的表现是封面整列闪烁，或者重复 key
/// 撞 `DuplicateKey`（关窗 / 退 UI 线程）。
///
/// 返回 `(网格 View, 估算总高)`：总高仍用估算值，供调用方给"分隔标记 / 下一段"
/// 定位（真实高度由 repeater 自己撑开，不需要精确）。
pub fn repeater_masonry<K, V>(
    cols: usize,
    spacing: f64,
    count: usize,
    estimate_height: impl Fn(usize) -> f64,
    key_of: K,
    view_of: V,
) -> (View, f64)
where
    K: Fn(usize) -> String + Clone + 'static,
    V: Fn(usize) -> View + Clone + 'static,
{
    if count == 0 || cols == 0 {
        return (StackPanel::new().into(), 0.0);
    }
    let layout = build_layout(cols, spacing, count, estimate_height);
    // 整表 key 指纹：一次性算好（列内 key 由同一套 `key_of` 产出，顺序一致）。
    let keys: Vec<String> = (0..count).map(&key_of).collect();
    let revision = key_revision(keys.iter().map(|s| s.as_str()));
    let total = layout.total;
    let mut col_elems: Vec<KeyedView> = Vec::with_capacity(cols);
    for c in 0..cols {
        let idxs: Vec<usize> = layout.col_indices[c].clone();
        let col_count = idxs.len();
        let idxs = std::rc::Rc::new(idxs);
        let key_idxs = std::rc::Rc::clone(&idxs);
        let key_of_col = key_of.clone();
        let view_idxs = std::rc::Rc::clone(&idxs);
        let view_of_col = view_of.clone();
        col_elems.push(KeyedView::new(
            format!("col{c}"),
            Border::new()
                .grid_column(c as i32)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .content(
                    StackPanel::new().spacing(spacing).children((repeater_column(
                        col_count,
                        revision,
                        // 列内第 i 项 → 全局下标 → 同一个 key（与整表指纹同源）
                        move |i| key_of_col(key_idxs[i]),
                        move |i| view_of_col(view_idxs[i]),
                    ),)),
                ),
        ));
    }
    let grid: View = Grid::new()
        .columns(std::iter::repeat_n(GridLength::Star(1.0), cols))
        .column_spacing(16.0)
        .keyed_children(col_elems)
        .into();
    (grid, total)
}

/// 单列的虚拟化内容：`[顶部占位 spacer] + [可见卡片] + [底部占位 spacer]`，
/// 连同该列的可见卡片数一起返回（调用方用于统计）。
///
/// `card(i)` 用 items 里的**全局下标**建卡片，返回 `(key, view)`：key 必须既稳定
/// （虚拟窗口平移、顶部 spacer 出现/消失会让该列 children 整体平移一位，位置匹配
/// 会让所有卡片被重新 mount → 封面统一闪烁）又唯一（重复 key 撞 reactor 的
/// `DuplicateKey`：关掉整个窗口 / 退出 UI 线程，不是"丢一帧"）。key 由调用方决定，
/// 本模块不猜业务标识。
///
/// ⚠️ 迁移：新版 `children()` 只接受静态形状（`()` / 元组 / 定长数组），Vec 与
/// 迭代器一律走 `keyed_children`，且 `keyed_children` 的条目类型是
/// `KeyedView`（不是 `(key, view)` 元组）——所以这里直接产出 `KeyedView`。
pub fn column_children(
    layout: &GridLayout,
    col: usize,
    top: f64,
    bottom: f64,
    card: impl Fn(usize) -> (String, View),
) -> (Vec<KeyedView>, usize) {
    let cum = &layout.col_cum[col];
    let idxs = &layout.col_indices[col];
    let (start, end) = visible_range(cum, top, bottom);
    let visible = end.saturating_sub(start);
    let mut children: Vec<KeyedView> = Vec::new();
    // 顶部占位：该列可见区之前的累积估算高度
    let top_h = if start > 0 { cum[start - 1] } else { 0.0 };
    if top_h > 0.5 {
        children.push(KeyedView::new(format!("col{col}_top"), spacer(top_h)));
    }
    // 可见卡片（真实布局堆叠，卡间 spacing 精确、无错位）
    for &i in &idxs[start..end] {
        let (key, view) = card(i);
        children.push(KeyedView::new(key, view));
    }
    // 底部占位：使该列底对齐估算总高（后面还有卡时才有）
    let bottom_h = if end == 0 {
        layout.col_totals[col] // 整列在可见窗口下方，占位撑满
    } else if end < idxs.len() {
        (layout.col_totals[col] - cum[end - 1]).max(0.0)
    } else {
        0.0 // 已到列底
    };
    if bottom_h > 0.5 {
        children.push(KeyedView::new(format!("col{col}_bottom"), spacer(bottom_h)));
    }
    (children, visible)
}
