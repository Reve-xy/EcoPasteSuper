use tauri::{AppHandle, State};

use crate::core::Result;
use crate::device_transfer::{
    DeviceTransfer, Pairing, PeerInput, Preferences, TransferActivity, View,
};
use crate::i18n::current_language;

#[tauri::command]
pub async fn get_device_transfer(app: AppHandle, state: State<'_, DeviceTransfer>) -> Result<View> {
    Ok(state.view(&app).await)
}

#[tauri::command]
pub async fn save_device_transfer_preferences(
    app: AppHandle,
    state: State<'_, DeviceTransfer>,
    preferences: Preferences,
) -> Result<View> {
    state
        .save_preferences(&app, preferences)
        .await
        .map_err(|error| error.localized(current_language(&app)))?;
    Ok(state.view(&app).await)
}

#[tauri::command]
pub async fn save_device_transfer_peer(
    app: AppHandle,
    state: State<'_, DeviceTransfer>,
    input: PeerInput,
) -> Result<View> {
    state
        .save_peer(&app, input)
        .await
        .map_err(|error| error.localized(current_language(&app)))?;
    Ok(state.view(&app).await)
}

#[tauri::command]
pub async fn remove_device_transfer_peer(
    app: AppHandle,
    state: State<'_, DeviceTransfer>,
    id: String,
) -> Result<View> {
    state
        .remove_peer(&app, &id)
        .await
        .map_err(|error| error.localized(current_language(&app)))?;
    Ok(state.view(&app).await)
}

#[tauri::command]
pub async fn copy_device_transfer_details(
    app: AppHandle,
    state: State<'_, DeviceTransfer>,
    token: bool,
    pairing: Option<bool>,
) -> Result<()> {
    state
        .copy_address(&app, token, pairing.unwrap_or_default())
        .await
        .map_err(|error| error.localized(current_language(&app)))
}

#[tauri::command]
pub fn parse_device_transfer_pairing(app: AppHandle, text: String) -> Result<Pairing> {
    Pairing::parse(&text).map_err(|error| error.localized(current_language(&app)))
}

#[tauri::command]
pub async fn check_device_transfer_item(
    app: AppHandle,
    state: State<'_, DeviceTransfer>,
    item_id: String,
) -> Result<()> {
    state
        .check_item(&app, &item_id)
        .await
        .map_err(|error| error.localized(current_language(&app)))
}

#[tauri::command]
pub async fn retry_device_transfer(
    app: AppHandle,
    state: State<'_, DeviceTransfer>,
    id: String,
) -> Result<TransferActivity> {
    state
        .retry_failure(&app, &id)
        .await
        .map_err(|error| error.localized(current_language(&app)))
}

#[tauri::command]
pub fn open_device_transfer_files(app: AppHandle) -> Result<()> {
    crate::device_transfer::open_received_files(&app)
        .map_err(|error| error.localized(current_language(&app)))
}

#[tauri::command]
pub async fn send_device_transfer(
    app: AppHandle,
    state: State<'_, DeviceTransfer>,
    peer_id: String,
    item_id: Option<String>,
) -> Result<TransferActivity> {
    state
        .send_to(&app, &peer_id, item_id.as_deref())
        .await
        .map_err(|error| error.localized(current_language(&app)))
}
