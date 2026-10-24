//! 视觉基础件：旧 windows-reactor 的 type-ramp 便捷函数在新版被移除（新版要求
//! 显式 builder），这里按旧实现的**精确数值**重建，保证迁移后排版不漂移。
//!
//! 数值来源（windows-rs 提交 `65066a710`）：
//! `crates/libs/reactor/src/core/widgets/text_block.rs` 末尾的
//! "Type-ramp factories (WinUI 3 spec)" 一节。

use std::time::Duration;

use windows_reactor::*;
use crate::prefs::appearance::get;
use crate::prefs::appearance::effective_is_dark;
use crate::prefs::font::family_for_display;
use crate::prefs::theme;

/// 本文件是全站文字的**唯一构造入口**（诊断浮层那两处等宽数字是唯一例外，走
/// [`text_block_monospace`]），所以字体族在这里设一次就等于**全局生效** —— 这是
/// reactor 不提供全局字体钩子的情况下唯一能覆盖全站的单点。
///
/// 成本：每次构造多一次 `RwLock` 读 + 一次小 `String` 克隆。全站几百处、每帧一次，
/// 相对元素本身那个必然存在的文本 `String` 分配可以忽略。
///
/// `family_for_display()` 返回 `None` 时**不调** `font_family`：留空让元素走主题
/// 继承，比塞一个空字体名稳 —— 后者是"设成空字体族"，找不到字体就静默退回默认。
fn new_text(text: impl Into<String> + AsRef<str>) -> TextBlock {
    let tb = TextBlock::new().text(text);
    match family_for_display() {
        Some(f) => tb.font_family(f),
        None => tb,
    }
}

/// 造一个**不套字体族**的 `TextBlock`。
///
/// 只给那些**有意与全站字体脱钩**的地方用（目前只有播放页诊断浮层里要按位对齐的
/// 数字列，用 `DIAG_NUM_FONT` 等宽字体）。普通文字一律走 [`text_block`]。
///
/// ⚠️ 两个方向都会出错，所以两个方向的注释都写在这：
/// - **误把这里套上字体** → 诊断数字从等宽变成比例字体，两列数字错开半个字符，
///   而那恰好是排查性能问题时最需要看清的地方。
/// - **该用这里却用了 [`text_block`]** → 数字列先套上用户字体、再被后面那行
///   `.font_family(DIAG_NUM_FONT)` 覆盖（声明式属性后写的赢），所以**结果**仍等宽；
///   但正确性依赖"覆盖顺序"这个隐式事实，很脆。
pub fn text_block_monospace(text: impl Into<String> + AsRef<str>) -> TextBlock {
    TextBlock::new().text(text)
}

/// `Vec<(key, 视图)>` → `Vec<KeyedView>`。
///
/// ⚠️ 迁移：新版 `keyed_children` 的条目类型是 `KeyedView`（不再是 `(key, view)`
/// 元组），而全站大量动态列表仍以元组组织。这里统一转换，避免在每个调用点重复
/// 写 `into_iter().map(..)`。
pub fn keyed(items: Vec<(String, View)>) -> Vec<KeyedView> {
    items
        .into_iter()
        .map(|(k, v)| KeyedView::new(k, v))
        .collect()
}

/// 14px Normal —— 与旧 `text_block(s)` 完全一致（WinUI TextBlock 默认字号即 14）。
pub fn text_block(text: impl Into<String> + AsRef<str>) -> TextBlock {
    new_text(text)
}

/// 28px Semibold —— 页面/分区标题（旧 `title(s)`）。
pub fn title(text: impl Into<String> + AsRef<str>) -> TextBlock {
    new_text(text)
        .font_size(28.0)
        .font_weight(FontWeight::SEMI_BOLD)
}

/// 20px Semibold —— 次级标题（旧 `subtitle(s)`）。
pub fn subtitle(text: impl Into<String> + AsRef<str>) -> TextBlock {
    new_text(text)
        .font_size(20.0)
        .font_weight(FontWeight::SEMI_BOLD)
}

/// 18px Normal —— 大号正文（旧 `body_large(s)`）。
pub fn body_large(text: impl Into<String> + AsRef<str>) -> TextBlock {
    new_text(text).font_size(18.0)
}

/// 14px Semibold —— 强调正文（旧 `body_strong(s)`）。
pub fn body_strong(text: impl Into<String> + AsRef<str>) -> TextBlock {
    new_text(text)
        .font_size(14.0)
        .font_weight(FontWeight::SEMI_BOLD)
}

/// 14px Normal —— 标准正文（旧 `body(s)`）。
pub fn body(text: impl Into<String> + AsRef<str>) -> TextBlock {
    new_text(text).font_size(14.0)
}

/// 12px Normal —— 说明文字与次要标签（旧 `caption(s)`）。
///
/// 全站播放量/弹幕数/时长角标等小字都走这里，迁移时务必认准 12px
/// ——旧实现就是这个值，改成 13/14 会让整站小字变粗。
pub fn caption(text: impl Into<String> + AsRef<str>) -> TextBlock {
    new_text(text).font_size(12.0)
}

// ===================== 调色板（全站唯一真源） =====================
//
// **必须是函数，不能是常量。** 常量在编译期定死：系统切到浅色主题之后，全站
// 仍然是深色主题那套近白文字——近白底 + 近白字就是"白底白字"，一个字都看不清。
// 这个文件此前把 `TEXT_PRIMARY` 等常量复制给了十个页面文件，每份各自写死，
// 于是"跟随系统"永远不可能成立：不是漏了哪个页面没改，而是**编译期定死的值
// 根本没有"跟随"这回事**。
//
// 每次调用现算即可（`system_is_dark()` 自己按 2 秒节流重读注册表），开销只是
// 一次原子读。**不要**在这里加 `OnceLock` / `static` 缓存：那等于把"跟随系统"
// 重新钉死成"进程启动时读到的那一次"，用户切换主题后全站配色再也不动。
//
// 取色分工（用户明确要求过，别混）：窗口背景 / 卡片一律走**中性色**（近黑或
// 近白），主题色只给控件（按钮、选中态、进度条）。强调色掺进背景，整窗会被
// 染上一层主题色，材质的通透感就没了。

/// 当前是否处于深色主题：全站配色的**唯一**明暗判据。
///
/// 页面里不要再各写一份 `if system_is_dark()`——散装判断正是这次"浅色主题
/// 白底白字"的成因：十份拷贝里只要有一份写反或漏改，整页就废掉。
///
/// 读 [`effective_is_dark`]（三态解析后的结果）而不是 `system_is_dark()`：
/// 用户强制深色而系统是浅色时后者返回 `false`，但界面**确实是深色的** ——
/// 配色分叉只关心前者。名字上的差别就是这道防线。
#[inline]
fn dark() -> bool {
    effective_is_dark()
}

/// 主文字色：标题、正文、按钮文字。
///
/// 深色沿用迁移前的原值 `#EFEFF3`（浮在近黑材质上的浅色，观感不动）；浅色取
/// `#1B1B1F`——对纯白底 17.2:1、对最暗的浅色材质底（MicaAlt 回落色 `#E8EAEF`）
/// 14.3:1，远超 WCAG AA 正文标准要求的 4.5:1。
pub fn text_primary() -> Color {
    if dark() {
        Color {
            a: 255,
            r: 0xEF,
            g: 0xEF,
            b: 0xF3,
        }
    } else {
        Color {
            a: 255,
            r: 0x1B,
            g: 0x1B,
            b: 0x1F,
        }
    }
}

/// 次要文字色：播放量、时长、说明文字、空列表提示。
///
/// 浅色取 `#5A6069`：对纯白底 6.3:1、对 `#E8EAEF` 5.3:1，同样过 AA 正文线
/// ——"次要"说的是视觉层级，不等于"可以看不清"。
pub fn text_secondary() -> Color {
    if dark() {
        Color {
            a: 255,
            r: 0xA2,
            g: 0xA7,
            b: 0xB0,
        }
    } else {
        Color {
            a: 255,
            r: 0x5A,
            g: 0x60,
            b: 0x69,
        }
    }
}

/// 卡片底：语义是"浮在窗口材质上的一层"。
///
/// ## 深色为什么是 `0x0F`（≈6% 白纱）而不是 0、也不是不透明
///
/// 这个值试过三档，两侧都撞过墙：
///
/// - `a = 0`：材质透得最彻底，但**卡片自己也"没了"**——深色下卡片与周围唯一
///   的差别是那圈描边，封面图又是彩色的，整个瀑布流看着像一堆浮空的图片。
/// - `a = 255` + `#262626`（已废）：卡片立起来了，但**材质被彻底盖住**。
///   用户截图指出播放器侧栏、首页/我的/UP 页所有卡片、设置页分组、下拉刷新
///   浮窗**全部**变成不透明实块。同一个 `card_bg()` 被全站共用，所以一处改
///   就是全站变。
/// - **当前 `0x0F`**：这是 WinUI/Fluent 对「亚克力之上的卡片层」的标准取值
///   （`LayerFillColorDefaultBrush` = 白 5.6%）。选它有两个理由：
///   ① 94% 的材质仍然透得上来——**材质可见性是这个功能的本体**，不能为了
///      "卡片更实"去牺牲它；
///   ② 剩下 6% 恰好补上"卡片离开纸面一点"的那一层体积感，让卡片不至于
///      退化成只有一圈描边。
///
/// 为什么是**白色**而不是黑色：深色材质上叠白纱 = 提亮，这是 Fluent 里
/// "这层浮在内容之上"的标准方向（浅色那侧反过来叠黑纱压暗，见下）。
///
/// ## 一次教训（不要重犯）
///
/// 中间那版不透明实色是**照抄 BiliDesk 的取值**（`ThemeService.cs:499`）
/// 却没有验证它在本地成立。B 站客户端深色亚克力下卡片确实用不透明 `#262626`，
/// 但它的**内容底与卡片底是配套的一对**（内容底 `0x4D` 半透明）。这里的内容底
/// 并没跟着改，等于只抄了"卡片"没抄"内容底"，结果卡片把材质盖死。
///
/// **表面色板是一整组**：它同时决定材质可见度、卡片层次、交互反馈方向三件事，
/// 而这三者是**相对关系**不是各自独立的取值。改动前必须回答"组里还有哪些值是
/// 配套的、改后关系还成立吗"。本次的答案是"不成立"，而编译器和单测都发现不了。
///
/// 浅色：近白微灰的**半透明**底（`0xB3`）——浅色材质本身已接近白，卡片若也全
/// 透明就等于没有卡片；而铺成不透明又会整块盖住材质。
pub fn card_bg() -> Color {
    if dark() {
        Color {
            a: 0x0F,
            r: 0xFF,
            g: 0xFF,
            b: 0xFF,
        }
    } else {
        Color {
            a: 0xB3,
            r: 0xF7,
            g: 0xF8,
            b: 0xFA,
        }
    }
}

/// 卡片描边：深色是半透明白（在近黑材质上勾出卡片边界），浅色是低透明度黑
/// （近白底上的浅灰线）。两个主题各往底色的反方向走一档，不是同一个值。
pub fn card_border() -> Color {
    if dark() {
        Color {
            a: 0x80,
            r: 0xFF,
            g: 0xFF,
            b: 0xFF,
        }
    } else {
        Color {
            a: 0x3D,
            r: 0x00,
            g: 0x00,
            b: 0x00,
        }
    }
}

/// 卡片悬停态：深色下是叠在透明卡上的一层很淡的白（材质照样透出来），浅色下换成
/// 一层很淡的黑——浅色卡片本身就是近白微灰，再叠白等于点了没反应。
pub fn card_bg_hover() -> Color {
    if dark() {
        Color {
            a: 20,
            r: 0xFF,
            g: 0xFF,
            b: 0xFF,
        }
    } else {
        Color {
            a: 0x12,
            r: 0x00,
            g: 0x00,
            b: 0x00,
        }
    }
}

/// 卡片按下态：比悬停再深一档，同一族只差明度。
pub fn card_bg_pressed() -> Color {
    if dark() {
        Color {
            a: 32,
            r: 0xFF,
            g: 0xFF,
            b: 0xFF,
        }
    } else {
        Color {
            a: 0x1F,
            r: 0x00,
            g: 0x00,
            b: 0x00,
        }
    }
}

/// 卡片描边的悬停态：比常态描边更清楚一档。
pub fn card_border_hover() -> Color {
    if dark() {
        Color {
            a: 0xB0,
            r: 0xFF,
            g: 0xFF,
            b: 0xFF,
        }
    } else {
        Color {
            a: 0x59,
            r: 0x00,
            g: 0x00,
            b: 0x00,
        }
    }
}

/// 卡片描边的按下态。
pub fn card_border_pressed() -> Color {
    if dark() {
        Color {
            a: 0xC8,
            r: 0xFF,
            g: 0xFF,
            b: 0xFF,
        }
    } else {
        Color {
            a: 0x70,
            r: 0x00,
            g: 0x00,
            b: 0x00,
        }
    }
}

/// 品牌强调色：转发到用户可配的主题色（默认 B 站粉）。
///
/// 只用在控件上（按钮底、选中态、进度条、图标、当前项高亮）。**不要**拿它铺
/// 背景：全站此前有九、十份 `BILI_PINK()` 各写一遍，形态早就漂了，一律走这里。
pub fn accent() -> Color {
    theme::accent()
}

/// 实底面板底：登录弹窗卡片、播放器浮窗、实心列表行（热搜行）。
///
/// 与 [`card_bg`] 的分工是"透不透材质"：这些面板里塞着大段正文和交互控件，
/// 底子跟着毛玻璃一起晃会读得很累，所以给一档**实心**色，只跟着明暗切换。
pub fn panel_bg() -> Color {
    if dark() {
        Color {
            a: 255,
            r: 0x2A,
            g: 0x2C,
            b: 0x32,
        }
    } else {
        Color {
            a: 255,
            r: 0xFB,
            g: 0xFB,
            b: 0xFC,
        }
    }
}

/// 实底面板的悬停态：同色系提亮一档（深色）/ 压暗一档（浅色），不引入新色相。
pub fn panel_bg_hover() -> Color {
    if dark() {
        Color {
            a: 255,
            r: 0x36,
            g: 0x39,
            b: 0x41,
        }
    } else {
        Color {
            a: 255,
            r: 0xF1,
            g: 0xF2,
            b: 0xF5,
        }
    }
}

/// 实底面板的按下态。
pub fn panel_bg_pressed() -> Color {
    if dark() {
        Color {
            a: 255,
            r: 0x23,
            g: 0x25,
            b: 0x29,
        }
    } else {
        Color {
            a: 255,
            r: 0xE9,
            g: 0xEA,
            b: 0xEE,
        }
    }
}

/// 全透明（未选中胶囊的常态底）
const TRANSPARENT: Color = Color {
    a: 0,
    r: 0,
    g: 0,
    b: 0,
};

/// 取一个强调色的半透明版本（保留 RGB，只换 alpha）。
fn tint(color: Color, alpha: u8) -> Color {
    Color { a: alpha, ..color }
}

/// 「可选中胶囊」：全站唯一的选中态控件实现（材质档 / 分类 tab / 分区 tab /
/// 登录方式 tab）。
///
/// **必须是真 `Button`**：`Border` 完全没有交互态——鼠标移上去、按下去、键盘 Tab
/// 走到它身上，屏幕上一点变化都没有，用户只能靠"点完变没变"去猜它可点；在 UI
/// Automation 树里它也不是按钮，读屏软件读不出来、键盘也到不了。`Button` 自带
/// hover / 按下 / 焦点框（`FocusVisual`）/ 空格与回车激活 / UIA 的 Button 模式。
///
/// **选中态的底色必须走 `Button::background()` 这种普通属性**，不能走覆写按钮模板
/// 主题资源（`resource_overrides` + `ButtonBackground*`）：实机连点四个材质档后
/// 确认，**模板的主题资源只解析一次并缓存**——第一颗被选中的胶囊的粉色填充永远不
/// 消失，之后新选中的胶囊只有文字变粉、底色始终透明（
/// `native/winui/mod.rs` 的 `lookup_resource_style` 把已解析好的 `Style` 交给
/// `SetStyle`，往元素 `Resources` 里再插同样的键不会让它重新取值）。
/// 普通属性走 `Command::SetProperty` 直接写依赖属性，声明即生效、每拍重算——这才
/// 是"高亮跟着 state 走"的可靠做法。
///
/// **内容用 `TextBlock` 而不是裸字符串**（为了拿到单行省略号），此时必须**显式**
/// 声明 `.automation_name(label)`：按钮的 UIA 名称默认从内容推导，内容换成复合
/// 元素后推导会落空（实测 `winapp ui search "云母"` 找不到任何元素），读屏软件
/// 只会念一个没有名字的"按钮"。
///
/// 旧注释曾写"reactor 没有暴露 `AutomationProperties.Name`"——**该说法已过时**：
/// `AutomationExt::automation_name` 早已存在（windows-rs
/// `crates/libs/reactor/src/element.rs:3263`）。本轮据此改写实现与注释。
///
/// **选中态的颜色**：`prefs::theme::accent()`（默认 B 站粉 `#FB7299`，跟「主题色」
/// 设置走）。刻意不用 `ButtonStyle::Accent`——那个样式取的是 **Windows 系统强调
/// 色**，不是本应用的主题色，会得到一颗系统蓝胶囊贴在全站粉色语言里（实测截图里
/// 正是如此：选中的分类 tab 是蓝的，紧挨着的热搜榜前三名是粉的）。
///
/// 悬停 / 按下 / 焦点框由按钮模板提供：指针移入时模板的 PointerOver 动画会在本
/// 地底色之上盖一层水洗，指针离开后动画撤销、自动恢复我们声明的底色。
///
/// **为什么必须收敛到一个 helper**：材质胶囊（`ui/appearance_window.rs`）、搜索分类
/// tab（`ui/page/search.rs`）、直播分区 tab（`ui/page/live.rs`）、登录方式 tab
/// （`ui/page/login.rs`）原先各写一遍，形态已经漂移成四种（8px 描边胶囊 / 16px
/// 全圆角 / 15px 半胶囊 / `ButtonStyle::Accent`），改一处不可能全站一致。
///
/// 返回值是 `View` 而不是 `Button`：调用点大多要把胶囊塞进 `KeyedView` 或网格
/// 单元格，`View` 是它们共同接受的形态。
pub fn chip(label: impl Into<String>, selected: bool, on_click: impl Fn() + Clone + 'static) -> View {
    let accent_color = accent();
    // 选中 = accent 的半透明底 + accent 文字；未选中 = 全透明底 + 正文色文字。
    // 两者都是**普通属性**，每拍重新声明（漏声明不会"保持原样"，而是保留上一次的
    // 值——胶囊从选中切成未选中时底色会留在 accent 上）。
    let (fill, text) = if selected {
        (tint(accent_color, 72), accent_color)
    } else {
        (TRANSPARENT, text_primary())
    };
    let label: String = label.into();
    Button::new()
        .on_click(on_click)
        // 8px：与全站卡片/浮层同一档圆角。不用全圆角（半高 = 胶囊）：一行
        // 三到六个等分格子里，"胖胶囊"会把格子挤满、与旁边的卡片语言对不上；
        // 也不能用直角——控制条那批直角控件用户已经明确否掉了。
        .corner_radius(8.0)
        // 纵向 5px：按钮模板自带 `MinHeight = 32`，够一颗胶囊的高度，不需要靠
        // padding 撑；横向 12px 是"云母 Alt"这类长标签不贴边的最小值。
        .padding(Thickness::new(12.0, 5.0, 12.0, 5.0))
        .background(fill)
        .foreground(text)
        // **撑满所在格子**：Button 模板默认 `HorizontalAlignment = Left`，按钮按
        // 内容宽度收缩——放进等宽 STAR 格子时，长标签会越过自己的格子压到右侧
        // 邻居上。搜索页"最近搜索"里标签一长，右边那颗删除 ✕ 就被挤掉一半
        // （用户 2026-09-14 反馈"历史记录的小叉显示不完整"）。
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .automation_name(label.clone())
        // 单行 + 字符省略号：长标签截断，而不是撑破格子。
        .content(
            text_block(label)
                .max_lines(1)
                .text_trimming(TextTrimming::CharacterEllipsis)
                .horizontal_alignment(HorizontalAlignment::Center),
        ).into()
}

/// 轻度错误条底色：深色是带一丝粉调的近黑（与卡片/浮层同色系），浅色是极浅粉白
/// ——"失败态"在两个主题下都留一点粉调，用来区别于普通卡片。
fn inline_error_bg() -> Color {
    if dark() {
        Color {
            a: 190,
            r: 0x2A,
            g: 0x1E,
            b: 0x24,
        }
    } else {
        Color {
            a: 255,
            r: 0xFF,
            g: 0xF4,
            b: 0xF7,
        }
    }
}

/// 轻度错误条描边：低透明度品牌粉（提示"这条是失败态"但不出圈）。
///
/// 转发 [`accent`]：用户换了主题色，错误条的高亮跟着换——此前这里写死默认粉，
/// 换色后全站只剩这条信息条还是旧粉色。
fn inline_error_border() -> Color {
    tint(accent(), 96)
}

/// 「列表**已有内容**时失败」的轻量错误条：一行文案 + 「重试」按钮，插在列表上方。
///
/// 专给"内容已经渲染出来了、只是这次翻页/加载更多失败"的场景用（首页、直播页
/// 的触底分页失败）。这类失败原先完全不可见——错误只在"列表为空"分支渲染，于是
/// 列表停在原地、既不报错也不来新内容，用户只会觉得客户端卡住了。
///
/// 形态分工（**不要互相替代**）：列表为空的首屏失败仍然走各页原有的**完整错误
/// 块**（18px 标题 + 完整错误文案 + 按钮）——首屏什么都没显示出来，提示得重；
/// 这里只在已有内容上面补一条紧凑信息，所以刻意做得轻（13px 小字、最长两行、
/// 超长省略；完整文案在首屏错误块里是全量展示的）。
///
/// 视觉一律走本文件顶部的调色板真源，首页与直播页共用这一份实现，避免两处各画
/// 一遍导致形态漂移。
/// `on_retry` 传 `None` 时**不渲染重试按钮**，错误条只剩一行文案。
///
/// 为什么需要这个开关：分区（`ranking/v2`）与番剧索引（`pgc/season/index/result`）
/// 都是**一次性快照** —— 切进分区那一刻拿到的就是当下最新的一份，B 站侧不会因为
/// 隔了几分钟就「更新」成另一批内容。用户实测反馈：在分区里点「重试」必然再失败
/// 一次（该分区本来就不被那个接口支持），于是这个按钮只会误导人，让人以为「刷新
/// 就能拿到新内容」。
///
/// 传 `None` 后恢复方式仍然存在，且是**唯一正确**的那种：切到别的分区再切回来
/// （`RootMsg::SetRegion` 里 rid 变化会重新触发 `FeedFire` / `ZonePgcFire`）。那条
/// 路径拿到的是**全新一次**请求，比同分区原地重试更接近「重新获取」。
pub fn inline_error(
    // ⚠️ 迁移：新版 `TextBlock::text` 收 `AsRef<str>`（不再收 `Into<String>`），
    // 这里的形参要同时满足两边的约束。
    text: impl Into<String> + AsRef<str>,
    on_retry: Option<impl Fn() + Clone + 'static>,
) -> View {
    Border::new()
        .background(inline_error_bg())
        .border_brush(inline_error_border())
        .border_thickness(Thickness::uniform(1.0))
        .corner_radius(8.0)
        .padding(Thickness::new(12.0, 8.0, 12.0, 8.0))
        // 左右 16 与两页内容区对齐（ScrollViewer 的 16 内边距 / 直播 tab 栏的
        // 16 左内边距）；上 8 是它与上方内容之间的间隙。
        .margin(Thickness::new(16.0, 8.0, 16.0, 0.0))
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .content(
            // 用 Grid 两列（文案 STAR + 按钮 Auto）而不是横向 StackPanel：横向
            // StackPanel 给子元素的是无限宽，长文案不会换行、会被拉成一整行把
            // 按钮顶出可视区；STAR 列才有确定宽度可换行。
            // 两个子元素各包一层 Border 承载网格位置：`View`（builder 已被
            // `content()` 消费）挂不了 grid_column，Border 可以。
            Grid::new()
                .columns([GridLength::Star(1.0), GridLength::Auto])
                .column_spacing(12.0)
                .vertical_alignment(VerticalAlignment::Center)
                .children((
                    Border::new()
                        .grid_column(0)
                        .vertical_alignment(VerticalAlignment::Center)
                        .content(
                            text_block(text)
                                .font_size(13.0)
                                .foreground(text_primary())
                                .text_wrapping(TextWrapping::Wrap)
                                .max_lines(2)
                                .text_trimming(TextTrimming::CharacterEllipsis),
                        ),
                    match on_retry {
                        // 显式 `View::from`：两个分支都写 `.into()` 时目标类型无从推断
                        // （元组元素类型未知），给出一个分支的确定类型即可。
                        Some(on_retry) => View::from(
                            Border::new()
                                .grid_column(1)
                                .vertical_alignment(VerticalAlignment::Center)
                                .content(Button::new().on_click(on_retry).content(
"
重试
"
)),
                        ),
                        None => StackPanel::new().into(),
                    },
                )),
        ).into()
}

// ===================== 动画真源（时长与开关） =====================
//
// 和上面的调色板一样，**必须收敛到一处**。时长散落在各调用点有两个后果：
// ① "整体调慢一点"要改十处，还会改漏；
// ② "关闭动画"根本无从实现——每个调用点各自决定要不要挂过渡属性，只要漏一处，
//    用户关掉动画之后它照样会动。
//
// 这里只管**时长与开关**，不管曲线：WinUI 的 UIElement 隐式过渡
// （`UIElement.OpacityTransition` / `ScaleTransition` / `TranslationTransition`）
// 只有 `Duration` 一个属性，`ScalarTransition` / `Vector3Transition` 上没有任何
// 缓动入口——缓动是系统内置的，想换成"轻微 / 强烈"这类自定义曲线只能改走
// Composition API（`Compositor` + `KeyframeAnimation` + `CubicBezierEasingFunction`），
// 而 reactor 目前只在 `CompositionHostEvent::Ready` 上把 `ICompositor` 透出来，
// 没有元素级的 easing 口子。**所以"速度档位"能配，"缓动档位"暂时配不了。**

/// 动画的语义角色。时长基准写在角色上，而不是写在各调用点。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MotionRole {
    /// 指针悬停 / 按下这类即时反馈。
    ///
    /// 调用点：`ui/card.rs`（我的页 / 历史 / 收藏的卡片）与 `ui/page/search.rs`
    /// （搜索结果卡片、hover 播放浮层的淡入）。
    Hover,
    /// 页面切换（导航切页）。
    ///
    /// ⚠️ **当前没有调用者**：换页淡入已停用——它把整页挂在 `opacity = 0` 上、
    /// 靠下一拍抬回 1，第二拍不来（定时器没建出来 / 消息没送达）就是整页全黑，
    /// 而收益只有一个 150ms 的淡入（见 `app.rs::begin_page_fade` 的说明）。
    /// 保留这个角色而不是连它一起删掉：它是"页面过渡该用多长"的语义真源，
    /// 将来要恢复任何形式的换页过渡，直接取它，不要在调用点另写一个数字。
    Page,
    /// 浮层开合（对话框、面板）。
    ///
    /// 调用点：`ui/page/login.rs`（遮罩淡入 + 卡片从下方 12px 落位）。
    Overlay,
}

impl MotionRole {
    /// 标准档下的时长（ms）。数值来自 `docs/ui-blueprint.md` 的动画章节：
    /// hover 150ms、页面过渡 150~200ms、控制栏浮现 200ms。
    fn base_ms(self) -> f64 {
        match self {
            Self::Hover => 150.0,
            Self::Page => 150.0,
            Self::Overlay => 180.0,
        }
    }
}

/// 当前档位下某一类动画的时长；`None` = 用户把动画档位设成了「关闭」
/// （见 `crate::prefs::appearance::Motion`）。
///
/// 拿到 `None` 时调用方要**直接渲染终值**，不要给元素挂 `*_transition`——
/// 也不要退化成 `Some(Duration::ZERO)`：WinUI 的 `ScalarTransition` /
/// `Vector3Transition` 只接受正时长，0 不是"关闭"。
///
/// 返回值可以直接喂给 reactor 的 `*_transition(impl Into<Option<Duration>>)`：
/// 各调用点（`card.rs` / `search.rs` 的卡片 hover、`login.rs` 的弹窗入场）都是
/// 这个用法，`None` 自然就是不挂过渡。
///
/// 返回值只取决于全局档位，**可以每拍调用**（`appearance::get()` 就是取一次全局
/// 设置锁 + Copy 一个 `Appearance`），不必在调用点缓存——缓存反而会让"改档位后
/// 已经挂在元素上的过渡不跟着更新"。
pub fn motion(role: MotionRole) -> Option<Duration> {
    let scale = get().motion.scale();
    if scale <= 0.0 {
        return None;
    }
    Some(Duration::from_millis(
        (role.base_ms() * scale).round() as u64,
    ))
}

/// **分页控件**（复刻 WinUI Gallery 的 `PipsPager` 示例版式）：
///
/// ```text
///   • • • • ● •          ← 圆点：当前页居中高亮
///  [上一页] [下一页]  第 5 页 / 共 9 页
/// ```
///
/// ## 为什么自己拼而不是直接用 `PipsPager`
///
/// 库里的 `PipsPager` 在这版把事件载荷固定成了 `EventValue::Unit`（**零参数**
/// 回调），且没有任何"读回当前页"的入口 —— 宿主无法知道用户点了第几页，
/// 圆点点击因而做不到跳页（同款问题见 `ui/page/search.rs` 的记录）。
///
/// 所以这里用"圆点（纯视觉反馈）+ 两个按钮（真正的驱动）"复刻同一观感：
/// 观感与 Gallery 示例一致，行为可控、可验证。
///
/// ## 参数
///
/// * `page` —— 当前页（从 1 起）
/// * `total_pages` —— 已知总页数（接口给了 total 才算得出；游标分页给 `None`，
///   此时只显示"第 N 页"）
/// * `has_more` —— 还有下一页吗（决定「下一页」是否可点）
/// * `loading` —— 正在加载（两个按钮一起置灰，防连点与并发翻页）
///
/// 边界处按钮是**禁用而不是隐藏**：隐藏会让控件宽度跳动，看起来像界面坏了。
pub fn pager(
    page: u32,
    total_pages: Option<u32>,
    has_more: bool,
    loading: bool,
    on_prev: impl Fn() + 'static,
    on_next: impl Fn() + 'static,
) -> View {
    // 圆点最多画 7 个（窗口窄也放得下）；超出时只显示包含当前页的局部窗口，
    // 语义与 Gallery 的 `max_visible_pips` 一致。
    const MAX_PIPS: u32 = 7;
    let page = page.max(1);
    let last = total_pages.unwrap_or(page).max(page);
    let start = if last <= MAX_PIPS {
        1
    } else {
        (page.saturating_sub(MAX_PIPS / 2)).clamp(1, last - MAX_PIPS + 1)
    };
    let end = (start + MAX_PIPS - 1).min(last);
    let mut dots: Vec<KeyedView> = Vec::with_capacity((end - start + 1) as usize);
    for p in start..=end {
        let cur = p == page;
        let dot: View = Border::new()
            .width(if cur { 9.0 } else { 7.0 })
            .height(if cur { 9.0 } else { 7.0 })
            .corner_radius(5.0)
            .background(if cur { accent() } else { text_secondary() })
            .into();
        dots.push(KeyedView::new(format!("pip-{p}"), dot));
    }
    let pips: View = StackPanel::new()
        .orientation(Orientation::Horizontal)
        .spacing(6.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center)
        .keyed_children(dots)
        .into();

    let label = match total_pages {
        Some(t) if t > 0 => format!("第 {page} 页 / 共 {t} 页"),
        _ => format!("第 {page} 页"),
    };

    let buttons: View = StackPanel::new()
        .orientation(Orientation::Horizontal)
        .spacing(12.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center)
        .children((
            Button::new()
                .is_enabled(page > 1 && !loading)
                .on_click(move || on_prev())
                .content("上一页"),
            Button::new()
                .is_enabled(has_more && !loading)
                .on_click(move || on_next())
                .content("下一页"),
            caption(label).foreground(text_secondary()),
        ))
        .into();

    StackPanel::new()
        .spacing(10.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center)
        .children((pips, buttons))
        .into()
}
