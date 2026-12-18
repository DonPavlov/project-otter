//! UI language: the GUI speaks German by default and English on request; the CLI stays English.

use std::sync::atomic::{AtomicBool, Ordering};

static GERMAN: AtomicBool = AtomicBool::new(false);

pub fn set_german(on: bool) {
    GERMAN.store(on, Ordering::Relaxed);
}

pub fn de() -> bool {
    GERMAN.load(Ordering::Relaxed)
}

/// The English or German text, by the current UI language.
pub fn t(en: &'static str, de: &'static str) -> &'static str {
    if self::de() { de } else { en }
}

/// `format!` with an English and a German format string.
macro_rules! tf {
    ($en:literal, $de:literal $(, $a:expr)* $(,)?) => {
        if $crate::lang::de() { format!($de $(, $a)*) } else { format!($en $(, $a)*) }
    };
}
pub(crate) use tf;
