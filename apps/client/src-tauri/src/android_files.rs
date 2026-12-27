//! Handing a saved file to another Android app.
//!
//! The attachment itself never crosses back into JavaScript: the downloader has
//! already written plaintext to the app download folder, so opening or sharing
//! only needs a `content://` URI. `FileProvider` is declared in the generated
//! manifest with `<external-path path=".">` and `<files-path path=".">`, which
//! covers the folder `PathPlugin.getDownloadDir` hands us.
//!
//! The whole module is Android-only; the desktop shell uses the OS handler.

use jni::objects::{JObject, JString, JValue};
use jni::JNIEnv;
use std::path::Path;

const FLAG_GRANT_READ_URI_PERMISSION: i32 = 0x0000_0001;
const FLAG_ACTIVITY_NEW_TASK: i32 = 0x1000_0000;

/// Hand an HTTP(S) link to Android without navigating the app WebView.
pub fn open_url(url: &str) -> Result<(), String> {
    let url = tauri::Url::parse(url).map_err(|_| crate::language::text("Invalid link"))?;
    if !matches!(url.scheme(), "http" | "https") || !url.has_host() {
        return Err(crate::language::text("Only HTTP(S) links are allowed").into());
    }
    let context = ndk_context::android_context();
    // SAFETY: wry registers the VM and activity before Tauri dispatches commands.
    let vm = unsafe { jni::JavaVM::from_raw(context.vm().cast()) }.map_err(|e| e.to_string())?;
    let mut env = vm.attach_current_thread().map_err(|e| e.to_string())?;
    let activity = unsafe { JObject::from_raw(context.context().cast()) };
    env.with_local_frame(8, |env| -> jni::errors::Result<()> {
        let link = env.new_string(url.as_str())?;
        let uri = env
            .call_static_method(
                "android/net/Uri",
                "parse",
                "(Ljava/lang/String;)Landroid/net/Uri;",
                &[JValue::Object(&link)],
            )?
            .l()?;
        let action = env.new_string("android.intent.action.VIEW")?;
        let intent = env.new_object(
            "android/content/Intent",
            "(Ljava/lang/String;Landroid/net/Uri;)V",
            &[JValue::Object(&action), JValue::Object(&uri)],
        )?;
        env.call_method(
            &intent,
            "addFlags",
            "(I)Landroid/content/Intent;",
            &[JValue::Int(FLAG_ACTIVITY_NEW_TASK)],
        )?;
        env.call_method(
            &activity,
            "startActivity",
            "(Landroid/content/Intent;)V",
            &[JValue::Object(&intent)],
        )?;
        Ok(())
    })
    .map_err(|_| {
        let _ = env.exception_clear();
        crate::language::text("Could not open link. Check that a browser is installed.").to_owned()
    })
}

/// Open the file with the system default handler (`ACTION_VIEW`).
pub fn open_file(path: &Path, mime: &str) -> Result<(), String> {
    dispatch(path, mime, Launch::View)
}

/// Offer the file through the system share sheet (`ACTION_SEND` chooser).
pub fn share_file(path: &Path, mime: &str) -> Result<(), String> {
    dispatch(path, mime, Launch::Share)
}

#[derive(Clone, Copy)]
enum Launch {
    View,
    Share,
}

fn dispatch(path: &Path, mime: &str, launch: Launch) -> Result<(), String> {
    let context = ndk_context::android_context();
    let vm =
        unsafe { jni::JavaVM::from_raw(context.vm().cast()) }.map_err(|e| format!("JNI: {e}"))?;
    let mut env = vm
        .attach_current_thread()
        .map_err(|e| format!("JNI attach: {e}"))?;
    run(&mut env, path, mime, launch)
}

fn run(env: &mut JNIEnv<'_>, path: &Path, mime: &str, launch: Launch) -> Result<(), String> {
    // SAFETY: wry registers the activity before any Tauri command can run.
    let activity =
        unsafe { JObject::from_raw(ndk_context::android_context().context().cast::<_>()) };

    let package = env
        .call_method(&activity, "getPackageName", "()Ljava/lang/String;", &[])
        .and_then(|value| value.l())
        .map_err(|e| format!("JNI package: {e}"))?;
    let package_name = env
        .get_string(&JString::from(package))
        .map(String::from)
        .map_err(|e| format!("JNI package name: {e}"))?;

    let path_string = env
        .new_string(path.to_string_lossy())
        .map_err(|e| format!("JNI path: {e}"))?;
    let file = env
        .new_object(
            "java/io/File",
            "(Ljava/lang/String;)V",
            &[JValue::Object(&path_string)],
        )
        .map_err(|e| format!("JNI file: {e}"))?;
    let authority = env
        .new_string(format!("{package_name}.fileprovider"))
        .map_err(|e| format!("JNI authority: {e}"))?;
    let uri = env
        .call_static_method(
            "androidx/core/content/FileProvider",
            "getUriForFile",
            "(Landroid/content/Context;Ljava/lang/String;Ljava/io/File;)Landroid/net/Uri;",
            &[
                JValue::Object(&activity),
                JValue::Object(&authority),
                JValue::Object(&file),
            ],
        )
        .and_then(|value| value.l())
        .map_err(|e| format!("JNI content uri: {e}"))?;

    let intent = env
        .new_object("android/content/Intent", "()V", &[])
        .map_err(|e| format!("JNI intent: {e}"))?;
    let mime_string = env.new_string(mime).map_err(|e| format!("JNI mime: {e}"))?;
    match launch {
        Launch::View => {
            let action = env
                .new_string("android.intent.action.VIEW")
                .map_err(|e| format!("JNI action: {e}"))?;
            env.call_method(
                &intent,
                "setAction",
                "(Ljava/lang/String;)Landroid/content/Intent;",
                &[JValue::Object(&action)],
            )
            .map_err(|e| format!("JNI setAction: {e}"))?;
            env.call_method(
                &intent,
                "setDataAndType",
                "(Landroid/net/Uri;Ljava/lang/String;)Landroid/content/Intent;",
                &[JValue::Object(&uri), JValue::Object(&mime_string)],
            )
            .map_err(|e| format!("JNI setDataAndType: {e}"))?;
        }
        Launch::Share => {
            let action = env
                .new_string("android.intent.action.SEND")
                .map_err(|e| format!("JNI action: {e}"))?;
            env.call_method(
                &intent,
                "setAction",
                "(Ljava/lang/String;)Landroid/content/Intent;",
                &[JValue::Object(&action)],
            )
            .map_err(|e| format!("JNI setAction: {e}"))?;
            env.call_method(
                &intent,
                "setType",
                "(Ljava/lang/String;)Landroid/content/Intent;",
                &[JValue::Object(&mime_string)],
            )
            .map_err(|e| format!("JNI setType: {e}"))?;
            let extra = env
                .new_string("android.intent.extra.STREAM")
                .map_err(|e| format!("JNI extra: {e}"))?;
            env.call_method(
                &intent,
                "putExtra",
                "(Ljava/lang/String;Landroid/os/Parcelable;)Landroid/content/Intent;",
                &[JValue::Object(&extra), JValue::Object(&uri)],
            )
            .map_err(|e| format!("JNI putExtra: {e}"))?;
        }
    }
    env.call_method(
        &intent,
        "addFlags",
        "(I)Landroid/content/Intent;",
        &[JValue::Int(
            FLAG_GRANT_READ_URI_PERMISSION | FLAG_ACTIVITY_NEW_TASK,
        )],
    )
    .map_err(|e| format!("JNI addFlags: {e}"))?;

    let launch_intent = match launch {
        Launch::View => intent,
        Launch::Share => {
            let title = env
                .new_string(crate::language::text("Open with"))
                .map_err(|e| format!("JNI chooser title: {e}"))?;
            env.call_static_method(
                "android/content/Intent",
                "createChooser",
                "(Landroid/content/Intent;Ljava/lang/CharSequence;)Landroid/content/Intent;",
                &[JValue::Object(&intent), JValue::Object(&title)],
            )
            .and_then(|value| value.l())
            .map_err(|e| format!("JNI chooser: {e}"))?
        }
    };
    env.call_method(
        &activity,
        "startActivity",
        "(Landroid/content/Intent;)V",
        &[JValue::Object(&launch_intent)],
    )
    .map_err(|e| format!("JNI startActivity: {e}"))?;
    Ok(())
}
