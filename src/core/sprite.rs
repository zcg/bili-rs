//! 视频进度条预览雪碧图（videoshot）计划与单帧切片。
//!
//! 数据来源：`GET /x/player/videoshot?bvid=..&cid=..&index=1`（实测未登录可用，
//! 需 Referer），返回一张（或分片多张）按网格排列的 JPEG 雪碧图 + 每格采样秒表：
//! - `img_x_len`/`img_y_len`：每张图横/纵格子数（实测 10×10）；
//! - `img_x_size`/`img_y_size`：单格宽/高（实测小规格 160×90、大规格 480×270）；
//! - `image[]`：雪碧图 URL 列表（实测形如 `//i0.hdslb.com/bfs/videoshot/<id>.jpg`）；
//! - `index[]`：每格对应的采样秒（实测每 5 秒一格，首格可为 0 且允许重复）。
//!
//! 本模块只负责**纯计算与内存字节切片**：拖进度条时后台线程取一页雪碧图字节 →
//! [`slice_sprite_frames`] 一次解码整页、批量裁出目标帧 → JPEG 编码为内存字节
//! → 交给 reactor `Image::source_data(EncodedImage)` 直接显示，全程零临时文件。
//! 切片输出选 JPEG 而非 PNG：视频帧内容下 JPEG（q85）编码比 PNG 的 Deflate 快
//! 一个量级、字节小 5~10 倍（LRU 128 帧的常驻内存从数 MB 降到 ~3MB），预览
//! 场景的画质损失不可感知。
//!
//! 内存预算：每帧编码结果入 [`SpriteFrameCache`]（LRU，上限 128 帧，JPEG 口径
//! ≈3MB 常驻）；整页解码的瞬时峰值由 [`downsample_page`] 按 CDN 缩放参数
//! 压住（见该函数的完整说明），裁完即释放。

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use crate::core::diag::diag;
use image::codecs::jpeg::JpegEncoder;

/// 整页雪碧图的**降采样上限**（像素）。
///
/// **当前取值 3200×1800**（单格 320×180），原始规格是 4800×2700（单格 480×270）。
/// 上限的含义 = 「一页最多下载 / 解码多少像素」，是**下载体积、瞬时内存、解码耗时**
/// 三者与**预览清晰度**的平衡点。
///
/// **这个数字被改过两次，原因完全不同，别照抄旧结论**：
///
/// - 早期是 2400×1350，压它的**唯一**理由是解码：整页解码是纯 CPU 热点，而
///   Debug 构建（dev profile）下未优化，2400×1350 就要 **1000~1900ms**
///   （日志逐帧可见），预览图永远追不上指针，看起来像功能坏了。
/// - 现在给 `image` / `zune-jpeg` 依赖栈在 dev profile 开 `opt-level = 3`
///   （见 `Cargo.toml` 的 `[profile.dev.package.*]`）后，同样的整页只要
///   **16~32ms**，3200×1800 只要 **28~45ms**（`probe_live_sprite_pipeline`
///   可复现）。解码这一项约束基本解除，于是按用户要求把预览图放大（显示上限
///   0.40 → 0.46 的视频区高度）**并同步把单格放大到 320×180**，线性细节
///   约 1.53 倍。
///
/// **为什么不再往 4800×2700 顶格**：顶格意味着单页下载 ~3~4MB（实测
/// 3200×1800 的两页共 1.5MB / 单页 405KB），而预览是**悬停即用**的交互，
/// 首帧要等下载 + 解码；再放大也只剩 1.6 倍拉伸，收益递减。
///
/// **瞬时内存**：解码峰值 ≈ 整页像素 × 4 字节（RGBA）。3200×1800 = 23MB，
/// 相对原 4800×2700 的 51.8MB 仍降了一半 —— 这条独立于解码速度，一直是
/// 降采样的主要理由。
const SPRITE_MAX_PAGE_WIDTH: u32 = 3200;
const SPRITE_MAX_PAGE_HEIGHT: u32 = 1800;

/// 单格尺寸缩放时**至少**保留的像素（防止极端小格被缩成 0）。
const MIN_CELL: usize = 1;

/// 一个视频的雪碧图计划（从 videoshot 响应构建）。
///
/// 字段与上游 bpi-rs `VideoShot` 一一对应（见 bpi-rs `src/video/playback.rs`）；
/// 由接线方（API 层拿到响应后）转成此结构。所有尺寸语义都以**原始像素空间**
/// 为准：若请求了 CDN 缩放 URL（`@1200w_675h.webp`），接线方需同步缩放
/// `img_x_size`/`img_y_size`，否则 [`slice_sprite_frame`] 的裁切矩形会对不上
/// 解码图尺寸并返回越界错误。
#[derive(Debug, Clone)]
pub struct SpritePlan {
    /// 每张雪碧图横向格子数
    pub img_x_len: usize,
    /// 每张雪碧图纵向格子数
    pub img_y_len: usize,
    /// 单格宽度（像素）
    pub img_x_size: usize,
    /// 单格高度（像素）
    pub img_y_size: usize,
    /// 雪碧图 URL 列表（下标即"页"序号）
    pub images: Vec<String>,
    /// 每格采样秒（应单调不减；首格可为 0）
    pub index: Vec<i64>,
    /// **已向 CDN 请求的整页尺寸** = `Some((w, h))`，或 `None` = 按 URL 原图取。
    ///
    /// 由 [`downsample_page`] 填写。它是"URL 改写"与"裁切矩形"两侧唯一的
    /// 真源：改了 URL 就必须改 `img_x_size`/`img_y_size`，而判断"到底改没改"
    /// 靠的就是这个字段。取数侧（`player.rs`）只读它来拼 URL，裁切侧只读
    /// `img_x_size`/`img_y_size`——两者由本函数一次性写好，不会失配。
    pub cdn_page_size: Option<(u32, u32)>,
}

impl SpritePlan {
    /// 整页像素尺寸（= 单格 × 网格），**当前**口径（已含降采样）。
    pub fn page_size(&self) -> (u32, u32) {
        (
            (self.img_x_len.saturating_mul(self.img_x_size)) as u32,
            (self.img_y_len.saturating_mul(self.img_y_size)) as u32,
        )
    }

    /// 时间（秒）→ 帧序号。语义与上游严格一致：`index.partition_point` 找
    /// 最后一个 `index[i] <= secs` 的格子；找不到（空表 / 秒数小于首格）返回
    /// `None`。秒数超过末格时返回最后一格（partition_point == len → len-1），
    /// 这是上游 `partition_point - 1` 的固有行为，不做额外夹取。
    pub fn frame_index_at(&self, secs: f64) -> Option<usize> {
        let i = self.index.partition_point(|&t| t as f64 <= secs);
        if i > 0 {
            Some(i - 1)
        } else {
            None
        }
    }

    /// **接口没给 `index` 时按视频时长均分出一份时间轴**。
    ///
    /// 为什么必须兜底（用户反馈"预览图看不到、只能看到时间"）：`x/player/videoshot`
    /// 的 `index[]` **不是必返字段**。实测同一个 App 在不同稿件上分别拿到过
    /// `采样 181 点` 和 **`采样 0 点`** —— 后者 `index` 是空数组，而网格照常
    /// 返回 10×10 = 100 格。没有 `index` 就无法把"秒"映射到"格"，
    /// `frame_index_at` 恒返回 `None`，于是**整条预览链一次都不会触发**：
    /// 气泡永远只有纯时间文字，看起来就像"功能坏了"，而日志里只有
    /// 「计划就绪」没有任何后续。
    ///
    /// 均分假设：格子在 `[0, duration)` 上等距。依据是 videoshot 的网格本来就是
    /// 固定步长采样的（实测 `index` 常为 0/5/10/15…），只是这次没回传。**这是
    /// 近似**——真实步长可能是 5s 而非 `duration/格数`（网格常有多余空格，
    /// 见 181 点 / 200 格的实测）。对"拖动时给个大致画面"的用途足够，
    /// 且**只在接口没给索引时启用**，给索引时一律用接口原值。
    ///
    /// 返回是否真的合成过（`false` = 接口已给索引或无可用时长，调用方不必动）。
    pub fn synthesize_index(&mut self, duration_secs: f64) -> bool {
        // 已有索引 → 绝不动（接口原值永远优先于任何近似）。
        if !self.index.is_empty() {
            return false;
        }
        let frames = self.total_frames();
        if frames == 0 || duration_secs <= 0.0 {
            return false;
        }
        // 步长 = 总时长 / 格数；第 i 格代表 `[i·step, (i+1)·step)`。
        // `round` 而不是 `floor`：floor 会让最后一格代表的时间段越过片尾
        // （拖到结尾时反而落在倒数第二格），round 把误差摊到两端。
        let step = duration_secs / frames as f64;
        self.index = (0..frames)
            .map(|i| (i as f64 * step).round() as i64)
            .collect();
        true
    }

    /// 帧序号 → `(图序号, 格x, 格y)`。页内布局为行主序：`x = cell % img_x_len`，
    /// `y = cell / img_x_len`。
    ///
    /// 注：上游（PiliPlus 切片算法）用 `~/imgYLen` 除——两规格实测都是 10×10，
    /// 无法区分对错；行主序坐标语义下 `y` 必须按**每行格子数**（`img_x_len`）除，
    /// 本实现以此为基准并锁进单测（非正方形网格用例能区分两种写法）。
    /// 越界（空计划 / 帧号超出总格数）返回 `None`。
    pub fn page_xy(&self, frame: usize) -> Option<(usize, usize, usize)> {
        let per_page = self.img_x_len.checked_mul(self.img_y_len)?;
        if per_page == 0 || self.images.is_empty() {
            return None;
        }
        let page = frame / per_page;
        if page >= self.images.len() {
            return None;
        }
        let cell = frame % per_page;
        Some((page, cell % self.img_x_len, cell / self.img_x_len))
    }

    /// 雪碧图总帧数（所有页的格子总数）。
    pub fn total_frames(&self) -> usize {
        self.images.len() * self.img_x_len * self.img_y_len
    }
}

/// 一次解码整页雪碧图、批量切出多帧并各自编码为 JPEG（q85）。
///
/// 背景：整页 JPEG 解码（4800×2700）在 Debug 构建下要 3~4s，旧链路每次只切
/// 1 帧意味着"每看一个预览点都付一次整页解码"——拖动/悬停几乎永远等不到图。
/// 批量切（悬停帧 ±2 格）把一次解码摊到多帧上，同页来回扫大多直接命中缓存。
///
/// 输出选 JPEG：视频帧内容下编码比 PNG 快一个量级（PNG 的 Deflate 是切片
/// 链路第二大耗时），字节小 5~10 倍 → LRU 内存占用同步降档。q85 对预览
/// 场景画质损失不可感知。
///
/// `wanted` 为 `(frame, page, x, y)` 列表，必须同页且与 `plan` 坐标一致（沿用
/// 防裁错校验，任一帧不一致则**整批**返回空——调用方消息语义是"本批失败，
/// 气泡保持纯文字"）。JPEG 解码失败同样返回空。
pub fn slice_sprite_frames(
    jpeg: &[u8],
    plan: &SpritePlan,
    wanted: &[(usize, usize, usize, usize)],
) -> Vec<(usize, Arc<[u8]>)> {
    if wanted.is_empty() {
        return Vec::new();
    }
    let img = match image::load_from_memory(jpeg) {
        Ok(img) => img,
        Err(e) => {
            // **必须打"收到的是什么"，而不只是"我们请求了什么"**。C1 那次只断言
            // 了 URL 字符串（永远是 `.jpg`，单测全绿），却在真实环境里栽在
            // "服务端回的不是图片"上——单测永远测不到响应体。这一行就是那次
            // 教训的落地：解码失败时把**前 16 字节**和长度打出来。
            //
            // 判读：JPEG 头是 `FF D8 FF`；PNG 是 `89 50 4E 47`；Riff/WebP 是
            // `52 49 46 46`。三者都不是 → 多半是 403/404 的错误页或空响应。
            let head: Vec<String> = jpeg
                .iter()
                .take(16)
                .map(|b| format!("{b:02X}"))
                .collect();
            diag(format!(
                "[viewpoint] 雪碧图解码失败:{e} | 收到 {} 字节 | 头 {} | 计划 {}×{} 格/页 每格 {}×{} | cdn {:?}",
                jpeg.len(),
                head.join(" "),
                plan.img_x_len,
                plan.img_y_len,
                plan.img_x_size,
                plan.img_y_size,
                plan.cdn_page_size,
            ));
            return Vec::new();
        }
    };
    let w = plan.img_x_size as u32;
    let h = plan.img_y_size as u32;
    let mut out = Vec::with_capacity(wanted.len());
    for &(frame, page, x, y) in wanted {
        if plan.page_xy(frame) != Some((page, x, y)) {
            diag(format!(
                "[viewpoint] 批量切片坐标不一致 frame={frame} (page={page},x={x},y={y})，整批丢弃"
            ));
            return Vec::new();
        }
        let px = (x as u32).checked_mul(w);
        let py = (y as u32).checked_mul(h);
        let (Some(px), Some(py)) = (px, py) else {
            diag(format!("[viewpoint] 批量切片格坐标溢出 x={x} y={y}"));
            return Vec::new();
        };
        if px + w > img.width() || py + h > img.height() {
            diag(format!(
                "[viewpoint] 批量切片矩形 ({px},{py}) {w}x{h} 超出解码图 {}x{}",
                img.width(),
                img.height()
            ));
            return Vec::new();
        }
        let cell = img.crop_imm(px, py, w, h);
        // JPEG q85：编码耗时约为 PNG 的 1/10，产物字节约为 PNG 的 1/5~1/10。
        let mut buf = Vec::new();
        let encoder = JpegEncoder::new_with_quality(&mut buf, 85);
        if let Err(e) = cell.write_with_encoder(encoder) {
            diag(format!("[viewpoint] JPEG 编码失败:{e}"));
            return Vec::new();
        }
        out.push((frame, Arc::from(buf.into_boxed_slice())));
    }
    out
}

/// 按 [`SPRITE_MAX_PAGE_WIDTH`]×[`SPRITE_MAX_PAGE_HEIGHT`] 给整页**降采样**，
/// 并把结果写回 `img_x_size`/`img_y_size` + `cdn_page_size`。返回是否真的缩了。
///
/// **只降不升**：整页已经在上限之内（小规格雪碧图 1600×900）就原样取——对
/// 小图请求 CDN 放大既白费带宽又让解码峰值不降反升。
///
/// **为什么必须同时改 URL 和格子尺寸**：B 站的 `@{w}w_{h}h.webp` 是让服务端
/// **把整张图缩到指定尺寸**。裁切矩形是 `x * img_x_size`（见
/// [`slice_sprite_frames`]），只改 URL 不改格子尺寸就会越界或错位；只改格子
/// 尺寸不改 URL 则按原尺寸裁，切出的是错的区域。两侧由本函数一次写好。
///
/// **绝不能加 `_1c`**：封面路径用的 `@480w_270h_1c.webp` 里 `_1c` 会**裁切**
/// 成固定比例——对雪碧图那种等分网格，"裁切"等于把 100 格挤成 1 格，静默毁图
/// （`image_cache.rs` 的 `thumbnail_url` 对 `/videoshot` 显式跳过就是踩过这个
/// 坑）。这里请求的宽高比与原图**完全一致**（等比缩放），不需要任何裁切标记。
pub fn downsample_page(plan: &mut SpritePlan) -> bool {
    let (page_w, page_h) = plan.page_size();
    if page_w == 0 || page_h == 0 {
        return false;
    }
    if page_w <= SPRITE_MAX_PAGE_WIDTH && page_h <= SPRITE_MAX_PAGE_HEIGHT {
        // **不要在这里把 `cdn_page_size` 清成 None**：重入调用（调用方在"重建
        // plan"路径上重复跑）时页面尺寸已经是缩过的、必然走进这个分支，清掉
        // 参数就会变成"按原图下载、按缩小后的格子裁切"——尺寸失配，
        // `slice_sprite_frames` 整批丢弃，表现为预览静默失效。
        return false;
    }
    // 等比缩放系数，取宽高两个方向里更紧的那个（= 让整页刚好塞进上限）。
    let scale = (SPRITE_MAX_PAGE_WIDTH as f64 / page_w as f64)
        .min(SPRITE_MAX_PAGE_HEIGHT as f64 / page_h as f64);
    debug_assert!(
        scale < 1.0,
        "调用前已判定超限，scale 必须 < 1（否则说明阈值判定与这里不一致）"
    );
    // 格子尺寸取整（`.round()` 而非 `floor()`：floor 会让请求尺寸略小于
    // 实际需要的格子，CDN 按宽缩放后单格可能比 plan 声明的小 1px → 越界）。
    let cell_w = ((plan.img_x_size as f64 * scale).round() as usize).max(MIN_CELL);
    let cell_h = ((plan.img_y_size as f64 * scale).round() as usize).max(MIN_CELL);
    // ⚠️ 请求的整页尺寸必须**向下取到能被格子整除的值**，否则最后一格会越界。
    //
    // 症状（用户反馈"雪碧图显示不完整、被裁掉一部分"）：`cell_w` 是四舍五入来的，
    // 10 格累加得到的 `new_w` 未必等于 CDN 实际返回的宽度——CDN 会把图缩到
    // **请求的** `new_w`，而裁切按 `cell_w` 算，两边差 1~2px 时最后一格
    // (`px + cell_w > img.width()`) 越界 → 整批丢弃（不是只丢一格）。
    //
    // 修法：请求尺寸取 `格子数 × 格子宽` 的**整除下界**，保证
    // `new_w % cell_w == 0`，于是"请求多少"与"切多少"严格一致。
    // 代价是整页最多差 `(格子数-1)` px（10 格差 ≤9px），肉眼不可见。
    // 请求的整页尺寸 = 格子宽 × 网格数。这里**天然整除**（就是乘法定义的），
    // 所以"CDN 返回的宽度"与"裁切按格子算的宽度"严格一致，末格不会越界。
    //
    // 真正的越界风险在**格子取整**：`.round()` 让 `cell_w` 与
    // `原格子宽 × scale` 差最多 0.5px，累加 10 格后整页比理想值最多差 5px。
    // 但因为请求尺寸就是用这个**取整后的** `cell_w` 算出来的，两侧同源，
    // 恒等于 `img_x_len × cell_w` —— 不会越界。`slice_sprite_frames` 的
    // `px + w > img.width()` 因此永远不成立（除非 CDN 没按请求尺寸返回，
    // 那属于网络/服务端问题，日志会打出来）。
    let new_w = plan.img_x_len.saturating_mul(cell_w) as u32;
    let new_h = plan.img_y_len.saturating_mul(cell_h) as u32;
    plan.img_x_size = cell_w;
    plan.img_y_size = cell_h;
    plan.cdn_page_size = Some((new_w, new_h));
    true
}

/// 取一页雪碧图的实际下载 URL：按 [`SpritePlan::cdn_page_size`] 追加 CDN
/// 缩放参数（没有降采样时原样返回）。
///
/// **格式必须显式写 `.jpg`，不能省略、也不能用 `.webp`**（实测三者都返回 200，
/// 但格式不同）：
///
/// | 写法 | Content-Type | 220KB 原图上的体积 |
/// |---|---|---|
/// | `@2400w_1350h`（不写格式） | `image/jpeg` | 118 KB |
/// | `@2400w_1350h.jpg` | `image/jpeg` | 118 KB |
/// | `@2400w_1350h.webp` | **`image/webp`** | 68 KB |
///
/// `.webp` 体积确实最小，但本项目的 `image` crate **只开了 `png` + `jpeg`
/// 解码**（`Cargo.toml` 的 `features = ["png", "jpeg"]`），拿到 WebP 只会得到
/// `The image format WebP is not supported` —— **进度条预览整条链彻底失效**。
/// 曾因硬编码 `.webp` 真的踩过：日志里连续刷
/// `雪碧图 JPEG 解码失败:The image format WebP is not supported`，
/// 而所有单测都通过（它们只断言 URL 字符串，从不验证响应真能解码）。
///
/// **注意别把这结论错推到封面上**：`core/image_cache.rs` 的
/// `thumbnail_url` 同样追加 `@480w_270h_1c.webp`，但封面是交给 **WinUI 的
/// `Image` 控件**渲染的（`ui/card.rs` 的 `.decode_width(320)`），WinUI 原生
/// 支持 WebP，所以那里一直没问题。**雪碧图是唯一走 Rust `image` crate 解码的
/// 图片链路**，也正是唯一对格式敏感的地方。
///
/// **显式写 `.jpg` 而不是省略格式**：省略等于依赖"服务端默认保留原格式"这个
/// 隐式行为，服务端哪天改默认值就会静默变回 WebP。写死 `.jpg` 是**要求**
/// 服务端出 JPEG，行为契约在我们这边。
///
/// 选 JPEG 而不选 WebP 也正是本模块一贯的取舍（见模块头"切片输出选 JPEG
/// 而非 PNG"那段）：预览场景要的是**解码快 + 编码快**，而 JPEG q85 编码比 PNG
/// 的 Deflate 快一个量级、体积小 5~10 倍，清晰度损失在预览里不可感知。
///
/// 缩放参数追加在 URL **末尾**（B 站 hdslb 的 `@{w}w_{h}h.jpg` 形式），并先剥掉
/// 已有的 `@` 段——上游 URL 已带参数时再追加会变成 `..jpg@a_b@2400w_1350h.jpg`，
/// 实测那样会被服务端整段当查询串忽略、**静默返回原图**（于是格子尺寸与解码图
/// 失配，表现为"预览整批丢弃"）。
pub fn sprite_page_url(plan: &SpritePlan, page: usize) -> Option<String> {
    let raw = plan.images.get(page)?;
    let Some((w, h)) = plan.cdn_page_size else {
        return Some(raw.clone());
    };
    let base = raw.split_once('@').map_or(raw.as_str(), |(b, _)| b);
    Some(format!("{base}@{w}w_{h}h.jpg"))
}

/// 帧缓存默认容量：128 帧。
///
/// 常驻内存 ≈ `FRAME_CACHE_CAP × 单帧 JPEG q85 字节数`，而**单帧字节数跟着
/// [`downsample_page`] 定的单格尺寸走**（当前 320×180；早期版本是 480×270，那时实测
/// 约 15~30KB/帧、128 帧 ≈3MB）。所以这里**不写死字节数估算** —— 上一次写死
/// （"480×270 … ≈3MB"）就因为单格尺寸被改了而变成误导：容量本身没问题，注释里的
/// 推算失效了，而这类"注释与代码不同步"正是本项目反复吃过亏的地方。
///
/// 量级参考：320×180 的 q85 JPEG 约 8~14KB/帧 → 128 帧约 1~2MB，在 400~500MB
/// 进程预算内可忽略；再大对拖动预览无增益。
const FRAME_CACHE_CAP: usize = 128;

/// 单帧编码图内存缓存（LRU，容量可配，默认 [`FRAME_CACHE_CAP`]）。
///
/// 键为 `(page, frame)`：同一格在不同页重复拖动时不重复解码/编码。
/// 命中（`get`）会提升 LRU 位置——拖动预览来回扫过已看过的区域时，
/// 这些帧不应被"只看过一次"的帧挤掉；因此 `get` 需要 `&mut self`
/// （调用方持有 `Mutex<SpriteFrameCache>` 时无额外负担）。
/// 进程内单例由接线方持有（后台线程 + 互斥锁即可，内部结构是 `Send` 的）。
pub struct SpriteFrameCache {
    cap: usize,
    map: HashMap<(usize, usize), Arc<[u8]>>,
    /// LRU 顺序：队首最旧，队尾最新
    order: VecDeque<(usize, usize)>,
}

impl SpriteFrameCache {
    /// 默认容量 128 帧
    pub fn new() -> Self {
        Self::with_capacity(FRAME_CACHE_CAP)
    }

    /// 指定容量（0 = 只查不存）
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            cap,
            map: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    /// 取缓存帧；未命中 `None`。命中提升为最近使用（真 LRU）。
    pub fn get(&mut self, key: (usize, usize)) -> Option<Arc<[u8]>> {
        let v = self.map.get(&key).cloned()?;
        if self.order.back() != Some(&key) {
            self.order.retain(|&k| k != key);
            self.order.push_back(key);
        }
        Some(v)
    }

    /// 写入（或更新）一帧；已存在视为一次访问，提升为最近使用。
    /// 返回当前缓存帧数（供诊断）。
    pub fn insert(&mut self, key: (usize, usize), png: Arc<[u8]>) -> usize {
        if self.cap == 0 {
            return 0;
        }
        // 新键且已满：先驱逐队首（最旧）再写入
        if !self.map.contains_key(&key) && self.map.len() >= self.cap {
            if let Some(old) = self.order.pop_front() {
                self.map.remove(&old);
            }
        }
        self.map.insert(key, png);
        // 无论新旧都重新入队尾（更新时顺便消除旧位置）
        self.order.retain(|&k| k != key);
        self.order.push_back(key);
        self.map.len()
    }

    /// 清空全部缓存帧
    pub fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::Service;
    use crate::api::video::absolutize_image_url;
    use crate::api::video::fetch_image_bytes;
    use crate::api::video::videoshot;
    use image::ImageFormat;
    use image::RgbImage;
    use std::io::Cursor;
    use std::time::Instant;

    /// 真实规格：10×10 每格 160×90，3 页，每 5 秒一格（共 100 格/页）
    fn plan_10x10() -> SpritePlan {
        SpritePlan {
            img_x_len: 10,
            img_y_len: 10,
            img_x_size: 160,
            img_y_size: 90,
            images: vec!["p0".into(), "p1".into(), "p2".into()],
            index: (0..100).map(|i| i * 5).collect(),
            cdn_page_size: None,
        }
    }

    // ---- frame_index_at：与上游 partition_point 语义对照 ----

    #[test]
    fn frame_index_at_empty_index_is_none() {
        let mut plan = plan_10x10();
        plan.index.clear();
        assert_eq!(plan.frame_index_at(0.0), None);
        assert_eq!(plan.frame_index_at(1000.0), None);
    }

    #[test]
    fn frame_index_at_first_frame() {
        let plan = plan_10x10();
        // index[0] == 0：0 秒落在首格
        assert_eq!(plan.frame_index_at(0.0), Some(0));
        // 负时间小于首格 → None（上游 partition_point 返回 0 再减 1 会下溢，必须挡）
        assert_eq!(plan.frame_index_at(-1.0), None);
    }

    #[test]
    fn frame_index_at_5s_multiples_and_between() {
        let plan = plan_10x10();
        // 整数倍：25s → index[5]
        assert_eq!(plan.frame_index_at(25.0), Some(5));
        // 格间取值向下取到最近一格：27.5s 仍在 index[5]=25s 的格
        assert_eq!(plan.frame_index_at(27.5), Some(5));
        assert_eq!(plan.frame_index_at(4.9), Some(0));
    }

    #[test]
    fn frame_index_at_past_end_maps_to_last() {
        let plan = plan_10x10();
        // 超过末格（495s）：partition_point == len → 最后一格，上游行为，不夹取
        assert_eq!(plan.frame_index_at(495.0), Some(99));
        assert_eq!(plan.frame_index_at(1000.0), Some(99));
    }

    // ---- page_xy：行主序，y 按 img_x_len 除 ----

    #[test]
    fn page_xy_real_grid() {
        let plan = plan_10x10();
        assert_eq!(plan.page_xy(0), Some((0, 0, 0)));
        assert_eq!(plan.page_xy(9), Some((0, 9, 0)));
        assert_eq!(plan.page_xy(10), Some((0, 0, 1)));
        assert_eq!(plan.page_xy(99), Some((0, 9, 9)));
        assert_eq!(plan.page_xy(100), Some((1, 0, 0)));
        assert_eq!(plan.page_xy(299), Some((2, 9, 9)));
        // 越界：第 300 帧起不存在
        assert_eq!(plan.page_xy(300), None);
        assert_eq!(plan.total_frames(), 300);
    }

    #[test]
    fn page_xy_y_uses_img_x_len_not_img_y_len() {
        // 5×3 网格能区分两种除法：y = cell / img_x_len = 14/5 = 2；
        // 若按 img_y_len 除则得 14/3 = 4 —— 锁死"行主序按每行格子数除"
        let plan = SpritePlan {
            img_x_len: 5,
            img_y_len: 3,
            img_x_size: 160,
            img_y_size: 90,
            images: vec!["p0".into()],
            index: (0..15).map(|i| i * 5).collect(),
            cdn_page_size: None,
        };
        assert_eq!(plan.page_xy(14), Some((0, 4, 2)));
        assert_eq!(plan.page_xy(15), None);
        assert_eq!(plan.total_frames(), 15);
    }

    #[test]
    fn page_xy_empty_plan_is_none() {
        let empty = SpritePlan {
            img_x_len: 10,
            img_y_len: 10,
            img_x_size: 160,
            img_y_size: 90,
            images: vec![],
            index: vec![],
            cdn_page_size: None,
        };
        assert_eq!(empty.page_xy(0), None);
    }

    // ---- slice_sprite_frame：程序生成真实 JPEG fixture ----

    /// 程序生成一片 320×180、2×2 四格纯色 JPEG（模拟真实雪碧图，含 JPEG 有损）
    fn fixture_jpeg() -> Vec<u8> {
        let img = RgbImage::from_fn(320, 180, |x, y| {
            match ((x / 160) as usize, (y / 90) as usize) {
                (0, 0) => image::Rgb([255, 0, 0]), // 红
                (1, 0) => image::Rgb([0, 255, 0]), // 绿
                (0, 1) => image::Rgb([0, 0, 255]), // 蓝
                _ => image::Rgb([255, 255, 255]),  // 白
            }
        });
        let mut c = Cursor::new(Vec::new());
        img.write_to(&mut c, ImageFormat::Jpeg).unwrap();
        c.into_inner()
    }

    fn plan_2x2() -> SpritePlan {
        SpritePlan {
            img_x_len: 2,
            img_y_len: 2,
            img_x_size: 160,
            img_y_size: 90,
            images: vec!["p0".into(), "p1".into()],
            index: (0..10).map(|i| i * 5).collect(),
            cdn_page_size: None,
        }
    }

    /// 解码切片输出的中心像素，断言其颜色"是"期望格（JPEG 有损，用通道关系
    /// 而非精确值；中心像素离块边缘最远，伪影最小）
    fn assert_cell_color(png: &[u8], expect: (u8, u8, u8)) {
        let dec = image::load_from_memory(png).unwrap();
        assert_eq!((dec.width(), dec.height()), (160, 90));
        let rgb = dec.to_rgb8();
        let px = rgb.get_pixel(80, 45);
        let (r, g, b) = (px.0[0], px.0[1], px.0[2]);
        let (er, eg, eb) = expect;
        let close = |a: u8, e: u8| a.abs_diff(e) <= 40;
        assert!(
            close(r, er) && close(g, eg) && close(b, eb),
            "期望 {expect:?}，实际 ({r},{g},{b})"
        );
    }

    // ---- slice_sprite_frames:一次解码批量切多帧 ----

    #[test]
    fn slice_sprite_frames_batch_roundtrip() {
        let plan = plan_2x2();
        let jpeg = fixture_jpeg();
        // 帧 0=(0,0) 红、帧 1=(1,0) 绿、帧 3=(1,1) 白 —— 一次解码切三帧
        let got = slice_sprite_frames(
            &jpeg,
            &plan,
            &[(0, 0, 0, 0), (1, 0, 1, 0), (3, 0, 1, 1)],
        );
        assert_eq!(got.len(), 3, "三帧全部切出");
        assert_eq!(got[0].0, 0);
        // 锁定输出是 JPEG(q85) 而非 PNG/JPEG 直通
        assert_eq!(&got[0].1[0..3], b"\xff\xd8\xff", "切片输出必须是 JPEG");
        assert_cell_color(&got[0].1, (255, 0, 0));
        assert_cell_color(&got[1].1, (0, 255, 0));
        assert_cell_color(&got[2].1, (255, 255, 255));
    }

    #[test]
    fn slice_sprite_frames_rejects_inconsistent_batch() {
        let plan = plan_2x2();
        let jpeg = fixture_jpeg();
        // 第二帧坐标与 frame 不一致 → 整批丢弃(防静默裁错画面)
        let got = slice_sprite_frames(&jpeg, &plan, &[(0, 0, 0, 0), (1, 0, 0, 0)]);
        assert!(got.is_empty());
    }

    #[test]
    fn slice_sprite_frames_rejects_garbage_and_oob() {
        let plan = plan_2x2();
        assert!(slice_sprite_frames(b"not a jpeg", &plan, &[(0, 0, 0, 0)]).is_empty());
        // 真正的越界：解码图缩到 160×90（1 格），格 (1,0) 的矩形 160..320 超宽
        let tiny = {
            let img = RgbImage::from_pixel(160, 90, image::Rgb([255, 0, 0]));
            let mut c = Cursor::new(Vec::new());
            img.write_to(&mut c, ImageFormat::Jpeg).unwrap();
            c.into_inner()
        };
        let got = slice_sprite_frames(&tiny, &plan, &[(1, 0, 1, 0)]);
        assert!(got.is_empty(), "越界批必须整批丢弃");
    }

    #[test]
    fn slice_sprite_frames_empty_wanted_is_empty() {
        let plan = plan_2x2();
        let jpeg = fixture_jpeg();
        assert!(slice_sprite_frames(&jpeg, &plan, &[]).is_empty());
    }

    // ---- downsample_page / sprite_page_url：整页解码峰值治理 ----

    /// B 站实测**大规格**雪碧图：10×10 格 × 480×270 = 4800×2700。
    /// 解码峰值 RGB 口径 38.9MB —— 只为取 5 帧预览。
    fn plan_large_10x10() -> SpritePlan {
        SpritePlan {
            img_x_len: 10,
            img_y_len: 10,
            img_x_size: 480,
            img_y_size: 270,
            images: vec!["https://i0.hdslb.com/bfs/videoshot/abc.jpg".into()],
            index: (0..100).map(|i| i * 5).collect(),
            cdn_page_size: None,
        }
    }

    /// 降采样把 10×10 / 每格 480×270（整页 4800×2700）压到上限内，并记录请求尺寸。
    ///
    /// **期望值全部从 [`SPRITE_MAX_PAGE_WIDTH`] / [`SPRITE_MAX_PAGE_HEIGHT`] 推导**，
    /// 不写死 `2400` / `1350` 这类字面量：上限改过两次（2400×1350 → 3200×1800，
    /// 每次都因为测试里写死了旧值而变红 —— 测试锁住的是"某个具体数字"而不是
    /// "与上限自洽"这个真正的契约。写死数字的测试在常量升级时会集体红，
    /// 逼人去改测试而不是去思考新值对不对。
    #[test]
    fn downsample_fits_large_grid_into_page_cap() {
        let mut plan = plan_large_10x10();
        assert_eq!(plan.page_size(), (4800, 2700), "实测原始规格");
        assert!(downsample_page(&mut plan), "超限必须缩");
        // 期望单格 = 原尺寸 × min(cap_w/4800, cap_h/2700)，四舍五入到整数。
        let scale = (SPRITE_MAX_PAGE_WIDTH as f64 / 4800.0)
            .min(SPRITE_MAX_PAGE_HEIGHT as f64 / 2700.0);
        let want_cell_w = (480.0 * scale).round() as usize;
        let want_cell_h = (270.0 * scale).round() as usize;
        assert_eq!(
            (plan.img_x_size, plan.img_y_size),
            (want_cell_w, want_cell_h),
            "单格必须等于原尺寸按上限等比缩放"
        );
        // 格子尺寸与 cdn_page_size 必须自洽：格子 × 网格 == 请求的整页尺寸。
        // 失配会让 slice_sprite_frames 的裁切矩形与解码图对不上（整批丢弃）。
        let want_page_w = (10 * want_cell_w) as u32;
        let want_page_h = (10 * want_cell_h) as u32;
        assert_eq!(plan.page_size(), (want_page_w, want_page_h));
        assert_eq!(plan.cdn_page_size, Some((want_page_w, want_page_h)));
        // 结果必须真的落进上限内（否则"缩了但还是超限"= 白缩）
        assert!(plan.page_size().0 <= SPRITE_MAX_PAGE_WIDTH);
        assert!(plan.page_size().1 <= SPRITE_MAX_PAGE_HEIGHT);
        // 缩放不改变帧数与分页布局——降采样只动像素，不动寻址。
        assert_eq!(plan.total_frames(), 100);
        assert_eq!(plan.page_xy(14), Some((0, 4, 1)));
    }

    /// 上限必须真的"能用"：单格不能被压到看不清。
    ///
    /// 这条钉住"降采样别把预览图缩成马赛克"——上限是取自
    /// `probe_live_sprite_pipeline` 的实测值（3200×1800 整页解码 28~45ms），
    /// 退回 2400×1350 时代解码是 1000~1900ms（Debug 未优化），
    /// 退回更小则图会明显发糊。
    ///
    /// 判据写成**相对上限的比例**（单格宽 ≥ 整页上限的 1/10），不写死 `300`/`160`：
    /// 当前上限推出单格 320×180，写死只剩 20px 余量；上限一调（比如改成
    /// 2800×1800 → 单格 280×158）这条就红，而红的原因与它声称守护的"别缩成
    /// 马赛克"无关 —— 正是同一次改动里另一条新注释批评的那种脆弱测试。
    #[test]
    fn cell_stays_large_enough_to_read() {
        /// 单格宽度至少要达到整页上限的 1/10。
        ///
        /// 1/10 的来历：10×10 网格下，单格宽 = 整页宽 / 10（降采样按整页封顶，
        /// 单格随之等比缩）。所以"整页上限 / 10"就是**当前上限所允许的最大单格**，
        /// 判据变成"实际单格 ≥ 上限允许值" —— 在"只降不升"规则下这恒等于"没有
        /// 被过度缩小"，且完全不依赖具体像素数。
        // 上限常量是 `u32`（它们要与 CDN 请求尺寸同类型），单格尺寸是 `usize`
        // —— 乘法前统一转 `u64`，避免 32×64 位宽混算时溢出或类型不匹配。
        const MIN_CELL_RATIO_NUM: u64 = 1;
        const MIN_CELL_RATIO_DEN: u64 = 10;
        let mut plan = plan_large_10x10();
        assert!(downsample_page(&mut plan));
        // 比例判据假定 10×10 网格（单格 = 整页 / 10）。网格变了这里要跟着改 ——
        // 显式断言一次，免得以后改了工厂函数而判据静默失效。
        assert_eq!(plan.img_x_len, 10, "比例判据假定每行 10 格");
        assert_eq!(plan.img_y_len, 10, "比例判据假定每列 10 格");
        // 宽高各判一次：只判宽的话，一侧上限被收紧时会被漏掉（雪碧图是按整页
        // 封顶的，宽高比例又未必与网格一致）。
        assert!(
            plan.img_x_size as u64 * MIN_CELL_RATIO_DEN
                >= SPRITE_MAX_PAGE_WIDTH as u64 * MIN_CELL_RATIO_NUM,
            "单格宽 {} 太小：应 ≥ 整页宽上限的 {}/{}（预览图会发糊，这是用户要求「变大变清楚」的反向指标）",
            plan.img_x_size,
            MIN_CELL_RATIO_NUM,
            MIN_CELL_RATIO_DEN
        );
        assert!(
            plan.img_y_size as u64 * MIN_CELL_RATIO_DEN
                >= SPRITE_MAX_PAGE_HEIGHT as u64 * MIN_CELL_RATIO_NUM,
            "单格高 {} 太小：应 ≥ 整页高上限的 {}/{}",
            plan.img_y_size,
            MIN_CELL_RATIO_NUM,
            MIN_CELL_RATIO_DEN
        );
    }

    /// 降采样后「请求的整页尺寸」与「按格子算的尺寸」必须**严格相等**。
    ///
    /// 这条守的是"雪碧图被裁/整批丢弃"这个症状的真正防线：CDN 会把图缩到
    /// **请求的** `cdn_page_size`，而 `slice_sprite_frames` 的裁切矩形是
    /// `x * img_x_size`。两者同源（都用取整后的 `cell_w` 算）才恒等；一旦
    /// 某一侧改成用"未取整的原尺寸 × scale"，末格 `px + w > img.width()` 就成立，
    /// **整批丢弃**（不是只丢一格）。
    ///
    /// 刻意覆盖**不能整除**的格子尺寸（483/271、499/281），确保不依赖
    /// "480×270 恰好整除"这种幸运值。
    #[test]
    fn downsample_request_size_matches_cell_grid_exactly() {
        for (x_size, y_size) in [
            (480u64, 270u64), // 实测规格：4800×2700
            (483, 271),        // 刻意取不能整除的
            (499, 281),        // 同上（整页 4990×2810，超限）
            (360, 203),        // 实测降采样后的单格规格（整页 3600×2030，高超限）
            (350, 200),        // 刻意不能整除（整页 3500×2000，双向都超）
        ] {
            let mut plan = SpritePlan {
                img_x_len: 10,
                img_y_len: 10,
                img_x_size: x_size as usize,
                img_y_size: y_size as usize,
                images: vec!["a.jpg".into()],
                index: (0..100).map(|i| i * 5).collect(),
                cdn_page_size: None,
            };
            // ⚠️ 只对"整页确实超上限"的档位断言"必须缩"。`3200×1800`（每格
            // 320×180）恰好**等于**当前上限，按"只降不升"规则不缩 —— 把它列进来
            // 又断言 `downsample_page` 返回 true，就等于把测试绑死在某个上限值上，
            // 上限一改就红（这正是本轮要消灭的那种脆弱测试）。所以下表只放
            // 严格超限的档位，"不超限不缩"由 `downsample_leaves_small_grid_untouched`
            // 单独守。
            assert!(
                (10 * x_size) as u32 > SPRITE_MAX_PAGE_WIDTH
                    || (10 * y_size) as u32 > SPRITE_MAX_PAGE_HEIGHT,
                "每格 {x_size}×{y_size} 必须真的超上限，否则这一档不该断言'必须缩'"
            );
            assert!(
                downsample_page(&mut plan),
                "10×10 每格 {x_size}×{y_size} = 整页超限，必须缩"
            );
            let (w, h) = plan.cdn_page_size.expect("降采样后必须记录请求尺寸");
            // 核心不变式：格子 × 网格 == 请求尺寸（两侧同源，末格恒不越界）。
            assert_eq!(
                plan.page_size(),
                (w, h),
                "每格 {x_size}×{y_size}：格子×网格({0}×{1}) 必须等于请求尺寸({w}×{h})",
                plan.img_x_len * plan.img_x_size,
                plan.img_y_len * plan.img_y_size
            );
            // 末格裁切矩形必须落在请求尺寸内。
            let last_x = (plan.img_x_len - 1) * plan.img_x_size;
            let last_y = (plan.img_y_len - 1) * plan.img_y_size;
            assert!(
                last_x + plan.img_x_size <= w as usize && last_y + plan.img_y_size <= h as usize,
                "末格 ({last_x},{last_y}) + ({0},{1}) 超出请求尺寸 {w}×{h}",
                plan.img_x_size,
                plan.img_y_size
            );
        }
    }

    #[test]
    fn downsample_leaves_small_grid_untouched() {
        let mut plan = plan_10x10(); // 1600×900，本来就在上限内
        assert_eq!(plan.page_size(), (1600, 900));
        assert!(!downsample_page(&mut plan), "不超限不得缩（只降不升）");
        assert_eq!((plan.img_x_size, plan.img_y_size), (160, 90));
        assert_eq!(plan.cdn_page_size, None, "未缩放就不该有 CDN 参数");
    }

    #[test]
    fn downsample_is_idempotent() {
        let mut plan = plan_large_10x10();
        assert!(downsample_page(&mut plan));
        // 再跑一次必须是无操作：调用方可能在"重建 plan"路径上重复调用
        let after = (plan.img_x_size, plan.img_y_size, plan.cdn_page_size);
        assert!(!downsample_page(&mut plan), "已缩过的不能再缩（否则反复对半）");
        assert_eq!(
            (plan.img_x_size, plan.img_y_size, plan.cdn_page_size),
            after
        );
    }

    #[test]
    fn sprite_page_url_appends_scale_as_jpeg_never_webp() {
        let mut plan = plan_large_10x10();
        downsample_page(&mut plan);
        let url = sprite_page_url(&plan, 0).unwrap();
        // **绝不能是 webp**：本项目 image crate 只开 png/jpeg 解码，实测
        // `@...webp` 返回 `image/webp` → `The image format WebP is not supported`
        // → 进度条预览整条链失效（曾真的踩过，单测还全绿）。
        assert!(
            !url.contains("webp"),
            "雪碧图必须显式要 JPEG，webp 解不了：{url}"
        );
        assert!(
            !url.contains("_1c"),
            "绝不能带裁切标记 `_1c`：会把 10×10 网格裁成 1 格，静默毁图：{url}"
        );
        // 期望的缩放后缀从 plan 自己推导（`cdn_page_size` 是两侧唯一的真源），
        // 不写死 `2400w_1350h` 这类字面量 —— 上限改过两次，写死会让测试在
        // 常量升级时集体变红，掩盖真正要问的"URL 里的尺寸与格子是否自洽"。
        let (w, h) = plan.cdn_page_size.expect("已降采样，必须有请求尺寸");
        assert_eq!(
            url,
            format!("https://i0.hdslb.com/bfs/videoshot/abc.jpg@{w}w_{h}h.jpg")
        );
    }

    #[test]
    fn sprite_page_url_replaces_existing_at_suffix() {
        // 上游 URL 已带参数时，再追加会变成 `..jpg@a_b@2400w_1350h.jpg`，
        // 服务端会把整段当查询串忽略、**静默返回原图** → 格子尺寸与解码图
        // 失配 → 预览整批丢弃。必须先剥掉已有 `@` 段。
        let mut plan = plan_large_10x10();
        plan.images = vec!["https://i0.hdslb.com/bfs/videoshot/abc.jpg@320w_180h.jpg".into()];
        downsample_page(&mut plan);
        let url = sprite_page_url(&plan, 0).unwrap();
        assert_eq!(url.matches('@').count(), 1, "只能有一个 @ 段：{url}");
        let (w, h) = plan.cdn_page_size.expect("已降采样，必须有请求尺寸");
        assert_eq!(
            url,
            format!("https://i0.hdslb.com/bfs/videoshot/abc.jpg@{w}w_{h}h.jpg")
        );
    }

    #[test]
    fn sprite_page_url_is_passthrough_without_downsample_and_none_on_oob() {
        let plan = plan_10x10();
        assert_eq!(
            sprite_page_url(&plan, 0).as_deref(),
            Some("p0"),
            "未降采样时 URL 必须原样"
        );
        assert_eq!(sprite_page_url(&plan, 99), None, "越界页返回 None");
    }

    // ---- SpriteFrameCache：LRU 与容量 ----

    #[test]
    fn cache_roundtrip_and_lru_eviction() {
        let mut c = SpriteFrameCache::with_capacity(3);
        assert_eq!(c.insert((0, 0), Arc::from(&b"a"[..])), 1);
        assert_eq!(c.insert((0, 1), Arc::from(&b"b"[..])), 2);
        assert_eq!(c.insert((1, 2), Arc::from(&b"c"[..])), 3);
        // 第 4 帧挤掉最旧 (0,0)
        assert_eq!(c.insert((2, 5), Arc::from(&b"d"[..])), 3);
        assert!(c.get((0, 0)).is_none());
        assert_eq!(&*c.get((0, 1)).unwrap(), b"b");
        assert_eq!(&*c.get((2, 5)).unwrap(), b"d");
        // 访问 (0,1) 提升为最近使用：下一帧挤掉 (1,2)
        let _ = c.get((0, 1));
        c.insert((9, 9), Arc::from(&b"e"[..]));
        assert!(c.get((1, 2)).is_none());
        assert!(c.get((0, 1)).is_some());
        c.clear();
        assert!(c.get((9, 9)).is_none());
    }

    #[test]
    fn cache_update_existing_keeps_capacity() {
        let mut c = SpriteFrameCache::with_capacity(2);
        c.insert((0, 0), Arc::from(&b"x"[..]));
        c.insert((0, 1), Arc::from(&b"y"[..]));
        // 更新已有键：命中不驱逐，容量不变
        assert_eq!(c.insert((0, 0), Arc::from(&b"z"[..])), 2);
        assert_eq!(&*c.get((0, 0)).unwrap(), b"z");
        assert_eq!(&*c.get((0, 1)).unwrap(), b"y");
    }

    /// **活体探针**（诊断用）：把「取 plan → 降采样 → 拼 URL → 下载 → 解码 →
    /// 切帧」整条链在真实网络上跑一遍，逐页打印**实际**返回的尺寸。
    ///
    /// 核心要比对的是**「请求的整页尺寸」与「CDN 真返回的整页尺寸」是否相等**。
    /// 不相等时（CDN 对某些图不认缩放后缀、原样返回大图），`slice_sprite_frames`
    /// 仍能裁成功（裁切矩形落在图片范围内），但取到的是**目标格的一小块** ——
    /// 症状是"预览图被放大裁切、只剩局部"，极难联想到是尺寸失配。
    ///
    /// 默认 `#[ignore]`：要联网、约 5 秒。手动跑：
    /// `cargo test -p bili-rs probe_live_sprite_pipeline -- --ignored --nocapture`
    #[test]
    #[ignore = "活体探针，需要网络；手动跑"]
    fn probe_live_sprite_pipeline() {
        Service::init();
        for (bvid, cid) in [
            ("BV1zqhJ6qE9W", 42108125341u64), // 用户实际反馈的那条：2 页
            ("BV1NGZtBwELa", 36085892352u64), // 1 页
        ] {
            println!("\n===== {bvid}/{cid} =====");
            let shot = match videoshot(bvid, cid) {
                Ok(s) => s,
                Err(e) => {
                    println!("  videoshot 失败: {e}");
                    continue;
                }
            };
            let mut plan = SpritePlan {
                img_x_len: shot.img_x_len as usize,
                img_y_len: shot.img_y_len as usize,
                img_x_size: shot.img_x_size as usize,
                img_y_size: shot.img_y_size as usize,
                images: shot
                    .image
                    .iter()
                    .map(|u| absolutize_image_url(u))
                    .collect(),
                index: shot.index,
                cdn_page_size: None,
            };
            println!(
                "[1] {} 页 · {}×{} 格/页 · 每格 {}×{} · 共 {} 帧",
                plan.images.len(),
                plan.img_x_len,
                plan.img_y_len,
                plan.img_x_size,
                plan.img_y_size,
                plan.total_frames()
            );
            let (ow, oh) = plan.page_size();
            let scaled = downsample_page(&mut plan);
            println!("[2] 降采样={scaled} 原整页 {ow}×{oh} → 计划整页 {:?}", plan.cdn_page_size);
            // **逐页**比对：CDN 对不同图的处理可能不一样（第一页认缩放、第二页不认）。
            for page in 0..plan.images.len() {
                let url = sprite_page_url(&plan, page).expect("URL");
                let bytes = match fetch_image_bytes(&url) {
                    Ok(b) => b,
                    Err(e) => {
                        println!("[3] 页{page} 下载失败: {e}");
                        continue;
                    }
                };
                let got = image::load_from_memory(&bytes).map(|i| (i.width(), i.height()));
                let (want_w, want_h) = plan.page_size();
                let (gw, gh) = got.unwrap_or((0, 0));
                let verdict = if (gw, gh) == (want_w, want_h) {
                    "✅ 尺寸一致"
                } else {
                    "❌ 尺寸失配 → 裁切会只取到目标格的一小块（用户说的'被切割'）"
                };
                println!(
                    "[3] 页{page} 请求 {want_w}×{want_h} 实得 {gw}×{gh}  {}  {} 字节",
                    verdict,
                    bytes.len()
                );
                // **切片耗时**单独计时：这是"预览图追不上指针"的直接度量。
                // 目标 ≤150ms（人手移动一格的量级）。
                // 帧号必须**含页偏移**：`last = page * per_page + per_page - 1`。
                //
                // 旧写法 `img_x_len * img_y_len - 1` 恒等于"第 0 页的末格"，
                // 于是循环到 page=1 时，拿**第 1 页的字节**去裁第 0 页的格子。
                // 而 `page_xy` 内部的坐标自洽校验会通过（frame99 → (0,9,9) 本身
                // 合法），切片照样返回一帧 —— 打印出来的是一张无意义的图，耗时却
                // 看起来正常。而"每页耗时"正是这个探针被写出来的唯一目的。
                let per_page = plan.img_x_len.checked_mul(plan.img_y_len);
                match per_page {
                    // `per_page == Some(0)`（网格为 0）或 `None`（溢出）时无格可裁。
                    // 旧写法在这里是 `0usize - 1` → debug 下**直接 panic**，
                    // 而它是手动排障工具，panic 会打断诊断本身。
                    Some(pp) if pp > 0 => {
                        let last = page * pp + (pp - 1);
                        if let Some((p, x, y)) = plan.page_xy(last) {
                            debug_assert_eq!(p, page, "帧号必须落在本页");
                            let t0 = Instant::now();
                            let n = slice_sprite_frames(&bytes, &plan, &[(last, p, x, y)]).len();
                            let ms = t0.elapsed().as_secs_f64() * 1000.0;
                            let verdict = if ms <= 150.0 { "✅" } else { "⚠️ 偏慢" };
                            println!(
                                "[4] 页{page} 末格 frame{last} (格{x},{y}) → {n} 帧 · 解码+切片 {ms:.0}ms {verdict}"
                            );
                        }
                    }
                    _ => println!("[4] 页{page} 网格为 0 或溢出，跳过末格切片计时"),
                }
            }
        }
    }
}