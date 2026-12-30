//! 給人看的字都有中文與英文兩份。

/// `[中文, English]`
pub type T = [String; 2];

/// `t!("有 {n} 首", "{n} songs")`
#[macro_export]
macro_rules! t {
    ($zh:literal, $en:literal $(, $v:expr)* $(,)?) => {
        [format!($zh $(, $v)*), format!($en $(, $v)*)]
    };
}

/// 兩種語言一樣的字
pub fn same(s: impl ToString) -> T {
    [s.to_string(), s.to_string()]
}

pub fn yes(b: bool) -> T {
    if b { t!("會", "yes") } else { t!("不會", "no") }
}

/// 秒，一位小數
pub fn sec(s: f64) -> T {
    t!("{s:.1} 秒", "{s:.1} s")
}
