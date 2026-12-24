//! New versions of the client: `bunker-setup.exe` and `bunker-setup.json` in the folder `updates`.
//! They are looked at each time, so that new ones need no restart.

use crate::media::too_fast;
use crate::{
    AppState,
    accounts::AuthUser,
    error::{ApiError, ApiResult},
};
use axum::Json;
use axum::body::Body;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use bunker_update::Offer;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::fs::File;

const NONE: ApiError = ApiError(StatusCode::NOT_FOUND, "This server has no update.");

pub async fn find(folder: &Path) -> Option<(Offer, File)> {
    let offer = tokio::fs::read(folder.join("bunker-setup.json")).await.ok()?;
    let offer: Offer = serde_json::from_slice(&offer).ok()?;
    let file = File::open(folder.join("bunker-setup.exe")).await.ok()?;
    // One of the two may be from another version
    (file.metadata().await.ok()?.len() == offer.size).then_some((offer, file))
}

pub async fn offer(State(state): State<Arc<AppState>>, _: AuthUser) -> ApiResult<Offer> {
    let folder = state.chat.updates.as_deref().ok_or(NONE)?;
    find(folder).await.map(|(offer, _)| Json(offer)).ok_or(NONE)
}

pub async fn installer(State(state): State<Arc<AppState>>, user: AuthUser) -> Result<Response, ApiError> {
    if !state
        .chat
        .allow(&format!("update:{}", user.id), 10, Duration::from_secs(600))
    {
        return Err(too_fast());
    }
    let folder = state.chat.updates.as_deref().ok_or(NONE)?;
    let (offer, file) = find(folder).await.ok_or(NONE)?;
    let headers = [
        (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
        (header::CONTENT_LENGTH, offer.size.to_string()),
        (
            header::CONTENT_DISPOSITION,
            "attachment; filename=\"bunker-setup.exe\"".to_owned(),
        ),
    ];
    Ok((headers, Body::from_stream(tokio_util::io::ReaderStream::new(file))).into_response())
}
