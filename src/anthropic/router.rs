//! Anthropic API 路由配置

use axum::{
    Router,
    extract::DefaultBodyLimit,
    middleware,
    routing::{get, post},
};

use crate::kiro::provider::KiroProvider;

use super::{
    handlers::{
        count_tokens_route, get_model, get_models, post_messages_cc_route, post_messages_route,
    },
    middleware::{AppState, auth_middleware, cors_layer},
};

/// 请求体最大大小限制 (50MB)
const MAX_BODY_SIZE: usize = 50 * 1024 * 1024;

/// 创建 Anthropic API 路由
///
/// # 端点
/// - `GET /v1/models` - 获取可用模型列表
/// - `POST /v1/messages` - 创建消息（对话）
/// - `POST /v1/messages/count_tokens` - 计算 token 数量
///
/// # 认证
/// 所有 `/v1` 路径需要 API Key 认证，支持：
/// - `x-api-key` header
/// - `Authorization: Bearer <token>` header
///
/// # 参数
/// - `api_keys`: API 密钥集合，任一密钥均可验证客户端请求
/// - `kiro_provider`: 可选的 KiroProvider，用于调用上游 API
/// - `extract_thinking`: 是否从非流式响应中提取 thinking 块
/// - `cc_buffered_stream`: 是否缓冲 Claude Code 流式响应以更正初始 usage
/// - `force_stream`: 是否强制客户端消息请求使用 SSE
#[cfg(test)]
pub fn create_router_with_provider(
    api_keys: impl IntoIterator<Item = impl Into<String>>,
    kiro_provider: Option<KiroProvider>,
    extract_thinking: bool,
    cc_buffered_stream: bool,
    force_stream: bool,
) -> Router {
    create_router_with_shared_keys(
        std::sync::Arc::new(parking_lot::RwLock::new(
            api_keys.into_iter().map(Into::into).collect(),
        )),
        kiro_provider,
        extract_thinking,
        cc_buffered_stream,
        force_stream,
    )
}

pub(crate) fn create_router_with_shared_keys(
    api_keys: crate::common::auth::ClientKeys,
    kiro_provider: Option<KiroProvider>,
    extract_thinking: bool,
    cc_buffered_stream: bool,
    force_stream: bool,
) -> Router {
    let limits = kiro_provider
        .as_ref()
        .map(|provider| provider.request_limits().clone())
        .unwrap_or_default();
    let guard = super::middleware::RequestGuard {
        max_upstream_attempts: limits.max_upstream_attempts,
        slots: std::sync::Arc::new(tokio::sync::Semaphore::new(limits.max_concurrent_requests)),
        timeout: std::time::Duration::from_secs(limits.total_timeout_seconds),
    };
    let mut state = AppState::new(Vec::<String>::new(), extract_thinking);
    state.api_keys = api_keys;
    state.cc_buffered_stream = cc_buffered_stream;
    state.force_stream = force_stream;
    if let Some(provider) = kiro_provider {
        state = state.with_kiro_provider(provider);
    }

    // 需要认证的 /v1 路由
    let v1_routes = Router::new()
        .route("/models", get(get_models))
        .route("/models/{model_id}", get(get_model))
        .route("/messages", post(post_messages_route))
        .route("/messages/count_tokens", post(count_tokens_route))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            super::middleware::capture_debug_request,
        ))
        .layer(middleware::from_fn_with_state(
            guard.clone(),
            super::middleware::limit_request,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth_middleware,
        ));

    // 需要认证的 /cc/v1 路由（Claude Code 兼容端点）
    // 与 /v1 的区别：流式响应会等待 contextUsageEvent 后再发送 message_start
    let cc_v1_routes = Router::new()
        .route("/models", get(get_models))
        .route("/models/{model_id}", get(get_model))
        .route("/messages", post(post_messages_cc_route))
        .route("/messages/count_tokens", post(count_tokens_route))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            super::middleware::capture_debug_request,
        ))
        .layer(middleware::from_fn_with_state(
            guard.clone(),
            super::middleware::limit_request,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth_middleware,
        ));

    Router::new()
        .nest("/v1", v1_routes)
        .nest("/cc/v1", cc_v1_routes)
        .layer(cors_layer())
        .layer(DefaultBodyLimit::max(MAX_BODY_SIZE))
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{kiro::token_manager::MultiTokenManager, model::config::Config};
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use std::{collections::HashMap, sync::Arc};
    use tower::ServiceExt;

    async fn models_response(app: Router, path: &str) -> (StatusCode, serde_json::Value) {
        let response = app
            .oneshot(
                Request::builder()
                    .uri(path)
                    .header("x-api-key", "test-key")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 100_000)
            .await
            .unwrap();
        (status, serde_json::from_slice(&body).unwrap())
    }

    #[tokio::test]
    async fn model_pagination_traverses_both_directions_and_details_are_stable() {
        let app = create_router_with_provider(["test-key"], None, true, true, false);
        for prefix in ["/v1", "/cc/v1"] {
            let (status, all) = models_response(app.clone(), &format!("{prefix}/models")).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(all["has_more"], false);
            let expected: Vec<_> = all["data"]
                .as_array()
                .unwrap()
                .iter()
                .map(|model| model["id"].as_str().unwrap().to_owned())
                .collect();
            assert_eq!(all["first_id"], expected[0]);
            assert_eq!(all["last_id"], *expected.last().unwrap());
            for backwards in [false, true] {
                let mut cursor = None;
                let mut seen = Vec::new();
                for _ in 0..expected.len() {
                    let path = match &cursor {
                        Some(cursor) => format!(
                            "{prefix}/models?limit=3&{}={cursor}",
                            if backwards { "before_id" } else { "after_id" }
                        ),
                        None => format!("{prefix}/models?limit=3"),
                    };
                    // Start backward traversal just before the final item.
                    if backwards && cursor.is_none() {
                        seen.push(expected.last().unwrap().clone());
                        cursor = Some(expected.last().unwrap().clone());
                        continue;
                    }
                    let (status, page) = models_response(app.clone(), &path).await;
                    assert_eq!(status, StatusCode::OK);
                    let ids: Vec<_> = page["data"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|model| model["id"].as_str().unwrap().to_owned())
                        .collect();
                    assert!(ids.len() <= 3);
                    assert_eq!(page["first_id"], *ids.first().unwrap());
                    assert_eq!(page["last_id"], *ids.last().unwrap());
                    cursor = Some(
                        if backwards { ids.first() } else { ids.last() }
                            .unwrap()
                            .clone(),
                    );
                    if backwards {
                        seen.splice(0..0, ids);
                    } else {
                        seen.extend(ids);
                    }
                    if page["has_more"] == false {
                        break;
                    }
                }
                assert_eq!(seen, expected);
            }
            for id in &expected {
                let (_, detail) =
                    models_response(app.clone(), &format!("{prefix}/models/{id}")).await;
                let (_, again) =
                    models_response(app.clone(), &format!("{prefix}/models/{id}")).await;
                assert_eq!(detail, again);
                let created =
                    chrono::DateTime::parse_from_rfc3339(detail["created_at"].as_str().unwrap())
                        .unwrap()
                        .timestamp();
                let entry = all["data"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|model| model["id"] == *id)
                    .unwrap();
                assert_eq!(entry["created"], created);
                assert_eq!(entry["max_tokens"], detail["max_tokens"]);
                assert_eq!(entry["max_input_tokens"], detail["max_input_tokens"]);
            }
            for (name, id) in [
                ("before_id", expected.first().unwrap()),
                ("after_id", expected.last().unwrap()),
            ] {
                let (status, empty) =
                    models_response(app.clone(), &format!("{prefix}/models?{name}={id}")).await;
                assert_eq!(status, StatusCode::OK);
                assert_eq!(empty["data"], serde_json::json!([]));
                assert_eq!(empty["has_more"], false);
                assert!(empty["first_id"].is_null() && empty["last_id"].is_null());
            }
        }
    }

    #[tokio::test]
    async fn invalid_model_pagination_returns_anthropic_errors() {
        let app = create_router_with_provider(["test-key"], None, true, true, false);
        for prefix in ["/v1", "/cc/v1"] {
            for query in [
                "limit=0",
                "limit=1001",
                "limit=-1",
                "limit=abc",
                "limit=1&limit=2",
                "before_id=kimi-k3&after_id=gpt-5.6-sol",
                "after_id=unknown",
                "before_id=",
                "limit=99999999999999999999999999",
            ] {
                let (status, error) =
                    models_response(app.clone(), &format!("{prefix}/models?{query}")).await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {error}");
                assert_eq!(error["error"]["type"], "invalid_request_error");
            }
        }
    }

    #[tokio::test]
    async fn stop_sequences_are_ignored_or_validated_on_both_message_routes() {
        use axum::body::to_bytes;
        use serde_json::{Value, json};

        let app = create_router_with_provider(["test-key"], None, true, true, false);
        for path in ["/v1/messages", "/cc/v1/messages"] {
            for stream in [false, true] {
                for (stop_sequences, validation_error) in [
                    (None, None),
                    (Some(Value::Null), None),
                    (Some(json!([])), None),
                    (Some(json!(["STOP"])), None),
                    (Some(json!(["STOP", "END"])), None),
                    (Some(json!("STOP")), Some("stop_sequences must be")),
                    (Some(json!([42])), Some("stop_sequences must be")),
                ] {
                    let mut payload = json!({
                        "model": "claude-opus-5-5", "max_tokens": 1024,
                        "messages": [{"role": "user", "content": "hi"}], "stream": stream
                    });
                    if let Some(value) = stop_sequences {
                        payload["stop_sequences"] = value;
                    }
                    let response = app
                        .clone()
                        .oneshot(
                            Request::builder()
                                .method("POST")
                                .uri(path)
                                .header("x-api-key", "test-key")
                                .header("content-type", "application/json")
                                .body(Body::from(payload.to_string()))
                                .unwrap(),
                        )
                        .await
                        .unwrap();
                    let status = response.status();
                    let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
                    let body: Value = serde_json::from_slice(&bytes).unwrap();
                    if let Some(error) = validation_error {
                        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {body}");
                        assert_eq!(body["error"]["type"], "invalid_request_error");
                        assert!(body["error"]["message"].as_str().unwrap().contains(error));
                    } else {
                        // No provider is configured: reaching this error proves both
                        // outer and inner request validation accepted the default.
                        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{path}: {body}");
                        assert_eq!(body["error"]["message"], "Kiro API provider not configured");
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn endpoint_groups_share_capacity_and_authentication_precedes_admission() {
        let config: Config = serde_json::from_value(serde_json::json!({
            "requestLimits": {"maxConcurrentRequests": 1}
        }))
        .unwrap();
        let manager = Arc::new(MultiTokenManager::new(config, vec![], None, None, true).unwrap());
        let endpoints = HashMap::from([(
            "ide".into(),
            Arc::new(crate::kiro::endpoint::IdeEndpoint::new())
                as Arc<dyn crate::kiro::endpoint::KiroEndpoint>,
        )]);
        let provider = KiroProvider::with_proxy(manager, None, endpoints, "ide".into());
        let app = create_router_with_provider(["test-key"], Some(provider), true, true, false);
        let request = |path: &str, key: &str| {
            Request::builder()
                .uri(path)
                .header("x-api-key", key)
                .body(Body::empty())
                .unwrap()
        };
        let active = app
            .clone()
            .oneshot(request("/v1/models", "test-key"))
            .await
            .unwrap();
        assert_eq!(active.status(), StatusCode::OK);
        let unauthorized = app
            .clone()
            .oneshot(request("/cc/v1/models", "wrong"))
            .await
            .unwrap();
        assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
        let rejected = app
            .clone()
            .oneshot(request("/cc/v1/models", "test-key"))
            .await
            .unwrap();
        assert_eq!(rejected.status(), StatusCode::TOO_MANY_REQUESTS);
        drop(active);
        let response = app
            .oneshot(request("/cc/v1/models", "test-key"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }
}
