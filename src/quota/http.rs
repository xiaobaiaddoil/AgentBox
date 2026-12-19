use std::sync::atomic::AtomicBool;

use super::{QuotaError, QuotaErrorKind};

#[derive(Debug, Clone)]
pub(crate) struct HttpResponse {
    pub status: u16,
    pub body: String,
}

#[allow(dead_code)]
pub(crate) fn get_json(
    _url: &str,
    _allowed_host: &str,
    _headers: &[(&str, &str)],
    _cancel: &AtomicBool,
) -> Result<HttpResponse, QuotaError> {
    Err(QuotaError::new(QuotaErrorKind::Unsupported, "unimplemented"))
}
