use std::{ffi::OsString, net::SocketAddr, sync::Arc};

use super::*;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Request, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::Response,
    routing::post,
};
use serde::Deserialize;
use tokio::sync::Semaphore;

#[derive(Debug, Args)]
pub(super) struct ServeArgs {
    #[arg(long, default_value = "127.0.0.1:8081")]
    listen: SocketAddr,
    #[arg(long, value_enum, default_value_t=SearchBackend::Searxng)]
    engine: SearchBackend,
}

#[derive(Clone)]
struct Service {
    /// The `Authorization` value of each person's key.
    auth: Arc<[String]>,
    slots: Arc<Semaphore>,
    engine: SearchBackend,
}

async fn guard(State(s): State<Service>, req: Request, next: Next) -> Result<Response, StatusCode> {
    let given = req.headers().get(header::AUTHORIZATION).map(|v| v.as_bytes());
    if !s.auth.iter().any(|known| given == Some(known.as_bytes())) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let _permit = s.slots.try_acquire().map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    tokio::time::timeout(std::time::Duration::from_secs(120), next.run(req))
        .await
        .map_err(|_| StatusCode::GATEWAY_TIMEOUT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Query {
    query: String,
    limit: Option<usize>,
    #[serde(default)]
    paginate: bool,
    #[serde(default)]
    category: SearchCategory,
}
async fn search(
    State(s): State<Service>,
    Json(q): Json<Query>,
) -> Result<Json<search_headless::types::SearchResponse>, StatusCode> {
    let limit = q.limit.unwrap_or(config::SEARCH_LIMIT);
    if !(1..=20).contains(&limit) || q.query.trim().is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }
    if matches!(s.engine, SearchBackend::Brave) && q.category != SearchCategory::General {
        return Err(StatusCode::BAD_REQUEST);
    }
    let deadline = Deadline::new(config::TIMEOUT_MS);
    Ok(Json(match s.engine {
        SearchBackend::Searxng => {
            search_searxng(
                &q.query,
                &SearchSearxngOptions {
                    limit,
                    paginate: q.paginate,
                    category: q.category,
                    ..SearchSearxngOptions::new(deadline)
                },
            )
            .await
        }
        SearchBackend::Brave => {
            search_brave(
                &q.query,
                &SearchBraveOptions { limit, paginate: q.paginate, ..SearchBraveOptions::new(deadline) },
            )
            .await
        }
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Page {
    url: String,
    max_chars: Option<usize>,
}
async fn fetch(Json(p): Json<Page>) -> Result<Json<search_headless::types::FetchedContent>, StatusCode> {
    let max_chars = p.max_chars.unwrap_or(config::MAX_CHARS);
    if !(1000..=200000).contains(&max_chars) {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(Json(
        fetch_content(
            &p.url,
            &FetchContentOptions {
                max_chars,
                allow_private_urls: false,
                ..FetchContentOptions::new(Deadline::new(config::TIMEOUT_MS))
            },
        )
        .await,
    ))
}

const KEY: &str = "SEARCH_HEADLESS_API_TOKEN";

/// `SEARCH_HEADLESS_API_TOKEN` and any `SEARCH_HEADLESS_API_TOKEN_<NAME>`, so one key can go without the others.
fn keys(env: impl Iterator<Item = (OsString, OsString)>) -> anyhow::Result<Arc<[String]>> {
    let mut auth = vec![];
    for (name, value) in env {
        let Some(name) = name
            .to_str()
            .filter(|name| name.strip_prefix(KEY).is_some_and(|rest| rest.is_empty() || rest.starts_with('_')))
        else {
            continue;
        };
        let key = value.to_str().unwrap_or_default();
        anyhow::ensure!(
            key.len() >= 32 && key.bytes().all(|b| b.is_ascii_graphic()),
            "{name} must contain at least 32 visible ASCII characters"
        );
        auth.push(format!("Bearer {key}"));
    }
    anyhow::ensure!(!auth.is_empty(), "Set {KEY} to a random key of at least 32 visible ASCII characters");
    Ok(auth.into())
}

pub(super) async fn run(args: ServeArgs) -> anyhow::Result<()> {
    let auth = keys(std::env::vars_os())?;
    let s = Service { auth, slots: Arc::new(Semaphore::new(4)), engine: args.engine };
    let app = Router::new()
        .route("/v1/search", post(search))
        .route("/v1/fetch", post(fetch))
        .layer(DefaultBodyLimit::max(16384))
        .route_layer(middleware::from_fn_with_state(s.clone(), guard))
        .with_state(s);
    axum::serve(tokio::net::TcpListener::bind(args.listen).await?, app).await?;
    Ok(())
}
