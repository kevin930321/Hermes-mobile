//! The few things that differ between Android and a desktop host: where data lives, the device
//! language, opening a link, the photo library, notifications, and whether the app is in the
//! background. On Android everything here goes through JNI straight to the platform's own
//! classes: there is no Java in this app.

use std::sync::atomic::{AtomicBool, Ordering};

/// One photo in the device's library.
#[derive(Debug, Clone)]
pub struct Photo {
    pub id: i64,
    pub name: String,
    pub mime: String,
}

static BACKGROUND: AtomicBool = AtomicBool::new(false);

/// The app is not on screen (the person switched away or locked the phone).
pub fn in_background() -> bool {
    BACKGROUND.load(Ordering::Relaxed)
}

pub fn set_background(background: bool) {
    BACKGROUND.store(background, Ordering::Relaxed);
}

#[cfg(target_os = "android")]
mod imp {
    use super::Photo;
    use jni::objects::{JByteArray, JObject, JObjectArray, JString, JValue};
    use jni::JNIEnv;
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

    /// Run `f` with a JNI environment on this thread and the activity (also the app's Context).
    /// A Java exception becomes an error, and is cleared so the next call starts clean.
    fn with_activity<T>(f: impl FnOnce(&mut JNIEnv, &JObject) -> jni::errors::Result<T>) -> Result<T, String> {
        let app = APP.get().ok_or("the activity is not running")?;
        let vm = unsafe { jni::JavaVM::from_raw(app.vm_as_ptr().cast()) }.map_err(|e| e.to_string())?;
        let mut env = vm.attach_current_thread().map_err(|e| e.to_string())?;
        // The activity reference is owned by the system: borrowed here, never released.
        let activity = unsafe { JObject::from_raw(app.activity_as_ptr().cast()) };
        let result = f(&mut env, &activity);
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_describe();
            let _ = env.exception_clear();
        }
        result.map_err(|e| e.to_string())
    }

    fn sdk_int(env: &mut JNIEnv) -> jni::errors::Result<i32> {
        env.get_static_field("android/os/Build$VERSION", "SDK_INT", "I")?.i()
    }

    /// Hand a link to the system (`Intent.ACTION_VIEW`), which opens the browser.
    pub fn open_url(url: &str) -> Result<(), String> {
        with_activity(|env, activity| {
            let jurl = env.new_string(url)?;
            let uri = env.call_static_method("android/net/Uri", "parse", "(Ljava/lang/String;)Landroid/net/Uri;", &[JValue::Object(&jurl)])?.l()?;
            let action = env.new_string("android.intent.action.VIEW")?;
            let intent =
                env.new_object("android/content/Intent", "(Ljava/lang/String;Landroid/net/Uri;)V", &[JValue::Object(&action), JValue::Object(&uri)])?;
            env.call_method(activity, "startActivity", "(Landroid/content/Intent;)V", &[JValue::Object(&intent)])?;
            Ok(())
        })
    }

    fn has_permission(env: &mut JNIEnv, activity: &JObject, name: &str) -> jni::errors::Result<bool> {
        let jname = env.new_string(name)?;
        Ok(env.call_method(activity, "checkSelfPermission", "(Ljava/lang/String;)I", &[JValue::Object(&jname)])?.i()? == 0)
    }

    fn request(env: &mut JNIEnv, activity: &JObject, names: &[&str], code: i32) -> jni::errors::Result<()> {
        let array: JObjectArray = env.new_object_array(names.len() as i32, "java/lang/String", JObject::null())?;
        for (i, name) in names.iter().enumerate() {
            let jname = env.new_string(name)?;
            env.set_object_array_element(&array, i as i32, jname)?;
        }
        env.call_method(activity, "requestPermissions", "([Ljava/lang/String;I)V", &[JValue::Object(&array), JValue::Int(code)])?;
        Ok(())
    }

    fn photo_permission(sdk: i32) -> &'static str {
        if sdk >= 33 {
            "android.permission.READ_MEDIA_IMAGES"
        } else {
            "android.permission.READ_EXTERNAL_STORAGE"
        }
    }

    /// Whether the photo library may be read (Android 14's "selected photos" counts).
    pub fn photos_allowed() -> bool {
        with_activity(|env, activity| {
            let sdk = sdk_int(env)?;
            if has_permission(env, activity, photo_permission(sdk))? {
                return Ok(true);
            }
            if sdk >= 34 {
                return has_permission(env, activity, "android.permission.READ_MEDIA_VISUAL_USER_SELECTED");
            }
            Ok(false)
        })
        .unwrap_or(false)
    }

    /// Ask for the photo library. The answer is read back with `photos_allowed` when the app
    /// comes back from the system's dialog.
    pub fn ask_for_photos() {
        let _ = with_activity(|env, activity| {
            let sdk = sdk_int(env)?;
            if sdk >= 34 {
                request(env, activity, &["android.permission.READ_MEDIA_IMAGES", "android.permission.READ_MEDIA_VISUAL_USER_SELECTED"], 7101)
            } else {
                request(env, activity, &[photo_permission(sdk)], 7101)
            }
        });
    }

    /// Ask, once, to post notifications (Android 13 and later need the person's yes).
    pub fn ask_for_notifications() {
        let _ = with_activity(|env, activity| {
            if sdk_int(env)? >= 33 && !has_permission(env, activity, "android.permission.POST_NOTIFICATIONS")? {
                request(env, activity, &["android.permission.POST_NOTIFICATIONS"], 7102)?;
            }
            Ok(())
        });
    }

    fn images_uri<'a>(env: &mut JNIEnv<'a>) -> jni::errors::Result<JObject<'a>> {
        env.get_static_field("android/provider/MediaStore$Images$Media", "EXTERNAL_CONTENT_URI", "Landroid/net/Uri;")?.l()
    }

    fn photo_uri<'a>(env: &mut JNIEnv<'a>, id: i64) -> jni::errors::Result<JObject<'a>> {
        let base = images_uri(env)?;
        env.call_static_method(
            "android/content/ContentUris",
            "withAppendedId",
            "(Landroid/net/Uri;J)Landroid/net/Uri;",
            &[JValue::Object(&base), JValue::Long(id)],
        )?
        .l()
    }

    fn resolver<'a>(env: &mut JNIEnv<'a>, activity: &JObject) -> jni::errors::Result<JObject<'a>> {
        env.call_method(activity, "getContentResolver", "()Landroid/content/ContentResolver;", &[])?.l()
    }

    fn string_or_empty(env: &mut JNIEnv, value: JObject) -> String {
        if value.is_null() {
            return String::new();
        }
        let s = JString::from(value);
        env.get_string(&s).map(|s| s.into()).unwrap_or_default()
    }

    /// The newest photos, newest first.
    pub fn recent_photos(limit: usize) -> Result<Vec<Photo>, String> {
        with_activity(|env, activity| {
            let cr = resolver(env, activity)?;
            let uri = images_uri(env)?;
            let columns = ["_id", "_display_name", "mime_type"];
            let projection: JObjectArray = env.new_object_array(columns.len() as i32, "java/lang/String", JObject::null())?;
            for (i, c) in columns.iter().enumerate() {
                let jc = env.new_string(c)?;
                env.set_object_array_element(&projection, i as i32, jc)?;
            }
            let order = env.new_string("date_added DESC")?;
            let cursor = env
                .call_method(
                    &cr,
                    "query",
                    "(Landroid/net/Uri;[Ljava/lang/String;Ljava/lang/String;[Ljava/lang/String;Ljava/lang/String;)Landroid/database/Cursor;",
                    &[
                        JValue::Object(&uri),
                        JValue::Object(&projection),
                        JValue::Object(&JObject::null()),
                        JValue::Object(&JObject::null()),
                        JValue::Object(&order),
                    ],
                )?
                .l()?;
            let mut photos = Vec::new();
            if cursor.is_null() {
                return Ok(photos);
            }
            while photos.len() < limit && env.call_method(&cursor, "moveToNext", "()Z", &[])?.z()? {
                let photo = env.with_local_frame(8, |env| -> jni::errors::Result<Photo> {
                    let id = env.call_method(&cursor, "getLong", "(I)J", &[JValue::Int(0)])?.j()?;
                    let name = env.call_method(&cursor, "getString", "(I)Ljava/lang/String;", &[JValue::Int(1)])?.l()?;
                    let mime = env.call_method(&cursor, "getString", "(I)Ljava/lang/String;", &[JValue::Int(2)])?.l()?;
                    Ok(Photo { id, name: string_or_empty(env, name), mime: string_or_empty(env, mime) })
                })?;
                photos.push(photo);
            }
            env.call_method(&cursor, "close", "()V", &[])?;
            Ok(photos)
        })
    }

    /// A small JPEG of a photo, for the picker's grid.
    pub fn photo_thumbnail(id: i64) -> Result<Vec<u8>, String> {
        with_activity(|env, activity| {
            env.with_local_frame(16, |env| {
                let cr = resolver(env, activity)?;
                let bitmap = if sdk_int(env)? >= 29 {
                    let uri = photo_uri(env, id)?;
                    let size = env.new_object("android/util/Size", "(II)V", &[JValue::Int(240), JValue::Int(240)])?;
                    env.call_method(
                        &cr,
                        "loadThumbnail",
                        "(Landroid/net/Uri;Landroid/util/Size;Landroid/os/CancellationSignal;)Landroid/graphics/Bitmap;",
                        &[JValue::Object(&uri), JValue::Object(&size), JValue::Object(&JObject::null())],
                    )?
                    .l()?
                } else {
                    env.call_static_method(
                        "android/provider/MediaStore$Images$Thumbnails",
                        "getThumbnail",
                        "(Landroid/content/ContentResolver;JILandroid/graphics/BitmapFactory$Options;)Landroid/graphics/Bitmap;",
                        &[JValue::Object(&cr), JValue::Long(id), JValue::Int(1), JValue::Object(&JObject::null())],
                    )?
                    .l()?
                };
                if bitmap.is_null() {
                    return Ok(Vec::new());
                }
                let out = env.new_object("java/io/ByteArrayOutputStream", "()V", &[])?;
                let jpeg = env.get_static_field("android/graphics/Bitmap$CompressFormat", "JPEG", "Landroid/graphics/Bitmap$CompressFormat;")?.l()?;
                env.call_method(
                    &bitmap,
                    "compress",
                    "(Landroid/graphics/Bitmap$CompressFormat;ILjava/io/OutputStream;)Z",
                    &[JValue::Object(&jpeg), JValue::Int(80), JValue::Object(&out)],
                )?;
                let bytes = JByteArray::from(env.call_method(&out, "toByteArray", "()[B", &[])?.l()?);
                env.convert_byte_array(&bytes)
            })
        })
    }

    /// A photo's file, as stored.
    pub fn read_photo(id: i64) -> Result<Vec<u8>, String> {
        const MAX: usize = 40 * 1024 * 1024;
        with_activity(|env, activity| {
            env.with_local_frame(16, |env| {
                let cr = resolver(env, activity)?;
                let uri = photo_uri(env, id)?;
                let stream = env.call_method(&cr, "openInputStream", "(Landroid/net/Uri;)Ljava/io/InputStream;", &[JValue::Object(&uri)])?.l()?;
                let buf = env.new_byte_array(64 * 1024)?;
                let mut data = Vec::new();
                let mut chunk = vec![0i8; 64 * 1024];
                loop {
                    let n = env.call_method(&stream, "read", "([B)I", &[JValue::Object(&buf)])?.i()?;
                    if n < 0 || data.len() > MAX {
                        break;
                    }
                    let n = n as usize;
                    env.get_byte_array_region(&buf, 0, &mut chunk[..n])?;
                    data.extend(chunk[..n].iter().map(|b| *b as u8));
                }
                env.call_method(&stream, "close", "()V", &[])?;
                Ok(data)
            })
        })
    }

    /// Where the phone's own files start (shared storage).
    pub fn files_root() -> PathBuf {
        PathBuf::from("/storage/emulated/0")
    }

    /// Whether the phone's files may be read: "All files access" on Android 11 and later,
    /// the storage permission before.
    pub fn files_allowed() -> bool {
        with_activity(|env, activity| {
            if sdk_int(env)? >= 30 {
                env.call_static_method("android/os/Environment", "isExternalStorageManager", "()Z", &[])?.z()
            } else {
                has_permission(env, activity, "android.permission.READ_EXTERNAL_STORAGE")
            }
        })
        .unwrap_or(false)
    }

    /// Ask for it: the system's "All files access" page for this app, or the permission dialog.
    pub fn ask_for_files() {
        let result = with_activity(|env, activity| {
            if sdk_int(env)? < 30 {
                return request(env, activity, &["android.permission.READ_EXTERNAL_STORAGE"], 43);
            }
            let package = env.call_method(activity, "getPackageName", "()Ljava/lang/String;", &[])?.l()?;
            let package: String = env.get_string(&JString::from(package))?.into();
            let url = env.new_string(format!("package:{package}"))?;
            let uri = env.call_static_method("android/net/Uri", "parse", "(Ljava/lang/String;)Landroid/net/Uri;", &[JValue::Object(&url)])?.l()?;
            let action = env.new_string("android.settings.MANAGE_APP_ALL_FILES_ACCESS_PERMISSION")?;
            let intent =
                env.new_object("android/content/Intent", "(Ljava/lang/String;Landroid/net/Uri;)V", &[JValue::Object(&action), JValue::Object(&uri)])?;
            env.call_method(activity, "startActivity", "(Landroid/content/Intent;)V", &[JValue::Object(&intent)])?;
            Ok(())
        });
        if result.is_err() {
            // Some builds only have the general list.
            let _ = with_activity(|env, activity| {
                let action = env.new_string("android.settings.MANAGE_ALL_FILES_ACCESS_PERMISSION")?;
                let intent = env.new_object("android/content/Intent", "(Ljava/lang/String;)V", &[JValue::Object(&action)])?;
                env.call_method(activity, "startActivity", "(Landroid/content/Intent;)V", &[JValue::Object(&intent)])?;
                Ok(())
            });
        }
    }

    /// Save a file in the phone's Download folder (`Download/Hermes`); answers where it went.
    /// Android 10 and later take it through MediaStore without any permission; older ones
    /// keep it in the app's own Download folder.
    pub fn save_download(name: &str, mime: &str, bytes: &[u8]) -> Result<String, String> {
        let name = if name.trim().is_empty() { "download" } else { name.trim() };
        let mime = if mime.is_empty() { "application/octet-stream" } else { mime };
        let older = with_activity(|env, activity| {
            env.with_local_frame(32, |env| {
                if sdk_int(env)? >= 29 {
                    let resolver = env.call_method(activity, "getContentResolver", "()Landroid/content/ContentResolver;", &[])?.l()?;
                    let values = env.new_object("android/content/ContentValues", "()V", &[])?;
                    for (key, value) in [("_display_name", name), ("mime_type", mime), ("relative_path", "Download/Hermes")] {
                        let k = env.new_string(key)?;
                        let v = env.new_string(value)?;
                        env.call_method(&values, "put", "(Ljava/lang/String;Ljava/lang/String;)V", &[JValue::Object(&k), JValue::Object(&v)])?;
                    }
                    let collection = env.get_static_field("android/provider/MediaStore$Downloads", "EXTERNAL_CONTENT_URI", "Landroid/net/Uri;")?.l()?;
                    let uri = env
                        .call_method(
                            &resolver,
                            "insert",
                            "(Landroid/net/Uri;Landroid/content/ContentValues;)Landroid/net/Uri;",
                            &[JValue::Object(&collection), JValue::Object(&values)],
                        )?
                        .l()?;
                    if uri.is_null() {
                        return Err(jni::errors::Error::NullPtr("MediaStore refused the file"));
                    }
                    let stream = env.call_method(&resolver, "openOutputStream", "(Landroid/net/Uri;)Ljava/io/OutputStream;", &[JValue::Object(&uri)])?.l()?;
                    let data = env.byte_array_from_slice(bytes)?;
                    env.call_method(&stream, "write", "([B)V", &[JValue::Object(&data)])?;
                    env.call_method(&stream, "close", "()V", &[])?;
                    Ok(None)
                } else {
                    let kind = env.new_string("Download")?;
                    let dir = env.call_method(activity, "getExternalFilesDir", "(Ljava/lang/String;)Ljava/io/File;", &[JValue::Object(&kind)])?.l()?;
                    if dir.is_null() {
                        return Err(jni::errors::Error::NullPtr("no Download folder"));
                    }
                    let path: JString = env.call_method(&dir, "getAbsolutePath", "()Ljava/lang/String;", &[])?.l()?.into();
                    let path: String = env.get_string(&path)?.into();
                    Ok(Some(path))
                }
            })
        })?;
        match older {
            None => Ok(format!("Download/Hermes/{name}")),
            Some(dir) => {
                let target = PathBuf::from(&dir).join(name);
                std::fs::write(&target, bytes).map_err(|e| e.to_string())?;
                Ok(target.display().to_string())
            }
        }
    }

    /// Post a notification that opens the app when tapped.
    pub fn notify(title: &str, text: &str) -> Result<(), String> {
        with_activity(|env, activity| {
            env.with_local_frame(32, |env| {
                let service = env.new_string("notification")?;
                let manager = env.call_method(activity, "getSystemService", "(Ljava/lang/String;)Ljava/lang/Object;", &[JValue::Object(&service)])?.l()?;
                let channel_id = env.new_string("turns")?;
                let channel_name = env.new_string("Hermes")?;
                // IMPORTANCE_DEFAULT
                let channel = env.new_object(
                    "android/app/NotificationChannel",
                    "(Ljava/lang/String;Ljava/lang/CharSequence;I)V",
                    &[JValue::Object(&channel_id), JValue::Object(&channel_name), JValue::Int(3)],
                )?;
                env.call_method(&manager, "createNotificationChannel", "(Landroid/app/NotificationChannel;)V", &[JValue::Object(&channel)])?;

                let builder = env.new_object(
                    "android/app/Notification$Builder",
                    "(Landroid/content/Context;Ljava/lang/String;)V",
                    &[JValue::Object(activity), JValue::Object(&channel_id)],
                )?;
                let info = env.call_method(activity, "getApplicationInfo", "()Landroid/content/pm/ApplicationInfo;", &[])?.l()?;
                let icon = env.get_field(&info, "icon", "I")?.i()?;
                env.call_method(&builder, "setSmallIcon", "(I)Landroid/app/Notification$Builder;", &[JValue::Int(icon)])?;
                let jtitle = env.new_string(title)?;
                env.call_method(&builder, "setContentTitle", "(Ljava/lang/CharSequence;)Landroid/app/Notification$Builder;", &[JValue::Object(&jtitle)])?;
                let jtext = env.new_string(text)?;
                env.call_method(&builder, "setContentText", "(Ljava/lang/CharSequence;)Landroid/app/Notification$Builder;", &[JValue::Object(&jtext)])?;
                let style = env.new_object("android/app/Notification$BigTextStyle", "()V", &[])?;
                env.call_method(&style, "bigText", "(Ljava/lang/CharSequence;)Landroid/app/Notification$BigTextStyle;", &[JValue::Object(&jtext)])?;
                env.call_method(&builder, "setStyle", "(Landroid/app/Notification$Style;)Landroid/app/Notification$Builder;", &[JValue::Object(&style)])?;
                env.call_method(&builder, "setAutoCancel", "(Z)Landroid/app/Notification$Builder;", &[JValue::Bool(1)])?;

                // Tapping it brings the running app back to the front.
                let pm = env.call_method(activity, "getPackageManager", "()Landroid/content/pm/PackageManager;", &[])?.l()?;
                let package = env.call_method(activity, "getPackageName", "()Ljava/lang/String;", &[])?.l()?;
                let launch =
                    env.call_method(&pm, "getLaunchIntentForPackage", "(Ljava/lang/String;)Landroid/content/Intent;", &[JValue::Object(&package)])?.l()?;
                if !launch.is_null() {
                    // FLAG_ACTIVITY_SINGLE_TOP | FLAG_ACTIVITY_REORDER_TO_FRONT
                    env.call_method(&launch, "addFlags", "(I)Landroid/content/Intent;", &[JValue::Int(0x2000_0000 | 0x0002_0000)])?;
                    // FLAG_IMMUTABLE | FLAG_UPDATE_CURRENT
                    let pending = env
                        .call_static_method(
                            "android/app/PendingIntent",
                            "getActivity",
                            "(Landroid/content/Context;ILandroid/content/Intent;I)Landroid/app/PendingIntent;",
                            &[JValue::Object(activity), JValue::Int(0), JValue::Object(&launch), JValue::Int(0x0400_0000 | 0x0800_0000)],
                        )?
                        .l()?;
                    env.call_method(
                        &builder,
                        "setContentIntent",
                        "(Landroid/app/PendingIntent;)Landroid/app/Notification$Builder;",
                        &[JValue::Object(&pending)],
                    )?;
                }
                let notification = env.call_method(&builder, "build", "()Landroid/app/Notification;", &[])?.l()?;
                env.call_method(&manager, "notify", "(ILandroid/app/Notification;)V", &[JValue::Int(1), JValue::Object(&notification)])?;
                Ok(())
            })
        })
    }
}

#[cfg(not(target_os = "android"))]
mod imp {
    use super::Photo;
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

    pub fn photos_allowed() -> bool {
        false
    }

    pub fn ask_for_photos() {}

    pub fn ask_for_notifications() {}

    pub fn recent_photos(_limit: usize) -> Result<Vec<Photo>, String> {
        Err("The photo library is only available on Android".into())
    }

    pub fn photo_thumbnail(_id: i64) -> Result<Vec<u8>, String> {
        Err("unsupported".into())
    }

    pub fn read_photo(_id: i64) -> Result<Vec<u8>, String> {
        Err("unsupported".into())
    }

    pub fn notify(_title: &str, _text: &str) -> Result<(), String> {
        Ok(())
    }

    pub fn files_root() -> PathBuf {
        std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
    }

    pub fn files_allowed() -> bool {
        true
    }

    pub fn ask_for_files() {}

    /// On a desktop host: the user's Downloads folder.
    pub fn save_download(name: &str, _mime: &str, bytes: &[u8]) -> Result<String, String> {
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).ok_or("no home folder")?;
        let dir = PathBuf::from(home).join("Downloads");
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let target = dir.join(if name.is_empty() { "download" } else { name });
        std::fs::write(&target, bytes).map_err(|e| e.to_string())?;
        Ok(target.display().to_string())
    }
}

pub use imp::*;
