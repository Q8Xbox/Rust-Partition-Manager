//! Interface language: English (the default, left to right) or Arabic (right to left).
//! Chosen from the rail and remembered in a one-word file in the data folder.
//!
//! Every user-facing string is written in both languages where it is used:
//! `l!("عربي", "English")` for fixed text and `lf!("… {} …", "… {} …", args)` for formatted text.

use std::sync::atomic::{AtomicBool, Ordering};

static EN: AtomicBool = AtomicBool::new(false);
/// Set by the off-screen renderer: switching language there must not change the saved choice.
static TRANSIENT: AtomicBool = AtomicBool::new(false);

/// True when the interface is in English.
pub fn en() -> bool {
    EN.load(Ordering::Relaxed)
}

fn path() -> std::path::PathBuf {
    crate::data_dir().join("language")
}

/// Read the saved choice; English when there is none.
pub fn load() {
    EN.store(english(std::fs::read_to_string(path()).ok().as_deref()), Ordering::Relaxed);
}

/// The saved word means English unless it says Arabic; nothing saved means English.
fn english(saved: Option<&str>) -> bool {
    saved.is_none_or(|s| s.trim() != "ar")
}

/// Switch language and remember the choice.
pub fn set(en: bool) {
    EN.store(en, Ordering::Relaxed);
    if TRANSIENT.load(Ordering::Relaxed) {
        return;
    }
    let p = path();
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(p, if en { "en" } else { "ar" });
}

/// Use a language for this process only (the off-screen renderer), without saving it.
#[cfg(feature = "shots")]
pub fn use_for_now(en: bool) {
    EN.store(en, Ordering::Relaxed);
    TRANSIENT.store(true, Ordering::Relaxed);
}

/// "n <noun>" in the interface language. Arabic has four forms (1, 2, 3–10, 11+; the first two
/// carry no digit, e.g. "عملية واحدة", "عمليتان"); English has two ("1 operation", "5 operations").
pub fn count(n: usize, ar: [&str; 4], en: [&str; 2]) -> String {
    count_in(self::en(), n, ar, en)
}

fn count_in(english: bool, n: usize, ar: [&str; 4], en: [&str; 2]) -> String {
    if english {
        format!("{} {}", grouped(n as u64), if n == 1 { en[0] } else { en[1] })
    } else {
        match n {
            1 => ar[0].to_string(),
            2 => ar[1].to_string(),
            3..=10 => format!("{n} {}", ar[2]),
            _ => format!("{} {}", grouped(n as u64), ar[3]),
        }
    }
}

/// A whole number with thousands separators: 1,615,526.
pub fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// List separator: the Arabic comma, or ", ".
pub fn comma() -> &'static str {
    if en() { ", " } else { "، " }
}

/// Fixed text in both languages: `l!("عربي", "English")`.
#[macro_export]
macro_rules! l {
    ($ar:expr, $en:expr $(,)?) => {
        if $crate::lang::en() { $en } else { $ar }
    };
}

/// Formatted text in both languages, with the same arguments:
/// `lf!("حُذف {}", "Deleted {}", name)`. Inline captures (`{name}`) work too.
#[macro_export]
macro_rules! lf {
    ($ar:literal, $en:literal $(, $($arg:tt)+)?) => {
        if $crate::lang::en() { format!($en $(, $($arg)+)?) } else { format!($ar $(, $($arg)+)?) }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    // Tests run in parallel and never call load(), so the shared switch stays at its initial
    // value (Arabic) here; the saved-choice default is checked by `english_unless_arabic_was_chosen`.
    #[test]
    fn arabic_by_default_and_counts_in_both() {
        let n = 3;
        assert_eq!(l!("نعم", "Yes"), "نعم");
        assert_eq!(lf!("{n} عمليات", "{n} operations"), "3 عمليات");
        let forms = ["عملية واحدة", "عمليتان", "عمليات", "عملية"];
        assert_eq!(count_in(false, 1, forms, ["operation", "operations"]), "عملية واحدة");
        assert_eq!(count_in(false, 2, forms, ["operation", "operations"]), "عمليتان");
        assert_eq!(count_in(false, 11, forms, ["operation", "operations"]), "11 عملية");
        assert_eq!(count_in(true, 1, forms, ["operation", "operations"]), "1 operation");
        assert_eq!(count_in(false, 1_615_526, forms, ["operation", "operations"]), "1,615,526 عملية");
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(1000), "1,000");
        assert_eq!(grouped(123_456_789), "123,456,789");
    }

    #[test]
    fn english_unless_arabic_was_chosen() {
        assert!(english(None));
        assert!(english(Some("en")));
        assert!(!english(Some("ar\r\n")));
    }
}
