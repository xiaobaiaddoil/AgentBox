use std::sync::atomic::AtomicBool;

use super::{QuotaError, QuotaErrorKind, QuotaQueryContext, QuotaReport};

pub(crate) fn query_profile(
    _ctx: &QuotaQueryContext,
    _profile_id: &str,
    _cancel: &AtomicBool,
) -> Result<QuotaReport, QuotaError> {
    Err(QuotaError::new(QuotaErrorKind::Unsupported, "unimplemented"))
}

pub(crate) fn query_host(
    _ctx: &QuotaQueryContext,
    _cancel: &AtomicBool,
) -> Result<QuotaReport, QuotaError> {
    Err(QuotaError::new(QuotaErrorKind::Unsupported, "unimplemented"))
}

pub(crate) fn query_box(
    _ctx: &QuotaQueryContext,
    _box_name: &str,
    _cancel: &AtomicBool,
) -> Result<QuotaReport, QuotaError> {
    Err(QuotaError::new(QuotaErrorKind::Unsupported, "unimplemented"))
}
