//! Only control and status cross the WebView boundary. The native pump survives
//! a hidden WebView and is created only after explicit Android permission.
use serde::{Deserialize, Serialize};

#[derive(Clone, Serialize, Deserialize)]
pub struct Status {
    state: String,
    peers: usize,
}

impl Status {
    fn new(state: &str) -> Self {
        Self {
            state: state.into(),
            peers: 0,
        }
    }
}

#[tauri::command]
pub async fn ble_status(app: tauri::AppHandle) -> Status {
    #[cfg(target_os = "android")]
    {
        android::status(&app).await
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = app;
        Status::new("unsupported")
    }
}

#[tauri::command]
pub async fn ble_set_enabled(app: tauri::AppHandle, enabled: bool) -> Result<Status, String> {
    #[cfg(target_os = "android")]
    {
        android::set(app, enabled).await
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = (app, enabled);
        Ok(Status::new("unsupported"))
    }
}

#[cfg(any(target_os = "android", test))]
fn exchange_ms(peers: usize, incoming: bool, queued: bool) -> u64 {
    if peers == 0 && !incoming && !queued {
        2_000
    } else {
        750
    }
}

#[test]
fn exchange_slows_only_when_idle() {
    assert_eq!(exchange_ms(0, false, false), 2_000);
    assert_eq!(exchange_ms(1, false, false), 750);
    assert_eq!(exchange_ms(0, true, false), 750);
    assert_eq!(exchange_ms(0, false, true), 750);
}

#[cfg(target_os = "android")]
pub mod android {
    use super::*;
    use crate::{blocking, AppState};
    use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
    use messeger_client_core::engine::ble::BleTransport;
    use serde_json::{json, Value};
    use tauri::{plugin::PluginHandle, AppHandle, Manager, Wry};
    use tokio::sync::Mutex;

    struct Radio {
        plugin: PluginHandle<Wry>,
        session: Mutex<(u64, Status)>,
    }
    #[derive(Deserialize)]
    struct Snapshot {
        #[serde(flatten)]
        status: Status,
        frames: Vec<String>,
    }
    impl Status {
        fn active(&self) -> bool {
            matches!(self.state.as_str(), "connected" | "scanning")
        }
    }
    impl Radio {
        async fn call(&self, name: &str, args: Value) -> Snapshot {
            self.plugin
                .run_mobile_plugin_async(name, args)
                .await
                .unwrap_or_else(|_| Snapshot {
                    status: Status::new("error"),
                    frames: vec![],
                })
        }
    }
    pub fn install(builder: tauri::Builder<Wry>) -> tauri::Builder<Wry> {
        builder.plugin(
            tauri::plugin::Builder::<Wry>::new("svyaz-ble")
                .setup(|app, api| {
                    app.manage(Radio {
                        plugin: api.register_android_plugin("app.svyaz.node", "BlePlugin")?,
                        session: Mutex::new((0, Status::new("disabled"))),
                    });
                    Ok(())
                })
                .build(),
        )
    }
    pub async fn status(app: &AppHandle) -> Status {
        app.state::<Radio>().session.lock().await.1.clone()
    }
    pub async fn set(app: AppHandle, enabled: bool) -> Result<Status, String> {
        let radio = app.state::<Radio>();
        let mut session = radio.session.lock().await;
        if enabled && session.1.active() {
            return Ok(session.1.clone());
        }
        session.0 += 1;
        let engine = app.state::<AppState>().engine.clone();
        let command = if enabled { "start" } else { "stop" };
        session.1 = radio.call(command, json!({})).await.status;
        if enabled && session.1.active() {
            if let Err(e) = blocking(move || engine.ble_start().map_err(crate::err)).await {
                radio.call("stop", json!({})).await;
                session.1 = Status::new("disabled");
                return Err(e);
            }
            tauri::async_runtime::spawn(pump(app.clone(), session.0));
        } else {
            blocking(move || {
                engine.ble_stop();
                Ok(())
            })
            .await?;
        }
        Ok(session.1.clone())
    }
    async fn pump(app: AppHandle, epoch: u64) {
        let radio = app.state::<Radio>();
        let mut frames = Vec::<String>::new();
        let mut previous = Vec::new();
        loop {
            let mut session = radio.session.lock().await;
            if session.0 != epoch {
                return;
            }
            let engine = app.state::<AppState>().engine.clone();
            let batch = blocking(move || {
                let values = frames
                    .into_iter()
                    .take(512)
                    .filter_map(|s| B64.decode(s).ok())
                    .collect();
                Ok(engine.ble_exchange(values))
            })
            .await;
            let Ok(Some(packets)) = batch else {
                stop_radio(&app, &radio).await;
                session.1 = Status::new("disabled");
                return;
            };
            let args = if previous == packets {
                json!({})
            } else {
                let encoded = packets.iter().map(|p| B64.encode(p)).collect::<Vec<_>>();
                previous = packets;
                json!({"packets":encoded})
            };
            let snapshot = radio.call("exchange", args).await;
            session.1 = snapshot.status;
            if !session.1.active() {
                stop_radio(&app, &radio).await;
                return;
            }
            frames = snapshot.frames;
            let delay = exchange_ms(session.1.peers, !frames.is_empty(), !previous.is_empty());
            drop(session);
            tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
        }
    }

    async fn stop_radio(app: &AppHandle, radio: &Radio) {
        radio.call("stop", json!({})).await;
        let engine = app.state::<AppState>().engine.clone();
        let _ = blocking(move || {
            engine.ble_stop();
            Ok(())
        })
        .await;
    }
}
