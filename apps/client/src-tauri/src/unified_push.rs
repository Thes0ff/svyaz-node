use crate::{blocking, err, AppState};
use messeger_client_core::{Engine, EngineEvent};
use serde_json::{json, Value};
use std::sync::Arc;
use tauri::{ipc::Channel, plugin::PluginHandle, AppHandle, Manager, Wry};
use tokio::sync::Mutex;

struct Push(PluginHandle<Wry>, Mutex<()>);

pub fn install(builder: tauri::Builder<Wry>) -> tauri::Builder<Wry> {
    builder.plugin(
        tauri::plugin::Builder::<Wry>::new("svyaz-push")
            .setup(|app, api| {
                app.manage(Push(
                    api.register_android_plugin("app.svyaz.node", "UnifiedPushPlugin")?,
                    Mutex::new(()),
                ));
                Ok(())
            })
            .build(),
    )
}

async fn owner(engine: Arc<Engine>) -> Result<String, String> {
    blocking(move || engine.push_owner().map_err(err)).await
}

impl Push {
    async fn call(&self, owner: &str, mut args: Value) -> Result<Value, String> {
        args["owner"] = owner.into();
        self.0
            .run_mobile_plugin_async("control", args)
            .await
            .map_err(|_| crate::language::text("UnifiedPush registration failed").to_owned())
    }

    // Serialize writes so a slow previous upload cannot undo a rotation or disable.
    async fn publish(&self, engine: &Engine, owner: &str) -> Result<(), String> {
        let _guard = self.1.lock().await;
        let mut pending = self.call(owner, json!({"action":"pending"})).await?;
        let Some(revision) = pending["revision"].as_str().map(str::to_owned) else {
            return Ok(());
        };
        let data = pending.get_mut("subscription").map(Value::take);
        let result = engine.update_unified_push(owner, data).await;
        self.call(
            owner,
            json!({"action":"ack", "revision":revision, "ok":result.is_ok()}),
        )
        .await?;
        result.map_err(|_| crate::language::text("Could not update subscription on node").into())
    }
}

pub async fn forget(app: &AppHandle) {
    if let Ok(id) = owner(app.state::<AppState>().engine.clone()).await {
        let _ = app
            .state::<Push>()
            .call(&id, json!({"action":"disable"}))
            .await;
    }
}

#[tauri::command]
pub async fn unified_push(
    app: AppHandle,
    action: String,
    distributor: Option<String>,
) -> Result<Value, String> {
    let engine = app.state::<AppState>().engine.clone();
    let id = owner(engine.clone()).await?;
    let push = app.state::<Push>();
    match action.as_str() {
        "enable" => {
            let vapid = engine.unified_push_key().await.map_err(err)?;
            push.call(&id, json!({"action":"enable", "distributor":distributor.unwrap_or_default(), "vapid":vapid})).await?;
            let _ = push.publish(&engine, &id).await;
        }
        "disable" => {
            push.call(&id, json!({"action":"disable"})).await?;
            push.publish(&engine, &id).await?;
        }
        "sendTestPush" => engine.test_unified_push().await.map_err(err)?,
        "getStatus" | "listDistributors" => (),
        _ => return Err(crate::language::text("Unknown UnifiedPush command").into()),
    }
    push.call(&id, json!({"action":"status"})).await
}

pub fn watch(app: AppHandle, engine: Arc<Engine>) {
    let mut events = engine.subscribe();
    tauri::async_runtime::spawn(async move {
        let push = app.state::<Push>();
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let handler = Channel::<String>::new(move |message| {
            if let Ok(event) = message.deserialize::<String>() {
                let _ = tx.try_send(event);
            }
            Ok(())
        });
        if push
            .0
            .run_mobile_plugin_async::<()>(
                "registerListener",
                json!({"event":"push", "handler":handler}),
            )
            .await
            .is_err()
        {
            tracing::warn!("UnifiedPush listener unavailable");
        }
        loop {
            let wake = tokio::select! {
                Some(event) = rx.recv() => event == "wake",
                event = events.recv() => match event {
                    Ok(EngineEvent::Connection { online: true }) => false,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    _ => continue,
                }
            };
            if let Ok(id) = owner(engine.clone()).await {
                if wake {
                    let _ = engine.sync_all().await;
                }
                let _ = push.publish(&engine, &id).await;
            }
        }
    });
}
