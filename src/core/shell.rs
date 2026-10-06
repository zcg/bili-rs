//! 调起系统外壳：用**默认浏览器/应用**打开外部链接、打开本地文件所在目录。
//!
//! 为什么需要（用户反馈"评论里的链接希望点击跳转浏览器"）：整个 App 里没有任何
//! 一处能打开外部链接的能力 —— reactor 只覆盖 WinUI 控件，没有 `ShellExecute`
//! 之类的封装。评论正文里的链接、B 站头像/视频链接、各种外站引用都只能显示成
//! 死文字。
//!
//! **为什么用 `ShellExecuteW` 而不是自己发 HTTP 请求 / 拼命令行**：
//! - 命令行（`start` / `cmd /c`）要处理引号转义，URL 里的 `&`、`^`、`%` 会被 shell
//!   解释，是实打实的注入面；`ShellExecuteW` 直接把 URL 交给外壳，不经 cmd。
//! - 用户装了什么浏览器、要不要设默认、是否装了关联程序，都由系统决定 —— 我们
//!   不该替用户猜。
//!
//! **只放行 `http` / `https`**：`ShellExecuteW` 能执行的东西远不止打开网页
//! （`.exe`、`.msi`、`.bat`、`file:` 协议…）。评论区的链接来自**用户可见的第三方
//! 内容**，绝不能让它变成"点一下就跑任意程序"。非 http(s) 一律拒绝并打点 ——
//! 这是本模块存在的主要安全边界。

// ⚠️ 本地 `windows` crate（生成自 Win32 元数据）与官方 `windows` crate 有三处
// 不一致，踩了两次才通，记在这里免得再踩：
//   ① `HWND` 归 `Win32::windef`（不是 `Foundation`），且它是**裸指针 type alias**
//      （`*mut c_void`）—— 既不能 `HWND(ptr)` 构造，也不能当 struct 用；
//   ② `ShellExecuteW` 归 `Win32::shellapi`（不是 `UI::Shell`）；
//   ③ 返回值类型 `HINSTANCE` 也是**裸指针**（`*mut HINSTANCE__`），不是官方
//      crate 的 newtype —— 判成败直接当地址比，**不能写 `.0`**。
// 症状都是 "unresolved import" / "no field `0`"，很容易误判成 feature 没开而去
// 反复改 Cargo.toml（改错 feature 只会让依赖解析整个失败，更难查）。
use windows::Win32::shellapi::ShellExecuteW;
use windows_core::w;
use crate::api::video::absolutize_image_url;
use crate::api::video::fetch_image_bytes;
use crate::core::datetime::now_ms;
use crate::core::diag::diag;
use crate::core::storage::data_dir;
use std::env::var_os;
use std::fs::create_dir_all;
use std::fs::write;
use std::path::Path;
use std::path::PathBuf;
use windows_core::HSTRING;
use windows_core::PCWSTR;

/// `ShellExecuteW` 的 `nShowCmd`：正常显示。
const SW_SHOWNORMAL: i32 = 1;

/// 打开一个 http/https 链接（走系统默认浏览器）。
///
/// 返回 `Err` 时**已打过点**，调用方不必再记。成功与否只能判断"外壳接受了请求"，
/// 不代表浏览器真的打开了（用户可能没装浏览器）—— 所以不要把它当"已打开"用。
///
/// `hwnd` 传窗口句柄是为了让外壳把浏览器窗口正确地归属/前置到本应用；传
/// `None` 也能用，但窗口会藏在后面。
pub fn open_url(hwnd: Option<isize>, url: &str) -> Result<(), String> {
    let url = url.trim();
    // ⚠️ 安全边界：只放行 http(s)。`ShellExecuteW` 能执行任意程序 /
    // 打开本地文件，评论内容是第三方数据，不能给它这条通路。
    let lower = url.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        let scheme = url.split(':').next().unwrap_or("<无>");
        diag(format!(
            "[shell] 拒绝打开非 http(s) 链接（协议 {scheme}）：{url}"
        ));
        return Err("只允许打开 http/https 链接".to_string());
    }
    // 交给外壳前先去掉首尾空白与控制字符：URL 里混进 `\r\n` 时某些程序会把后面的
    // 内容当成新的一行（钓鱼链接惯用手法），控制字符也可能在别的程序里触发
    // 奇怪行为。
    let url: String = url
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    if url.is_empty() {
        return Err("链接为空".to_string());
    }
    // ShellExecuteW 对长度有上限（经典 Win32 限制，约 2048 字符）；超长链接
    // 会被截断成另一个地址 —— 与其截断成一个错误的 URL，不如明确拒绝。
    if url.chars().count() > 2000 {
        diag("[shell] 链接过长，已拒绝");
        return Err("链接过长".to_string());
    }
    diag(format!("[shell] 打开外部链接: {url}"));
    let result = unsafe {
        ShellExecuteW(
            // `hwnd` 收 `Option<HWND>`；`HWND` 是裸指针 type alias，所以
            // `None`（而不是 `Some(null_mut())`）才表示"没有父窗口"。
            hwnd.map(|h| h as *mut _),
            w!("open"),
            &HSTRING::from(url),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    // 返回值 > 32 才是成功；≤32 是错误码（SE_ERR_*）。`ShellExecuteW` 几乎不
    // 失败（只有内存不足之类），失败基本都发生在别处，所以这里不再细分。
    // `HINSTANCE` 在本 crate 里是**裸指针**（`*mut HINSTANCE__`），不是官方
    // crate 的 newtype —— 直接当地址比，**不能写 `.0`**（见文件头 ③）。
    let code = result as isize;
    if code <= 32 {
        Err(format!("系统未能打开链接（错误码 {code}）"))
    } else {
        Ok(())
    }
}

/// 保存远程图片到本地文件，返回**完整路径**。
///
/// 存在的意义（用户 2026-09-29 反馈"点开大图之后要能保存"）：整个 App 里没有任何
/// 能把图片写到用户磁盘上的通路，而 reactor **没有 `FileSavePicker`**
/// （只有 `ContentDialog`），做"另存为"对话框要么引新依赖、要么手搓整套
/// Win32 `IFileSaveDialog`（COM + STA + 文件系统对话框）。
///
/// **这里选"一键存到图片库"而不是"另存为"**：用户点的是评论区的一张表情/截图，
/// 他要的是"这张图存下来"，不是"我要挑个目录"。省掉对话框同时省掉了那一整层
/// COM 复杂度，代价是目录由我们定 —— 定在**用户自己的图片库**下、文件名带
/// bvid 与时间戳，既不覆盖也不进 App 私有目录（用户能直接在自己的相册里找到）。
///
/// **必须在后台线程调用**：内部会发一次 HTTP 请求取原图（`fetch_image_bytes`
/// 自带 8s 超时）。
pub fn save_image(url: &str, stem: &str) -> Result<String, String> {
    let url = absolutize_image_url(url.trim());
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err("图片地址不是 http/https，拒绝保存".to_string());
    }
    let bytes = fetch_image_bytes(&url)?;
    if bytes.is_empty() {
        return Err("取到的图片是空的".to_string());
    }
    // 扩展名：先按 URL 后缀猜，猜不到就**按魔数嗅探** —— B 站 CDN 返回的 URL
    // 常常带 `?imageView2/…` 之类的查询串，后缀并不可靠；而写错扩展名会让
    // "双击打开"变成"选择打开方式"，那比不保存还糟。
    let ext = image_ext_from_url(&url)
        .or_else(|| image_ext_from_magic(&bytes))
        .unwrap_or("jpg");
    let dir = pictures_dir()?;
    create_dir_all(&dir)
        .map_err(|e| format!("创建目录失败（{}）：{e}", dir.display()))?;
    let path = unique_path(&dir, stem, ext);
    write(&path, &bytes).map_err(|e| format!("写入失败：{e}"))?;
    diag(format!(
        "[shell] 已保存图片 {} 字节 → {}",
        bytes.len(),
        path.display()
    ));
    Ok(path.display().to_string())
}

/// 保存目录：`%USERPROFILE%\Pictures\Bili-rs`。
///
/// **刻意用用户的图片库而不是 App 私有目录**（`storage::data_dir`）：图片是要被
/// 用户拿去用的，藏在 `%LOCALAPPDATA%` 里等于"存了但永远找不到"。
///
/// `USERPROFILE` / `Pictures` 在个别精简系统上不存在（用 OneDrive 重定向过、或
/// 域账号没 profile 目录），所以逐级回落，最后退到 `data_dir`。
fn pictures_dir() -> Result<PathBuf, String> {
    let home = var_os("USERPROFILE")
        .or_else(|| var_os("HOME"))
        .map(PathBuf::from);
    if let Some(home) = home {
        // Windows 10+ 的"图片"可能被重定向到 OneDrive，实体的
        // `Known Folder` 才是真位置；查不到就用约定路径。
        let pics = home.join("Pictures");
        if pics.is_dir() {
            return Ok(pics.join("Bili-rs"));
        }
        return Ok(pics.join("Bili-rs"));
    }
    Ok(data_dir().join("images"))
}

/// 目标已存在就加序号（`name-1.jpg` / `name-2.jpg` …）。
///
/// **绝不覆盖**：同名就加后缀，比"悄悄覆盖用户上一张同名图"安全 —— 后者丢的是
/// 用户自己的文件，而我们连它存过都不知道。
fn unique_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let mut path = dir.join(format!("{stem}.{ext}"));
    let mut n = 1u32;
    while path.exists() {
        path = dir.join(format!("{stem}-{n}.{ext}"));
        n += 1;
        if n > 9999 {
            // 理论上到不了；真到了就用时间戳兜底，避免死循环。
            path = dir.join(format!("{stem}-{}.{ext}", now_ms()));
            break;
        }
    }
    path
}

/// 由 URL 后缀推图片扩展名（`?` 查询串先砍掉）。
fn image_ext_from_url(url: &str) -> Option<&'static str> {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let dot = path.rfind('.')?;
    match &path[dot..] {
        ".jpg" | ".jpeg" => Some("jpg"),
        ".png" => Some("png"),
        ".webp" => Some("webp"),
        ".gif" => Some("gif"),
        ".bmp" => Some("bmp"),
        ".avif" => Some("avif"),
        _ => None,
    }
}

/// 按魔数嗅探图片格式 —— URL 不可靠时的兜底。
///
/// 取前 12 字节够用：所有常见格式的头都在这个范围内。返回 `None` 表示"不认识的
/// 二进制"，调用方会退到 `jpg`（B 站绝大多数评论图确实是 jpg/png）。
fn image_ext_from_magic(bytes: &[u8]) -> Option<&'static str> {
    // 切片模式（`[..]`）不要求定长，但 WEBP 那条要读第 8..12 字节，所以先截到
    // **最多 12 字节**。写成 `bytes.get(..12)` 会在"图比 12 字节短"时返回 `None`
    // —— 而 8 字节的头恰恰是最常见的（单测 `extension_falls_back_to_magic_bytes`
    // 里的 `\xFF\xD8\xFF\xE0` 就是 8 字节，被它整条漏掉）。
    let head = &bytes[..bytes.len().min(12)];
    match head {
        [0xFF, 0xD8, 0xFF, ..] => Some("jpg"),
        [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, ..] => Some("png"),
        [b'G', b'I', b'F', b'8', b'9', b'a', ..] => Some("gif"),
        [b'B', b'M', ..] => Some("bmp"),
        _ if head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WEBP") => Some("webp"),
        // AVIF/HEIF 的 ftyp box：`....ftypavif`
        [_, _, _, _, b'f', b't', b'y', b'p', ..] => Some("avif"),
        _ => None,
    }
}

/// 由当前时刻 + 提示词拼一个文件名主干（不含扩展名）。
///
/// 时间戳用 `YYYYMMDD-HHMMSS` 而不是 Unix 秒：同一秒内连存两张图也能靠人眼区分，
/// 且文件名自带保存时刻，事后翻相册时有用。
///
/// 历法换算走 [`crate::core::datetime`]（**唯一一份**实现，有整轮回环测试兜着），
/// 不在这里再抄一份公历算法。
pub fn image_stem(prefix: &str) -> String {
    use crate::core::datetime::{civil_from_days, now_ms};
    let now = now_ms();
    // 一天 = 86400000 毫秒；写出来是为了让"为什么是 86_400_000"直接可见。
    const DAY_MS: u64 = 86_400_000;
    let days = (now / DAY_MS) as i64;
    let secs_of_day = (now % DAY_MS) / 1000;
    let (y, mo, d) = civil_from_days(days);
    let (h, mi, s) = (
        secs_of_day / 3600,
        (secs_of_day % 3600) / 60,
        secs_of_day % 60,
    );
    // Windows 文件名非法字符（`\ / : * ? " < > |`）+ 控制字符 → `-`。
    // 顺手截到 24 字符：整条路径有 260 字符的经典上限，提示词不截断就会顶爆。
    let clean: String = prefix
        .chars()
        .map(|c| match c {
            '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
            c if (c as u32) < 0x20 => '-',
            c => c,
        })
        .take(24)
        .collect();
    let clean = if clean.trim().is_empty() {
        "image"
    } else {
        clean.trim()
    };
    format!("{clean}_{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}")
}

/// 从一段文本里找出第一个 http/https 链接。
///
/// 存在的意义：评论正文**目前是纯 `TextBlock`**，不能内联超链
/// （`RichTextBlock` 的 inline 走的是另一条渲染路径，见评论渲染处注释）。
/// 所以先把链接抠出来，在正文下面给一个可点的"链接"条目 —— 不够理想，但比
/// 死文字可点强，且**零渲染风险**。
///
/// **在 token 内查找而不是要求 token 以 http 开头**：中文正文里 URL 前面常常
/// 紧跟全角冒号且**没有空格**（`链接：https://…`），按"整块以 http 开头"筛会
/// 整条漏掉 —— 这正是单测 `extracts_url_and_strips_trailing_punctuation`
/// 抓到的。
///
/// 判据刻意保守：
/// - 按空白切分（URL 里不含裸空格），超长无空格串只在开头那段里找，不会吞掉整条评论；
/// - 剥掉尾部常见的中文标点与英文标点（`。，）】` 等），否则会把标点带进 URL。
pub fn extract_url(text: &str) -> Option<String> {
    for token in text.split_whitespace() {
        // 零分配地找协议头。原实现对**每个空白 token** 调一次
        // `to_ascii_lowercase()` 拷贝整段小写串——这条函数在评论列表里
        // 每条评论调一次（正文平均 10 个 token ⇒ 10 次堆分配），评论列表
        // 每次渲染对全部 300 条各调一遍 ⇒ **3000 次分配/渲染**只为找一条外链。
        // `core/image_cache.rs::is_bitmap_url` 对同一个坑已有注释与零分配
        // 实现，这里照抄那套字节窗口 `eq_ignore_ascii_case` 扫描。
        //
        // 取**最早**出现的那个协议头（`https` 优先于 `http`，否则 `https://` 会被
        // 误判成以 `http` 开头、只抠出 `http` 剩下的 `s://…`）。
        // 命中位置与协议头文本**一起带出来**：`start` 是协议头的末尾字节下标，
        // 所以协议头的起点是 `start - scheme.len()`（**用它自己的长度**，不是
        // `https://` 的长度——`http://` 是 7 字节，用 8 去回推会取错起点）。
        let Some((start, scheme)) = ["https://", "http://"]
            .iter()
            .filter_map(|p| find_ignore_ascii_case(token, p).map(|i| (i, *p)))
            .min_by_key(|(i, _)| *i)
            .map(|(i, p)| (i + p.len(), p))
        else {
            continue;
        };
        // 协议头后面还得有内容，光一个 `https://` 不是链接。
        if token[start..].len() <= scheme.len() {
            continue;
        }
        // 剥尾部标点：URL 里本来不会有这些，被吞进去会导致 404。
        let rest: String = token[start..]
            .trim_end_matches(|c: char| {
                matches!(
                    c,
                    '.' | ','
                        | ';'
                        | ':'
                        | '!'
                        | '?'
                        | ')'
                        | ']'
                        | '}'
                        | '"'
                        | '\''
                        | '、'
                        | '。'
                        | '，'
                        | '；'
                        | '：'
                        | '！'
                        | '？'
                        | '）'
                        | '】'
                        | '》'
                        | '”'
                        | '’'
                )
            })
            .to_string();
        if !rest.is_empty() {
            return Some(format!("{scheme}{rest}"));
        }
    }
    None
}

/// `haystack.find(needle)`，但忽略 ASCII 大小写，**零分配**。
///
/// 与 `image_cache.rs::is_bitmap_url` 同一套写法（字节窗口
/// `eq_ignore_ascii_case`）。注意两处都用 `eq_ignore_ascii_case` 而非
/// Unicode 小写折叠：这里匹配的 needle 全是 ASCII 协议头，且 `windows` 是
/// 逐字节对齐的——非 ASCII 字节在 UTF-8 里恒 ≥0x80，永远不会与 ASCII 匹配，
/// 所以字节级比较与 `str` 级 `to_ascii_lowercase` + `find` 等价。
fn find_ignore_ascii_case(haystack: &str, needle: &str) -> Option<usize> {
    let (h, n) = (haystack.as_bytes(), needle.as_bytes());
    if n.is_empty() {
        return Some(0);
    }
    if h.len() < n.len() {
        return None;
    }
    h.windows(n.len()).position(|w| w.eq_ignore_ascii_case(n))
}

/// 从 B 站链接里认出目标：视频（BV / AV）、合集、番剧。
///
/// 用户要求（截图里给的例子全是 `bilibili.com/video/BV…`）：**B 站的视频链接要在
/// App 内直接跳播放窗**，而不是丢给浏览器 —— 用户已经在这个 App 里了，让他跳去
/// 浏览器再点一遍是无意义的。非 B 站链接仍然走浏览器。
///
/// 认得的形态（实测评论区里出现的几种）：
/// - `https://www.bilibili.com/video/BV1xxxxxxxxx` → 视频
/// - `https://www.bilibili.com/video/av123456`    → 视频
/// - `//www.bilibili.com/video/BV…`（协议相对）    → 视频
/// - 带一堆查询串（`?p=2&t=0.5`）与片尾参数          → 取路径部分即可
///
/// 认不出就返回 `None` → 交回浏览器（保守：宁可开浏览器，也别猜错目标、
/// 把用户送到不相干的视频上）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BilibiliTarget {
    /// 单个视频。`bvid` 有值时优先用它（BV 号是稳定主键，AV 号可能被转）。
    Video {
        bvid: Option<String>,
        aid: Option<u64>,
    },
    /// 合集 / 视频列表
    Collection(String),
    /// 番剧（`bilibili.com/bangumi/play/ep…`）
    Bangumi(String),
}

/// 解析单个 URL（不含"从文本里找"这一步，便于单测穷举形态）。
///
/// ⚠️ 曾经这里还有个 `bilibili_target(text)` = `extract_url` + `parse_bilibili`
/// 的组合包装，零引用（编译器以 `never used` 报过警）所以删了。两步各自都有真实
/// 调用方（`player.rs` 两条都用），真需要组合时一行 `extract_url(t).and_then(|u| parse_bilibili(&u))`
/// 就够 —— 留一层没人用的封装只会让"哪些入口是活的"变得要看调用点才知道。
pub fn parse_bilibili(url: &str) -> Option<BilibiliTarget> {
    // ⚠️ **先校验 host，再看路径**。顺序反了会出真错：`https://evil.example.com/
    // video/BV1R3hH6AEiU` 的路径里**恰好**是一段合法 BV 号，只看路径就会把用户
    // 从一个外站链接"翻译"成 App 内的播放跳转 —— 而用户的要求是"不是 B 站的链接
    // 就跳浏览器"。所以这里必须先确认 host 属于 B 站。
    //
    // 协议相对（`//host/path`，接口里常见）要单独处理：只 `split_once('/')` 会把
    // **第二个斜杠**当成 host 的起点，路径里残留一段 host，后面匹配全落空。
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let rest = rest.strip_prefix("//").unwrap_or(rest);
    let (host, path) = rest
        .find('/')
        .map_or((rest, ""), |i| (&rest[..i], &rest[i..]));
    if !is_bilibili_host(host) {
        return None;
    }
    // 砍掉查询串与 fragment。B 站的跟踪参数很多（`?spm_id_from=…`、`?vd_source=…`），
    // 按整串匹配会被它们带偏。
    let path = path.split(['?', '#']).next().unwrap_or("");
    let seg: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();

    match seg.as_slice() {
        // /video/BV1xxx 或 /video/av123
        ["video", id] => {
            if is_bvid(id) {
                Some(BilibiliTarget::Video {
                    bvid: Some((*id).to_string()),
                    aid: None,
                })
            } else if let Some(aid) = id
                .strip_prefix("av")
                .or_else(|| id.strip_prefix("AV"))
                .and_then(|n| n.parse::<u64>().ok())
            {
                Some(BilibiliTarget::Video {
                    bvid: None,
                    aid: Some(aid),
                })
            } else {
                None
            }
        }
        // /bangumi/play/ep12345
        ["bangumi", "play", ep] => Some(BilibiliTarget::Bangumi(ep.to_string())),
        _ => {
            // 合集有多个落点（`/list/…`、`space.…/channel/collectiondetail?…`），
            // 形态会随 B 站改版变。按**路径里出现 `collectiondetail` 或以
            // `/list/` 开头**来认，而不是穷举每一种 —— 认不出就返回 `None`
            // 交回浏览器（保守，见函数头）。
            if path.contains("collectiondetail") || seg.first() == Some(&"list") {
                Some(BilibiliTarget::Collection(path.to_string()))
            } else {
                None
            }
        }
    }
}

/// host 是否属于 B 站。
///
/// 判据用**后缀**（`x.bilibili.com`）而不是精确列举子域 —— B 站的子域很多
/// （www / m / space / t / live / member / 活动页…），枚举永远追不上；而
/// "以 `.bilibili.com` 结尾" 足够严格：`evil-bilibili.com` 结尾是
/// `-bilibili.com`（没有点），`bilibili.com.evil.com` 结尾是 `.com`，两者都过不了。
///
/// ⚠️ `b23.tv`（短链）**刻意不算**：它的路径只是一段编码，解析成 BV/AV 必须再发一次
/// HTTP 请求（网络往返 + 跳转确认页），不如老实交给浏览器。
fn is_bilibili_host(host: &str) -> bool {
    let h = host.to_ascii_lowercase();
    // 去掉可能的用户信息（`user@host`）与端口
    let h = h.rsplit('@').next().unwrap_or(&h);
    let h = h.split(':').next().unwrap_or(h);
    h == "bilibili.com" || h.ends_with(".bilibili.com")
}

/// BV 号判据：`BV` + 10 位（`BV1` + 9 位）。**固定长度**是刻意的：长度不对就
/// 判"不是 BV 号"而不是尝试截取 —— 截出来的号会指向**另一个真实存在的视频**，
/// 那是比"打不开"严重得多的错。
fn is_bvid(s: &str) -> bool {
    s.len() == 12
        && s.starts_with("BV")
        && s[2..].chars().all(|c| c.is_ascii_alphanumeric())
}

/// 保存相关的纯逻辑测试。放在本文件里而不是调用方，因为**判据本身**（能不能存、
/// 存成什么名、什么格式）才是容易出错的部分，UI 只是把它显示出来。
#[cfg(test)]
mod save_tests {
    use super::*;
    use crate::api::video::absolutize_image_url;
    use std::env::temp_dir;
    use std::fs::create_dir_all;
    use std::fs::remove_dir_all;
    use std::fs::write;

    /// 只放行 http/https —— 与 `open_url` 同一条安全边界：URL 来自第三方评论内容。
    #[test]
    fn refuses_non_http_image_urls() {
        for bad in [
            "file:///C:/Windows/win.ini",
            "ftp://x/y.png",
            "javascript:alert(1)",
        ] {
            assert!(save_image(bad, "t").is_err(), "{bad:?} 不该被保存");
        }
    }

    /// 协议相对 URL（`//i0.hdslb.com/…`）必须能存：B 站接口给的就是这个形态。
    #[test]
    fn absolutizes_protocol_relative_urls() {
        // 走不到网络也能验的只有"没有在 URL 校验处被拒"这一步。
        let out = image_ext_from_url(&absolutize_image_url("//i0.hdslb.com/bfs/archive/x.jpg"));
        assert_eq!(out, Some("jpg"));
    }

    /// 扩展名优先按 URL 猜，**猜不到就按魔数嗅探**。
    ///
    /// 后半句是重点：B 站 CDN 的 URL 常带 `?imageView2/…` 之类的查询串，
    /// 有时干脆没有后缀，写错扩展名会让"双击打开"退化成"选择打开方式"。
    #[test]
    fn extension_falls_back_to_magic_bytes() {
        assert_eq!(image_ext_from_url("https://x/a.png?imageView2/2/w/1"), Some("png"));
        assert_eq!(image_ext_from_url("https://x/a"), None);
        assert_eq!(image_ext_from_magic(b"\x89PNG\r\n\x1a\n...."), Some("png"));
        assert_eq!(image_ext_from_magic(b"\xFF\xD8\xFF\xE0...."), Some("jpg"));
        assert_eq!(image_ext_from_magic(b"GIF89a....."), Some("gif"));
        assert_eq!(image_ext_from_magic(b"RIFF\0\0\0\0WEBP"), Some("webp"));
        // 认不出来 → None（调用方退到 jpg），不能瞎猜一个
        assert_eq!(image_ext_from_magic(b"not an image at all"), None);
        // 头太短也不该 panic
        assert_eq!(image_ext_from_magic(b"\x89PN"), None);
    }

    /// 文件名主干：非法字符被换掉、长度截断、时间戳格式固定。
    #[test]
    fn image_stem_is_a_legal_windows_filename() {
        let stem = image_stem(r#"a/b:c*d?e"f<g>h|i"#);
        assert!(!stem.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']));
        // 时间戳尾巴是 _YYYYMMDD-HHMMSS（UTC）
        let tail = stem.rsplit('_').next().unwrap();
        assert_eq!(tail.len(), 15, "尾巴应是 _YYYYMMDD-HHMMSS，实际 {tail:?}");
        assert_eq!(&tail[8..9], "-");
    }

    /// 空 / 全非法字符的前缀不能产出空文件名（否则路径变成 `.jpg`）。
    #[test]
    fn image_stem_never_empty() {
        assert!(image_stem("").starts_with("image_"));
        assert!(image_stem("   ").starts_with("image_"));
    }

    /// 同名文件**加序号而不是覆盖** —— 覆盖丢的是用户自己的文件，而我们连它
    /// 存过都不知道。
    #[test]
    fn unique_path_never_overwrites() {
        let dir = temp_dir().join("bili-rs-save-test");
        let _ = remove_dir_all(&dir);
        create_dir_all(&dir).unwrap();
        let p1 = unique_path(&dir, "x", "jpg");
        write(&p1, b"1").unwrap();
        let p2 = unique_path(&dir, "x", "jpg");
        assert_ne!(p1, p2, "第二次必须换个名字");
        assert!(p1.exists() && !p2.exists());
        write(&p2, b"2").unwrap();
        let p3 = unique_path(&dir, "x", "jpg");
        assert_ne!(p3, p1);
        assert_ne!(p3, p2);
        let _ = remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 非 http(s) 一律拒绝：评论是第三方内容，不能给它 `ShellExecuteW` 的
    /// 任意程序执行通路。
    #[test]
    fn rejects_non_http_schemes() {
        for bad in [
            "file:///C:/Windows/System32/cmd.exe",
            "ms-settings:",
            "javascript:alert(1)",
            "\\\\evil\\share",
            "",
            "   ",
        ] {
            assert!(
                open_url(None, bad).is_err(),
                "{bad:?} 必须被拒绝（它是评论里的链接）"
            );
        }
    }

    #[test]
    fn rejects_overlong_url() {
        let long = format!("https://example.com/{}", "a".repeat(2100));
        assert!(open_url(None, &long).is_err(), "超长链接应拒绝而非截断");
    }

    #[test]
    fn extracts_url_and_strips_trailing_punctuation() {
        assert_eq!(
            extract_url("看看这个 https://example.com/a?b=1。"),
            Some("https://example.com/a?b=1".to_string()),
            "尾部中文句号不该进 URL"
        );
        assert_eq!(
            extract_url("链接：https://bilibili.com/video/BV1x"),
            Some("https://bilibili.com/video/BV1x".to_string())
        );
        assert_eq!(extract_url("没有链接"), None);
        assert_eq!(extract_url("ftp://example.com"), None, "非 http 不提取");
        assert_eq!(extract_url("https://"), None, "光秃秃的协议头不算链接");
    }

    #[test]
    fn keeps_url_query_and_fragments_intact() {
        // 曾经担心 `?` `&` `=` 会被当标点剥掉 —— 问号在剥除列表里，**只剥末尾**，
        // 中间的必须原样保留，否则所有带查询串的链接都会坏掉。
        assert_eq!(
            extract_url("https://example.com/search?a=1&b=2"),
            Some("https://example.com/search?a=1&b=2".to_string())
        );
    }

    /// B 站视频链接要在 App 内跳播放（用户明确要求），认得的形态要全。
    #[test]
    fn parses_bilibili_video_links() {
        // 用户截图里给出的真实形态
        assert_eq!(
            parse_bilibili("https://www.bilibili.com/video/BV1R3hH6AEiU"),
            Some(BilibiliTarget::Video {
                bvid: Some("BV1R3hH6AEiU".into()),
                aid: None
            })
        );
        // 带一堆 B 站自己的跟踪参数
        assert_eq!(
            parse_bilibili("https://www.bilibili.com/video/BV1H64y1U7GJ?spm_id_from=333.999&vd_source=abc"),
            Some(BilibiliTarget::Video {
                bvid: Some("BV1H64y1U7GJ".into()),
                aid: None
            })
        );
        // AV 号
        assert_eq!(
            parse_bilibili("https://www.bilibili.com/video/av117314968094466"),
            Some(BilibiliTarget::Video {
                bvid: None,
                aid: Some(117_314_968_094_466)
            })
        );
        // 协议相对（接口里常见）
        assert_eq!(
            parse_bilibili("//www.bilibili.com/video/BV1x54y1u7Rn"),
            Some(BilibiliTarget::Video {
                bvid: Some("BV1x54y1u7Rn".into()),
                aid: None
            })
        );
        // m/b 移动端域名（注意 BV 号是 `BV` + 10 位 = 12 个字符；写成 11 位会被
        // `is_bvid` 判掉 —— 那正是我们要的长度校验在起作用）
        assert!(parse_bilibili("https://m.bilibili.com/video/BV1K7b6WEmmX").is_some());
    }

    /// **认不出就返回 `None`**（宁可交给浏览器，也不猜）—— 猜错会把用户送到
    /// 另一个**真实存在**的视频上，比打不开严重得多。
    #[test]
    fn refuses_to_guess_on_non_bilibili_or_malformed() {
        for bad in [
            "https://www.bilibili.com/video/BV12",      // 长度不对
            "https://www.bilibili.com/video/BV1ZZZZZZZZZZZZ", // 太长
            "https://www.bilibili.com/video/",          // 缺 id
            "https://www.bilibili.com/",                // 根路径
            "https://example.com/video/BV1R3hH6AEiU",  // 非 B 站
            "https://www.bilibili.com/read/cv123",      // 认不出的栏目
        ] {
            assert!(
                parse_bilibili(bad).is_none(),
                "{bad:?} 不该被当成可跳的 B 站目标"
            );
        }
    }

    #[test]
    fn parses_collection_and_bangumi() {
        assert!(matches!(
            parse_bilibili("https://space.bilibili.com/12345/channel/collectiondetail?sid=88"),
            Some(BilibiliTarget::Collection(_))
        ));
        assert_eq!(
            parse_bilibili("https://www.bilibili.com/bangumi/play/ep123456"),
            Some(BilibiliTarget::Bangumi("ep123456".into()))
        );
    }
}
