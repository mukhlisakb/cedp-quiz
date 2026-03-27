use axum::{
    extract::State,
    http::StatusCode,
    response::Json,
    routing::{get, post},
    Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    env,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::time::timeout;
use tracing::{error, info, warn};

#[derive(Clone)]
struct AppState {
    leaked_chunks: Arc<Mutex<Vec<Vec<u8>>>>,
    active_queries: Arc<Mutex<u32>>,
    leak_threshold_bytes: usize,
    query_timeout_ms: u64,
    max_concurrent_queries: u32,
}

impl AppState {
    fn new() -> Self {
        let leak_threshold_mb: usize = env::var("LEAK_THRESHOLD_MB")
            .unwrap_or_else(|_| "100".to_string())
            .parse()
            .unwrap_or(100);

        let query_timeout_ms: u64 = env::var("QUERY_TIMEOUT_MS")
            .unwrap_or_else(|_| "500".to_string())
            .parse()
            .unwrap_or(500);

        let max_concurrent_queries: u32 = env::var("MAX_CONCURRENT_QUERIES")
            .unwrap_or_else(|_| "5".to_string())
            .parse()
            .unwrap_or(5);

        AppState {
            leaked_chunks: Arc::new(Mutex::new(Vec::new())),
            active_queries: Arc::new(Mutex::new(0)),
            leak_threshold_bytes: leak_threshold_mb * 1024 * 1024,
            query_timeout_ms,
            max_concurrent_queries,
        }
    }


    fn total_leaked_bytes(&self) -> usize {
        let lock = self.leaked_chunks.lock().unwrap();
        lock.iter().map(|v| v.len()).sum()
    }

 
    fn is_memory_critical(&self) -> bool {
        self.total_leaked_bytes() >= self.leak_threshold_bytes
    }
}


fn internal_error(reason: &str, detail: &str) -> (StatusCode, Json<Value>) {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({
            "error": "Internal Server Error",
            "reason": reason,
            "detail": detail,
        })),
    )
}


async fn health_handler() -> Json<Value> {
    Json(json!({ "status": "ok", "service": "rust-stress-sim" }))
}

async fn status_handler(State(state): State<AppState>) -> Json<Value> {
    let leaked_bytes = state.total_leaked_bytes();
    let active = *state.active_queries.lock().unwrap();

    Json(json!({
        "leaked_bytes":       leaked_bytes,
        "leaked_mb":          leaked_bytes / 1024 / 1024,
        "threshold_bytes":    state.leak_threshold_bytes,
        "threshold_mb":       state.leak_threshold_bytes / 1024 / 1024,
        "memory_critical":    state.is_memory_critical(),
        "active_queries":     active,
        "max_queries":        state.max_concurrent_queries,
        "query_timeout_ms":   state.query_timeout_ms,
    }))
}


#[derive(Deserialize)]
struct LeakRequest {
    size_kb: Option<usize>,
}

async fn leak_handler(
    State(state): State<AppState>,
    body: Option<Json<LeakRequest>>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if state.is_memory_critical() {
        let leaked_mb = state.total_leaked_bytes() / 1024 / 1024;
        error!(
            leaked_mb,
            "Memory leak threshold exceeded – returning 500"
        );
        return Err(internal_error(
            "memory_leak_threshold_exceeded",
            &format!(
                "Server has leaked {}MB which exceeds the {}MB threshold. \
                 The process is critically low on memory.",
                leaked_mb,
                state.leak_threshold_bytes / 1024 / 1024
            ),
        ));
    }

    let size_kb = body
        .and_then(|b| b.size_kb)
        .unwrap_or(512);

    let size_bytes = size_kb.min(16_384) * 1024; 

    let chunk: Vec<u8> = vec![0xDE; size_bytes];
    {
        let mut lock = state.leaked_chunks.lock().unwrap();
        lock.push(chunk);
        let total_mb = lock.iter().map(|v| v.len()).sum::<usize>() / 1024 / 1024;
        info!(total_mb, size_kb, "Memory leaked – chunk added");
    }

    let leaked_mb = state.total_leaked_bytes() / 1024 / 1024;
    Ok(Json(json!({
        "status":      "leaked",
        "chunk_kb":    size_kb,
        "total_leaked_mb": leaked_mb,
        "threshold_mb": state.leak_threshold_bytes / 1024 / 1024,
        "warning": if leaked_mb > (state.leak_threshold_bytes / 1024 / 1024 * 8 / 10) {
            "Approaching memory threshold!"
        } else {
            "OK"
        }
    })))
}


async fn query_handler(
    State(state): State<AppState>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if state.is_memory_critical() {
        error!("Memory critical – refusing new query");
        return Err(internal_error(
            "memory_leak_threshold_exceeded",
            "Server is out of usable memory due to memory leaks. Cannot process query.",
        ));
    }

    {
        let mut active = state.active_queries.lock().unwrap();
        if *active >= state.max_concurrent_queries {
            warn!(
                active = *active,
                max = state.max_concurrent_queries,
                "Query bottleneck – too many concurrent queries"
            );
            return Err(internal_error(
                "query_bottleneck_exceeded",
                &format!(
                    "CPU is saturated. {} concurrent heavy queries are already running \
                     (max: {}). The server cannot accept more requests.",
                    *active, state.max_concurrent_queries
                ),
            ));
        }
        *active += 1;
    }

    let timeout_ms = state.query_timeout_ms;
    let active_ref = Arc::clone(&state.active_queries);

    let result = timeout(
        Duration::from_millis(timeout_ms),
        tokio::task::spawn_blocking(move || {
            let start = Instant::now();

            let limit = 2_500_000usize;
            let mut is_prime = vec![true; limit + 1];
            is_prime[0] = false;
            if limit > 0 {
                is_prime[1] = false;
            }
            let mut i = 2usize;
            while i * i <= limit {
                if is_prime[i] {
                    let mut j = i * i;
                    while j <= limit {
                        is_prime[j] = false;
                        j += i;
                    }
                }
                i += 1;
            }
            let prime_count: usize = is_prime.iter().filter(|&&p| p).count();

            let mut acc: u64 = 0;
            for x in 0..3_000u64 {
                for y in 0..3_000u64 {
                    acc = acc.wrapping_add(x ^ y);
                }
            }

            let elapsed = start.elapsed();
            (prime_count, acc, elapsed)
        }),
    )
    .await;

    {
        let mut active = active_ref.lock().unwrap();
        if *active > 0 {
            *active -= 1;
        }
    }

    match result {
        Err(_elapsed) => {
            error!(timeout_ms, "Query timed out – returning 500");
            Err(internal_error(
                "query_timeout",
                &format!(
                    "The heavy query exceeded the {}ms timeout. \
                     CPU is bottlenecked and cannot complete the request in time.",
                    timeout_ms
                ),
            ))
        }
        Ok(Err(join_err)) => {
            error!(%join_err, "Spawn-blocking task panicked");
            Err(internal_error("query_panic", "Query computation panicked."))
        }
        Ok(Ok((prime_count, checksum, elapsed))) => {
            info!(
                prime_count,
                checksum,
                elapsed_ms = elapsed.as_millis(),
                "Query completed"
            );
            Ok(Json(json!({
                "status":       "ok",
                "prime_count":  prime_count,
                "checksum":     checksum,
                "elapsed_ms":   elapsed.as_millis(),
                "timeout_ms":   timeout_ms,
            })))
        }
    }
}


async fn reset_handler(State(state): State<AppState>) -> Json<Value> {
    let before = state.total_leaked_bytes();
    {
        let mut lock = state.leaked_chunks.lock().unwrap();
        lock.clear();
    }
    info!(freed_mb = before / 1024 / 1024, "Memory reset");
    Json(json!({
        "status":    "reset",
        "freed_mb":  before / 1024 / 1024,
    }))
}


#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info".into()),
        )
        .init();

    let state = AppState::new();

    info!(
        leak_threshold_mb = state.leak_threshold_bytes / 1024 / 1024,
        query_timeout_ms  = state.query_timeout_ms,
        max_concurrent_queries = state.max_concurrent_queries,
        "Starting rust-stress-sim"
    );

    let app = Router::new()
        .route("/health", get(health_handler))
        .route("/status", get(status_handler))
        .route("/leak",   post(leak_handler))
        .route("/query",  get(query_handler))
        .route("/reset",  post(reset_handler))
        .with_state(state);

    let addr = "0.0.0.0:8080";
    info!("Listening on {addr}");
    let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
    axum::serve(listener, app).await.unwrap();
}
