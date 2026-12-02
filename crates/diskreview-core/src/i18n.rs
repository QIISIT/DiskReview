//! UI text is translated before interpolation so file names, registry values and IDs stay intact.
use std::sync::atomic::{AtomicBool, Ordering};

static ENGLISH: AtomicBool = AtomicBool::new(false);
pub fn set_english(enabled: bool) {
    ENGLISH.store(enabled, Ordering::Relaxed);
}
pub fn english() -> bool {
    ENGLISH.load(Ordering::Relaxed)
}
pub fn text(source: &str) -> &str {
    if english() {
        translation(source).unwrap_or(source)
    } else {
        source
    }
}
include!(concat!(env!("OUT_DIR"), "/translations.rs"));

#[cfg(test)]
mod tests {
    #[test]
    fn translations_preserve_input_paths() {
        assert_eq!(
            super::translation("Очистка реестра"),
            Some("Registry cleanup")
        );
        assert!(super::translation(r"C:\Users\Пользователь\Очистка реестра").is_none());
    }
}
