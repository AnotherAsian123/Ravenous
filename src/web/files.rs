//! Downloaded files, as they are and as small copies.

use std::{io, path::PathBuf, sync::Arc};

use axum::{
    extract::{Path, Request, State},
    http::{HeaderValue, StatusCode, header},
    response::IntoResponse,
};
use tower_http::services::ServeFile;

use super::Reply;
use crate::App;

type Ctx = State<Arc<App>>;

/// A post's file never changes, so a browser that has it need not ask again.
const FOR_GOOD: HeaderValue = HeaderValue::from_static("private, max-age=31536000, immutable");

pub async fn original(
    State(app): Ctx,
    Path((id, idx)): Path<(String, i64)>,
    request: Request,
) -> Reply {
    match app.db.saved_file(id, idx).await? {
        Some((_, path)) => send(path, request).await,
        None => missing(),
    }
}

pub async fn small(
    State(app): Ctx,
    Path((id, idx)): Path<(String, i64)>,
    request: Request,
) -> Reply {
    let Some((kind, path)) = app.db.saved_file(id.clone(), idx).await? else {
        return missing();
    };
    match app.thumbs.of(&id, idx, &kind, &path).await {
        Ok(copy) => send(copy, request).await,
        Err(e) => {
            log::warn!("Preview of {id}_{idx} failed: {e:?}");
            // a photo can stand in for its own copy, a video cannot
            if kind == "photo" { send(path, request).await } else { missing() }
        }
    }
}

fn missing() -> Reply {
    Ok(StatusCode::NOT_FOUND.into_response())
}

/// Sends a file, or the part of it that was asked for.
async fn send(path: PathBuf, request: Request) -> Reply {
    match ServeFile::new(&path).try_call(request).await {
        Ok(response) => {
            let mut response = response.into_response();
            response.headers_mut().insert(header::CACHE_CONTROL, FOR_GOOD);
            Ok(response)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            log::warn!("{} is not on the disk any more", path.display());
            missing()
        }
        Err(e) => Err(e.into()),
    }
}
