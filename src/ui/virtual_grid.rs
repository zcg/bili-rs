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

/// 列分配结果：每列挂哪些 item + 整个网格的估算总高。
///
/// ⚠️ **2026-10-24 性能专项：删掉了 `col_cum` 与 `col_totals` 两个字段。**
/// 它们是"宿主自算可见区间"时代的产物（用 `col_cum` 二分查可见卡），而可见窗口
/// 早已交给 `ItemsRepeater` 按视口决定（见 [`repeater_masonry`]），两者**全仓
/// 再无任何读取方**（编译器 `fields ... are never read` 警告即是证据）。
/// 留着的真实成本是**每次渲染**都要多分配两组嵌套 `Vec<f64>`、多做一遍逐项累加
/// ——首页 192 项 × 6 列，每帧白算 192 次加法 + 一批小 Vec 分配。
pub struct GridLayout {
    /// 每列的 item 索引（按列内顺序）
    pub col_indices: Vec<Vec<usize>>,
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
    // 逐项算高度时**顺手记下**该项的估算高度，供末尾求列总高——
    // 避免像旧实现那样再遍历一遍 `col_indices` 重算累积。
    let mut card_h: Vec<f64> = Vec::with_capacity(count);
    for i in 0..count {
        let h = height(i);
        card_h.push(h);
        let col = col_heights
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| a.partial_cmp(b).unwrap_or(Ordering::Equal))
            .map(|(c, _)| c)
            .unwrap_or(0);
        col_indices[col].push(i);
        col_heights[col] += h + spacing;
    }
    // 列总高（去掉末尾 spacing）= 该列所有卡高之和 + (项数-1)*spacing。
    // 仍是一次 O(count) 的纯算术，但不再构造 `col_cum` 那组嵌套 Vec。
    let mut col_totals = vec![0.0f64; cols];
    for (c, idxs) in col_indices.iter().enumerate() {
        if idxs.is_empty() {
            continue;
        }
        let sum: f64 = idxs.iter().map(|&i| card_h[i]).sum();
        col_totals[c] = sum + spacing * (idxs.len() as f64 - 1.0);
    }
    let total = col_totals.iter().cloned().fold(0.0, f64::max);
    GridLayout {
        col_indices,
        total,
    }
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
    repeater_column_with_tail(count, revision, key_of, view_of, None)
}

/// [`repeater_column`] + **触底自动加载**（`tail`）。
///
/// ## 为什么这个方案比"滚动观察"更好
///
/// `ItemsRepeater` 只在项**即将进入视口**时才调用 `view_of(i)` —— 这本身就是
/// 一个精确的滚动探针，不需要界面库暴露滚动位置（那个 API 已被移除且无替代）。
/// 于是"用户滚到接近底部"可以等价成"`view_of` 被调用的下标进入了最后 `tail`
/// 项"，在这里顺手触发一次加载即可。
///
/// 对比旧做法（底部放一颗「加载更多」按钮）：
/// * 用户不用去找、也不用点，滚动到底自然续上；
/// * 不需要 `observe_scroll_offsets`（本版已无）；
/// * 触发点精确到"项被 realize"，不会因为估算高度误差而提前/滞后太多。
///
/// `on_tail` 必须**幂等且廉价**：它会在每次 realize 尾部项时被调用（可能一帧
/// 多次），真正的"防连发 / 到底判定"由调用方（`is_loading` / `has_more`）负责。
/// 这也正是 app.rs 里那些 `spawn_*_more` 已有的守卫。
pub fn repeater_column_with_tail(
    count: usize,
    revision: u64,
    key_of: impl Fn(usize) -> String + 'static,
    view_of: impl Fn(usize) -> View + 'static,
    // `(尾部项数, 触发回调)`：`None` = 不做触底加载。
    tail: Option<(usize, std::rc::Rc<dyn Fn()>)>,
) -> View {
    let source = VirtualSource::new(
        revision,
        count,
        move |index| Key::from(key_of(index)),
        move |index| {
            // ⚠️ **实测结论（2026-10-24，别再重走这条路）**：
            // reactor 的 `ItemsRepeater` 目前**只 realize 首屏那一批项**（实测
            // 一列 27 项时，`view_of` 只被调用 0..7，滚动后仍是 0..7）——
            // 它的虚拟化没有和 ScrollViewer 的滚动位置联动。
            //
            // 后果有两条，都要记住：
            // 1. **不能用"尾部项被 realize"做触底探针**：尾部永远进不来，
            //    探针一次都不会命中（实测 0 次）。触底加载改用**分页按钮**。
            // 2. **滚动到底会看不到后续项**（首屏之外的项永远不 realize）——
            //    所以页面不能只依赖 repeater 撑起长列表，分页才是可达路径。
            //
            // 下面这段 trace 保留：将来库修好滚动联动时，用它一条命令就能确认
            //（`BILI_RS_VIRTUAL_TRACE=1` 看 realize 下标是否随滚动增长）。
            if std::env::var_os("BILI_RS_VIRTUAL_TRACE").is_some() {
                crate::core::diag::diag(format!(
                    "[virtual] realize index={index} / count={count}"
                ));
            }
            // 触底探针保留但**默认不生效**（只有调用方显式给 tail 才会走）：
            // 当前所有页面都不再传 tail（见 me.rs / up.rs 的分页按钮）。
            if let Some((tail, on_tail)) = &tail
                && index + tail >= count
            {
                crate::core::diag::diag(format!(
                    "[virtual] 触底命中：index={index} + tail={tail} >= count={count}"
                ));
                on_tail();
            }
            view_of(index)
        },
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

/// [`key_revision`] 的**流式版本**：边算边吃，不需要先把所有 key 收集成 `Vec`。
///
/// 为什么需要它：`repeater_masonry` 每次渲染都要算整表指纹，而**渲染每帧都跑**
/// （消息驱动的整树重建）。旧写法先 `(0..count).map(&key_of).collect::<Vec<String>>()`
/// 把 N 个 key 全**分配**一遍再算 hash —— 首页 192 项就是每帧 192 次 `String`
/// 分配 + 192 次 `format!`，而这些 String 算完指纹就立刻丢弃，一个都不留。
/// 卡片真正需要的 key 由列内 `key_of` 自己再产出（那才是库要的）。
///
/// 流式写法把「算指纹」与「产出 String」解耦：调用方给一个**只读不分配**的
/// 闭包即可（`|i| items[i].bvid.as_str()`），每帧省掉整表的临时 String。
pub fn key_revision_stream(count: usize, key_at: impl Fn(usize) -> String) -> u64 {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = FNV_OFFSET;
    for i in 0..count {
        // 这里仍然会产出 String（`key_of` 的签名如此，且 key 形态由调用方决定），
        // 但**不再收集成 Vec**：算完立即 drop，峰值只多一个 key 的存活期。
        let key = key_at(i);
        for byte in key.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(FNV_PRIME);
        }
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
    repeater_masonry_with_tail(cols, spacing, count, estimate_height, key_of, view_of, None)
}

/// [`repeater_masonry`] + **触底自动加载**（`on_tail` 在尾部项被 realize 时调用）。
///
/// `tail` = 尾部项数：任意一列里"全局下标 + tail >= count"的项被构建时触发一次。
/// 调用方负责幂等（`is_loading` / `has_more` 守卫），因为一次滚动可能触发多次。
#[allow(clippy::too_many_arguments)]
pub fn repeater_masonry_with_tail<K, V>(
    cols: usize,
    spacing: f64,
    count: usize,
    estimate_height: impl Fn(usize) -> f64,
    key_of: K,
    view_of: V,
    tail: Option<(usize, std::rc::Rc<dyn Fn()>)>,
) -> (View, f64)
where
    K: Fn(usize) -> String + Clone + 'static,
    V: Fn(usize) -> View + Clone + 'static,
{
    if count == 0 || cols == 0 {
        return (StackPanel::new().into(), 0.0);
    }
    let layout = build_layout(cols, spacing, count, estimate_height);
    // 整表 key 指纹：**流式**算（不再先把 N 个 key 收集成 Vec<String>）。
    // 每帧渲染都跑这一句，旧写法的 `collect::<Vec<String>>()` 是首页每帧 192 次
    // 临时 String 分配，算完即弃。见 [`key_revision_stream`]。
    let revision = key_revision_stream(count, &key_of);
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
        let tail_col = tail.clone();
        col_elems.push(KeyedView::new(
            format!("col{c}"),
            Border::new()
                .grid_column(c as i32)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .content(
                    StackPanel::new().spacing(spacing).children((
                        repeater_column_with_tail(
                            col_count,
                            revision,
                            // 列内第 i 项 → 全局下标 → 同一个 key（与整表指纹同源）
                            move |i| key_of_col(key_idxs[i]),
                            {
                                // 触底探针必须在**全局下标**上判：列分配打乱了顺序，
                                // "列内最后一项"不等于"整表最后一项"。所以这里不用
                                // `repeater_column_with_tail` 的 tail 参数，而是自己
                                // 在 view 闭包里判全局下标。
                                let tail = tail_col.clone();
                                let view_idxs = std::rc::Rc::clone(&view_idxs);
                                let view_of_col = view_of_col.clone();
                                move |i| {
                                    let global = view_idxs[i];
                                    if let Some((tail, on_tail)) = &tail
                                        && global + tail >= count
                                    {
                                        on_tail();
                                    }
                                    view_of_col(global)
                                }
                            },
                            // tail 传 None：判据已在上面的 view 闭包里按全局下标做完。
                            None,
                        ),
                    )),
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

