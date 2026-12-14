//! Desktop host entry point: run the interface in a window, or render its screens to PNG files
//! when `HERMES_SHOTS` names a directory (what CI does). Android does not use this binary.

#[cfg(not(target_os = "android"))]
fn main() {
    let result = match std::env::var("HERMES_SHOTS") {
        Ok(dir) if !dir.is_empty() => hermes_mobile::shots::capture(&dir),
        _ => hermes_mobile::run(),
    };
    if let Err(error) = result {
        eprintln!("hermes-mobile: {error}");
        std::process::exit(1);
    }
}

#[cfg(target_os = "android")]
fn main() {}
