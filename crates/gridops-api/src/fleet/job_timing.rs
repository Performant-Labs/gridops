//! `GET /api/v1/fleet/job-timing` (#505): per pool, how many CI jobs finished
//! in the window, with their queue-wait and run-time histograms, and nothing
//! else. A token needs `timing:read`, which opens no other route.
//!
//! The rows, the clock and the cache are the fleet health state's
//! (`health.rs`), so both routes describe the same hours.

use axum::{Json, extract::State};
use gridops_core::{fleet::protocol::browser::ErrorCode, fleet_health::timing::JobTiming};

use super::{
    boundary::{FleetUser, Timing},
    error::{FleetApiError, RequestContext},
    health::{HealthParams, bad_window, requested_window},
    profiles::require_admin,
    query_boundary::FleetQuery,
};
use crate::state::AppState;

/// The job timing of a window. Administrators only, as health is. Every bad
/// query, an unknown parameter included, is the 400 that names the windows.
pub(super) async fn job_timing(
    State(state): State<AppState>,
    context: RequestContext,
    user: FleetUser<Timing>,
    query: Result<FleetQuery<HealthParams>, FleetApiError>,
) -> Result<Json<JobTiming>, FleetApiError> {
    require_admin(&state, &context, user.principal()).await?;
    let FleetQuery(params) = query.map_err(|_| bad_window(context))?;
    let window = requested_window(context, params.window.as_deref())?;
    state
        .fleet_health
        .job_timing(window)
        .await
        .map(Json)
        .map_err(|()| context.error(ErrorCode::DependencyUnavailable))
}
