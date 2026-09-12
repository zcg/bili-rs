# 把 Erika 的 VOD 源从「分段预取」改成「顺序长读」——照抄 mpv/PiliPlus 的连接模型

配套文档：`research_report_cdn_switch_vs_piliplus.md`（对照研究与问题定位）。
本文件只讲怎么改。

---

## 0. 一句话概括

**删掉"每 256KB 一个 Range 请求 + 一个线程"的分段预取，换成"一条连接、一个 open-ended Range 请求、靠 TCP 背压节流"的顺序长读。**

这不是调参，是把访问模型换成和 mpv / 浏览器 / 官方客户端一致。做完之后，Erika 对 CDN 而言就不再是"一个下载器在扒文件"。

---

## 1. 抄什么，不抄什么

先把边界划清楚，避免抄错方向。

**要抄的（这是 PiliPlus 流畅的全部原因）：**

| 抄什么 | PiliPlus 的值 | 我们要改成 |
|---|---|---|
| 连接模型 | libavformat 单连接顺序读到尾，open-ended GET | 顺序长读主通路（本方案 S3） |
| 前向缓冲 | `demuxer-max-bytes` 4 MiB | 已改：`DEFAULT_READ_AHEAD_BYTES` 2MB → 4MB |
| 后向缓冲 | `demuxer-max-back-bytes` 4 MiB | 已是 4MB，不动 |
| 节流方式 | 缓冲满 → 不读 → TCP 背压 | 同（本方案核心） |
| 默认源选择 | `CDNService.backupUrl`，原样用 B 站调度结果 | 建议 `cdn.json = ["default", "ali"]` |
| 播放中不换源 | 无 ABR、无换源 | **不抄这条**，见下 |

**不抄的：**

- **不抄"没有 ABR"**。PiliPlus 在弱网下会卡住只能干等，它扛得住是因为缓冲深；我们要在更差的网络下也能自愈，ABR 与 self-heal 保留。
- **不抄"没有换 host"**。换 host 是我们相对 PiliPlus 的优势，且改造后它变得**更简单也更无感**（见 §4.5）——因为不再有"在飞段"这个概念，切换时没有需要撤销的东西。
- **不能抄 mpv 的 demuxer cache 实现本身**。它是 FFmpeg `AVIOContext` 与 mpv 内部结构的耦合产物；我们在自定义 AVIO 之上，得自己实现等效的字节窗口（`StreamBuffer`）。
- **不抄"整片不预载"这句话的字面意思**。PiliPlus 暂停时 mpv 会继续填满 4 MiB 前向缓冲；我们用"缓冲满才节流"实现同样的效果，同时删掉 512MB 整片预载桶（它在新模型下是纯冗余，见 §6）。

---

## 2. 目标与验收判据

| 编号 | 目标 | 现状 | 目标值 |
|---|---|---|---|
| G1 | 一次播放的 HTTP 请求数 | 1 小时 1080P ≈ 5400 个 Range 请求 | **每流每次 seek 1 个**，稳态 O(1) |
| G2 | 稳态并发连接数 | 视频 2 段 + 桶 1 + 音频 2 = 5 | **2**（video + audio 各 1） |
| G3 | 前向缓冲深度 | 1080P ≈ 5.3s | ≈ 11s（已通过 S0 达成） |
| G4 | 换 host 无感 | 需 epoch + 撤销在飞段 | 天然无感，代码更简单 |
| G5 | 代码量 | — | 净删除 600~900 行 |

量化验收（§8）：注入 mock server 计数请求数；真机 5 分钟连续播放统计 `SwitchHost` / `Downshift` / `Reopen` 次数。

---

## 3. 总体架构

```
                    demux 线程（FFmpeg AVIO 回调内）
                              │ read_range(range)
                              ▼
                    HttpRangeSource::read_range_stream
                              │ 命中？ ── 是 ──► 复制返回（零网络）
                              │ 否
                              ▼  Condvar::wait_timeout(250ms) 循环
                    ┌──────────────────────┐
                    │   StreamBuffer       │  ← 单写者 / 单读者
                    │  [base ──── write_pos)│     受 front_cap / back_cap 约束
                    └──────────────────────┘
                              ▲ push(64KB chunk)
                              │
                    ┌──────────────────────┐
                    │ SequentialReader 线程 │
                    │  GET Range: bytes=N-  │  ← 一条长连接，open-ended
                    │  缓冲满 → 不读 → 背压 │
                    └──────────────────────┘
                              ▲ cmd: Seek | SwitchHost | Stop
```

旧的 `prefetch` 队列、`PendingHttpFetch`、整片预载桶在新模型下**全部消失**。

---

## 4. 详细设计

### 4.1 `StreamBuffer`：顺序字节窗口

语义等价于 mpv 的 demuxer cache：以 `base` 为起点的连续区间 `[base, write_pos)`。

```rust
/// 顺序流的字节窗口。单写者（reader 线程）/ 单读者（demux 线程）。
/// 用 `VecDeque` 而非 `Vec`：`Vec::drain(..n)` 在 4MB 窗口上是 O(n) memmove，
/// demux 每读 64KB 就搬 4MB 会直接吃掉一个核。VecDeque 的环形语义让
/// 头部丢弃与尾部追加都是 O(追加量)。
pub(crate) struct StreamBuffer {
    base: u64,                  // bytes[0] 对应的文件绝对偏移
    bytes: VecDeque<u8>,
    consumed: u64,              // demux 已消费前沿（由 read_range 推进）
    front_cap: usize,           // 前向缓冲上限 = read_ahead_bytes
    back_cap: usize,            // 后向保留上限 = back_bytes
    eof: bool,                  // 源已读到文件尾
    error: Option<String>,      // 连接级错误（reader 线程写入，demux 侧读取）
}
```

关键方法：

```rust
impl StreamBuffer {
    fn write_pos(&self) -> u64 { self.base + self.bytes.len() as u64 }
    fn front_len(&self) -> u64 { self.write_pos().saturating_sub(self.consumed) }

    fn covers(&self, start: u64, len: u64) -> bool {
        start >= self.base && start.saturating_add(len) <= self.write_pos()
    }

    fn read(&self, start: u64, len: u64) -> Option<Vec<u8>>;   // 命中复制，未命中 None

    fn push(&mut self, chunk: &[u8]) { self.bytes.extend(chunk); }

    /// demux 消费推进：裁掉 [base, consumed - back_cap)。
    /// **必须调用**，否则 front_len 不下降 → reader 永久节流 → 播放停摆。
    fn consume_to(&mut self, pos: u64) {
        if pos > self.consumed { self.consumed = pos; }
        let keep_from = self.consumed.saturating_sub(self.back_cap as u64).max(self.base);
        if keep_from > self.base {
            let drop = (keep_from - self.base) as usize;
            self.bytes.drain(..drop);
            self.base = keep_from;
        }
    }

    /// seek：丢弃全部已缓冲字节，从新偏移重建（旧位置字节不可复用）。
    fn reset(&mut self, base: u64) {
        self.bytes.clear();
        self.base = base;
        self.consumed = base;
        self.eof = false;
        self.error = None;
    }
}
```

**注意 `consume_to` 是正确性关键**：`front_len` 是 reader 节流的唯一依据，若 demux 忘记推进它，reader 会认为缓冲一直是满的而永久停止读取。这一点要在单测里显式覆盖。

### 4.2 `SequentialReader`：一条长连接

```rust
enum ReaderCmd { Seek(u64), SwitchHost, Stop }

pub(crate) struct SequentialReader {
    cmd_tx: Sender<ReaderCmd>,
    buf: Arc<Mutex<StreamBuffer>>,
    arrived: Arc<AtomicU64>,      // 到达字节总量（带宽估算用）
    data_cv: Arc<Condvar>,        // 新字节到达通知
    handle: Option<JoinHandle<()>>,
}
```

线程主循环（这是整个方案的心脏）：

```rust
fn sequential_reader_loop(
    agent: ureq::Agent,                 // 必须是「无 body 总时长超时」的 agent，见 §4.3
    uri: Arc<Mutex<String>>,            // 换 host 时宿主改这里
    headers: Vec<(String, String)>,
    buf: Arc<Mutex<StreamBuffer>>,
    arrived: Arc<AtomicU64>,
    data_cv: Arc<Condvar>,
    cmd_rx: Receiver<ReaderCmd>,
) {
    let mut backoff = Duration::ZERO;
    'outer: loop {
        // ---- 1. 命令优先 ----
        match cmd_rx.try_recv() {
            Ok(ReaderCmd::Stop) => return,
            Ok(ReaderCmd::Seek(pos)) => {
                buf.lock().unwrap().reset(pos);
            }
            Ok(ReaderCmd::SwitchHost) => { /* 下面会自然用新 uri 重连 */ }
            Err(_) => {}
        }

        // ---- 2. 背压：缓冲满就不读 ----
        // **这是"观众"与"下载器"的分界线**。不关闭连接、不发新请求，只是
        // 不调用 reader.read()。socket 接收缓冲填满 → TCP 窗口收缩 → 服务端
        // 自然降速。mpv 与浏览器正是这样工作的。旧模型在这里做的是"关闭
        // 连接、等下次需要时再发一个新 Range"——那才是下载器行为。
        {
            let g = buf.lock().unwrap();
            if g.eof || g.front_len() as usize >= g.front_cap {
                drop(g);
                std::thread::sleep(Duration::from_millis(50));
                continue 'outer;
            }
        }

        // ---- 3. 从 write_pos 发起 open-ended Range ----
        let (start, uri_now) = {
            let g = buf.lock().unwrap();
            (g.write_pos(), uri.lock().unwrap().clone())
        };
        if backoff > Duration::ZERO { std::thread::sleep(backoff); }

        let mut request = agent.get(&uri_now).header("Range", &format!("bytes={start}-"));
        for (name, value) in &headers {
            request = request.header(name, value);
        }
        let mut response = match request.call() { /* 失败 → backoff 递增，continue */ };

        // 206 且 content-range 起点 == start，否则视为服务器不支持续传 → 报错
        // （复用 `parse_content_range_start`；200 且 start>0 必须拒绝，
        //   与既有 `fetch_http_range` 的守卫语义一致，防止静默错位）

        // ---- 4. 分块读，写缓冲，通知 ----
        let mut chunk = [0u8; HTTP_RECV_CHUNK_BYTES];   // 64KB
        let mut body = response.body_mut().as_reader();
        loop {
            // 每次读之前检查背压：缓冲满了就停在这，不消费 socket
            {
                let g = buf.lock().unwrap();
                if g.front_len() as usize >= g.front_cap {
                    drop(g);
                    std::thread::sleep(Duration::from_millis(50));
                    continue;   // 注意：不 break，保持连接
                }
            }
            match body.read(&mut chunk) {
                Ok(0) => { /* EOF：整片读完或服务端关闭 */ break; }
                Ok(n) => {
                    let mut g = buf.lock().unwrap();
                    g.push(&chunk[..n]);
                    drop(g);
                    arrived.fetch_add(n as u64, Ordering::Relaxed);
                    data_cv.notify_all();
                    backoff = Duration::ZERO;   // 有进展 → 重置退避
                }
                Err(_) => { /* 传输错误：保留已到字节，退避后从 write_pos 续传 */ break; }
            }
        }
    }
}
```

要点：

- **`Range: bytes=N-`（open-ended）** 是浏览器/mpv 看视频的标准形式。一次请求拿走从 N 到文件尾的数据，缓冲满由 TCP 背压自然限速。
- **连接断开（Ok(0) 或 Err）不视为致命**。记录后从 `write_pos` 重新发 Range 续传——HTTP Range 天然支持，已缓冲字节不丢。**这直接消灭了现在的一整类问题**：连接被 CDN 掐断不再是"卡住 5~30 秒"，而是一次几十毫秒的静默续传。
- 退避从 200ms 起、每次翻倍、上限 2s（既有 `RETRY_BACKOFF` 的节奏）。
- 线程必须在 `Drop` 里 join（见记忆里的铁律：**spawn 后台线程必须与同层 worker 保持一致的 join 语义**，detached 线程是 use-after-free 温床）。

### 4.3 必须用「无 body 总时长超时」的 agent

这是代码里已经踩过一次的坑，直接复用现成结论：

`http_agent()` 的 `timeout_recv_response = 15s` / `timeout_recv_body = 60s` 是**自响应头起算的总时长 deadline**。对直播流这会导致"播 15s 必断"（`http_live_agent` 的注释里完整记录了根因）。顺序长读的 VOD 连接是同一类无限长 body，**必须用同款 agent**。

改造方式：把 `http_live_agent()` 改名/泛化为 `http_stream_agent()`，保留"只有 connect 超时 4s、无 body 总时长限制"，VOD 顺序读与直播流共用。现有的 `http_agent()`（带 body 超时）留给长度探测、候选测速这类短请求。

### 4.4 `read_range` 改造

```rust
fn read_range(&mut self, range: ByteRange) -> Result<Vec<u8>> {
    self.last_read_call_ms = now_ms();
    self.maybe_switch_host();
    if self.stream.is_some() {
        return self.read_range_stream(range);
    }
    // ... 旧的分段预取路径（S3 期间由 ERIKA_HTTP_SEQUENTIAL 并存，S5 删除）
}

fn read_range_stream(&mut self, range: ByteRange) -> Result<Vec<u8>> {
    let stream = self.stream.as_ref().expect("checked by caller");
    let budget = Instant::now() + HTTP_FETCH_TOTAL_BUDGET;   // 20s，沿用既有常量
    let length = range.length.unwrap_or(0);

    loop {
        {
            let mut g = stream.buf.lock().expect("stream buffer poisoned");
            g.consume_to(range.start);                 // 推进消费前沿 + 裁后向
            if let Some(bytes) = g.read(range.start, length) {
                return Ok(bytes);                       // 命中
            }
            if g.eof {
                return Ok(Vec::new());                  // 真 EOF（整片读完）
            }
            if let Some(error) = g.error.take() {
                return Err(SourceError::Http(error));
            }
        }

        if Instant::now() >= budget {
            // 20s 拿不到字节：与既有同步 fetch 的总预算语义一致，让上层
            // 走 self-heal / 换源，而不是把 demux 线程永久挂住。
            return Err(SourceError::Http(format!(
                "stream stalled: no bytes for {:?} at {}", HTTP_FETCH_TOTAL_BUDGET, range.start
            )));
        }

        // 250ms 分片等待：与已落地的 take_prefetch 分片轮询同构，
        // 保证阻塞期间仍能换 host（继承 G1 的修复，不退回到旧缺口）。
        let guard = stream.buf.lock().expect("stream buffer poisoned");
        let _unused = stream
            .data_cv
            .wait_timeout(guard, Duration::from_millis(250))
            .unwrap_or_else(|poisoned| {
                //  poison 不可恢复：直接放弃等待，交由上面的错误分支汇报
                poisoned.into_inner();
                unreachable!()
            });
        drop(_unused);
        self.maybe_switch_host();
    }
}
```

**注意**：`wait_timeout` 返回的 guard 必须显式 `drop`，否则下一轮循环加锁会自死锁——这是记忆里"非递归 Mutex 重入自死锁"铁律的同类陷阱，务必写进代码注释。

### 4.5 换 host 变得简单得多

现在的实现需要 `host_epoch`、在飞段作废、重发窗口这一整套机制，因为**切换时有正在旧 host 上飞的段需要撤销**。新模型下没有"在飞段"这个概念，只有一条连接和一份已收到的字节：

```rust
fn maybe_switch_host(&mut self) {
    // ... 原有的死连 / 慢速判据与冷却（MULTI_HOST_STALL_MS=6s / LOW_BPS / COOLDOWN=4s）完全保留
    // 切换时：
    *self.uri.lock().unwrap() = next_uri;      // 1. 换 URI
    self.stream.cmd_tx.send(ReaderCmd::SwitchHost);  // 2. 通知 reader 重连
    // 3. 完事。已缓冲字节不动，reader 从 write_pos 在新 host 上续传。
}
```

**已收到的字节不会丢**（它们在 `StreamBuffer` 里），新连接从 `write_pos` 续。切换的物理代价 = 新 host 上第一个 64KB 块到达的时间。**这是真正的无感**，而且比现在的实现少了一大堆状态。

`request_host_switch(slot)` 公共 API 与 `HOST_SWITCH_REQ` 保持原样，`policy.rs` 的双流对照判据完全不用改。

### 4.6 seek

`prefetch_hint`（AVIO seek 钩子）改造：

```rust
fn prefetch_hint(&mut self, target: u64) {
    if let Some(stream) = &self.stream {
        let mut g = stream.buf.lock().unwrap();
        if g.covers(target, 1) {
            return;                    // 回退/小幅前跳命中缓冲：零网络
        }
        drop(g);
        let _ = stream.cmd_tx.send(ReaderCmd::Seek(target));
        return;
    }
    // ... 旧路径
}
```

seek 后的首次 `read_range` 会等新连接首字节。这与 mpv 行为一致（mpv seek 到缓冲外同样要重新发起请求）。

### 4.7 诊断与带宽估计

| 字段 | 新取值 |
|---|---|
| `cache_start` | `buf.base` |
| `cache_end` | `buf.write_pos()` |
| `demux_cache_end` | `buf.write_pos()`（与 `cache_end` 相同，桶消失后不再有区别） |
| `prefetch_in_flight` | 0 或 1（连接在飞） |
| `est_bps` | `arrived` 的 2s 窗口 EMA（复用既有 `refresh_bandwidth`） |
| `host_epoch` | 保留，语义简化为"重连次数"，`policy.rs` 只用于诊断显示 |

`policy.rs` 与 `player_window.rs` 的快照构建**不需要改**。

---

## 5. 分阶段实施

| 阶段 | 内容 | 涉及 | 预估 | 风险 |
|---|---|---|---|---|
| **S0** ✅ | `DEFAULT_READ_AHEAD_BYTES` 2MB→4MB（对齐 PiliPlus） | `source.rs` | 已做 | 无 |
| **S1** | `cdn.json` 改为 `["default", "ali"]` | 用户配置 | 1min | 无 |
| **S2** | `deadline` 解析 + 过期前预刷新 + 403 触发重拉 `play_url` | `src/service/video.rs`、`player_window.rs` | 0.5d | 低 |
| **S3** | `StreamBuffer` + `SequentialReader` + `read_range_stream`，`ERIKA_HTTP_SEQUENTIAL=1` 并存 | `source.rs` 新代码 | 2~3d | 中 |
| **S4** | 切换默认到新路径 + 真机验证 | `source.rs` | 0.5d | 中 |
| **S5** | 删除旧路径、整片预载桶、prefetch 全套 | `source.rs` | 0.5d | 中 |

**S3 期间新旧路径并存**，用 `ERIKA_HTTP_SEQUENTIAL` 环境变量切换，跑通后再切默认。这是控制风险的关键——任何一步出问题都能一行环境变量回退。

---

## 6. 整片预载桶可以直接删掉

`FullPreloadState` / `full_preload_step` / `full_preload_loop` / `enable_full_preload` 及其 512MB 上限，在新模型下**是纯冗余**。它原本解决的问题是"暂停后 demux 不再读，谁继续往前缓冲"，而新模型的答案是：

> 暂停时 demux 不读 → `front_len` 不下降 → 但同时 `front_len` 会一直小于 `front_cap`（因为字节还在持续到达、把窗口填满）→ reader 一直读到 `front_len == front_cap` 才停。

也就是说"暂停后继续填满前向缓冲"是**背压机制的必然结果**，不需要单独的实现。而且它自动受 `front_cap`（4MB）约束，不会再出现"一路拉到 512MB"的流量失控。

音频优先（`AUDIO_FIRST`）原本靠"音频桶激进整条拉完"实现，新模型下改为：**音频流的 `front_cap` 按音频码率给足（保持 2MB），视频流在音频未达标前把自己的 `front_cap` 临时压到 256KB**（让视频更早进入背压、把带宽让给音频）。语义等价，实现更简单。

---

## 7. 风险与应对

| 风险 | 影响 | 应对 |
|---|---|---|
| `timeout_recv_body` 掐断长连接 | 顺序读播 60s 后断流（与直播 15s 断流同一个坑） | 必须换用 `http_stream_agent`（无 body 总时长超时）；这一点在 §4.3 单列，实现时第一个检查 |
| 单连接无法聚合 per-connection 限速 | 若限速确为 per-connection，吞吐可能低于现在的 2 并行段 | **先跑 `research_report` §5.1 的判别实验**。若确为 per-connection，保留 `ERIKA_HTTP_PARALLEL` 旁路（在新缓冲之上叠加 2 段预取，仅在 `front_len < 25% front_cap` 时启用）；若为 per-IP，现在的并行本就是负收益，删掉更好 |
| `consume_to` 漏调用 → reader 永久节流 | 播放直接停摆 | 单测显式覆盖；`push` 时若 `front_len` 已超 `front_cap` 且 `consumed` 长时间不动，trace 打告警 |
| AVIO 回调内 panic → 进程 abort | 闪退（0xc0000409） | 新代码禁用 `unwrap/expect` 于可能 poison 的锁，改用 `unwrap_or_else`；沿用既有 `is_finite()` 守卫；`saturating_*` 替代减法 |
| `wait_timeout` 的 guard 未 drop → 自死锁 | 全进程卡死 | 代码注释写明；单测用超时断言兜底 |
| 长连接被中间设备（NAT/防火墙）静默丢弃 | 卡住 | 这正是"卡住 5~30s"的主要成因之一。新模型下 reader 侧加**空闲心跳**：连续 30s socket 无字节且 EOF 未至 → 主动断开续传。比等 demux 侧的 6s 死连判定更早 |
| 服务端不支持 open-ended Range（返回 200 全片） | 一次读进整个文件 | 必须校验：206 且 content-range 起点 == 请求起点；200 且 start>0 直接报错（与既有 `fetch_http_range` 守卫一致） |
| Erika 是本地 path 依赖 | 影响其他工程 | 只新增类型与私有方法；S5 之前的删除不动任何 `pub` 签名 |

---

## 8. 验证

### 8.1 单测（复用现有 `spawn_mock_http_server`）

| 用例 | 断言 |
|---|---|
| `sequential_read_uses_single_open_ended_range` | 8MB 资源播放前 4MB：mock 只收到 **1** 个请求，且 `Range: bytes=0-` |
| `sequential_read_throttles_at_front_cap` | `front_cap=64KB`：reader 停在 64KB 前不越界，且**不关闭连接**（后续消费后能继续推进，不产生第二个 Range 请求） |
| `sequential_seek_hits_buffer_without_refetch` | 回退 seek 到缓冲内：请求数不增加 |
| `sequential_host_switch_preserves_buffer` | 换 host 后已缓冲字节仍可读；新请求起点 == 换前 `write_pos`；新请求 host == 新候选 |
| `sequential_reconnects_after_body_eof` | mock 传输中途关闭连接：reader 从 `write_pos` 续传，demux 侧无感知（无 Err） |
| `stream_buffer_consume_to_trims_back_buffer` | 消费推进后 `base` 按 `back_cap` 前移，`bytes.len()` 不无界增长 |
| `stream_buffer_reset_drops_stale_bytes` | seek 后旧偏移的 `read` 返回 `None`（不会读到错位字节） |

### 8.2 手动验收

| 场景 | 通过标准 |
|---|---|
| 正常网 1080P 播 10 分钟 | mock/抓包计数：每条流 Range 请求数 ≤ `1 + seek 次数`；`[policy]` 输出只有 `Hold` |
| 慢网（Clumsy 限速 200KB/s）播 5 分钟 | `Reopen` = 0；`SwitchHost` ≤ 6；>2s 冻结 ≤ 2 次 |
| 死 host 注入（hosts 屏蔽当前 mirror） | 冻结 ≤ 8s 恢复，无 `Reopen`；trace 出现 `http_stream_reconnect` |
| 拖动进度条 20 次 | 每次 seek 缓冲内命中零请求；缓冲外命中每次恰好 1 个新 Range |
| 播放 30 分钟后暂停 10 分钟再恢复 | 恢复后立即可播；期间流量增长 ≤ `front_cap`（4MB），不是 512MB |
| 开播首帧 | `open-begin → first-frame` P95 不比改造前差 10% |

---

## 9. 净收益

删除清单（S5）：`PendingHttpFetch` 及 `spawn/is_finished/range_end`、`prefetch` 队列、`spawn_prefetch_window`、`take_prefetch`、`maybe_start_prefetch`、`prefetch_segment_bytes`、`prefetch_join_timeout`、`PREFETCH_JOIN_TIMEOUT(_MAX)`、`MIN_PREFETCH_SEGMENT_BYTES`、`SEEK_PREFETCH_SEGMENT_BYTES`、`host_epoch` 与在飞段撤销逻辑、`switching_host`、`FullPreloadState` 全套、`enable_full_preload`、`AUDIO_FIRST` 桶相关分支，以及约 12 个随之失效的单测。

保守估计**净删除 600~900 行**，同时得到：请求数从 O(文件) 降到 O(seek)、并发从 5 降到 2、换 host 从"需要撤销在飞段"变成"换 URI 重连"、暂停预载从 512MB 失控变成 4MB 有界。

---

## 10. 现在就能做的两件事（不需要等 S3）

**其一，S1：把 `cdn.json` 改成 `["default", "ali"]`。** 文件在 `%LOCALAPPDATA%\bili-rs\cdn.json`，当前是 `["cos","hw08h","tf_hw"]`。改完后主源是 B 站 GSLB 按你的 IP/运营商调度出来的节点（PiliPlus 的默认行为），`ali` 只作为故障时的无感换 host 退路。附带地解决了两个既有问题：`hw08h` 已被历史排查标记为不稳；`upos-tf-all-hw` 与 `upos-sz-mirror*` 不是同类节点，混在一条循环轮换链里等于假设它们等价。

**其二，跑判别实验**（`research_report_cdn_switch_vs_piliplus.md` §5.1）：对同一条 URL 做恒定速率、读完即丢的裸下载，看吞吐是否也在若干秒后掉到固定值。**这一步决定 S3 里要不要保留并行旁路**，建议在动手 S3 之前先做完，成本不到十分钟。
