mod api;
mod capture;
#[cfg(feature = "cut-detection")]
mod cut_detection;
mod live;
mod osc;
mod parameters;
mod pose;

use std::{net::SocketAddr, sync::Arc};

#[cfg(not(feature = "cut-detection"))]
use std::time::Duration;

use clap::Parser;
use tokio::net::TcpListener;
use vrchat_osc::VRChatOSC;

use crate::pose::PoseState;

#[derive(Parser)]
#[command(
    version,
    about = "Expose the VRChat user camera pose and Spout captures over HTTP"
)]
struct Arguments {
    /// Delay after moving the camera before capturing a Spout frame, in milliseconds.
    #[cfg(not(feature = "cut-detection"))]
    #[arg(long, default_value_t = 45)]
    capture_delay: u64,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    env_logger::builder()
        .filter_level(log::LevelFilter::Info)
        .filter_module("vrchat_osc", log::LevelFilter::Warn)
        .init();
    let arguments = Arguments::parse();
    #[cfg(feature = "cut-detection")]
    let _ = arguments;

    let pose_state = Arc::new(PoseState::new());
    let capture_state = Arc::new(capture::CaptureState::new()?);
    let vrchat_osc = VRChatOSC::new(None).await?;
    let camera_stream_state = Arc::new(osc::CameraStreamState::default());
    let live_state = Arc::new(live::LiveState::new());
    let app = api::router(
        Arc::clone(&pose_state),
        Arc::clone(&vrchat_osc),
        Arc::clone(&capture_state),
        Arc::clone(&camera_stream_state),
        Arc::clone(&live_state),
        #[cfg(not(feature = "cut-detection"))]
        Duration::from_millis(arguments.capture_delay),
    );
    let listener = TcpListener::bind(SocketAddr::from(([0, 0, 0, 0], 3000))).await?;
    let port = listener.local_addr()?.port();

    osc::register_usercamera_service(
        &vrchat_osc,
        pose_state,
        Arc::clone(&camera_stream_state),
        live_state,
    )
    .await?;
    if let Err(error) = osc::initialize_camera_stream_state(&vrchat_osc, &camera_stream_state).await
    {
        log::warn!("Unable to query initial VRChat camera state: {error}");
    }

    log::info!("Pose API: http://localhost:{port}/usercamera/pose");
    log::info!("OSC API: http://localhost:{port}/osc");
    log::info!("Pose WebSocket: ws://localhost:{port}/usercamera/pose/ws");
    log::info!("Live OSC WebSocket: ws://localhost:{port}/osc/ws");
    log::info!("Capture API: http://localhost:{port}/usercamera/capture");
    log::info!("API documentation: http://localhost:{port}/swagger-ui/");
    log::info!("Press Ctrl+C to exit.");

    tokio::select! {
        result = axum::serve(listener, app) => result?,
        result = tokio::signal::ctrl_c() => result?,
    }

    vrchat_osc.shutdown().await?;
    Ok(())
}
