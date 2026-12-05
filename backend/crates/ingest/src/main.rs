//! Ingest API: receives batched, protobuf-encoded GPS telemetry from driver apps
//! and writes it durably to NATS JetStream. It does no heavy work itself, so a
//! single small instance can accept a very large number of uploads per second.
//!
//! Endpoints:
//!   POST /v1/devices/register   {"device_id": "..."} -> {"token": "..."}
//!   POST /v1/telemetry          TelemetryBatch (protobuf, optional gzip), Bearer token
//!   GET  /health

use anyhow::Result;
use async_nats::jetstream::{self, stream};
use axum::{
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use bytes::Bytes;
use hmac::{Hmac, Mac};
use prost::Message;
use rp_common::{env_or, env_parse, in_ghana, STREAM_TELEMETRY, SUBJECT_TELEMETRY, TELEMETRY_SHARDS};
use rp_proto::TelemetryBatch;
use serde::Deserialize;
use serde_json::json;
use sha2::Sha256;
use std::{io::Read, sync::Arc, time::Duration};
use tracing::{info, warn};

type HmacSha256 = Hmac<Sha256>;

const MAX_BODY: usize = 1 << 20; // 1 MiB on the wire
const MAX_DECODED: u64 = 4 << 20; // 4 MiB after gzip (guards against zip bombs)
const MAX_FIXES: usize = 2000;

struct AppState {
    js: jetstream::Context,
    secret: Vec<u8>,
    max_age_ms: i64,
}

#[derive(Debug)]
enum ApiError {
    BadRequest(&'static str),
    Unauthorized,
    Unavailable,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> axum::response::Response {
        let (code, msg) = match self {
            ApiError::BadRequest(m) => (StatusCode::BAD_REQUEST, m),
            ApiError::Unauthorized => (StatusCode::UNAUTHORIZED, "invalid or missing device token"),
            ApiError::Unavailable => (StatusCode::SERVICE_UNAVAILABLE, "temporarily unavailable, retry later"),
        };
        (code, Json(json!({ "error": msg }))).into_response()
    }
}

fn device_token(secret: &[u8], device_id: &str) -> String {
    let mut mac = HmacSha256::new_from_slice(secret).expect("hmac key");
    mac.update(device_id.as_bytes());
    hex::encode(&mac.finalize().into_bytes()[..20])
}

fn verify_token(secret: &[u8], device_id: &str, token: &str) -> bool {
    let Ok(raw) = hex::decode(token) else { return false };
    let mut mac = HmacSha256::new_from_slice(secret).expect("hmac key");
    mac.update(device_id.as_bytes());
    raw.len() == 20 && mac.verify_truncated_left(&raw).is_ok()
}

fn valid_id(s: &str) -> bool {
    (8..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

#[derive(Deserialize)]
struct RegisterReq {
    device_id: String,
}

/// Issues a token bound to the device id. Stateless: the token is an HMAC, so
/// verifying uploads needs no database lookup.
async fn register(State(st): State<Arc<AppState>>, Json(req): Json<RegisterReq>) -> Result<impl IntoResponse, ApiError> {
    if !valid_id(&req.device_id) {
        return Err(ApiError::BadRequest("device_id must be 8-64 letters, digits, '-' or '_'"));
    }
    Ok(Json(json!({ "token": device_token(&st.secret, &req.device_id) })))
}

async fn telemetry(State(st): State<Arc<AppState>>, headers: HeaderMap, body: Bytes) -> Result<impl IntoResponse, ApiError> {
    // Decompress if needed.
    let gz = headers
        .get("content-encoding")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("gzip"));
    let raw: Bytes = if gz {
        let mut out = Vec::with_capacity(body.len() * 4);
        flate2::read::GzDecoder::new(&body[..])
            .take(MAX_DECODED)
            .read_to_end(&mut out)
            .map_err(|_| ApiError::BadRequest("invalid gzip body"))?;
        out.into()
    } else {
        body
    };

    let batch = TelemetryBatch::decode(&raw[..]).map_err(|_| ApiError::BadRequest("invalid protobuf"))?;
    if !valid_id(&batch.device_id) || !valid_id(&batch.trip_id) {
        return Err(ApiError::BadRequest("invalid device_id or trip_id"));
    }

    let token = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or(ApiError::Unauthorized)?;
    if !verify_token(&st.secret, &batch.device_id, token) {
        return Err(ApiError::Unauthorized);
    }

    if batch.fixes.is_empty() && !batch.trip_end {
        return Err(ApiError::BadRequest("no fixes"));
    }
    if batch.fixes.len() > MAX_FIXES {
        return Err(ApiError::BadRequest("too many fixes in one batch"));
    }
    if !batch.fixes.is_empty() {
        let now = chrono::Utc::now().timestamp_millis();
        let fixes = batch.abs_fixes();
        let (first, last) = (fixes[0].t_ms, fixes[fixes.len() - 1].t_ms);
        if first < now - st.max_age_ms || last > now + 5 * 60_000 {
            return Err(ApiError::BadRequest("timestamps out of range"));
        }
        if !fixes.iter().any(|f| in_ghana(f.lat, f.lon)) {
            return Err(ApiError::BadRequest("no fixes inside Ghana"));
        }
    }

    // Shard by trip so one trip is always handled by the same processor.
    let shard = xxhash_rust::xxh3::xxh3_64(batch.trip_id.as_bytes()) % TELEMETRY_SHARDS;
    let mut hdrs = async_nats::HeaderMap::new();
    // JetStream drops duplicates with the same id (phone retries after a timeout).
    hdrs.insert("Nats-Msg-Id", format!("{}:{}:{}", batch.device_id, batch.trip_id, batch.seq).as_str());
    let ack = st
        .js
        .publish_with_headers(format!("{SUBJECT_TELEMETRY}.{shard}"), hdrs, raw)
        .await
        .map_err(|e| {
            warn!(error = %e, "publish failed");
            ApiError::Unavailable
        })?;
    ack.await.map_err(|e| {
        warn!(error = %e, "publish not acknowledged");
        ApiError::Unavailable
    })?;

    Ok((StatusCode::ACCEPTED, Json(json!({ "accepted": batch.fixes.len() }))))
}

#[tokio::main]
async fn main() -> Result<()> {
    rp_common::init_tracing();
    let nats_url = env_or("NATS_URL", "nats://localhost:4222");
    let bind = env_or("BIND", "0.0.0.0:8080");
    let secret = env_or("DEVICE_TOKEN_SECRET", "dev-only-change-me").into_bytes();
    let max_age_ms = env_parse::<i64>("MAX_FIX_AGE_HOURS", 24) * 3_600_000;

    let nc = async_nats::ConnectOptions::new()
        .retry_on_initial_connect()
        .connect(&nats_url)
        .await?;
    let js = jetstream::new(nc);
    js.get_or_create_stream(stream::Config {
        name: STREAM_TELEMETRY.into(),
        subjects: vec![format!("{SUBJECT_TELEMETRY}.>")],
        storage: stream::StorageType::File,
        max_age: Duration::from_secs(24 * 3600),
        duplicate_window: Duration::from_secs(10 * 60),
        ..Default::default()
    })
    .await?;

    let state = Arc::new(AppState { js, secret, max_age_ms });
    let app = Router::new()
        .route("/health", get(|| async { "ok" }))
        .route("/v1/devices/register", post(register))
        .route("/v1/telemetry", post(telemetry))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(&bind).await?;
    info!(%bind, "ingest listening");
    axum::serve(listener, app).with_graceful_shutdown(shutdown()).await?;
    Ok(())
}

async fn shutdown() {
    let _ = tokio::signal::ctrl_c().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_roundtrip() {
        let t = device_token(b"k", "device-123456");
        assert!(verify_token(b"k", "device-123456", &t));
        assert!(!verify_token(b"k", "device-999999", &t));
        assert!(!verify_token(b"other", "device-123456", &t));
        assert!(!verify_token(b"k", "device-123456", &t[..10]));
    }
}
