//! Static files, built into the program, and cached digest thumbnails.

use std::{
    hash::{DefaultHasher, Hash, Hasher},
    sync::{Arc, LazyLock},
};

use axum::{
    body::Bytes,
    extract::{Path, RawQuery, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};

use crate::App;

/// (path below /static, media type, contents)
macro_rules! embed {
    ($($path:literal: $kind:literal,)*) => {
        &[$(($path, $kind, include_bytes!(concat!("../../app/static/", $path)))),*]
    };
}

static ASSETS: &[(&str, &str, &[u8])] = embed! {
    "css/app.css": "text/css; charset=utf-8",
    "icons/icon-192.png": "image/png",
    "icons/icon-512.png": "image/png",
    "icons/ravenous.svg": "image/svg+xml",
    "js/alpine.min.js": "text/javascript; charset=utf-8",
    "js/app.js": "text/javascript; charset=utf-8",
    "js/gallery.js": "text/javascript; charset=utf-8",
    "js/htmx.min.js": "text/javascript; charset=utf-8",
    "js/idiomorph-ext.min.js": "text/javascript; charset=utf-8",
    "js/sw.js": "text/javascript; charset=utf-8",
    "manifest.webmanifest": "application/manifest+json",
};

/// Changes whenever any file does. Pages append it to static URLs, so browsers
/// keep files for good yet pick up new ones right after a container update.
pub fn stamp() -> &'static str {
    static STAMP: LazyLock<String> = LazyLock::new(|| {
        let mut hasher = DefaultHasher::new();
        ASSETS.hash(&mut hasher);
        format!("{:x}", hasher.finish())
    });
    &STAMP
}

const FOR_GOOD: &str = "public, max-age=31536000, immutable";

pub async fn serve(
    Path(path): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let Some((_, kind, bytes)) = ASSETS.iter().find(|(name, ..)| *name == path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let etag = format!("\"{}\"", stamp());
    if headers.get(header::IF_NONE_MATCH).is_some_and(|known| known.as_bytes() == etag.as_bytes()) {
        return StatusCode::NOT_MODIFIED.into_response();
    }
    let stamped = query.is_some_and(|q| q == format!("v={}", stamp()));
    let caching = if stamped { FOR_GOOD } else { "no-cache" };
    (
        [(header::CONTENT_TYPE, *kind), (header::CACHE_CONTROL, caching), (header::ETAG, &etag)],
        Bytes::from_static(bytes),
    )
        .into_response()
}

pub async fn thumbnail(State(app): State<Arc<App>>, Path(name): Path<String>) -> Response {
    let inside = !name.starts_with('.') && !name.contains(['/', '\\']);
    match tokio::fs::read(app.settings.thumbs_dir().join(&name)).await {
        Ok(image) if inside => {
            ([(header::CONTENT_TYPE, "image/jpeg"), (header::CACHE_CONTROL, FOR_GOOD)], image)
                .into_response()
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}
