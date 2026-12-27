use messeger_client_core::{Engine, EngineEvent};
use messeger_shared::CallParticipantState;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{ipc::Channel, plugin::PluginHandle, AppHandle, Emitter, Manager, Wry};

struct Permissions(PluginHandle<Wry>);
struct Calls(PluginHandle<Wry>);

pub async fn set_language(app: &AppHandle, language: &str) -> Result<(), String> {
    app.state::<Permissions>()
        .0
        .run_mobile_plugin_async::<()>("setLanguage", json!({"language":language}))
        .await
        .map_err(super::err)
}

pub fn install(builder: tauri::Builder<Wry>) -> tauri::Builder<Wry> {
    builder
        .plugin(
            tauri::plugin::Builder::<Wry>::new("svyaz-permissions")
                .setup(|app, api| {
                    app.manage(Permissions(
                        api.register_android_plugin("app.svyaz.node", "PermissionsPlugin")?,
                    ));
                    Ok(())
                })
                .build(),
        )
        .plugin(
            tauri::plugin::Builder::<Wry>::new("svyaz-calls")
                .setup(|app, api| {
                    app.manage(Calls(
                        api.register_android_plugin("app.svyaz.node", "CallsPlugin")?,
                    ));
                    Ok(())
                })
                .build(),
        )
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    Camera,
    Microphone,
    Notifications,
    FullScreenIntent,
    BatteryOptimization,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Granted,
    Denied,
    PermanentlyDenied,
    Prompt,
    Unsupported,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    camera: Status,
    microphone: Status,
    notifications: Status,
    full_screen_intent: Status,
    battery_optimization: Status,
}

async fn permissions(
    app: AppHandle,
    command: &str,
    kind: Option<Kind>,
) -> Result<Snapshot, String> {
    app.state::<Permissions>()
        .0
        .run_mobile_plugin_async(command, json!({"kind":kind}))
        .await
        .map_err(super::err)
}

#[tauri::command]
pub async fn get_permissions_status(app: AppHandle) -> Result<Snapshot, String> {
    permissions(app, "getPermissionsStatus", None).await
}

#[tauri::command]
pub async fn request_permission(app: AppHandle, kind: Kind) -> Result<Snapshot, String> {
    permissions(app, "requestPermission", Some(kind)).await
}

#[tauri::command]
pub async fn open_permission_settings(app: AppHandle, kind: Kind) -> Result<Snapshot, String> {
    permissions(app, "openPermissionSettings", Some(kind)).await
}

#[tauri::command]
pub async fn take_call_action(app: AppHandle, id: String) -> Result<Value, String> {
    app.state::<Calls>()
        .0
        .run_mobile_plugin_async("takeCallAction", json!({"id":id}))
        .await
        .map_err(super::err)
}

pub async fn sync(app: &AppHandle, engine: Option<&Engine>) {
    let mut payload = json!({"state":"idle", "id":""});
    if let Some((call, me)) = engine.and_then(|e| e.active_call().zip(e.current_user())) {
        let state = match call.state_of(&me.id) {
            Some(CallParticipantState::Ringing) if call.initiator_id != me.id => "incoming",
            Some(CallParticipantState::Joined) => "active",
            _ => "idle",
        };
        // Keep contact details out of lock screen notifications.
        payload = json!({"state":state, "id":call.call_id});
    }
    if app
        .state::<Calls>()
        .0
        .run_mobile_plugin_async::<()>("syncCall", payload)
        .await
        .is_err()
    {
        tracing::warn!("Android call notification update failed");
    }
}

// Dedicated subscriber: WebView timers can freeze on screen lock. Re-read the
// current room after lag, so a dropped end event cannot leave the service alive.
pub fn watch(app: AppHandle, engine: std::sync::Arc<Engine>) {
    use tokio::sync::broadcast::error::RecvError;
    let mut rx = engine.subscribe();
    tauri::async_runtime::spawn(async move {
        // Declining from the keyguard cannot depend on unlocking the WebView.
        let (tx, mut declined) = tokio::sync::mpsc::channel(4);
        let handler = Channel::<String>::new(move |message| {
            if let Ok(id) = message.deserialize::<String>() {
                let _ = tx.try_send(id);
            }
            Ok(())
        });
        if app
            .state::<Calls>()
            .0
            .run_mobile_plugin_async::<()>(
                "registerListener",
                json!({"event":"decline", "handler":handler}),
            )
            .await
            .is_err()
        {
            tracing::warn!("Android call action listener unavailable");
        }
        loop {
            let event = tokio::select! {
                event = rx.recv() => event,
                Some(id) = declined.recv() => {
                    if let Some(call) = engine.active_call().filter(|call| call.call_id == id) {
                        let mine = engine.current_user().and_then(|me| call.state_of(&me.id));
                        if mine == Some(CallParticipantState::Ringing) {
                            let _ = engine.decline_call(&id);
                            let _ = app.emit("engine-event", EngineEvent::CallEnded {
                                call_id: id, chat_id: call.chat_id, reason: "declined".into(),
                            });
                            sync(&app, Some(&engine)).await;
                        }
                    }
                    continue;
                }
            };
            match event {
                Ok(
                    EngineEvent::CallIncoming { .. }
                    | EngineEvent::CallUpdated { .. }
                    | EngineEvent::CallEnded { .. },
                )
                | Err(RecvError::Lagged(_)) => sync(&app, Some(&engine)).await,
                Ok(EngineEvent::SessionRevoked { .. } | EngineEvent::CallError { .. }) => {
                    sync(&app, None).await
                }
                Err(RecvError::Closed) => break,
                _ => {}
            }
        }
    });
}
