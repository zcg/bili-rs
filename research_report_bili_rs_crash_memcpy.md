# Bili-rs 崩溃根因修正报告（memcpy 访问违规 / demux 线程 detached）

## 结论摘要

前两轮的「swapchain 重建竞态」诊断被推翻。真正根因是 **`memcpy` 访问违规**：崩溃点 `ucrtbase.dll + 0xee3fa` 经 dumpbin 验证落在 C 运行时 `memcpy`/`memmove` 函数内部（导出 RVA 0xEE210，偏移 +1322 字节处）。三次崩溃（18:07 点播放、18:33 拖拽、19:26 进播放页自动闪退）崩点完全相同，是**同一个底层 bug**，之前所有修复（`SetSwapChain(null)`、去抖 150ms）都只是缓解、没触及根因。

根因是 Erika 的 **demux 线程被 detached、不 join**：`AsyncDemuxer::spawn` 丢弃 `JoinHandle`、`Drop` 只 `send Stop` 不 join。播放器销毁后 demux 线程仍在 `read_packet`（FFmpeg `av_read_frame` → AVIO 回调 → `CustomAvio::read_packet` 的 `copy_nonoverlapping`）里拷贝数据，生命周期与播放器脱钩，与新播放器初始化并发产生 use-after-free → `memcpy` 拷贝失效指针 → `0xc0000005`。已修复：`AsyncDemuxer` 持有 `JoinHandle`，`Drop` 时 `send Stop` + 有限超时 join。

## 证据链

1. 用 dumpbin 反查 `ucrtbase.dll` 导出表：`memcpy`/`memmove` 导出 RVA = 0xEE210（十进制 975568），崩溃偏移 0xee3fa = 975568 + 1322，即崩溃落在 `memcpy` 函数体内部。

2. 三次崩溃签名完全一致（异常码 `0xc0000005`、模块 `ucrtbase.dll`、偏移 `0xee3fa`），但每次 exe 时间戳都变了（`0x6a97f356` → `0x6a97fa33` → `0x6a9802c7`），证明用户每次都用了重新构建的版本，前两轮修复均未消除崩溃。

3. 19:26 崩溃场景最简：搜索 → 点卡片进播放页 → 自动预载（转圈圈，`state=Ready playing=false`，缓冲约 0.2MB）→ 没点任何东西就崩溃。此场景**无 resize、无拖拽、无点播放**，直接排除 swapchain/resize 竞态。stderr 显示 `bg_open_ok`（新视频 d3d11va h264 open 成功）后崩溃。

## 根因

`D:/Projects/Erika/crates/erika/src/playback.rs`：

```rust
struct AsyncDemuxer {
    packets: Receiver<DemuxMessage>,
    commands: Sender<DemuxCommand>,
    generation: u64,
    active: bool,
    // 缺失：JoinHandle！
}

fn spawn(demuxer: Demuxer) -> Self {
    ...
    thread::Builder::new().name("erika-demux")
        .spawn(move || run_demux_worker(demuxer, packet_sender, command_receiver))
        .expect("spawn erika demux worker");   // 句柄被丢弃 → detached
    ...
}

impl Drop for AsyncDemuxer {
    fn drop(&mut self) {
        let _ = self.commands.send(DemuxCommand::Stop);   // 只发 Stop，不 join
    }
}
```

demux 线程里 `run_demux_worker` 循环调 `demuxer.read_packet()` → FFmpeg `av_read_frame` → 自定义 AVIO 回调 `custom_avio_read_packet` → `CustomAvio::read_packet` 的 `unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), buffer, copy_len) }`（ffmpeg.rs:3737，即 memcpy，把源字节拷进 FFmpeg 的 64KB AVIO buffer）。

**关键对照证据**：playback worker（`erika-playback`）是**正确 join 的**——`PlaybackRuntime` 持有 `worker: Option<JoinHandle<()>>`，`shutdown()` 里 `worker.join()`（core.rs:1032-1083）。唯独 demux worker（`erika-demux`）没存句柄、不 join。这种不一致就是 bug：播放器销毁时 playback 线程被 join、demux 线程却 detached 继续跑，破坏线程生命周期一致性，demux 线程在新播放器初始化期间仍在读写已失效的 FFmpeg AVIO 上下文/源 → use-after-free → memcpy 访问违规。

## 修复

`playback.rs` 两处：

1. `AsyncDemuxer` 增加 `handle: Option<std::thread::JoinHandle<()>>`，`spawn` 时保存句柄。
2. `Drop` 改为 `send Stop` + **有限超时 join（2s）**：demux 线程正常收到 Stop 后 <100ms 退出，join 成功即保证 demuxer（含 FFmpeg AVIO 上下文与源）完全释放；仅当阻塞在慢速 `read_range`（最长 30s 段 join 超时）时才 2s 超时 detach 兜底（此时 demuxer 自包含在 demux 线程栈上、最终仍会安全释放），不阻塞 UI 线程。

`cargo check` 与 `cargo build --release` 均通过（1m17s，产物 `target\release\bili-rs.exe`）。

## 验证

1. 反复「搜索 → 点卡片进播放页 → 自动预载」；
2. 从播放页点另一条相关视频/搜索结果切换（触发旧 Player drop + 新 open 的交织）；
3. 拖拽窗口、点播放等之前触发过的动作各复现几轮；
4. 观察不再出现 `ucrtbase.dll 0xc0000005 @ 0xee3fa` 崩溃。

## 说明与后续

本次根因定位是「静态证据强关联」：崩溃点是 `memcpy`、demux 线程 detached 不 join 且与 playback 线程的 join 不一致、崩溃场景均在播放器 open/demux 拉流阶段。但要 100% 坐实 memcpy 的具体调用点，需抓崩溃 minidump（可用 `reg add "HKLM\SOFTWARE\Microsoft\Windows\Windows Error Reporting\LocalDumps" ...` 开启 LocalDumps，或 cdb `-c ".dump"`）。若修复后仍偶发崩溃，建议开 LocalDumps 抓一个完整 dump 发我，即可从崩溃栈精确定位到具体的 memcpy 调用点。

## 参考

1. Windows 事件查看器 `Application` 日志（18:07 / 18:33 / 19:26 三次 `ucrtbase.dll` 0xc0000005 @ 0xee3fa）
2. `%TEMP%\bili-rs-diag.log`（19:26 崩溃前 `state=Ready playing=false` 预载中、无 resize/点播放）
3. `%TEMP%\bili-rs-stderr.log`（`bg_open_ok` + `video_decoder_changed d3d11va h264`）
4. `dumpbin /exports C:\Windows\System32\ucrtbase.dll`（memcpy/memmove RVA 0xEE210）
5. Erika `playback.rs`（AsyncDemuxer detached 不 join）、`core.rs`（PlaybackRuntime join 对照）、`ffmpeg.rs`（CustomAvio::read_packet 的 copy_nonoverlapping）
