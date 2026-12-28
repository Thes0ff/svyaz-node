use super::{blocking, AppState};
use messeger_client_core::engine::developer_feedback::Report;
use messeger_shared::DeveloperFeedbackStatus;
use tauri::State;
use tauri_plugin_dialog::DialogExt;

#[tauri::command]
pub async fn developer_feedback_access(state: State<'_, AppState>) -> Result<bool, String> {
    state
        .engine
        .developer_feedback_access()
        .await
        .map_err(String::from)
}

#[tauri::command]
pub async fn developer_feedback_load_key_file(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<bool, String> {
    let engine = state.engine.clone();
    let epoch = engine.developer_inbox.epoch();
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog().file().pick_file(move |path| {
        let _ = tx.send(path);
    });
    let Some(path) = rx.await.map_err(|_| "invalid_key")? else {
        return Ok(false);
    };
    let path = path.into_path().map_err(|_| "invalid_key")?;
    blocking(move || {
        engine
            .developer_inbox
            .load_file(epoch, &path)
            .map_err(String::from)
    })
    .await?;
    Ok(true)
}

#[tauri::command]
pub fn developer_feedback_clear_key(state: State<'_, AppState>) {
    state.engine.developer_inbox.clear();
}

#[tauri::command]
pub fn developer_feedback_key_status(state: State<'_, AppState>) -> serde_json::Value {
    serde_json::json!({"loaded": state.engine.developer_inbox.loaded()})
}

#[tauri::command]
pub async fn developer_feedback_list(
    state: State<'_, AppState>,
    limit: usize,
    offset: usize,
) -> Result<Vec<Report>, String> {
    state
        .engine
        .developer_feedback_list(limit, offset)
        .await
        .map_err(String::from)
}

#[tauri::command]
pub async fn developer_feedback_set_status(
    state: State<'_, AppState>,
    id: String,
    status: DeveloperFeedbackStatus,
) -> Result<(), String> {
    state
        .engine
        .developer_feedback_update(&id, Some(status))
        .await
        .map_err(String::from)
}

#[tauri::command]
pub async fn developer_feedback_delete(
    state: State<'_, AppState>,
    id: String,
) -> Result<(), String> {
    state
        .engine
        .developer_feedback_update(&id, None)
        .await
        .map_err(String::from)
}
