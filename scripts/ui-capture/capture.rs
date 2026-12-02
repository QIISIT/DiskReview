// This module is injected into a temporary source copy by capture.py.
// It drives the normal window without invoking any cleanup or registry action.
pub(super) fn start(app: &crate::AppWindow) -> Result<slint::Timer, Box<dyn std::error::Error>> {
    use slint::ComponentHandle;
    use std::{cell::Cell, fs, io::Write, path::PathBuf, time::Duration};
    let before = std::env::var("DISKREVIEW_CAPTURE_STAGE")? == "before";
    let output = PathBuf::from(std::env::var_os("DISKREVIEW_CAPTURE_OUTPUT").unwrap());
    let windows = cfg!(windows);
    let pages = [
        ("overview", 0, 0), ("cleanup", 1, 0),
        ("registry", if before && !windows { 1 } else { 9 }, 0),
        ("startup-services", if before { 3 } else { 16 }, if before { 3 } else { 0 }),
        ("programs", 6, 0), ("disk-map", 8, 0),
        ("privacy", if before && !windows { 1 } else { 11 }, 0),
        ("history", 4, 0),
    ];
    app.show()?;
    app.window().set_size(slint::LogicalSize::new(1100.0, 740.0));
    let timer = slint::Timer::default();
    let app = app.as_weak();
    let index = Cell::new(0usize);
    let rendered = Cell::new(false);
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(420), move || {
        let app = app.unwrap();
        if app.get_busy() { return; }
        let (name, page, tab) = pages[index.get()];
        if !rendered.replace(true) {
            app.invoke_section_requested(page);
            if tab != 0 { app.invoke_settings_requested(tab); }
            return;
        }
        assert_eq!(app.get_section(), page, "navigation to {name}");
        let pixels = app.window().take_snapshot().expect("Slint snapshot");
        let mut file = fs::File::create(output.join(format!("{name}.rgba"))).unwrap();
        file.write_all(&pixels.width().to_le_bytes()).unwrap();
        file.write_all(&pixels.height().to_le_bytes()).unwrap();
        file.write_all(pixels.as_bytes()).unwrap();
        rendered.set(false);
        index.set(index.get()+1);
        if index.get() == pages.len() { slint::quit_event_loop().unwrap(); }
    });
    Ok(timer)
}
