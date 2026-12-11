//! M0.3 硬件探测命令。

use tauri::State;

use crate::error::AppResult;
use crate::platform;
use crate::platform::HwInfo;
use crate::state::AppState;

#[tauri::command]
pub async fn hw_probe(state: State<'_, AppState>) -> AppResult<HwInfo> {
    Ok(platform::info(&state.hw))
}
