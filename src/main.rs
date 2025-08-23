// Ultra-low latency Wayland screen streaming via MoQ protocol
// Combines zero-copy DMA-buf capture with direct MoQ publishing

mod capture;
mod encoder;
mod moq_publisher;
mod pipeline;
mod config;
mod metrics;

use anyhow::{Context, Result};
use clap::Parser;
use config::StreamingConfig;
use pipeline::StreamingPipeline;
use tracing::{info, error};
use mio::{Events, Poll, Interest, Token};

/// Ultra-low latency Wayland screen streamer using MoQ protocol
#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
struct Args {
    /// MoQ relay server URL
    #[arg(
        long,
        default_value = "https://localhost:4443",
        help = "MoQ relay server URL (WebTransport endpoint)"
    )]
    url: url::Url,

    /// Broadcast name for the stream
    #[arg(
        long,
        default_value = "desktop",
        help = "Name of the broadcast stream"
    )]
    name: String,

    /// Target output name (e.g., DP-1, HDMI-A-1)
    #[arg(
        long,
        short,
        help = "Wayland output to capture (defaults to primary output)"
    )]
    output: Option<String>,

    /// Target framerate
    #[arg(
        long,
        default_value = "60",
        help = "Target framerate (fps)"
    )]
    fps: u32,

    /// Video codec to use
    #[arg(
        long,
        default_value = "h264",
        value_enum,
        help = "Video codec for encoding"
    )]
    codec: config::VideoCodec,

    /// Enable hardware acceleration
    #[arg(
        long,
        default_value = "true",
        help = "Use hardware-accelerated encoding (VAAPI/Vulkan)"
    )]
    hardware: bool,

    /// Capture cursor
    #[arg(
        long,
        default_value = "true", 
        help = "Include cursor in the capture"
    )]
    cursor: bool,

    /// Enable adaptive quality based on network conditions
    #[arg(
        long,
        help = "Enable adaptive quality scaling"
    )]
    adaptive: bool,

    /// DRI device path for hardware acceleration
    #[arg(
        long,
        help = "DRI device path (auto-detected if not specified)"
    )]
    dri_device: Option<String>,

    /// Verbose logging level
    #[arg(
        long,
        short,
        action = clap::ArgAction::Count,
        help = "Verbose logging (-v, -vv, -vvv)"
    )]
    verbose: u8,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    
    // Initialize tracing based on verbosity level
    let log_level = match args.verbose {
        0 => "info",
        1 => "debug", 
        2 => "trace",
        _ => "trace",
    };
    
    tracing_subscriber::fmt()
        .with_env_filter(format!("wayland_moq_streamer={log_level},hang={log_level},wayland_client={log_level}"))
        .init();

    info!(
        version = env!("CARGO_PKG_VERSION"),
        url = %args.url,
        name = %args.name,
        "Starting Wayland-MoQ streamer"
    );

    // Create streaming configuration
    let config = StreamingConfig {
        relay_url: args.url,
        broadcast_name: args.name,
        output_name: args.output,
        target_fps: args.fps,
        codec: args.codec,
        hardware_acceleration: args.hardware,
        capture_cursor: args.cursor,
        adaptive_quality: args.adaptive,
        dri_device: args.dri_device,
    };

    // Initialize and run the streaming pipeline
    match run_streaming_pipeline(config).await {
        Ok(()) => {
            info!("Streaming completed successfully");
            Ok(())
        }
        Err(e) => {
            error!("Streaming failed: {:#}", e);
            std::process::exit(1);
        }
    }
}

async fn run_streaming_pipeline(config: StreamingConfig) -> Result<()> {
    // Create the streaming pipeline
    let mut pipeline = StreamingPipeline::new(config)
        .await
        .context("Failed to initialize streaming pipeline")?;

    info!("Pipeline initialized, starting capture...");

    // Set up signal handling for graceful shutdown
    let mut signals = signal_hook_mio::v1_0::Signals::new(&[
        signal_hook::consts::SIGINT,
        signal_hook::consts::SIGTERM,
    ])?;

    // Run the streaming loop with signal handling
    tokio::select! {
        result = pipeline.run() => {
            result.context("Streaming pipeline error")
        }
        _ = wait_for_signal(&mut signals) => {
            info!("Received shutdown signal, stopping gracefully...");
            pipeline.shutdown().await?;
            Ok(())
        }
    }
}

async fn wait_for_signal(signals: &mut signal_hook_mio::v1_0::Signals) -> Result<()> {
    let mut poll = Poll::new()?;
    let mut events = Events::with_capacity(128);
    
    poll.registry().register(
        signals,
        Token(0),
        Interest::READABLE,
    )?;

    loop {
        poll.poll(&mut events, None)?;
        
        for event in events.iter() {
            if event.token() == Token(0) {
                // Process signals
                for signal in signals.pending() {
                    match signal {
                        signal_hook::consts::SIGINT | signal_hook::consts::SIGTERM => {
                            return Ok(());
                        }
                        _ => {}
                    }
                }
            }
        }
    }
}