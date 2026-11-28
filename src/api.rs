use std::sync::Arc;

#[cfg(not(feature = "cut-detection"))]
use std::time::Duration;

use axum::{
    Router,
    extract::{
        Path, Query, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Json, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use tower_http::cors::{Any, CorsLayer};
use utoipa::OpenApi;
use utoipa_swagger_ui::SwaggerUi;

use crate::{
    capture::CaptureState,
    live::{self, LiveMessage, LiveState},
    osc::{self, CameraStreamState},
    parameters::{self, SendError},
    pose::{CameraPose, SharedPoseState},
};

#[derive(OpenApi)]
#[openapi(
    paths(
        get_camera_pose,
        set_camera_pose,
        get_parameters,
        get_parameter_value,
        set_parameter,
        capture_camera_pose,
        camera_pose_websocket,
        live_osc_websocket
    ),
    components(schemas(CameraPose)),
    info(title = "User Camera Pose API", version = "0.1.0")
)]
struct ApiDoc;

#[derive(Clone)]
struct ApiState {
    pose_state: SharedPoseState,
    vrchat_osc: Arc<vrchat_osc::VRChatOSC>,
    capture_state: Arc<CaptureState>,
    camera_stream_state: Arc<CameraStreamState>,
    live_state: Arc<LiveState>,
    #[cfg(not(feature = "cut-detection"))]
    capture_delay: Duration,
    capture_request_lock: Arc<tokio::sync::Mutex<()>>,
}

pub fn router(
    pose_state: SharedPoseState,
    vrchat_osc: Arc<vrchat_osc::VRChatOSC>,
    capture_state: Arc<CaptureState>,
    camera_stream_state: Arc<CameraStreamState>,
    live_state: Arc<LiveState>,
    #[cfg(not(feature = "cut-detection"))] capture_delay: Duration,
) -> Router {
    Router::new()
        .route(
            "/usercamera/pose",
            get(get_camera_pose).post(set_camera_pose),
        )
        .route("/osc", get(get_parameters))
        .route("/osc/ws", get(live_osc_websocket))
        .route(
            "/osc/{*parameter}",
            get(get_parameter_value).post(set_parameter),
        )
        .route("/usercamera/pose/ws", get(camera_pose_websocket))
        .route("/usercamera/capture", post(capture_camera_pose))
        .merge(SwaggerUi::new("/swagger-ui").url("/api-docs/openapi.json", ApiDoc::openapi()))
        .layer(
            CorsLayer::new()
                .allow_origin(Any)
                .allow_methods(Any)
                .allow_headers(Any),
        )
        .with_state(ApiState {
            pose_state,
            vrchat_osc,
            capture_state,
            camera_stream_state,
            live_state,
            capture_request_lock: Arc::new(tokio::sync::Mutex::new(())),
            #[cfg(not(feature = "cut-detection"))]
            capture_delay,
        })
}

#[utoipa::path(
    get,
    path = "/usercamera/pose",
    responses((status = 200, description = "Current camera pose.", body = CameraPose))
)]
async fn get_camera_pose(State(state): State<ApiState>) -> Json<CameraPose> {
    Json(state.pose_state.get())
}

#[utoipa::path(
    post,
    path = "/usercamera/pose",
    request_body = CameraPose,
    responses(
        (status = 204, description = "Camera pose sent to VRChat and updated."),
        (status = 422, description = "Request body is not a six-element pose array."),
        (status = 502, description = "Unable to send the camera pose to VRChat.")
    )
)]
async fn set_camera_pose(
    State(state): State<ApiState>,
    Json(camera_pose): Json<CameraPose>,
) -> StatusCode {
    if let Err(error) = send_and_store_camera_pose(&state, camera_pose).await {
        log::error!("Failed to send camera pose to VRChat: {error}");
        return StatusCode::BAD_GATEWAY;
    }

    StatusCode::NO_CONTENT
}

async fn send_and_store_camera_pose(
    state: &ApiState,
    camera_pose: CameraPose,
) -> Result<(), vrchat_osc::Error> {
    osc::send_camera_pose(&state.vrchat_osc, camera_pose).await?;
    state.pose_state.update(camera_pose);
    Ok(())
}

#[utoipa::path(
    get,
    path = "/osc",
    responses(
        (status = 200, description = "VRChat's OSCQuery parameter tree, including each parameter's TYPE."),
        (status = 503, description = "VRChat's OSCQuery service is unavailable."),
        (status = 502, description = "Unable to query VRChat's OSCQuery service.")
    )
)]
async fn get_parameters(
    State(state): State<ApiState>,
) -> Result<Json<vrchat_osc::models::OscNode>, (StatusCode, String)> {
    let mut parameter_tree = parameters::get_all(&state.vrchat_osc)
        .await
        .map_err(|error| {
            log::error!("Failed to query VRChat parameters: {error}");
            (
                StatusCode::BAD_GATEWAY,
                "unable to query VRChat parameters".to_owned(),
            )
        })?
        .ok_or((
            StatusCode::SERVICE_UNAVAILABLE,
            "VRChat's OSCQuery service is unavailable".to_owned(),
        ))?;

    parameters::set_value(
        &mut parameter_tree,
        osc::USER_CAMERA_POSE_ADDRESS,
        state
            .pose_state
            .get()
            .0
            .into_iter()
            .map(|value| vrchat_osc::models::OscValue::Float(f64::from(value)))
            .collect(),
    );
    Ok(Json(parameter_tree))
}

#[utoipa::path(
    get,
    path = "/osc/{parameter}",
    params(("parameter" = String, Path, description = "OSC parameter path without its leading slash.")),
    responses(
        (status = 200, description = "Current OSC parameter value."),
        (status = 404, description = "Parameter was not found or has no current value."),
        (status = 502, description = "Unable to query VRChat's OSCQuery service.")
    )
)]
async fn get_parameter_value(
    State(state): State<ApiState>,
    Path(parameter): Path<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let parameter = format!("/{parameter}");
    if parameter == osc::USER_CAMERA_POSE_ADDRESS {
        return serde_json::to_value(state.pose_state.get())
            .map(Json)
            .map_err(|error| {
                log::error!("Failed to serialize the user camera pose: {error}");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "unable to serialize the user camera pose".to_owned(),
                )
            });
    }

    let node = parameters::get(&state.vrchat_osc, &parameter)
        .await
        .map_err(|error| {
            log::error!("Failed to query VRChat parameter {parameter}: {error}");
            (
                StatusCode::BAD_GATEWAY,
                "unable to query VRChat parameter".to_owned(),
            )
        })?
        .ok_or((StatusCode::NOT_FOUND, "parameter was not found".to_owned()))?;
    parameters::value(node)
        .map_err(|error| {
            log::error!("Failed to serialize VRChat parameter {parameter}: {error}");
            (
                StatusCode::BAD_GATEWAY,
                "unable to serialize VRChat parameter".to_owned(),
            )
        })?
        .map(Json)
        .ok_or((
            StatusCode::NOT_FOUND,
            "parameter has no current value".to_owned(),
        ))
}

#[utoipa::path(
    post,
    path = "/osc/{parameter}",
    params(("parameter" = String, Path, description = "OSC parameter path without its leading slash.")),
    request_body = Value,
    responses(
        (status = 204, description = "Parameter sent to VRChat."),
        (status = 403, description = "The user camera pose is set only through /usercamera/pose."),
        (status = 404, description = "Parameter was not found in VRChat's OSCQuery tree."),
        (status = 422, description = "Request body does not match the parameter TYPE."),
        (status = 502, description = "Unable to query or send the parameter to VRChat.")
    )
)]
async fn set_parameter(
    State(state): State<ApiState>,
    Path(parameter): Path<String>,
    Json(value): Json<Value>,
) -> Result<StatusCode, (StatusCode, String)> {
    let parameter = format!("/{parameter}");
    if parameter == osc::USER_CAMERA_POSE_ADDRESS {
        return Err((
            StatusCode::FORBIDDEN,
            "set the user camera pose through /usercamera/pose".to_owned(),
        ));
    }

    parameters::send(&state.vrchat_osc, &parameter, value)
        .await
        .map_err(|error| {
            let status = match &error {
                SendError::NotFound => StatusCode::NOT_FOUND,
                SendError::UnsupportedType | SendError::InvalidValue(_) => {
                    StatusCode::UNPROCESSABLE_ENTITY
                }
                SendError::Query(_) | SendError::Send(_) => StatusCode::BAD_GATEWAY,
            };
            log::error!("Failed to set VRChat parameter {parameter}: {error}");
            (status, error.to_string())
        })?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/usercamera/capture",
    request_body = CameraPose,
    responses(
        (status = 200, description = "PNG frame from the camera at the requested pose.", content_type = "image/png"),
        (status = 422, description = "Request body is not a six-element pose array."),
        (status = 502, description = "Unable to configure or move the VRChat camera."),
        (status = 503, description = "Spout capture is unavailable or did not produce a frame.")
    )
)]
async fn capture_camera_pose(
    State(state): State<ApiState>,
    Json(camera_pose): Json<CameraPose>,
) -> Result<Response, (StatusCode, String)> {
    // A Spout frame has no pose metadata. Serializing the full request prevents a later
    // request from moving the camera while this request waits for its post-move frame.
    let _capture_request_guard = state.capture_request_lock.lock().await;

    if let Err(error) =
        osc::configure_camera_stream(&state.vrchat_osc, &state.camera_stream_state).await
    {
        log::error!("Failed to configure VRChat camera streaming: {error}");
        return Err((
            StatusCode::BAD_GATEWAY,
            "unable to configure VRChat camera streaming".to_owned(),
        ));
    }

    if let Err(error) = osc::send_camera_pose(&state.vrchat_osc, camera_pose).await {
        log::error!("Failed to send capture camera pose: {error}");
        return Err((
            StatusCode::BAD_GATEWAY,
            "unable to move the VRChat camera".to_owned(),
        ));
    }
    state.pose_state.update(camera_pose);

    #[cfg(not(feature = "cut-detection"))]
    let capture = state.capture_state.capture_png_after(state.capture_delay);
    #[cfg(feature = "cut-detection")]
    let capture = state.capture_state.capture_png_on_cut();
    let png = capture.await.map_err(|error| {
        log::error!("Failed to capture Spout frame: {error}");
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "Spout did not produce a camera frame".to_owned(),
        )
    })?;
    Ok((
        [(header::CONTENT_TYPE, HeaderValue::from_static("image/png"))],
        png,
    )
        .into_response())
}

#[utoipa::path(
    get,
    path = "/usercamera/pose/ws",
    responses((status = 101, description = "Streams each subsequent camera pose as a JSON array."))
)]
async fn camera_pose_websocket(
    websocket: WebSocketUpgrade,
    State(state): State<ApiState>,
) -> Response {
    websocket.on_upgrade(move |socket| stream_camera_poses(socket, state.pose_state.subscribe()))
}

async fn stream_camera_poses(
    mut socket: WebSocket,
    mut pose_updates: tokio::sync::broadcast::Receiver<CameraPose>,
) {
    loop {
        match pose_updates.recv().await {
            Ok(camera_pose) => match serde_json::to_string(&camera_pose) {
                Ok(message) => {
                    if let Err(error) = socket.send(Message::Text(message.into())).await {
                        log::debug!("Camera pose websocket closed with an error: {error}");
                        break;
                    }
                }
                Err(error) => log::error!("Failed to serialize camera pose for websocket: {error}"),
            },
            Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                log::warn!("Camera pose websocket skipped {skipped} updates");
            }
            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
        }
    }
}

#[derive(Deserialize)]
struct LiveQuery {
    /// Only addresses starting with this prefix (default: everything).
    prefix: Option<String>,
}

#[utoipa::path(
    get,
    path = "/osc/ws",
    params(("prefix" = Option<String>, Query, description = "Only stream addresses starting with this prefix, e.g. /avatar/parameters.")),
    responses((status = 101, description = "First a snapshot of VRChat's current /avatar values ({\"type\":\"snapshot\",\"t\",\"values\":{address: value}}; values is empty when VRChat's OSCQuery is unavailable), then every OSC message VRChat sends, as it arrives: {\"type\":\"message\",\"t\",\"address\",\"value\"}. t is the receive time in Unix milliseconds."))
)]
async fn live_osc_websocket(
    websocket: WebSocketUpgrade,
    State(state): State<ApiState>,
    Query(query): Query<LiveQuery>,
) -> Response {
    // Subscribe before the snapshot is queried so no change falls between the two.
    let messages = state.live_state.subscribe();
    let prefix = query.prefix.unwrap_or_default();
    websocket.on_upgrade(move |socket| stream_live_osc(socket, state, messages, prefix))
}

async fn stream_live_osc(
    mut socket: WebSocket,
    state: ApiState,
    mut messages: tokio::sync::broadcast::Receiver<Arc<LiveMessage>>,
    prefix: String,
) {
    let t = live::unix_ms();
    let mut values = std::collections::BTreeMap::new();
    match parameters::get(&state.vrchat_osc, "/avatar").await {
        Ok(Some(node)) => live::flatten_values(&node, &mut values),
        Ok(None) => log::warn!("Live OSC snapshot: VRChat's OSCQuery service is unavailable"),
        Err(error) => log::warn!("Live OSC snapshot: unable to query VRChat: {error}"),
    }
    values.retain(|address, _| address.starts_with(&prefix));
    let snapshot = json!({ "type": "snapshot", "t": t, "values": values }).to_string();
    if socket.send(Message::Text(snapshot.into())).await.is_err() {
        return;
    }

    loop {
        tokio::select! {
            received = messages.recv() => match received {
                Ok(message) => {
                    if !message.address.starts_with(&prefix) {
                        continue;
                    }
                    let text = json!({
                        "type": "message",
                        "t": message.t,
                        "address": message.address,
                        "value": message.value,
                    })
                    .to_string();
                    if let Err(error) = socket.send(Message::Text(text.into())).await {
                        log::debug!("Live OSC websocket closed with an error: {error}");
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                    log::warn!("Live OSC websocket skipped {skipped} messages");
                    let text = json!({ "type": "lagged", "t": live::unix_ms(), "skipped": skipped }).to_string();
                    if socket.send(Message::Text(text.into())).await.is_err() {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            },
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                Some(Ok(_)) => {}
            },
        }
    }
}
