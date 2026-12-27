//! Android intents for links and downloaded attachments. Only a content URI
//! leaves the app; the attachment itself never crosses back into JavaScript.

use jni::objects::{JClass, JObject, JString, JValue};
use std::path::Path;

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

pub fn open_file(path: &Path, mime: &str) -> Result<(), String> {
    dispatch(path, mime, false)
}

pub fn share_file(path: &Path, mime: &str) -> Result<(), String> {
    dispatch(path, mime, true)
}

fn dispatch(path: &Path, mime: &str, share: bool) -> Result<(), String> {
    let failure = || crate::language::text("Could not open or share the file.").to_owned();
    let context = ndk_context::android_context();
    // SAFETY: wry registers the VM and activity before Tauri dispatches commands.
    let vm = unsafe { jni::JavaVM::from_raw(context.vm().cast()) }.map_err(|_| failure())?;
    let mut env = vm.attach_current_thread().map_err(|_| failure())?;
    let activity = unsafe { JObject::from_raw(context.context().cast()) };
    let error = env
        .with_local_frame(16, |env| -> jni::errors::Result<Option<String>> {
            // FindClass on an attached Rust worker only sees framework classes.
            let loader = env
                .call_method(&activity, "getClassLoader", "()Ljava/lang/ClassLoader;", &[])?
                .l()?;
            let name = env.new_string("app.svyaz.node.DownloadedFiles")?;
            let bridge = env
                .call_method(
                    loader,
                    "loadClass",
                    "(Ljava/lang/String;)Ljava/lang/Class;",
                    &[JValue::Object(&name)],
                )?
                .l()?;
            let path = env.new_string(path.to_string_lossy())?;
            let mime = env.new_string(mime)?;
            let message = env
                .call_static_method(
                    JClass::from(bridge),
                    "dispatch",
                    "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;Z)Ljava/lang/String;",
                    &[
                        JValue::Object(&activity),
                        JValue::Object(&path),
                        JValue::Object(&mime),
                        JValue::Bool(share.into()),
                    ],
                )?
                .l()?;
            if message.is_null() {
                return Ok(None);
            }
            let message = JString::from(message);
            let text = env.get_string(&message)?.into();
            Ok(Some(text))
        })
        .map_err(|_| {
            // A pending exception at thread detach terminates the Android process.
            let _ = env.exception_clear();
            failure()
        })?;
    error.map_or(Ok(()), Err)
}
