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
fn with_activity_jni<T>(
    f: impl FnOnce(*mut jni_sys::JNIEnv, jni_sys::jobject) -> Option<T>,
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

        let res = f(env, activity);

        if attached {
            if let Some(detach) = (**vm).DetachCurrentThread {
                detach(vm);
            }
        }
        res
    }
}

#[cfg(target_os = "android")]
pub(crate) fn open_cast_settings() {
    use std::ffi::CStr;
    let _ = with_activity_jni(|env, activity| unsafe {
        let cls = ((**env).GetObjectClass?)(env, activity);
        if cls.is_null() {
            return None;
        }
        let name = CStr::from_bytes_with_nul(b"openCastSettings\0").ok()?;
        let sig = CStr::from_bytes_with_nul(b"()V\0").ok()?;
        let mid = ((**env).GetMethodID?)(env, cls, name.as_ptr(), sig.as_ptr());
        if mid.is_null() {
            if let Some(clear) = (**env).ExceptionClear {
                clear(env);
            }
            return None;
        }
        ((**env).CallVoidMethod?)(env, activity, mid);
        if let Some(check) = (**env).ExceptionCheck {
            if check(env) != 0 {
                if let Some(clear) = (**env).ExceptionClear {
                    clear(env);
                }
            }
        }
        Some(())
    });
}

#[cfg(target_os = "android")]
pub(crate) fn haptic_tap() {
    use std::ffi::CStr;
    if !HAPTICS_ENABLED.load(Ordering::Relaxed) {
        return;
    }
    let _ = with_activity_jni(|env, activity| unsafe {
        let cls = ((**env).GetObjectClass?)(env, activity);
        if cls.is_null() {
            return None;
        }
        let name = CStr::from_bytes_with_nul(b"hapticTap\0").ok()?;
        let sig = CStr::from_bytes_with_nul(b"()V\0").ok()?;
        let mid = ((**env).GetMethodID?)(env, cls, name.as_ptr(), sig.as_ptr());
        if mid.is_null() {
            if let Some(clear) = (**env).ExceptionClear {
                clear(env);
            }
            return None;
        }
        ((**env).CallVoidMethod?)(env, activity, mid);
        if let Some(check) = (**env).ExceptionCheck {
            if check(env) != 0 {
                if let Some(clear) = (**env).ExceptionClear {
                    clear(env);
                }
            }
        }
        Some(())
    });
}

#[cfg(target_os = "android")]
pub(crate) fn android_set_can_go_back(can_go_back: bool) {
    use std::ffi::CStr;
    if LAST_CAN_GO_BACK.swap(can_go_back, Ordering::Relaxed) == can_go_back {
        return;
    }
    let _ = with_activity_jni(|env, activity| unsafe {
        let cls = ((**env).GetObjectClass?)(env, activity);
        if cls.is_null() {
            return None;
        }
        let name = CStr::from_bytes_with_nul(b"setCanGoBack\0").ok()?;
        let sig = CStr::from_bytes_with_nul(b"(Z)V\0").ok()?;
        let mid = ((**env).GetMethodID?)(env, cls, name.as_ptr(), sig.as_ptr());
        if mid.is_null() {
            if let Some(clear) = (**env).ExceptionClear {
                clear(env);
            }
            return None;
        }
        let arg: jni_sys::jboolean = if can_go_back { 1 } else { 0 };
        ((**env).CallVoidMethod?)(env, activity, mid, arg as std::ffi::c_int);
        if let Some(check) = (**env).ExceptionCheck {
            if check(env) != 0 {
                if let Some(clear) = (**env).ExceptionClear {
                    clear(env);
                }
            }
        }
        Some(())
    });
}

#[cfg(target_os = "android")]
pub(crate) fn android_consume_back() -> bool {
    use std::ffi::CStr;
    with_activity_jni(|env, activity| unsafe {
        let cls = ((**env).GetObjectClass?)(env, activity);
        if cls.is_null() {
            return None;
        }
        let name = CStr::from_bytes_with_nul(b"consumeBackPress\0").ok()?;
        let sig = CStr::from_bytes_with_nul(b"()Z\0").ok()?;
        let mid = ((**env).GetMethodID?)(env, cls, name.as_ptr(), sig.as_ptr());
        if mid.is_null() {
            if let Some(clear) = (**env).ExceptionClear {
                clear(env);
            }
            return None;
        }
        let v = ((**env).CallBooleanMethod?)(env, activity, mid);
        if let Some(check) = (**env).ExceptionCheck {
            if check(env) != 0 {
                if let Some(clear) = (**env).ExceptionClear {
                    clear(env);
                }
                return Some(false);
            }
        }
        Some(v != 0)
    })
    .unwrap_or(false)
}

#[cfg(target_os = "android")]
/// Queries real top/bottom safe-area insets (in dp) from `TvRemoteActivity.getSafeInsetsDp()`.
pub(crate) fn android_safe_insets() -> Option<(i8, i8)> {
    use std::ffi::{c_void, CStr};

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

        let res = (|| -> Option<(i8, i8)> {
            let get_cls = (**env).GetObjectClass?;
            let cls = get_cls(env, activity);
            if cls.is_null() {
                return None;
            }
            let get_mid = (**env).GetMethodID?;
            let name = CStr::from_bytes_with_nul(b"getSafeInsetsDp\0").ok()?;
            let sig = CStr::from_bytes_with_nul(b"()J\0").ok()?;
            let mid = get_mid(env, cls, name.as_ptr(), sig.as_ptr());
            if mid.is_null() {
                if let Some(clear) = (**env).ExceptionClear {
                    clear(env);
                }
                return None;
            }
            let call_long = (**env).CallLongMethod?;
            let packed = call_long(env, activity, mid);
            if let Some(check) = (**env).ExceptionCheck {
                if check(env) != 0 {
                    if let Some(clear) = (**env).ExceptionClear {
                        clear(env);
                    }
                    return None;
                }
            }
            if packed == 0 {
                return None;
            }
            let top = ((packed >> 32) as i64).clamp(14, 120) as i8;
            let bottom = ((packed & 0xffff_ffff) as i64).clamp(14, 120) as i8;
            Some((top, bottom))
        })();

        if attached {
            if let Some(detach) = (**vm).DetachCurrentThread {
                detach(vm);
            }
        }
        res
    }
}

#[cfg(target_os = "android")]
/// Invokes `TvRemoteActivity.pickBackgroundImage()` via JNI.
pub(crate) fn android_pick_image() -> Result<(), String> {
    use std::ffi::{c_void, CStr};

    let app = ANDROID_APP.get().ok_or("AndroidApp not initialized")?;
    let vm = app.vm_as_ptr() as *mut jni_sys::JavaVM;
    let activity = app.activity_as_ptr() as jni_sys::jobject;
    if vm.is_null() || activity.is_null() {
        return Err("missing JVM/Activity pointer".into());
    }

    unsafe {
        let mut env: *mut jni_sys::JNIEnv = std::ptr::null_mut();
        let get_env = (**vm).GetEnv.ok_or("missing GetEnv")?;
        let status = get_env(
            vm,
            &mut env as *mut *mut jni_sys::JNIEnv as *mut *mut c_void,
            jni_sys::JNI_VERSION_1_6 as jni_sys::jint,
        );
        let mut attached = false;
        if status == jni_sys::JNI_EDETACHED {
            let attach = (**vm)
                .AttachCurrentThread
                .ok_or("missing AttachCurrentThread")?;
            if attach(
                vm,
                &mut env as *mut *mut jni_sys::JNIEnv as *mut *mut c_void,
                std::ptr::null_mut(),
            ) != jni_sys::JNI_OK
            {
                return Err("AttachCurrentThread failed".into());
            }
            attached = true;
        } else if status != jni_sys::JNI_OK || env.is_null() {
            return Err(format!("GetEnv failed ({status})"));
        }

        let res = (|| -> Result<(), String> {
            let get_cls = (**env).GetObjectClass.ok_or("missing GetObjectClass")?;
            let cls = get_cls(env, activity);
            if cls.is_null() {
                return Err("GetObjectClass returned null".into());
            }
            let get_mid = (**env).GetMethodID.ok_or("missing GetMethodID")?;
            let name = CStr::from_bytes_with_nul(b"pickBackgroundImage\0").unwrap();
            let sig = CStr::from_bytes_with_nul(b"()V\0").unwrap();
            let mid = get_mid(env, cls, name.as_ptr(), sig.as_ptr());
            if mid.is_null() {
                if let Some(clear) = (**env).ExceptionClear {
                    clear(env);
                }
                return Err("pickBackgroundImage method not found".into());
            }
            let call_void = (**env).CallVoidMethod.ok_or("missing CallVoidMethod")?;
            call_void(env, activity, mid);
            if let Some(check) = (**env).ExceptionCheck {
                if check(env) != 0 {
                    if let Some(clear) = (**env).ExceptionClear {
                        clear(env);
                    }
                    return Err("Java exception launching photo picker".into());
                }
            }
            Ok(())
        })();

        if attached {
            if let Some(detach) = (**vm).DetachCurrentThread {
                detach(vm);
            }
        }
        res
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
