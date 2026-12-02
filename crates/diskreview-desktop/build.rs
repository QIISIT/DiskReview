fn main() {
    const PIN: &str = "DISKREVIEW_WINDOWS_PUBLISHER_SHA256";
    const REQUIRED: &str = "DISKREVIEW_REQUIRE_SIGNING";
    println!("cargo:rerun-if-env-changed={PIN}");
    println!("cargo:rerun-if-env-changed={REQUIRED}");
    let signing_required = std::env::var(REQUIRED)
        .is_ok_and(|value| value.trim() == "1" || value.trim().eq_ignore_ascii_case("true"));
    if signing_required
        && std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("PROFILE").as_deref() == Ok("release")
    {
        let valid_pin = std::env::var(PIN).is_ok_and(|value| {
            let pin = value.trim();
            pin.len() == 64 && pin.bytes().all(|byte| byte.is_ascii_hexdigit())
        });
        assert!(
            valid_pin,
            "Windows signing requires an embedded SHA-256 publisher fingerprint ({PIN})"
        );
    }

    slint_build::compile_with_config(
        "ui/app.slint",
        slint_build::CompilerConfiguration::new().with_style("fluent".into()),
    )
    .expect("compile DiskReview UI");
}
