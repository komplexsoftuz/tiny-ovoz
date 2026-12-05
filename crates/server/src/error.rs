//! Ошибки API: JSON `{"error": "<code>", "message": "…"}` с HTTP-статусом по коду.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, extract::multipart::MultipartError};

/// Тело ошибки.
#[derive(Debug, Clone, serde::Serialize, utoipa::ToSchema)]
pub struct ErrorBody {
    /// `bad_request`, `bad_audio`, `unauthorized`, `not_found`, `too_long`, `file_too_large`, `unsupported_language`,
    /// `busy`, `model_not_ready`, `internal`.
    #[schema(example = "bad_audio")]
    pub error: String,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: StatusCode,
    pub body: ErrorBody,
}

impl ApiError {
    pub fn new(status: StatusCode, code: &str, message: impl Into<String>) -> ApiError {
        ApiError { status, body: ErrorBody { error: code.into(), message: message.into() } }
    }

    pub fn bad_request(m: impl Into<String>) -> ApiError {
        ApiError::new(StatusCode::BAD_REQUEST, "bad_request", m)
    }

    pub fn busy(m: impl Into<String>) -> ApiError {
        ApiError::new(StatusCode::TOO_MANY_REQUESTS, "busy", m)
    }

    pub fn internal(m: impl Into<String>) -> ApiError {
        ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal", m)
    }
}

impl From<tiny_ovoz_core::Error> for ApiError {
    fn from(e: tiny_ovoz_core::Error) -> ApiError {
        use tiny_ovoz_core::Error as E;
        let status = match &e {
            E::BadAudio(_) | E::BadRequest(_) => StatusCode::BAD_REQUEST,
            E::TooLong { .. } => StatusCode::PAYLOAD_TOO_LARGE,
            E::UnsupportedLanguage(_) => StatusCode::UNPROCESSABLE_ENTITY,
            E::ModelNotReady(_) => StatusCode::SERVICE_UNAVAILABLE,
            E::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        ApiError::new(status, e.code(), e.to_string())
    }
}

impl From<MultipartError> for ApiError {
    fn from(e: MultipartError) -> ApiError {
        if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
            ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "file_too_large", "файл больше MAX_UPLOAD_MB")
        } else {
            ApiError::bad_request(format!("multipart: {}", e.body_text()))
        }
    }
}

/// Код ошибки в ответе: по нему middleware считает `tiny_ovoz_errors_total`.
#[derive(Debug, Clone)]
pub struct ErrorCode(pub String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let code = ErrorCode(self.body.error.clone());
        let mut r = (self.status, Json(self.body)).into_response();
        r.extensions_mut().insert(code);
        r
    }
}
