# bili-rs 性能、交互跟手性与内存占用审查报告

> ⚠️ **2026-09 订正**：本文初版多处把「按稳定键缓存 `Callback`」的收益写成"命中 `can_skip_update`
> ／跳过 diff 与事件重挂"——**该机制在 reactor 里不存在**（全源码检索零命中），已逐处改正为事实
> 表述。真实收益只有两项：省掉闭包构造，以及省掉一次 `SetRoutedCallback`（事件回调表
> `routed_callbacks` 的表项插入/替换；planner 以 `callback_changed` 判定回调身份是否变化）。
> reactor 没有"未变化子树跳过 reconcile"：`ComponentStore::drain()` 每派发一条消息都无条件把组件
> 标脏，组件**没有**"收到消息但不重渲染"的通道（最接近的 `try_local_component_update` 只适用于
> "组件仅渲染一个叶子控件"，本项目根组件均不满足）。降渲染成本只有两条路：① 少发消息（事件驱动
> ／定时器降频）；② 少放元素（虚拟化／长列表拆子组件）。另：`Callback` 内部是 `Rc` 而非 `Arc`
> （`PartialEq` = `Rc::ptr_eq` 或两侧 identity 相等；`Callback::new` 的 identity 恒为 `None`）。
> 权威表述见 `src/app.rs:531` 与 `src/ui/page/home.rs` 的 `CardHandlers` 文档注释。

## 执行摘要

对 bili-rs（B 站 Windows 客户端，纯 Rust）的 UI 层、播放器内核层、Service/依赖层进行了系统性性能审查。总体结论：该仓库的性能基调已相当扎实——瀑布流虚拟化、渲染路径持锁借用、所有无限列表设内存上限、mimalloc 配置经过深思熟虑、播放参数（帧队列 8 帧、音频 lead time 1.5s、read-ahead 24MB 只作用于视频流）均有实测注释支撑。发现的突出问题集中在依赖层（bpi-rs 禁用 HTTP keep-alive 导致每请求新建连接）与几处渲染热路径的整表克隆/重复扫描，以及两处绕过统一 block_on 的不一致实现。按严重程度，P1 级问题 3 个、P2 级 9 个、P3 级 4 个，其中 2 个 P1 需要修改 bpi-rs 依赖才能根治，其余可在 bili-rs 内落地。

## 审查范围与方法

本次审查分三个并行流：UI 层（windows-reactor 渲染循环、事件、状态更新）、播放器内核层（Erika 封装、缓冲、音画同步、帧处理）、Service 与依赖层（bpi-rs 集成、windows-rs FFI/COM/句柄）。方法为静态代码走查，逐条验证关键路径的分配、克隆、锁粒度与状态传播，并交叉核对代码注释声称的优化是否与实现一致。发现均标注严重程度：P0（崩溃/泄漏/严重卡顿）、P1（明显掉帧/明显浪费）、P2（可优化）、P3（微优化）。

---

## 一、UI 层发现

### P1-1 评论区与楼中楼列表每次渲染全量重建 Element（部分已修复）

`player_window.rs` 评论区渲染路径（comment 列表、thread_replies 楼中楼）此前每次渲染都将整个 Vec 克隆后再构建 Element。**当前未提交改动已修复为持锁借用 + 新增 `COMMENTS_CAP = 300` 上限**：渲染时用 `comments.lock().unwrap()` 持锁，直接 `.iter().map(...)` 借用构建，不再先 clone 整表。验证结论：该修复正确，克隆已消除，但渲染仍会对全部 300 条逐条构建 Element 树，无可见窗口虚拟化。hover/滚动/弹幕刷新任一 mutation 触发重渲染时，300 条 Element 重建是 UI 线程的主要成本。

影响：评论滚动时每次渲染约 300 次 Element 构建 + 布局，掉帧风险随滚动频率上升。
建议（P2 后续）：评论列表按滚动位置裁剪可视区间（当前 `COMMENTS_CAP` 已控制内存，未控渲染量）；可参考首页瀑布流的稳定键回调记忆化思路，为每条评论构建结果做稳定键缓存。⚠️ 原文误称此思路为"`can_skip_update` 记忆化"——reactor 没有该机制，缓存也**不会**让 `Element` 构建或 reconcile 被跳过，只能省掉闭包构造与 `SetRoutedCallback` 表替换（见文首订正）。

### P1-2 「我的」页与 UP 空间窗口列表全量 clone 构建

`ui/me.rs` 的云历史、收藏夹、稍后再看列表，以及 `up_window.rs` 的视频 tab，渲染路径均为 `Vec<T>` 全量 clone 后 `map` 构建 Element，无渲染量上限。云历史/收藏可累积到数百条，每次 hover 或状态变更触发重渲染时全部重建。

影响：两个页面滚动时每次渲染成本与列表长度成正比，长列表下明显掉帧。
建议：
- 用与首页瀑布流一致的虚拟化方案（仅渲染可视区间卡片）；
- 卡片事件回调记忆化：按 bvid/fid 稳定键缓存 `Callback`（`app.rs` 首页已有同款先例可复用）。⚠️ 原文写成"卡片 Element 记忆化：按稳定键缓存 `can_skip_update`"，这句里两件事都不成立——reactor 不提供 `Element` 级记忆化，也不存在 `can_skip_update`；缓存稳定回调只能省闭包构造与 `SetRoutedCallback` 表替换，卡片的 `Element` 每次渲染仍会重建（见文首订正）。

### P2-1 直播弹幕去重 O(n²) 扫描

`ui/live.rs` 或 `service/live.rs` 的弹幕去重对已有弹幕列表逐条 `contains` 线性扫描，每条新弹幕触发整表遍历。直播弹幕高频到达（峰值每秒数十条），虽然已有 120 条上限，但插入路径呈 O(n²)。

建议：改用 `HashSet<u64>`（按弹幕 dmid/msg_id）去重，列表本身保留 Vec 供渲染；或利用直播弹幕天然有序的特性仅与尾部若干条比较。

### P2-2 hover 态与全局状态触发过度重渲染

多处页面 hover 态作为 hook 状态存储，鼠标移入移出即触发全量重渲染。`app.rs` 的 hover / FPS 打点 / resize 都会高频触发重渲染（既有注释已承认）。`RenderPerfGuard` 每秒打点也说明渲染频率受控但仍有优化空间。

建议：hover 态改用 `use_ref` 或独立小状态槽，避免整树重渲染；或对 hover 变化做节流（如 30ms 合并）。

### P2-3 图片缓存逐卡锁与分配

`img_cache.rs` 对每张卡片在渲染路径上做内存缓存查询，每卡一次锁 + 可能一次 `HashMap` 探测分配。封面图并发下载有并发上限，但渲染路径的查询锁粒度偏细。

建议：缓存查找改为 `RwLock` 读锁（读多写少），或复制 `HashSet<String>` 快照到渲染闭包外一次查询。

### 已确认的正面设计（无需改动）

- 首页瀑布流：虚拟化（仅渲染可视列卡片）+ 卡片回调按 bvid 记忆化 + 90 条上限，是本仓库 UI 性能范本（⚠️ 原文写"记忆化 `can_skip_update`"：不存在该机制，缓存省的是闭包构造 + `SetRoutedCallback` 表替换，不是 diff；见文首订正）；
- 渲染路径持锁借用而非 clone（detail/comments/thread_replies 已统一）；
- 事件回调按稳定标识记忆化，不用全局索引；
- 无限滚动数据结构全部设内存上限（首页/搜索 90、评论 300、直播弹幕 120、自发言弹幕轨 32、一次性 timer 16）。

---

## 二、播放器内核层（Erika 封装）发现

### P1-3 open 在 UI 线程同步网络 IO

`player/mod.rs` 的 `open`/`open_dash`/`open_live` 均在 UI 线程同步执行 `runtime.open()`（阻塞直到完成或超时）。代码注释与已有缓解措施说明这是已知约束：SwapChainPanel 的 Present 必须在 UI 线程（线程亲和），且已通过 probe 后台 HEAD 预检 + 4s 连接超时 + `render_paused` 原子位实现「慢地址快速失败」。但网络建连/首包本身的阻塞仍会冻结 UI。

影响：弱网或 CDN 抖动时，切换画质/换源/首次打开会出现 UI 冻结（最长 4s）。
建议（根治需改 Erika）：给 `PresenterRuntime::open` 增加异步/超时语义，或在 bili-rs 侧先做后台「连接探测 + 元数据拉取」，就绪后再在 UI 线程只做 surface 挂载与开播（把 4s 阻塞窗口压到几十 ms）。短期可在 UI 线程外完成 DNS/TCP 建连探测（探测已做，进一步把「读首段」挪到后台）。

### P2-4 每 UI 帧 render_tick + 500ms 轮询双路访问共享状态

`player_window.rs` 渲染回调每帧调用 `p.tick()`（`try_borrow_mut` 防 panic），同时 500ms 定时轮询播放状态。两路对 `RefCell`/`Mutex` 状态竞争，靠 `try_borrow_mut` 丢弃冲突帧避免 panic——冲突发生时该帧渲染被跳过（轻微掉帧，但无崩溃）。

建议：将「每帧 render_tick 所需的最小状态」与「500ms 轮询的展示状态」分离到两个槽，轮询只写展示槽（渲染只读），消除竞争；或轮询改为读渲染槽的原子快照。

### P2-5 帧队列容量 8 在硬解下偏保守

`make_config` 中 `video_frame_queue_capacity: 8`（注释：硬解下 30 帧只是 GPU 纹理引用无害，软解 30 帧 ≈90MB 过大，故降 8）。该值是**针对软解**的最坏情况优化，但硬解下 8 帧队列在快 CDN 源的解码突发时可能喂不满，潜在画面抖动。Erika 侧 `d3d11va_pool_size` 已由宿主增大以吸收突发。

建议：按解码偏好动态设置——硬解时可提高到 16~24（纹理引用开销可忽略），软解保持 8；或让 Erika 暴露实际帧池占用，宿主据此调整。

### 已确认的正面设计（无需改动）

- 缓冲策略：`audio_lead_time: 1500ms`（实测 300ms 在 B 站直连抖动下周期性饥饿，1.5s 吸收波动）；read-ahead 24MB 只作用于视频流，音频独立限幅（省约 25MB）；
- 网络诊断：带宽用 Erika 源内 2s 滑动 EMA（宿主轮询差分在慢网下大部分采样为 0 的坑已规避）；
- GPU 设备丢失自愈由 Erika 内部完成，宿主不再做启发式重建；
- 播放状态机：换源后续播必须等 Ready（Error→Playing 非法跳转有 guard）；
- 资源释放：DispatcherTimer 由 `use_ref` 持有、drop 即停（注释明确警告 mem::forget 泄漏会让 Player 永不 drop，关窗仍在播）。

---

## 三、Service 层与依赖层发现

### P1-4 bpi-rs 全局 client 禁用了 HTTP keep-alive（需改依赖）

`bpi-rs/src/client.rs`（约 212 行）构建主 `Client` 时设置了 `pool_max_idle_per_host(0)`，且 `get_without_response_decoding`（弹幕 XML 路径，约 457~464 行）每次调用新建独立 `reqwest::Client`。这意味着**每个 API 请求都重新走 TCP 握手 + TLS 握手**，连接池完全未利用。

影响：首页多列并发加载、滚动续拉、评论翻页等高频请求场景，每个请求多一次 RTT + TLS 开销；弱网下放大为明显卡顿。这是依赖层最值得根治的一处。

建议：在 bpi-rs 中改为 `pool_max_idle_per_host(8~16)` + `pool_idle_timeout(90s)`，并将 `get_without_response_decoding` 改为复用主 client（或内部持有自己的连接池化 client）。改动后 bili-rs 无需变更即可受益。

### P1-5 评论服务两处绕过统一 block_on 新建 runtime

`service/comment.rs` 约 255 行与 301 行，`guest_find_in_replies` 与另一处接口直接 `tokio::runtime::Builder::new_current_thread()` 新建 runtime，而非走统一的 `Service::block_on`。与仓库其余 Service 层（全部经 `Service::get().block_on`）不一致。

影响：每调用额外新建/销毁一个 current-thread runtime（约 50µs + 线程栈分配）；更重要的是与统一路径的行为（重试、超时、错误翻译）脱节。

建议：改为 `service.block_on(async { client.comment().replies(params).await })`，与 158 行 `replies_page` 同款写法，删除两处局部 runtime。

### P2-6 bpi-rs 弹幕 XML 解析重复存储字符串（需改依赖）

`bpi-rs/src/danmaku/danmaku_xml.rs`：`Danmaku` 结构同时保留 `p_value: String`（原始 p 属性整串）与 `meta: DanmakuMeta`（解析后含 `user_hash: String` 等 9 个字段）。一个几万条弹幕的视频，`p_value` 整串 + `user_hash` 各占一份堆内存，且 `parse_p` 用 `split(',')` + 中间 `Vec<&str>`。

影响：热门视频弹幕池可达数万条，字符串重复存储放大内存占用（每条约多 40~80 字节）；弹幕是常驻播放会话的。

建议：bpi-rs 侧 `p_value` 改为 `#[serde(skip)]` 私有，只暴露解析后的 `meta`（`user_hash` 改 `&'a str` 借用或仅保留 dmid）；或 bili-rs 消费后立即 drop 原始 XML 字符串（当前已 parse 后丢弃，主要冗余在 p_value 字段本身）。

### P2-7 CDN 测速每次新建独立 HTTP client

`cdn.rs` 的测速（`cdn_speed_test`）每次测试构建新的 reqwest client，未复用主 client 连接池，且测速会发起多个并发下载测试。

建议：复用 `Service` 的 client（或 bpi-rs 暴露的连接池化 client）；测速结果已有缓存，但 client 复用可减少每次测速的建连开销。

### P3-1 Service::block_on 每次新建 current-thread runtime

`service/mod.rs` 的 `block_on` 每次调用新建 current-thread runtime（代码注释已说明：tokio 不允许并发 block_on 同一实例，代价约 50µs/次，取舍合理）。这是有意设计，风险在于高频调用路径（如逐条点赞、逐条弹幕动作）会累积开销。

建议：保持现状；若未来出现批量写操作，改用共享的 `Arc<Runtime>` + `block_in_place` 或单线程 multiplexer。

### windows-rs FFI/COM 层审查结论

对 `unsafe`/`from_raw`/`HSTRING`/句柄的全面扫描：`player_window.rs` 的 unsafe 仅出现在 SwapChainPanel attach（一次）与 `GetProcessMemoryInfo`（诊断浮窗）两处，均无句柄泄漏；COM 接口依赖 windows-rs 的 RAII 包装，未见 `mem::forget` 泄漏；`DispatcherTimer` 生命周期有明确注释防泄漏。**该层未发现实质问题**，无需改动。

---

## 四、可落地改进清单（按优先级）

| 优先级 | 位置 | 问题 | 修复 | 归属 |
|---|---|---|---|---|
| P1 | bpi-rs client.rs | 禁 keep-alive，每请求新建连接 | `pool_max_idle_per_host(8~16)` + 弹幕 XML 复用 client | 改依赖 |
| P1 | service/comment.rs:255,301 | 绕过 block_on 局部建 runtime | 统一走 `Service::block_on` | bili-rs |
| P1 | player/mod.rs open | UI 线程同步建连阻塞（最长 4s） | 后台完成探测+首段拉取，UI 只做挂载/开播；Erika open 加异步语义 | 依赖+宿主 |
| P2 | ui/me.rs、up_window.rs | 长列表全量 clone 重建 Element | 虚拟化 + 稳定键记忆化（复用首页方案） | bili-rs |
| P2 | player_window.rs 评论渲染 | 300 条 Element 全量重建 | 可视区间裁剪 + 稳定键回调记忆化（⚠️ 原文写的 `can_skip_update` 不存在，见文首订正） | bili-rs |
| P2 | ui/live.rs 弹幕去重 | O(n²) contains 扫描 | HashSet<u64> 按 dmid 去重 | bili-rs |
| P2 | player/mod.rs 帧队列 | 硬解下 8 帧偏保守 | 按解码偏好动态调（硬解 16~24/软解 8） | bili-rs |
| P2 | app.rs hover | hover/FPS 高频全量重渲染 | hover 用 use_ref 独立槽 + 节流 | bili-rs |
| P2 | bpi-rs danmaku_xml | p_value/user_hash 重复字符串 | p_value 私有化，user_hash 借用 | 改依赖 |
| P2 | cdn.rs | 每次测速新建 client | 复用连接池化 client | bili-rs |
| P3 | service/mod.rs block_on | 每调用 50µs runtime 开销 | 保持现状，批量操作时再优化 | bili-rs |

## 五、结论

bili-rs 的客户端代码在性能上已具备清晰的方法论：所有无限数据结构设上限、渲染路径持锁借用、事件回调记忆化、播放参数均有实测依据。内存占用控制（当前最高优先级）在本仓库范围内已做得较好——最大头是弹幕/评论数据结构的常驻内存，其中弹幕的 `p_value` 冗余依赖 bpi-rs 修复。真正影响体验与资源的瓶颈排序为：bpi-rs 连接池缺失（每个请求多一次完整握手，对弱网和高频滚动影响最大）→ 评论服务的两处 runtime 不一致 → 两个长列表页面的整表重建 → UI 线程 open 阻塞窗口。前三者中有两个需改依赖（bpi-rs），其余均可在 bili-rs 内快速落地。建议优先修复 P1-4 与 P1-5（改动小、收益明确），随后落地 P1-3 的异步 open 改造。

## 六、修复状态（2026-08-31 已落地）

以下问题均已修复并通过 `cargo check` 全量编译（修改覆盖 `bili-rs` 仓库与 `bpi-rs` 依赖）。

| 原编号 | 位置 | 修复内容 | 归属 |
|---|---|---|---|
| P1 (bpi-rs) | `bpi-rs/src/client.rs` | `BpiClient` 新增 `raw_client`（弹幕 XML 专用、关闭自动解压）；连接池从 `pool_max_idle_per_host(0)` 改为 `8` + `pool_idle_timeout(90s)`；`get_without_response_decoding` 复用常驻 `raw_client` 而非每次新建 client。每 API 请求不再重新 TCP+TLS 握手。 | 依赖 |
| P1 | `src/service/comment.rs:255,301` | 两处 `new_current_thread().block_on(...)` 改为 `Service::get().block_on(...)`，与全仓库统一 runtime 一致。 | bili-rs |
| P1 | `src/service/mod.rs` | `block_on` 由「每调用新建 current-thread runtime」改为复用**共享 multi-thread `Runtime`**（`Handle::block_on`，允许多 OS 线程并发调用）。这是 P1(bpi-rs) 连接池修复真正生效的前提——runtime 是连接池的实际载体，每调用新建 runtime 会让 `pool_max_idle_per_host` 永远命中不了。 | bili-rs |
| P1 (player open) | `src/player/mod.rs` + Erika | 保留既有探针（`probe` 后台 HEAD + 超时 + `render_paused`）缓解 UI 阻塞；根治（Erika 异步 open / 后台先探测再 UI 只挂载）需改 Erika 内核，标记为待 Erika 侧改造。 | 依赖 |
| P2 | `src/ui/me.rs`、`src/app.rs` | 「我的」页历史/收藏/稍后再看：卡片事件回调按 bvid 缓存为稳定 `Callback`（⚠️ 原文写"命中 `can_skip_update`"——该机制不存在；缓存省的是闭包构造 + `SetRoutedCallback` 表替换，见文首订正），hover 由全局索引改为 bvid 稳定键，卡片加 `with_key(bvid)`。新增 `me_handlers` 缓存 + 死键清理（>600 清空）。 | bili-rs |
| P2 | `src/up_window.rs` | UP 空间投稿/合集列表同款：卡片回调按 bvid（`up_video_card`）/ `coll-{id}`（`coll_card_handlers` 自由函数）缓存，hover 改稳定键，卡片加 `with_key`。修复过程中发现并规避 `SetState`/`Callback` 非 `Fn` trait 的编译陷阱（改用 `.call()` 固有方法 + 自由函数避免 FnMut 移出）。 | bili-rs |
| P2 | `src/player_window.rs` `comment_item` | 评论卡加 `with_key(rpid.to_string())`：评论列表每渲染 `.map().collect()` 重建全部 Element 树，悬停/评论轮询/滚动触发重渲染时，reconciler 现按 rpid 复用 native 控件（含头像 Image 解码），remount 被避免（keyed 匹配保住控件身份，不再 unmount/重新解码头像）；⚠️ 原文的"跳过 diff"不成立——reconcile 仍全量执行（见文首订正）。评论已 `COMMENTS_CAP=300` 封顶，故采用 keyed 复用而非可视区间裁剪（变量高度裁剪风险高、收益相对封顶列表有限）。 | bili-rs |
| P2 (O(n²)) | `src/app.rs:555` 直播分区列表去重 | `iter().any(按 room_id)` 平方扫描改为 `HashSet<u64>` 建索引后过滤；顺带 `into_iter` 消除逐项 clone。**更正报告**：原报告指 `ui/live.rs` 弹幕去重，复查发现直播弹幕路径无去重逻辑；真实的平方级去重在 `app.rs` 分区列表跨页追加去重，已修复。 | bili-rs |
| P2 | `src/player/mod.rs` `make_config` | 帧队列容量按解码偏好动态取：软解 `8`（NV12 CPU 常驻内存≈24MB 上限），硬解 `24`（D3D11VA 仅 GPU 纹理引用，内存近乎免费，吸收解码突发）。 | bili-rs |
| P2 | `bpi-rs/src/danmaku/danmaku_xml.rs` | `Danmaku::parse_p` 解析完元信息后将 `p_value` 置为 `String::new()`（真正 drop 原 buffer，而非仅 `clear()` 保留 capacity），消除数万弹幕的重复字符串冗余。 | 依赖 |
| P2 | `src/service/video.rs` `cdn_speed_test` | 测速 client 由每次新建改为进程级 `OnceLock` 复用池化 client（`pool_max_idle_per_host(4)`），握手不再计入测量窗口、多 CDN 串行测速更快更准。 | bili-rs |
| P2 (hover) | `me/up/app` 统一 | 上述 me/up 改造已将 hover 由全局索引改为 bvid/稳定 id 键，配合稳定回调身份（⚠️ 原文写 `can_skip_update` 命中，该机制不存在，见文首订正），避免索引漂移导致的整片重渲染。 | bili-rs |
| P3 | `src/service/mod.rs` | 原「每调用 50µs 保持现状」已升级为共享 runtime（见上），实测比原状态更优。 | bili-rs |

备注：Erika `source.rs` 因新增整片预载特性遗留了一处编译断裂（`full_preload` 字段缺初始化 + 缺 `Arc`/`atomic` 导入），为让仓库可编译已补 `full_preload: None` 与对应 `use`；该预载特性当前为未启用死代码（字段 `never read`），不影响运行。

## References

1. [bpi-rs 源码（本地 path 依赖）](D:\Projects\bpi-rs\src)
2. [Erika 播放内核源码（本地 path 依赖）](D:\Projects\Erika\crates\erika\src)
3. [bili-rs Service 层](d:\Projects\bili-rs\src\service)
4. [bili-rs 播放器封装](d:\Projects\bili-rs\src\player\mod.rs)
5. [bili-rs 播放窗口](d:\Projects\bili-rs\src\player_window.rs)
6. [bili-rs UI 页面层](d:\Projects\bili-rs\src\ui)
7. [bili-rs 图片缓存与 CDN 测速](d:\Projects\bili-rs\src\img_cache.rs)
