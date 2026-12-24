use crate::server::{ApiError, ApiResult};
use axum::{
    extract::Path,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use sha2::{Digest, Sha256};
fn bytes(path: &str) -> Option<&'static [u8]> {
    include!(concat!(env!("OUT_DIR"), "/assets.rs"))
}
pub async fn index(h: HeaderMap) -> ApiResult<Response> {
    asset(Path("index.html".into()), h).await
}
pub async fn asset(Path(path): Path<String>, h: HeaderMap) -> ApiResult<Response> {
    let body = bytes(&path).ok_or(ApiError(StatusCode::NOT_FOUND, "资源不存在"))?;
    let etag = format!("\"{:x}\"", Sha256::digest(body));
    let headers = [
        (header::ETAG, etag.as_str()),
        (header::CACHE_CONTROL, "public, no-cache"),
        (
            header::CONTENT_TYPE,
            mime_guess::from_path(&path)
                .first_raw()
                .unwrap_or("application/octet-stream"),
        ),
    ];
    if h.get(header::IF_NONE_MATCH)
        .is_some_and(|v| v == etag.as_str())
    {
        return Ok((StatusCode::NOT_MODIFIED, headers).into_response());
    }
    Ok((headers, body).into_response())
}
