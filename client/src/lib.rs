use std::sync::atomic::{AtomicBool, Ordering};

mod discover;
mod theme;
mod tv;
mod ui;

static HAPTICS_ENABLED: AtomicBool = AtomicBool::new(true);

pub(crate) fn set_haptics_enabled(enabled: bool) {
    HAPTICS_ENABLED.store(enabled, Ordering::Relaxed);
}

#[cfg(not(target_os = "android"))]
pub(crate) fn haptic_tap() {}

#[cfg(not(target_os = "android"))]
pub(crate) fn android_set_can_go_back(_can_go_back: bool) {}

#[cfg(not(target_os = "android"))]
pub(crate) fn android_consume_back() -> bool {
    false
}

#[cfg(not(target_os = "android"))]
pub(crate) fn android_consume_memory_trim() -> bool {
    false
}

#[cfg(not(target_os = "android"))]
pub(crate) fn android_consume_photo_picker_done() -> bool {
    false
}

#[cfg(not(target_os = "android"))]
pub(crate) fn android_is_paused() -> bool {
    false
}

#[cfg(not(target_os = "android"))]
pub(crate) fn android_refresh_insets_if_dirty() {}

#[cfg(not(target_os = "android"))]
pub fn run_desktop() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([340.0, 700.0]),
        ..Default::default()
    };
    eframe::run_native(
        "RemoteX",
        options,
        Box::new(|cc| Ok(Box::new(ui::RemoteApp::new(cc)))),
    )
}

#[cfg(target_os = "android")]
static ANDROID_APP: std::sync::OnceLock<android_activity::AndroidApp> = std::sync::OnceLock::new();

#[cfg(target_os = "android")]
static LAST_CAN_GO_BACK: AtomicBool = AtomicBool::new(false);

#[cfg(target_os = "android")]
/// Cached `(top_dp << 8) | bottom_dp`, 0 when not yet resolved.
static CACHED_INSETS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

#[cfg(target_os = "android")]
/// Runs `f` with a valid `(JNIEnv, activity, activity_class)` and always releases the
/// local class reference via `DeleteLocalRef` to prevent ART local-ref table overflow.
fn with_activity_jni<T>(
    f: impl FnOnce(*mut jni_sys::JNIEnv, jni_sys::jobject, jni_sys::jclass) -> Option<T>,
) -> Option<T> {
    use std::ffi::c_void;

    let app = ANDROID_APP.get()?;
    let vm = app.vm_as_ptr() as *mut jni_sys::JavaVM;
    let activity = app.activity_as_ptr() as jni_sys::jobject;
    if vm.is_null() || activity.is_null() {
        return None;
    }

    unsafe {
        let mut env: *mut jni_sys::JNIEnv = std::ptr::null_mut();
        let get_env = (**vm).GetEnv?;
        let status = get_env(
            vm,
            &mut env as *mut *mut jni_sys::JNIEnv as *mut *mut c_void,
            jni_sys::JNI_VERSION_1_6 as jni_sys::jint,
        );
        let mut attached = false;
        if status == jni_sys::JNI_EDETACHED {
            let attach = (**vm).AttachCurrentThread?;
            if attach(
                vm,
                &mut env as *mut *mut jni_sys::JNIEnv as *mut *mut c_void,
                std::ptr::null_mut(),
            ) != jni_sys::JNI_OK
            {
                return None;
            }
            attached = true;
        } else if status != jni_sys::JNI_OK {
            return None;
        }

        let cls = ((**env).GetObjectClass?)(env, activity);
        let res = if cls.is_null() {
            None
        } else {
            let out = f(env, activity, cls);
            if let Some(del) = (**env).DeleteLocalRef {
                del(env, cls);
            }
            out
        };

        if attached {
            if let Some(detach) = (**vm).DetachCurrentThread {
                detach(vm);
            }
        }
        res
    }
}

#[cfg(target_os = "android")]
unsafe fn clear_jni_exception(env: *mut jni_sys::JNIEnv) -> bool {
    if let Some(check) = (**env).ExceptionCheck {
        if check(env) != 0 {
            if let Some(clear) = (**env).ExceptionClear {
                clear(env);
            }
            return true;
        }
    }
    false
}

#[cfg(target_os = "android")]
fn call_void_noargs(method: &std::ffi::CStr) -> bool {
    with_activity_jni(|env, activity, cls| unsafe {
        let mid = ((**env).GetMethodID?)(env, cls, method.as_ptr(), c"()V".as_ptr());
        if mid.is_null() {
            clear_jni_exception(env);
            return None;
        }
        ((**env).CallVoidMethod?)(env, activity, mid);
        if clear_jni_exception(env) {
            return None;
        }
        Some(())
    })
    .is_some()
}

#[cfg(target_os = "android")]
fn call_bool_noargs(method: &std::ffi::CStr) -> bool {
    with_activity_jni(|env, activity, cls| unsafe {
        let mid = ((**env).GetMethodID?)(env, cls, method.as_ptr(), c"()Z".as_ptr());
        if mid.is_null() {
            clear_jni_exception(env);
            return None;
        }
        let v = ((**env).CallBooleanMethod?)(env, activity, mid);
        if clear_jni_exception(env) {
            return Some(false);
        }
        Some(v != 0)
    })
    .unwrap_or(false)
}

#[cfg(target_os = "android")]
pub(crate) fn open_cast_settings() {
    let _ = call_void_noargs(c"openCastSettings");
}

#[cfg(target_os = "android")]
pub(crate) fn haptic_tap() {
    if !HAPTICS_ENABLED.load(Ordering::Relaxed) {
        return;
    }
    let _ = call_void_noargs(c"hapticTap");
}

#[cfg(target_os = "android")]
pub(crate) fn android_set_can_go_back(can_go_back: bool) {
    if LAST_CAN_GO_BACK.swap(can_go_back, Ordering::Relaxed) == can_go_back {
        return;
    }
    let _ = with_activity_jni(|env, activity, cls| unsafe {
        let mid = ((**env).GetMethodID?)(env, cls, c"setCanGoBack".as_ptr(), c"(Z)V".as_ptr());
        if mid.is_null() {
            clear_jni_exception(env);
            return None;
        }
        let arg: jni_sys::jboolean = if can_go_back { 1 } else { 0 };
        ((**env).CallVoidMethod?)(env, activity, mid, arg as std::ffi::c_int);
        clear_jni_exception(env);
        Some(())
    });
}

#[cfg(target_os = "android")]
pub(crate) fn android_consume_back() -> bool {
    call_bool_noargs(c"consumeBackPress")
}

#[cfg(target_os = "android")]
pub(crate) fn android_consume_memory_trim() -> bool {
    call_bool_noargs(c"consumeMemoryTrim")
}

#[cfg(target_os = "android")]
pub(crate) fn android_consume_photo_picker_done() -> bool {
    call_bool_noargs(c"consumePhotoPickerDone")
}

#[cfg(target_os = "android")]
pub(crate) fn android_is_paused() -> bool {
    call_bool_noargs(c"isActivityPaused")
}

#[cfg(target_os = "android")]
/// Invalidates cached `WindowInsets` whenever Android's `OnApplyWindowInsetsListener`
/// or `onResume` signals an inset change.
pub(crate) fn android_refresh_insets_if_dirty() {
    if call_bool_noargs(c"consumeInsetsDirty") {
        CACHED_INSETS.store(0, Ordering::Relaxed);
    }
}

#[cfg(target_os = "android")]
/// Queries and caches real top/bottom safe-area insets (in dp) from `TvRemoteActivity`.
pub(crate) fn android_safe_insets() -> Option<(i8, i8)> {
    let cached = CACHED_INSETS.load(Ordering::Relaxed);
    if cached != 0 {
        let top = ((cached >> 8) & 0xff) as i8;
        let bottom = (cached & 0xff) as i8;
        return Some((top, bottom));
    }
    let res = with_activity_jni(|env, activity, cls| unsafe {
        let mid = ((**env).GetMethodID?)(env, cls, c"getSafeInsetsDp".as_ptr(), c"()J".as_ptr());
        if mid.is_null() {
            clear_jni_exception(env);
            return None;
        }
        let packed = ((**env).CallLongMethod?)(env, activity, mid);
        if clear_jni_exception(env) || packed == 0 {
            return None;
        }
        let top = ((packed >> 32) as i64).clamp(14, 120) as i8;
        let bottom = ((packed & 0xffff_ffff) as i64).clamp(14, 120) as i8;
        Some((top, bottom))
    });
    if let Some((top, bottom)) = res {
        let packed = ((top as u32) << 8) | (bottom as u32);
        CACHED_INSETS.store(packed, Ordering::Relaxed);
    }
    res
}

#[cfg(target_os = "android")]
/// Invokes `TvRemoteActivity.pickBackgroundImage()` via JNI.
pub(crate) fn android_pick_image() -> Result<(), String> {
    if call_void_noargs(c"pickBackgroundImage") {
        Ok(())
    } else {
        Err("could not launch Android photo picker".into())
    }
}

#[cfg(target_os = "android")]
#[no_mangle]
fn android_main(app: android_activity::AndroidApp) {
    android_logger::init_once(
        android_logger::Config::default().with_max_level(log::LevelFilter::Info),
    );
    let _ = ANDROID_APP.set(app.clone());

    // Private app storage for the paired credentials, favorites, theme & background
    match app.internal_data_path() {
        Some(dir) => tv::set_data_dir(dir),
        None => log::warn!("Android internal_data_path() returned None; config save may fail"),
    }

    let options = eframe::NativeOptions {
        android_app: Some(app),
        ..Default::default()
    };

    if let Err(e) = eframe::run_native(
        "RemoteX",
        options,
        Box::new(|cc| Ok(Box::new(ui::RemoteApp::new(cc)))),
    ) {
        log::error!("eframe::run_native failed: {e}");
    }
}
