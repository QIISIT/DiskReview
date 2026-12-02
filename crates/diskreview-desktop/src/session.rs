use std::path::Path;
use std::process::Command;

#[cfg(target_os = "linux")]
use std::ffi::CString;

pub fn require_display() -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        let missing = missing_libraries(&required_libraries());
        if missing.is_empty() {
            Ok(())
        } else {
            Err(display_error(&missing))
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        Ok(())
    }
}

#[cfg(target_os = "linux")]
fn required_libraries() -> Vec<&'static str> {
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
    let x11 = std::env::var_os("DISPLAY").is_some();
    let mut libs = vec!["libfontconfig.so.1"];
    if wayland && missing_libraries(&WAYLAND).is_empty() {
        libs.extend(WAYLAND);
    } else if x11 || !wayland {
        libs.extend(X11);
    } else {
        libs.extend(WAYLAND);
    }
    libs
}

#[cfg(target_os = "linux")]
const WAYLAND: [&str; 2] = ["libwayland-client.so.0", "libxkbcommon.so.0"];
#[cfg(target_os = "linux")]
const X11: [&str; 3] = ["libxkbcommon-x11.so.0", "libxkbcommon.so.0", "libX11.so.6"];

#[cfg(target_os = "linux")]
pub fn missing_libraries(names: &[&str]) -> Vec<String> {
    names
        .iter()
        .filter(|name| !library_loads(name))
        .map(|name| (*name).to_owned())
        .collect()
}

#[cfg(target_os = "linux")]
fn library_loads(name: &str) -> bool {
    let Ok(name) = CString::new(name) else {
        return false;
    };
    unsafe {
        let handle = libc::dlopen(name.as_ptr(), libc::RTLD_LAZY);
        if handle.is_null() {
            false
        } else {
            libc::dlclose(handle);
            true
        }
    }
}

pub fn display_error(missing: &[String]) -> String {
    diskreview_core::localized_format!(
        "Не удалось открыть окно DiskReview. Не найдены библиотеки графического сеанса: {}. Установите их или запустите install.sh из комплекта программы.",
        missing.join(", ")
    )
}

pub fn humanize_panic(payload: &(dyn std::any::Any + Send)) -> String {
    let detail = payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or(diskreview_core::i18n::text(
            "внутренняя ошибка при запуске окна",
        ));
    if detail.contains("could not be loaded") || detail.contains("Library ") {
        diskreview_core::localized_format!(
            "Не удалось открыть окно DiskReview. Не найдена библиотека графического сеанса ({detail}). Установите зависимости или запустите install.sh.",
            detail = detail
        )
    } else {
        diskreview_core::localized_format!(
            "Не удалось открыть окно DiskReview. {detail}",
            detail = detail
        )
    }
}

pub fn show_message(message: &str) {
    eprintln!("DiskReview: {message}");
    for program in ["/usr/bin/zenity", "/usr/bin/kdialog"] {
        if Path::new(program).is_file() {
            let mut command = Command::new(program);
            if program.ends_with("zenity") {
                command.args(["--error", "--title=DiskReview", "--text", message]);
            } else {
                command.args(["--error", message]);
            }
            let _ = command.status();
            break;
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn names_a_missing_display_library_instead_of_panicking() {
        let missing = missing_libraries(&["libdiskreview-missing-display.so.0", "libc.so.6"]);
        assert_eq!(missing, ["libdiskreview-missing-display.so.0"]);
        let message = display_error(&missing);
        assert!(message.contains("libdiskreview-missing-display.so.0"));
        assert!(message.contains("Не удалось открыть окно"));
        assert!(!message.to_lowercase().contains("panic"));
    }

    #[test]
    fn turns_a_library_panic_into_a_readable_message() {
        let message = humanize_panic(&"Library libxkbcommon-x11.so could not be loaded.");
        assert!(message.contains("libxkbcommon-x11"));
        assert!(message.contains("Не удалось открыть окно"));
        assert!(!message.contains("panicked at"));
    }
}
