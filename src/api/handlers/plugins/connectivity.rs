use axum::extract::{Path, State};
use axum::Json;
use serde::Serialize;
use std::sync::Arc;
use utoipa::ToSchema;

use crate::api::extractors::{api_err, validate_device_id};
use crate::api::types::*;
use crate::app::AppState;
use crate::plugins::connectivity::Sim;
use crate::utils::errors::Error;

#[derive(Debug, Serialize, ToSchema)]
pub struct ConnectivityResponse {
    pub device_id: String,
    /// Of the SIM with the best signal; -1 without any.
    pub signal_strength: i32,
    pub network_type: String,
    /// All of them, in the order of their slots.
    pub sims: Vec<Sim>,
}

impl ConnectivityResponse {
    fn new(device_id: &str, sims: Vec<Sim>) -> Self {
        // Of two that are as good, the first.
        let best = sims.iter().rev().max_by_key(|sim| sim.signal_strength);
        Self {
            device_id: device_id.to_string(),
            signal_strength: best.map_or(-1, |best| best.signal_strength),
            network_type: best.map_or("Unknown".to_string(), |best| best.network_type.clone()),
            sims,
        }
    }
}

#[utoipa::path(
    get,
    path = "/api/v1/devices/{device_id}/connectivity",
    tag = "connectivity",
    params(
        ("device_id" = String, Path, description = "Device unique identifier")
    ),
    responses(
        (status = 200, description = "Get connectivity report from device", body = ApiResponse<ConnectivityResponse>),
        (status = 401, description = "Invalid or missing API key", body = ApiError),
        (status = 404, description = "Device not found or no connectivity data", body = ApiError),
    ),
    security(("api_key" = []))
)]
pub async fn get_device_connectivity(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Result<Json<ApiResponse<ConnectivityResponse>>, (axum::http::StatusCode, Json<ApiError>)> {
    validate_device_id(&device_id).map_err(api_err)?;

    match state.plugins.connectivity.sims(&device_id) {
        Some(sims) => {
            let response = ConnectivityResponse::new(&device_id, sims);
            Ok(Json(ApiResponse::ok(response)))
        }
        None => Err(api_err(Error::not_found(
            "connectivity_report",
            Some(device_id),
        ))),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn the_first_of_the_best_stands_for_all() {
        let sims = [(1, "LTE"), (3, "5G"), (3, "HSPA")];
        let sims = sims.map(|(signal_strength, network_type)| Sim {
            id: 1,
            name: None,
            signal_strength,
            network_type: network_type.to_string(),
        });
        let response = ConnectivityResponse::new("phone-1", sims.to_vec());
        assert_eq!(
            serde_json::to_value(response).unwrap(),
            serde_json::json!({
                "device_id": "phone-1",
                "signal_strength": 3,
                "network_type": "5G",
                "sims": [
                    { "id": 1, "signal_strength": 1, "network_type": "LTE" },
                    { "id": 1, "signal_strength": 3, "network_type": "5G" },
                    { "id": 1, "signal_strength": 3, "network_type": "HSPA" },
                ],
            })
        );
        let none = ConnectivityResponse::new("phone-1", vec![]);
        assert_eq!(none.signal_strength, -1, "it has no SIM, and says so");
    }
}
