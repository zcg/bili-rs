//! 播放层：Erika presenter 封装（UI 线程渲染）
//!
//! SwapChainPanel 的交换链 Present 必须在 UI 线程（XAML 合成器线程亲和）——
//! 后台线程渲染的画面合成器不读取（实测 render_video 在跑但黑屏）。
//! 因此渲染循环在 UI 线程驱动；open 的网络 IO 阻塞通过 probe（后台 HEAD）
//! + 4s 连接超时缓解：慢地址快速失败，不长时间卡死 UI。

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use erika::core::{
    MediaRequest, MediaSourceHint, PlatformSurface, PlayerConfig, WgpuSurfaceHandle,
    WgpuSurfaceKind,
};
use erika::presenter::{PresenterConfig, PresenterRuntime};

/// B站播放地址防盗链所需的请求头。
/// UA 必须用 Safari：B站 CDN 对 Chrome UA 限速（参考 PiliPlus，
/// 测速代码同款结论）——Chrome UA 播放会周期性饥饿（一顿一顿）。
const BILI_HEADERS: &[(&str, &str)] = &[
    ("Referer", "https://www.bilibili.com"),
    (
        "User-Agent",
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/15.2 Safari/605.1.15",
    ),
];

/// 自发言弹幕 Manual 轨数量上限：单视频会话内发送超过后淘汰最旧轨，防无界累积。
const SELF_DANMAKU_TRACK_CAP: usize = 32;

/// GPU 设备丢失自愈已由 Erika 内部完成（GetDeviceRemovedReason 精确检测 →
/// 重建渲染器 → 重新 open → 等 player Ready 后延迟恢复状态）。宿主不再
/// 做 import_failures 启发式重建。
pub struct Player {
    runtime: PresenterRuntime,
    /// 当前已打开的媒体地址
    opened: Option<String>,
    /// 当前播放倍速（UI 选择的真实源，轮询据此检测播放器端是否被重置）
    rate: f64,
    /// 渲染循环暂停（open 期间置 true，避免解码线程启动期与 present 并发竞态）
    pub render_paused: AtomicBool,
    /// 暂停开始时间（ms，防呆：超时自动恢复）
    pub paused_since: AtomicU64,
    /// 渲染失败提示节流（ms）：Erika 自愈失败时 render_tick 持续报错，5s 一条
    last_render_error_at: AtomicU64,
    /// 自发言弹幕注入的 Manual 轨 id 队列（按发送顺序，超上限淘汰最旧的）
    self_danmaku_tracks: std::collections::VecDeque<u64>,
}

/// 单条流的网络/缓冲诊断（数据来自 Erika `source` 对应诊断槽）。
/// DASH 双流（video/audio）各占一份，独立发布互不覆盖。
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct StreamDiag {
    /// 是否有活动的源（非零快照即视为在播；源销毁后归零）
    pub active: bool,
    /// 媒体总长度（字节）；未知为 None
    pub content_length: Option<u64>,
    /// 已缓存窗口起点（字节）
    pub cache_start: u64,
    /// 已缓存窗口终点（字节，含）
    pub cache_end: u64,
    /// 正在下载的预取段数（多连接并行）
    pub prefetch_in_flight: usize,
    /// 累计已下载字节
    pub downloaded_bytes: u64,
    /// 实时下载速度（字节/秒）。**用 Erika 源内带宽估算**（2s 滑动 EMA，
    /// 每次 fetch 完成累加差分）——宿主轮询差分在慢网下（一段 2s+ 才
    /// publish 一次）大部分采样为 0，ABR/诊断会误判"无供给"而永不降档。
    pub download_speed_bps: f64,
}

impl StreamDiag {
    fn from_snapshot(snap: erika::source::SourceDiagSnapshot) -> Self {
        // "有音频源" ≠ "已缓冲到数据"：content_length 由 HEAD 探测拿到（源就绪，
        // 元信息已获取），cache_end/prefetch 才是实际缓冲。慢网下源就绪但还没
        // 缓冲到数据很常见（音频源 head 成功但 dl=0）——此时应显示"已就绪、
        // 缓冲 0%"，而非误判"无音频源"（浮窗整条音频消失/显示 0 误导）。
        let active =
            snap.content_length.is_some() || snap.cache_end > 0 || snap.prefetch_in_flight > 0;
        Self {
            active,
            content_length: snap.content_length,
            cache_start: snap.cache_start,
            cache_end: snap.cache_end,
            prefetch_in_flight: snap.prefetch_in_flight,
            downloaded_bytes: snap.downloaded_bytes,
            // 源内 est_bps 是 2s EMA 的稳定供给估算（与 poll 时机无关）
            download_speed_bps: snap.est_bps,
        }
    }
}

/// 流诊断浮窗数据：播放器网络/缓冲实时状态（由 `erika::source` 诊断槽
/// 提供，demux 线程写、此处 UI 线程读）。视频/音频分开保存——DASH 双流
/// 各自独立的缓存窗口不再互相覆盖。
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct NetworkDiag {
    pub video: StreamDiag,
    pub audio: StreamDiag,
}

impl Drop for Player {
    fn drop(&mut self) {
        eprintln!("[player] Player drop：停止播放");
        let _ = self.runtime.stop();
    }
}

impl Player {
    pub fn new() -> Result<Self, String> {
        let runtime = PresenterRuntime::new(Self::make_config()).map_err(|e| e.to_string())?;
        Ok(Self {
            runtime,
            opened: None,
            rate: 1.0,
            render_paused: AtomicBool::new(false),
            paused_since: AtomicU64::new(0),
            last_render_error_at: AtomicU64::new(0),
            self_danmaku_tracks: std::collections::VecDeque::new(),
        })
    }

    /// Presenter 配置：增强缓冲 + 解码模式（设置页选择）。
    /// 增强缓冲：B站网络直链下载波动时避免画面冻结。
    /// audio_lead_time 300ms 太小：B站直连抖动常达数百 ms，音频队列一空
    /// 就周期性饥饿（"播一小段卡一下"）。1.5s 缓冲吸收波动。
    /// 解码策略：固定默认硬解（D3D11VA），打开失败由 Erika 自动回退软解。
    /// Erika 的 D3D11VA 帧池已由宿主增大（ffmpeg.rs d3d11va_pool_size），
    /// 吸收快 CDN 源的解码突发，避免帧池耗尽。
    fn make_config() -> PresenterConfig {
        let player_config = PlayerConfig {
            // 帧队列容量：硬解下 30 只是 GPU 纹理引用（无害）；软解下每帧
            // 是 CPU NV12（1080p≈3MB），30 帧≈90MB 太大，降到 8 帧（≈24MB）。
            video_frame_queue_capacity: 30,
            audio_frame_queue_capacity: 30,
            playback: erika::playback::PlaybackSessionConfig {
                timing: erika::playback::PlaybackTimingConfig {
                    audio_lead_time: Duration::from_millis(1500),
                    ..Default::default()
                },
                video_decode: erika::playback::VideoDecodePreference::default(),
                ..Default::default()
            },
            ..Default::default()
        };
        PresenterConfig {
            player: player_config,
            ..Default::default()
        }
    }

    /// attach SwapChainPanel surface（raw = ISwapChainPanelNative*，UI 线程）
    pub fn attach_panel(&mut self, raw: *mut c_void, w: u32, h: u32) -> Result<(), String> {
        let surface = PlatformSurface::Wgpu(WgpuSurfaceHandle::new(
            WgpuSurfaceKind::WindowsSwapChainPanel,
            raw as u64,
            0,
            w,
            h,
            1.0,
        ));
        self.runtime.attach_surface(surface).map_err(|e| e.to_string())
    }

    pub fn resize(&mut self, w: u32, h: u32) {
        let _ = self.runtime.resize_surface(w, h, 1.0);
    }

    /// 打开播放地址（UI 线程同步网络 IO——调用前应置 render_paused；
    /// 4s 连接超时 + probe 预检保证快速失败）
    pub fn open(&mut self, url: &str) -> Result<(), String> {
        self.open_streams(url, None)
    }

    /// 打开 DASH 双流（video + audio m4s，Erika 内核合并为统一时间轴）。
    /// 与 `open` 相同的前置条件与超时策略。
    pub fn open_dash(&mut self, video_url: &str, audio_url: &str) -> Result<(), String> {
        self.open_streams(video_url, Some(audio_url))
    }

    /// 打开直播流（HTTP-FLV over HTTPS）：以流式源打开（不可 seek、无总
    /// 时长），Erika 侧 flv demuxer 进入 live 模式。与 `open` 相同的前置
    /// 条件（UI 线程、先 pause_rendering）与超时策略。
    pub fn open_live(&mut self, url: &str) -> Result<(), String> {
        let started = std::time::Instant::now();
        eprintln!("[player] open_live 入口：构造 MediaRequest（HttpStream）");
        let request = MediaRequest::new(url)
            .with_source_hint(MediaSourceHint::HttpStream)
            .with_http_headers(
                BILI_HEADERS
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
            );
        eprintln!("[player] open_live：调用 runtime.open（阻塞直到完成/超时）");
        let result = self.runtime.open(request).map_err(|e| e.to_string());
        eprintln!(
            "[player] open_live：runtime.open 返回 in {:.0}ms",
            started.elapsed().as_millis()
        );
        let _ = std::fs::write(
            std::env::temp_dir().join("bili-rs-open.log"),
            match &result {
                Ok(_) => format!(
                    "open LIVE OK in {:.0}ms: {url}\n",
                    started.elapsed().as_millis()
                ),
                Err(e) => format!(
                    "open LIVE FAILED in {:.0}ms: {e}\nurl={url}\n",
                    started.elapsed().as_millis()
                ),
            },
        );
        if result.is_ok() {
            self.opened = Some(url.to_string());
        }
        result
    }

    fn open_streams(&mut self, url: &str, audio_url: Option<&str>) -> Result<(), String> {
        let started = std::time::Instant::now();
        let mut request = MediaRequest::new(url);
        if let Some(audio) = audio_url {
            request = request.with_audio_uri(audio);
        }
        request = request.with_http_headers(
            BILI_HEADERS
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        );
        let result = self.runtime.open(request).map_err(|e| e.to_string());
        // open 结果日志（播放诊断；记录耗时——UI 线程阻塞时长）
        let kind = if audio_url.is_some() { "DASH" } else { "MP4" };
        let _ = std::fs::write(
            std::env::temp_dir().join("bili-rs-open.log"),
            match &result {
                Ok(_) => format!(
                    "open {kind} OK in {:.0}ms: {url}\n",
                    started.elapsed().as_millis()
                ),
                Err(e) => format!(
                    "open {kind} FAILED in {:.0}ms: {e}\nurl={url}\n",
                    started.elapsed().as_millis()
                ),
            },
        );
        if result.is_ok() {
            self.opened = Some(match audio_url {
                Some(audio) => format!("{url}#{audio}"),
                None => url.to_string(),
            });
        }
        result
    }

    pub fn play(&mut self) {
        let started = std::time::Instant::now();
        let result = self.runtime.play();
        crate::diag(format!(
            "[player] play() {:.1}ms -> {:?}",
            started.elapsed().as_secs_f64() * 1000.0,
            result.as_ref().map(|_| "ok").map_err(|e| e.to_string())
        ));
    }

    /// 预载：提前缓存媒体前 `target` 时长的源数据（**不播放、不渲染、不发声**）。
    /// 进入播放窗口即调用——用户点播放时命中缓存秒开。异步 open（Opening）
    /// 进行中会排队，Ready 后自动执行；播放开始自动取消。
    pub fn preload(&mut self, target: Duration) {
        let _ = self.runtime.preload(target);
    }

    pub fn pause(&mut self) {
        let _ = self.runtime.pause();
    }

    /// 停止播放（退出详情页时调用）
    pub fn stop(&mut self) {
        let _ = self.runtime.stop();
        self.opened = None;
    }

    pub fn is_playing(&self) -> bool {
        self.runtime.is_playing()
    }

    /// Erika 播放器状态机快照。open 是异步的（后台拉流），失败后状态回填
    /// `Error`；宿主据此感知 open 失败并换源重试，避免误显示"播放中"。
    pub fn state(&self) -> erika::core::PlayerState {
        self.runtime.state()
    }

    pub fn position(&self) -> f64 {
        self.runtime.media_time().as_secs_f64()
    }

    pub fn duration(&self) -> Option<f64> {
        self.runtime.duration().map(|d| d.as_secs_f64())
    }

    pub fn seek(&mut self, secs: f64) {
        let _ = self.runtime.seek(Duration::from_secs_f64(secs));
    }

    pub fn set_rate(&mut self, rate: f64) {
        self.rate = rate;
        let _ = self.runtime.set_playback_rate(rate);
    }

    /// 当前播放倍速（最近一次 set_rate 的值）。轮询据此做变化检测：
    /// 播放器端若被换源/重建意外重置回 1.0，仅在偏差时重设（避免无谓重锚时钟）。
    pub fn rate(&self) -> f64 {
        self.rate
    }

    pub fn set_volume(&mut self, volume: f64) {
        self.runtime.set_volume(volume);
    }

    pub fn volume(&self) -> f64 {
        self.runtime.volume()
    }

    /// 当前已打开的媒体地址
    pub fn opened_url(&self) -> Option<&str> {
        self.opened.as_deref()
    }

    /// 设置弹幕时间线（分P/视频切换时重新设置；Erika 自愈重建后会自动重设）
    pub fn set_danmaku_timeline(&mut self, timeline: erika::danmaku::DanmakuTimeline) {
        self.runtime.set_danmaku_timeline(timeline);
    }

    /// 应用弹幕样式（字号/透明度/描边/阴影）。Erika `set_danmaku_config`
    /// 增量应用：相同配置 Unchanged 零开销（可在轮询中每次重设兜底自愈重建），
    /// 字号变化 Layout 重建，透明/描边变化 PaintOnly 刷新。弹幕无全局颜色
    /// （B站每条弹幕颜色由数据自带），config 只覆盖外观。
    ///
    /// **保留当前 enabled 开关**：`to_erika` 用 default() 重建 config 会把
    /// `enabled` 重置为 true，而开关状态由 `set_danmaku_enabled` 单独管理。
    /// 不保留的话，轮询兜底重设样式会把用户关闭的弹幕每 500ms 强制打开
    /// （视觉上"点了没反应"）。
    pub fn apply_danmaku_style(&mut self, style: &crate::danmaku_settings::DanmakuStyle) {
        let mut config = style.to_erika();
        if let Some(cur) = self.runtime.danmaku_config() {
            config.enabled = cur.enabled;
        }
        self.runtime.set_danmaku_config(config);
    }

    /// 弹幕显示开关
    pub fn set_danmaku_enabled(&mut self, enabled: bool) {
        self.runtime.set_danmaku_enabled(enabled);
    }

    /// 发送弹幕成功后立即在界面回显（自发言弹幕，带背景框）。
    ///
    /// Erika `add_danmaku_track` 注入一条独立 Manual 轨，不影响正在播放的
    /// 正式弹幕时间线（默认轨）。`pts` 取当前播放位置 → 注入瞬间该弹幕即以
    /// 滚动模式出现在屏上，无需等服务器回包或塞回原时间线。`is_self: true`
    /// 触发 Erika 渲染端背景框。每发一条新轨；超 `SELF_DANMAKU_TRACK_CAP`
    /// 淘汰最旧（防长时间观看无界累积）。播放器自愈重建后旧轨 id 失效，
    /// 淘汰时 remove 返回 false 无害。
    pub fn inject_self_danmaku(&mut self, text: &str, color_rgb: u32, position_secs: f64) {
        use erika::danmaku::{
            DanmakuColor, DanmakuItem, DanmakuMode, DanmakuTimeline, DanmakuTrackSource,
        };
        let (r, g, b) = ((color_rgb >> 16) & 0xFF, (color_rgb >> 8) & 0xFF, color_rgb & 0xFF);
        let item = DanmakuItem {
            id: 0,
            pts: Duration::from_secs_f64(position_secs.max(0.0)),
            text: text.to_string(),
            mode: DanmakuMode::Scroll,
            // 0 → 使用设置页弹幕字号（effective_font_size 解析为 config 默认）
            font_size: 0.0,
            color: DanmakuColor::rgb_u8(r as u8, g as u8, b as u8),
            opacity: 1.0,
            is_self: true,
        };
        let Ok(timeline) = DanmakuTimeline::new(vec![item]) else {
            return;
        };
        let id = self.runtime.add_danmaku_track(
            timeline,
            "self",
            DanmakuTrackSource::Manual,
            Duration::ZERO.as_micros() as i64,
        );
        self.self_danmaku_tracks.push_back(id);
        while self.self_danmaku_tracks.len() > SELF_DANMAKU_TRACK_CAP {
            if let Some(old) = self.self_danmaku_tracks.pop_front() {
                self.runtime.remove_danmaku_track(old);
            }
        }
    }

    /// 添加外部字幕轨（B站字幕 VTT 文本写临时 .vtt 文件后传入路径），自动选中。
    /// 返回 Erika 轨道 id（换视频/分P 时可 remove_subtitle_track 清理旧轨）。
    pub fn set_subtitle_vtt(&mut self, vtt_path: &str) -> Result<i64, String> {
        let config = self
            .runtime
            .add_external_subtitle(vtt_path)
            .map_err(|e| e.to_string())?;
        self.runtime
            .select_subtitle_track(Some(config.id))
            .map_err(|e| e.to_string())?;
        Ok(config.id)
    }

    /// 关闭字幕（None = 禁用所有字幕轨）
    pub fn disable_subtitle(&mut self) {
        let _ = self.runtime.select_subtitle_track(None);
    }

    /// 应用字幕样式（字号全局缩放 + 样式配置，override 全量强制）。换视频/分P
    /// 或播放器自愈重建后需重设（Erika open 不清，但 presenter 重建会重置）。
    pub fn apply_subtitle_style(&mut self, style: &crate::subtitle_settings::SubtitleStyle) {
        self.runtime.set_subtitle_scale(style.font_scale);
        self.runtime.set_subtitle_style(style.to_erika());
    }

    /// 渲染循环（UI 渲染帧驱动；暂停期间跳过，超时自动恢复防呆）。
    ///
    /// 满频渲染：每个 UI 帧都调用 `render_tick`（Erika 内部按媒体时间对齐，
    /// 重复帧无害——官方 demo 即满频调用）。**不能按视频帧率节流**：
    /// 节流会把 60fps 视频砍到 30fps 渲染，60Hz 屏幕上每帧停留 2 个 vsync，
    /// 视觉上"一顿一顿"。
    ///
    /// 返回本次 `render_tick` 耗时，供 FPS 面板诊断 UI 线程负担。
    pub fn tick(&mut self) -> Option<Duration> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        if self.render_paused.load(Ordering::Relaxed) {
            // 防呆：暂停超过 1s 自动恢复（timer 异常/丢失时避免永久黑屏/帧池耗尽——
            // 快 CDN 源 1s 内解码器会产满帧池导致解码卡死）
            if now.saturating_sub(self.paused_since.load(Ordering::Relaxed)) > 1_000 {
                self.render_paused.store(false, Ordering::Relaxed);
            } else {
                return None;
            }
        }
        let started = std::time::Instant::now();
        // 传真实 host 时间（对齐官方 demo：`render_tick(start.elapsed().as_secs_f64())`）
        let host_secs = now as f64 / 1000.0;
        // render_tick 返回 Err = 渲染失败。Erika 内部含 GPU 设备丢失自愈
        // （GetDeviceRemovedReason 检测 → 重建渲染器 → 重新 open → player
        // Ready 后延迟恢复状态），走到这里说明自愈也失败（如网络 open 失败），
        // 节流提示宿主，避免每帧刷屏。
        if let Err(error) = self.runtime.render_tick(host_secs) {
            let last = self.last_render_error_at.load(Ordering::Relaxed);
            if now.saturating_sub(last) > 5_000 {
                self.last_render_error_at.store(now, Ordering::Relaxed);
                eprintln!("[player] 渲染失败（GPU 自愈未成功，请重开播放窗口）：{error}");
            }
        } else {
            self.last_render_error_at.store(0, Ordering::Relaxed);
        }
        Some(started.elapsed())
    }

    /// 暂停渲染循环（open 前调用；记录暂停起始时间）
    pub fn pause_rendering(&self) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        self.paused_since.store(now, Ordering::Relaxed);
        self.render_paused.store(true, Ordering::Relaxed);
    }

    /// 恢复渲染循环
    pub fn resume_rendering(&self) {
        self.render_paused.store(false, Ordering::Relaxed);
    }

    /// 解码/渲染统计
    pub fn stats(&self) -> erika::presenter::PresenterStats {
        self.runtime.stats()
    }

    /// 网络/缓冲诊断快照（流诊断浮窗数据源）。
    ///
    /// 读 `erika::source` 各诊断槽（DASH：video=0 / audio=1，独立发布互不
    /// 覆盖）；各槽累计下载字节与上次采样差分得实时速度。无播放时（source
    /// 未创建/已销毁）对应槽回零——UI 据此显示"未在播放"。
    pub fn network_diag(&self) -> NetworkDiag {
        let video_snap = erika::source::source_diag_snapshot_slot(0);
        let audio_snap = erika::source::source_diag_snapshot_slot(1);
        NetworkDiag {
            video: StreamDiag::from_snapshot(video_snap),
            audio: StreamDiag::from_snapshot(audio_snap),
        }
    }
}
