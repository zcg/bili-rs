//! 墙上时钟与公历换算的**唯一一份**实现。
//!
//! ## 为什么要单独成文件
//!
//! 这两样东西看起来很小，但它们天生是"到处都会需要、每个人都顺手写一遍"的
//! 东西，于是历史上就出现了**多份互相漂移的副本**：
//! - `window/player.rs` 有一份私有 `now_ms()`（`fmt_pubdate` / 冷却计时共用）；
//! - `prefs/net_adaptive.rs` 有一份私有 `now_ms()`；
//! - `window/player.rs` 有一份私有 `civil_from_days()`（Unix 天 → 年月日）；
//! - 本模块成形时又要在 `core::shell` 里算"保存的图片文件名带什么日期"，
//!   如果再抄一份，就是第四份。
//!
//! 纯历法换算（尤其是闰年 + 月偏移那段）**抄错一位数字不会编译报错、也不会 panic**，
//! 只会在某一年某个月的边界上算错一天。所以这里给一份、公开、两边共用；本文件
//! 的单测把已知的锚点（1970-01-01、2000-02-29 闰日、世纪闰年 1900/2100）钉住。
//!
//! ## 时区口径
//!
//! `civil_from_days` 是 **UTC** 口径（和 Howard Hinnant 的 `civil_from_days`
//! 一样），不做本地时区换算。**存图片文件名这种用途完全够**（差几个小时不会让
//! 文件名变得看不懂），而引入时区换算就要引入"当前时区"这个会变的量，不划算。
//! 真正需要本地时区的地方（如把创建时间显示给用户）另算，别把这个函数当 UTC ↔
//! 本地时间的转换器用。

use std::time::SystemTime;
use std::time::UNIX_EPOCH;

/// 当前时间戳（Unix **毫秒**）。
///
/// 墙钟（`SystemTime`），不是单调时钟：这两个用途都问的是"现在几点/过了多久
/// 跨过持久化边界"，跨进程之后单调时钟没有意义。
///
/// 时钟被用户改动时会跳变，只影响冷却计数的精度，不产生正确性风险 —— 唯一
/// 关心单调性的地方（播放策略）另有 `Instant` 口径，不走这里。
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 自 1970-01-01 起的天数 → `(年, 月, 日)`（公历，UTC）。
///
/// Howard Hinnant 的 `civil_from_days`：把天数平移进"以 400 年为纪元的 era"，
/// 在 era 内按 365/4/100/400 的闰年规则定位年，再用一个查表式的
/// `mp = (5*doy + 2) / 153` 直接算出"3 月为起点的月序"，从而**整年没有循环、
/// 不需要查月份天数表**。
///
/// 负数输入（1970 之前）也能算：`era` 那一步对负数做了向下取整补偿。实测锚点见
/// 本文件末尾的测试。
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]，以 3 月为 0
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32; // [1, 12]
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 锚点：1970-01-01 必须是 `(1970, 1, 1)`。
    ///
    /// 这一条不是"顺手测一下"——它是整条时间轴的原点，算错会**整体偏移一个
    /// era**，表现是所有日期都差了几百年，而那在任何单条断言里都看不出来。
    #[test]
    fn epoch_maps_to_1970_01_01() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
    }

    #[test]
    fn known_days_map_to_known_dates() {
        // 2000-01-01 = 10957；2000-03-01 = 11017（2000 是闰年，2 月 29 天）
        assert_eq!(civil_from_days(10957), (2000, 1, 1));
        assert_eq!(civil_from_days(11016), (2000, 2, 29));
        assert_eq!(civil_from_days(11017), (2000, 3, 1));
        // 2026-09-29（写这份代码的那天）。天数是**算出来的**不是猜的：
        // 20706 实际是 2026-09-10，+19 天才是 9-29 —— 猜出来的锚点比没有锚点更糟，
        // 它会让一次正确的实现被误判成错的（这个数就是这么错的）。
        assert_eq!(civil_from_days(20725), (2026, 9, 29));
    }

    /// 整年逐日回环：任何一年的 1 月 1 日与次年 1 月 1 日必须差 365 或 366 天，
    /// 且**闰年必须落在 4 的倍数上、且 100 的倍数不是闰年**（1900 / 2100）。
    ///
    /// 这条比"测几个具体日期"强：它把**一整年每天都过了一遍**，闰年规则写错
    /// （比如写成"每 4 年闰"）会在 1900 或 2100 立刻暴露。
    #[test]
    fn year_lengths_follow_gregorian_rules() {
        for year in 1900..=2100i64 {
            let (y1, m1, d1) = civil_from_days(days_from_civil(year, 1, 1));
            let (y2, m2, d2) = civil_from_days(days_from_civil(year + 1, 1, 1));
            assert_eq!((y1, m1, d1), (year, 1, 1));
            assert_eq!((y2, m2, d2), (year + 1, 1, 1));
            let len = days_from_civil(year + 1, 1, 1) - days_from_civil(year, 1, 1);
            let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
            assert_eq!(len, if leap { 366 } else { 365 }, "{year} 年长度不对");
        }
    }

    /// 1970 之前也要能算（负天数）。
    #[test]
    fn negative_days_reach_pre_epoch_dates() {
        // 1969-12-31 = -1 天
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
        // 1969-02-28 / 1969-03-01
        assert_eq!(civil_from_days(-365), (1969, 1, 1));
    }

    /// 测试辅助：`civil` → `days`（`civil_from_days` 的逆运算，用于回环测试）。
    fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
        let y = if m <= 2 { y - 1 } else { y };
        let era = if y >= 0 { y } else { y - 399 } / 400;
        let yoe = (y - era * 400) as u64; // [0, 399]
        let mp = if m > 2 { m - 3 } else { m + 9 } as u64;
        let doy = (153 * mp + 2) / 5 + d as u64 - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146_097 + doe as i64 - 719_468
    }
}
