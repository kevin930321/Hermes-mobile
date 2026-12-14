//! The few things that differ between Android and a desktop host: where data lives, the
//! device language, opening a link, and the demo switch used by automated screenshots.

#[cfg(target_os = "android")]
mod imp {
    use slint::android::AndroidApp;
    use std::ffi::{c_char, c_int, CString};
    use std::path::PathBuf;
    use std::sync::OnceLock;

    static APP: OnceLock<AndroidApp> = OnceLock::new();

    pub fn set_app(app: AndroidApp) {
        let _ = APP.set(app);
    }

    pub fn data_dir() -> Option<PathBuf> {
        APP.get().and_then(|app| app.internal_data_path())
    }

    pub fn language() -> String {
        APP.get().and_then(|app| app.config().language()).unwrap_or_default()
    }

    extern "C" {
        fn __system_property_get(name: *const c_char, value: *mut c_char) -> c_int;
    }

    /// An Android system property; empty when unset. `adb shell setprop debug.hermes.demo …`
    /// is how the emulator job asks for a canned screen.
    pub fn demo_scene() -> String {
        let Ok(name) = CString::new("debug.hermes.demo") else {
            return String::new();
        };
        // PROP_VALUE_MAX is 92 bytes including the terminator.
        let mut buf = [0u8; 128];
        let len = unsafe { __system_property_get(name.as_ptr(), buf.as_mut_ptr().cast::<c_char>()) };
        if len <= 0 {
            return String::new();
        }
        String::from_utf8_lossy(&buf[..(len as usize).min(buf.len())]).into_owned()
    }

    /// Hand a link to the system (`Intent.ACTION_VIEW`), which opens the browser.
    pub fn open_url(url: &str) -> Result<(), String> {
        use jni::objects::{JObject, JValue};
        let app = APP.get().ok_or("the activity is not running")?;
        let vm = unsafe { jni::JavaVM::from_raw(app.vm_as_ptr().cast()) }.map_err(|e| e.to_string())?;
        let mut env = vm.attach_current_thread().map_err(|e| e.to_string())?;
        let result = (|| -> jni::errors::Result<()> {
            // The activity reference is owned by the system: borrowed here, never released.
            let activity = unsafe { JObject::from_raw(app.activity_as_ptr().cast()) };
            let jurl = env.new_string(url)?;
            let uri = env.call_static_method("android/net/Uri", "parse", "(Ljava/lang/String;)Landroid/net/Uri;", &[JValue::Object(&jurl)])?.l()?;
            let action = env.new_string("android.intent.action.VIEW")?;
            let intent =
                env.new_object("android/content/Intent", "(Ljava/lang/String;Landroid/net/Uri;)V", &[JValue::Object(&action), JValue::Object(&uri)])?;
            env.call_method(&activity, "startActivity", "(Landroid/content/Intent;)V", &[JValue::Object(&intent)])?;
            Ok(())
        })();
        if result.is_err() {
            // No app can open the link, or it was malformed: clear the pending Java exception.
            let _ = env.exception_clear();
        }
        result.map_err(|e| e.to_string())
    }
}

#[cfg(not(target_os = "android"))]
mod imp {
    use std::path::PathBuf;

    pub fn data_dir() -> Option<PathBuf> {
        if let Ok(dir) = std::env::var("HERMES_MOBILE_DATA") {
            return Some(PathBuf::from(dir));
        }
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
        let dir = PathBuf::from(home).join(".hermes-mobile");
        std::fs::create_dir_all(&dir).ok()?;
        Some(dir)
    }

    pub fn language() -> String {
        std::env::var("LANG").unwrap_or_default()
    }

    pub fn demo_scene() -> String {
        std::env::var("HERMES_DEMO").unwrap_or_default()
    }

    pub fn open_url(url: &str) -> Result<(), String> {
        let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
        std::process::Command::new(opener).arg(url).spawn().map(|_| ()).map_err(|e| e.to_string())
    }
}

pub use imp::*;
