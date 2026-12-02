use std::{collections::BTreeMap, env, fmt::Write as _, fs, path::PathBuf};
fn main() {
    let path = "locales/en.json";
    println!("cargo:rerun-if-changed={path}");
    let pairs: BTreeMap<String, String> = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    let mut out = String::from("fn translation(s:&str)->Option<&'static str>{Some(match s {\n");
    for (ru, en) in &pairs {
        writeln!(out, "{ru:?}=>{en:?},").unwrap();
    }
    out.push_str("_=>return None,})}\n");
    out.push_str("#[macro_export] macro_rules! localized_format {\n");
    for (ru, en) in &pairs {
        if ru.contains('{') {
            writeln!(out,"({ru:?} $(, $($arg:tt)*)?) => {{{{ if $crate::i18n::english() {{format!({en:?} $(,$($arg)*)?)}} else {{format!({ru:?} $(,$($arg)*)?)}} }}}};").unwrap();
        }
    }
    out.push_str("($literal:literal $(, $($arg:tt)*)?)=>{format!($literal $(,$($arg)*)?)}; }\n");
    fs::write(
        PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("translations.rs"),
        out,
    )
    .unwrap();
}
