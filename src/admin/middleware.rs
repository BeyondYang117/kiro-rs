//! Admin API 中间件

use std::sync::Arc;

use axum::{
    body::Body,
    extract::State,
    http::{Request, StatusCode},
    middleware::Next,
    response::{IntoResponse, Json, Response},
};

use super::service::AdminService;
use super::types::AdminErrorResponse;
use crate::common::auth;

/// Admin API 共享状态
#[derive(Clone)]
pub struct AdminState {
    /// Admin API 密钥
    pub admin_api_key: String,
    /// Admin 服务
    pub service: Arc<AdminService>,
    failures: Arc<parking_lot::Mutex<FailureWindow>>,
}

impl AdminState {
    pub fn new(admin_api_key: impl Into<String>, service: AdminService) -> Self {
        Self {
            admin_api_key: admin_api_key.into(),
            service: Arc::new(service),
            failures: Arc::new(parking_lot::Mutex::new(FailureWindow::default())),
        }
    }
}

/// Admin API 认证中间件
pub async fn admin_auth_middleware(
    State(state): State<AdminState>,
    request: Request<Body>,
    next: Next,
) -> Response {
    // Check the bounded global window before comparing secrets. A blocked window
    // expires without traffic; forwarded headers cannot create unlimited buckets.
    let decision =
        state
            .failures
            .lock()
            .check(&request, &state.admin_api_key, std::time::Instant::now());
    let response = if decision == AuthDecision::Accepted {
        let method = request.method().clone();
        let route = request
            .extensions()
            .get::<axum::extract::MatchedPath>()
            .map(|path| path.as_str().to_owned())
            .unwrap_or_else(|| "unmatched".into());
        let response = next.run(request).await;
        tracing::info!(target: "security_audit", event = "admin_request", %method, %route,
            status = response.status().as_u16(), "authenticated admin request");
        response
    } else {
        if decision == AuthDecision::FirstFailure {
            tracing::warn!(target: "security_audit", event = "admin_auth_failure", "admin authentication failed (further failures aggregated for 60 seconds)");
        }
        if decision == AuthDecision::Limited {
            (
                StatusCode::TOO_MANY_REQUESTS,
                [("retry-after", "60")],
                Json(AdminErrorResponse::authentication_error()),
            )
                .into_response()
        } else {
            (
                StatusCode::UNAUTHORIZED,
                [("www-authenticate", "Bearer")],
                Json(AdminErrorResponse::authentication_error()),
            )
                .into_response()
        }
    };
    crate::common::security::private_api_response(response)
}

#[derive(Default)]
struct FailureWindow {
    start: Option<std::time::Instant>,
    count: u32,
}
#[derive(PartialEq, Debug)]
enum AuthDecision {
    Accepted,
    FirstFailure,
    Rejected,
    Limited,
}
impl FailureWindow {
    fn check(
        &mut self,
        request: &Request<Body>,
        expected: &str,
        now: std::time::Instant,
    ) -> AuthDecision {
        if self
            .start
            .is_none_or(|start| now.duration_since(start).as_secs() >= 60)
        {
            self.start = Some(now);
            self.count = 0;
        }
        if self.count >= 20 {
            return AuthDecision::Limited;
        }
        if auth::authenticate(request, expected) {
            return AuthDecision::Accepted;
        }
        self.count += 1;
        if self.count == 1 {
            AuthDecision::FirstFailure
        } else {
            AuthDecision::Rejected
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn limiter_is_shared_across_routes_and_recovers_with_private_responses() {
        use crate::{
            admin::{AdminService, create_admin_router},
            kiro::token_manager::MultiTokenManager,
            model::config::Config,
        };
        use tower::ServiceExt;
        let manager =
            Arc::new(MultiTokenManager::new(Config::default(), vec![], None, None, true).unwrap());
        let state = AdminState::new("test-admin", AdminService::new(manager, ["ide".into()]));
        let failures = state.failures.clone();
        let app = create_admin_router(state);
        for index in 0..22 {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(if index % 2 == 0 {
                            "/credentials"
                        } else {
                            "/settings"
                        })
                        .header("x-api-key", "wrong-synthetic-value")
                        .header("x-forwarded-for", format!("192.0.2.{index}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                response.status(),
                if index < 20 {
                    StatusCode::UNAUTHORIZED
                } else {
                    StatusCode::TOO_MANY_REQUESTS
                }
            );
            assert_eq!(response.headers()["cache-control"], "no-store");
            if index >= 20 {
                assert_eq!(response.headers()["retry-after"], "60");
            }
        }
        failures.lock().start =
            Some(std::time::Instant::now() - std::time::Duration::from_secs(61));
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/credentials")
                    .header("x-api-key", "test-admin")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[test]
    fn failures_block_before_comparison_and_recover_without_extending_the_window() {
        let now = std::time::Instant::now();
        let mut window = FailureWindow::default();
        let valid = Request::builder()
            .header("x-api-key", "test-key")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            window.check(&valid, "test-key", now),
            AuthDecision::Accepted
        );
        for attempt in 0..20 {
            let wrong = Request::builder()
                .header("x-forwarded-for", format!("192.0.2.{attempt}"))
                .body(Body::empty())
                .unwrap();
            assert_ne!(window.check(&wrong, "test-key", now), AuthDecision::Limited);
        }
        assert_eq!(window.check(&valid, "test-key", now), AuthDecision::Limited);
        assert_eq!(
            window.check(&valid, "test-key", now + std::time::Duration::from_secs(59)),
            AuthDecision::Limited
        );
        assert_eq!(
            window.check(&valid, "test-key", now + std::time::Duration::from_secs(60)),
            AuthDecision::Accepted
        );
    }
}
