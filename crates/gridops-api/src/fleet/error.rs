//! Fleet errors use a bounded public contract and server-owned request IDs.
//! Database, decoder and credential details never cross the HTTP boundary.

use axum::{
    Json,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use gridops_core::fleet::protocol::browser::{ErrorCode, ErrorDetails};
use gridops_core::fleet::registry::RegistryError;
use serde::Serialize;
use uuid::Uuid;

/// Created by the fleet middleware, never deserialized from request content.
#[derive(Debug, Clone, Copy)]
pub(super) struct RequestContext {
    id: Uuid,
}

impl RequestContext {
    pub(super) fn new() -> Self {
        Self { id: Uuid::new_v4() }
    }

    pub(super) const fn id(self) -> Uuid {
        self.id
    }

    pub(super) const fn error(self, code: ErrorCode) -> FleetApiError {
        FleetApiError {
            code,
            context: self,
            details: None,
            message: None,
        }
    }

    /// An error that says why in its own words, where the code's general
    /// message would not tell a person what to change.
    pub(super) const fn error_with_message(
        self,
        code: ErrorCode,
        message: &'static str,
    ) -> FleetApiError {
        FleetApiError {
            code,
            context: self,
            details: None,
            message: Some(message),
        }
    }

    /// An error carrying structured details, such as the scope a token
    /// denial names.
    pub(super) fn error_with_details(
        self,
        code: ErrorCode,
        details: gridops_core::fleet::protocol::browser::ErrorDetails,
    ) -> FleetApiError {
        FleetApiError {
            code,
            context: self,
            details: Some(details),
            message: None,
        }
    }

    pub(super) fn registry_error(self, error: &RegistryError) -> FleetApiError {
        if let RegistryError::HostNotDeletable(reasons) = error {
            return self.error_with_details(
                ErrorCode::HostNotDeletable,
                ErrorDetails::DeleteBlocked {
                    reasons: reasons.clone(),
                },
            );
        }
        if let RegistryError::HostNotRetirable(reasons) = error {
            return self.error_with_details(
                ErrorCode::HostNotRetirable,
                ErrorDetails::RetireBlocked {
                    reasons: reasons.clone(),
                },
            );
        }
        if let RegistryError::HostNameRefused(message) = error {
            return self.error_with_message(ErrorCode::InvalidRequest, message);
        }
        self.error(match error {
            RegistryError::Database(_) | RegistryError::Json(_) | RegistryError::Storage(_) => {
                // Messages can carry stored values, so only the class and the
                // SQLite code are logged: enough to tell a busy database from
                // a constraint or a decoding fault.
                let (kind, code) = dependency_class(error);
                tracing::error!(request_id = %self.id, kind, code = %code, "fleet registry dependency failed");
                ErrorCode::DependencyUnavailable
            }
            RegistryError::Forbidden | RegistryError::TargetScopeForbidden => ErrorCode::Forbidden,
            RegistryError::NotFound => ErrorCode::NotFound,
            RegistryError::EnrollmentGone => ErrorCode::EnrollmentExpired,
            RegistryError::InvalidCredential => ErrorCode::Unauthenticated,
            RegistryError::StaleRevision | RegistryError::StaleGeneration => {
                ErrorCode::RevisionConflict
            }
            RegistryError::RotationConflict | RegistryError::IdempotencyConflict => {
                ErrorCode::IdempotencyConflict
            }
            RegistryError::RotationGone => ErrorCode::GrantExpired,
            RegistryError::HostNotDeletable(_) => ErrorCode::HostNotDeletable,
            RegistryError::HostNotRetirable(_) => ErrorCode::HostNotRetirable,
            RegistryError::EnrollmentScopeMismatch
            | RegistryError::InvalidRequest(_)
            | RegistryError::HostNameRefused(_)
            | RegistryError::InvalidIdentifier(_)
            | RegistryError::Credential(_)
            | RegistryError::Input(_) => ErrorCode::InvalidRequest,
        })
    }
}

fn dependency_class(error: &RegistryError) -> (&'static str, String) {
    match error {
        RegistryError::Database(sqlx::Error::Database(database)) => (
            "database",
            database
                .code()
                .map(|code| code.into_owned())
                .unwrap_or_default(),
        ),
        RegistryError::Database(sqlx::Error::PoolTimedOut) => ("pool_timed_out", String::new()),
        RegistryError::Database(sqlx::Error::Io(error)) => {
            ("database_io", format!("{:?}", error.kind()))
        }
        RegistryError::Database(_) => ("database_other", String::new()),
        RegistryError::Json(_) => ("json", String::new()),
        RegistryError::Storage(error) => ("storage", format!("{:?}", error.kind())),
        _ => ("other", String::new()),
    }
}

#[derive(Debug)]
pub(super) struct FleetApiError {
    code: ErrorCode,
    context: RequestContext,
    details: Option<gridops_core::fleet::protocol::browser::ErrorDetails>,
    /// Replaces the code's general message.
    message: Option<&'static str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ErrorBody {
    code: ErrorCode,
    message: &'static str,
    request_id: Uuid,
    details: Option<ErrorDetails>,
}

impl IntoResponse for FleetApiError {
    fn into_response(self) -> Response {
        let status = match self.code.status() {
            400 => StatusCode::BAD_REQUEST,
            401 => StatusCode::UNAUTHORIZED,
            403 => StatusCode::FORBIDDEN,
            404 => StatusCode::NOT_FOUND,
            409 => StatusCode::CONFLICT,
            410 => StatusCode::GONE,
            413 => StatusCode::PAYLOAD_TOO_LARGE,
            429 => StatusCode::TOO_MANY_REQUESTS,
            _ => StatusCode::SERVICE_UNAVAILABLE,
        };
        tracing::warn!(request_id = %self.context.id, status = status.as_u16(), code = ?self.code, "fleet request refused");
        let message = match self.code {
            ErrorCode::InvalidRequest => "Invalid fleet request",
            ErrorCode::Unauthenticated => "Authentication required",
            ErrorCode::Forbidden => "Fleet action is not authorized",
            ErrorCode::NotFound => "Fleet resource was not found",
            ErrorCode::RevisionConflict => "Fleet revision has changed",
            ErrorCode::IdempotencyConflict => "Request conflicts with an earlier operation",
            ErrorCode::EnrollmentExpired => "Enrollment code is expired or already used",
            ErrorCode::GrantExpired => "Fleet authority has expired",
            ErrorCode::CursorExpired => "Fleet cursor has expired",
            ErrorCode::CursorGap => "Fleet event history is no longer available",
            ErrorCode::PayloadTooLarge => "Fleet request exceeds the size limit",
            ErrorCode::RateLimited => "Fleet request rate limit reached",
            ErrorCode::DependencyUnavailable => "Fleet service is temporarily unavailable",
            ErrorCode::NotReady => "Fleet is not ready for this operation",
            ErrorCode::ContractRange => "Fleet value is outside the supported range",
            ErrorCode::HostNotDeletable => "Machine cannot be deleted yet",
            ErrorCode::TokenNotAccepted => "This route does not accept API tokens",
            ErrorCode::HostNotRetirable => "Machine cannot be retired with an API token yet",
        };
        let mut response = (
            status,
            [(header::CACHE_CONTROL, "no-store")],
            Json(ErrorBody {
                code: self.code,
                message: self.message.unwrap_or(message),
                request_id: self.context.id,
                details: self.details,
            }),
        )
            .into_response();
        // The fleet middleware sets the same value again; outside the fleet
        // router (the pool routes, the token refusal) this keeps the header
        // and the body's `requestId` in agreement.
        if let Ok(value) = header::HeaderValue::from_str(&self.context.id.to_string()) {
            response.headers_mut().insert("x-request-id", value);
        }
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gridops_core::fleet::protocol::browser::FleetErrorResponse;

    #[tokio::test]
    async fn every_http_error_matches_the_shared_contract() -> anyhow::Result<()> {
        for code in [
            ErrorCode::InvalidRequest,
            ErrorCode::Unauthenticated,
            ErrorCode::Forbidden,
            ErrorCode::NotFound,
            ErrorCode::RevisionConflict,
            ErrorCode::IdempotencyConflict,
            ErrorCode::EnrollmentExpired,
            ErrorCode::GrantExpired,
            ErrorCode::CursorExpired,
            ErrorCode::CursorGap,
            ErrorCode::PayloadTooLarge,
            ErrorCode::RateLimited,
            ErrorCode::DependencyUnavailable,
            ErrorCode::NotReady,
            ErrorCode::ContractRange,
            ErrorCode::HostNotDeletable,
            ErrorCode::TokenNotAccepted,
            ErrorCode::HostNotRetirable,
        ] {
            let context = RequestContext::new();
            let response = context.error(code).into_response();
            assert_eq!(response.status().as_u16(), code.status());
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
            let response_request_id = response
                .headers()
                .get("x-request-id")
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned);
            let bytes = axum::body::to_bytes(response.into_body(), 1024).await?;
            let body: FleetErrorResponse = serde_json::from_slice(&bytes)?;
            assert_eq!(body.code, code);
            assert_eq!(body.request_id.as_uuid(), context.id());
            assert!(body.details.is_none());
            assert_eq!(
                response_request_id.as_deref(),
                Some(context.id().to_string().as_str())
            );
        }
        Ok(())
    }
}
