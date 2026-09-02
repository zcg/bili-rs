# bili-rs 性能优化第二轮（帧率 / 跟手性 / 内存）

对全仓 32 个源文件（约 2.4 万行）重新全面走查后的第二轮落地优化。上一轮（2026-08-31，见 `research_report_perf_review.md` §六）已修复连接池、评论区 keyed 复用、帧队列动态容量等问题；本轮针对**剩余**的 UI 线程同步 IO、渲染路径整表深拷贝与内存驻留问题，全部改动已通过 `cargo check` 全量编译（无新增警告）。

## 一、跟手性（输入响应延迟）

### A1. `diag()` 诊断日志改异步后台写入（main.rs）——本轮最高价值
旧版每次 `diag()` 调用 = OpenOptions + write + close 三个系统调用，而调用点全是高频 UI 路径：搜索页每次渲染 10+ 条（`[render] Search START/DONE`、`search_ui` 内 8 条分段打点）、播放窗 500ms 轮询 1-3 条、**进度条拖拽每次值变化 1 条**（`[drag]`）、tooltip 显示期间每次重渲染 1 条（`[dragtip]`）。鼠标拖动进度条 = 每秒几十次同步文件 IO 直接插在输入事件链路上。
改法：新增 `async_logger(path)`——按路径复用的无界 channel + 常驻写线程，文件句柄只开一次循环复用，逐行 flush。`diag()` 与 `diag_file()`（供播放窗 fullscreen.log 复用）全部走此通道，调用方零文件 IO。全部 13 处 `diag_log` 调用点与全仓 diag 调用点一次性受益，无需逐点修改。

### A2. 控制条自动隐藏 1s tick 的永久日志移除（player_window.rs）
`ensure_controls_hide_timer` 每秒写一条 `[controls] tick`——窗口开着就无限增长，且所排查问题已定位修复。保留 auto-hide 触发时的日志。

## 二、帧率（渲染路径成本）

### B1. 四个页面的渲染路径整表深拷贝 → 持锁借用（app.rs）
以下调用每次重渲染都把整表连同全部 String 深拷贝一遍（hover / FPS 打点 / resize / 滚动虚拟化每帧都会触发重渲染）：
- Me 页 `private_tabs` 传参：历史/收藏夹/稍后再看/错误列表共 5 处 `.borrow().lock().unwrap().clone()` → 持锁 guard 传切片（该函数本就按 `&[...]` 签名设计）；
- 直播页：`live_rooms` 整表 clone（虚拟化滚动每帧触发，列表可达数百条）→ 持锁借用传 `&*guard`；
- 搜索页：热搜榜 + 搜索历史两张表 → 持锁借用；
- 设置页：CDN 测速结果表 → 持锁借用。

### B2. 搜索分类行闭包捕获整条 item → 只捕获所需字段（ui/search.rs）
`category_row` 把整条 `CategorySearchItem`（title/desc/areas/styles 等七八个 String）clone 进 tapped 闭包，列表每次重渲染 × 每行一次深拷贝。改为只捕获 kind/bvid/room_id/live_status 四个字段。

### B3. 楼中楼动态评论列表整表 clone → 持锁借用（up_window.rs `dynamic_comments_view`）
滚动触底/加载信号高频触发重渲染，每次深拷贝全部评论。

## 三、内存占用

### C1. 弹幕时间线槽位改 `take()` 消费（player_window.rs on_mounted）
热门视频弹幕时间线可达数万条（数 MB）。旧实现 on_mounted 补喂时 clone 一份喂入，原份留在槽里**常驻整个播放会话**。喂入是槽位的最终消费（open-effect 与 mount 二选一命中），改 `take()` 取走即释放。

### C2. 播放进度文件内存缓存（player_window.rs）
`save_progress` 由进度心跳（播放中每 5s）与关窗回调调用，旧实现每次把整个 progress.json 读回解析再全量重写；`load_progress` 每次换视频读盘。改为 `PROGRESS_CACHE`（OnceLock + Mutex<HashMap>）首次读盘载入，之后读零 IO、写仍全量落盘。

### C3. 封面缩略图 URL 判定去分配（img_cache.rs）
`thumbnail_url` 每次调用 `to_ascii_lowercase()` 拷贝整个 URL——首页/搜索/直播每次重渲染对每张封面调一次（每帧几十次 String 分配）。改为字节窗口 `eq_ignore_ascii_case` 扫描，零分配、语义不变。

## 四、评估后不改的项（记录理由）

- **评论区 300 条每渲染全量构建 Element**：已有 `with_key(rpid)` keyed 复用（上轮），变量高度可视区间裁剪风险高、收益有限（列表已封顶），维持现状；
- **`copy_to_clipboard` 同步 PowerShell（~200ms）**：仅在点击分享按钮时发生，注释已声明取舍；改异步需 mutation 回调管线，建议后续单独做；
- **`[poll]` 每 500ms 一条播放诊断**：播放问题定位的关键通道，异步化后成本已可忽略；
- **`search_history_push` 同步写盘**：≤20 行小文件，click 时一次性，成本可忽略；
- **URI_CACHE 无上限**：条目 ~100B 且由去重后的封面 URL 集合界定，长会话也是 KB 量级。

## 五、涉及文件

`src/main.rs`（异步日志）、`src/player_window.rs`（diag_log 异步、tick 日志移除、sb_manual 借用、弹幕 take、进度缓存）、`src/app.rs`（四处渲染路径借用）、`src/up_window.rs`（动态评论借用）、`src/ui/search.rs`（闭包捕获裁剪）、`src/img_cache.rs`（零分配判定）。

## 六、验证

`cargo check` 全量通过；21 个 warning 全部为既有 dead-code 警告（`ui/me.rs` 未接线入口、theme 字体函数等），无本次改动引入。
