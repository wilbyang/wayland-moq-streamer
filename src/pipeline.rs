// Main streaming pipeline that orchestrates capture → encoding → publishing

use anyhow::{Context, Result};
use std::time::{Duration, Instant};
use tokio::time::{interval, timeout};
use tracing::{debug, error, info, warn};

use crate::{
    capture::{CaptureConfig, CaptureEngine, CapturedFrame},
    config::{HardwareConfig, NetworkConfig, QualityProfile, StreamingConfig},
    encoder::{EncodedFrame, HardwareEncoder},
    metrics::{PerformanceProfiler, StreamingMetrics},
    moq_publisher::{MoqPublisher, NetworkQualityMonitor},
};

/// Main streaming pipeline coordinator
pub struct StreamingPipeline {
    // Core components
    capture_engine: CaptureEngine,
    encoder: HardwareEncoder,
    publisher: MoqPublisher,
    
    // Configuration
    config: StreamingConfig,
    current_quality: QualityProfile,
    quality_ladder: Vec<QualityProfile>,
    
    // Monitoring and metrics
    metrics: StreamingMetrics,
    network_monitor: NetworkQualityMonitor,
    performance_profiler: PerformanceProfiler,
    
    // Adaptive streaming state
    last_quality_change: Instant,
    quality_change_cooldown: Duration,
    
    // Flow control
    frame_interval: Duration,
    last_frame_time: Option<Instant>,
    
    // Health monitoring
    consecutive_errors: u32,
    max_consecutive_errors: u32,
}

impl StreamingPipeline {
    /// Initialize the complete streaming pipeline
    pub async fn new(config: StreamingConfig) -> Result<Self> {
        info!("Initializing streaming pipeline");
        
        // Initialize capture engine
        let capture_config = CaptureConfig {
            output_name: config.output_name.clone(),
            capture_cursor: config.capture_cursor,
            damage_tracking: true, // Enable for efficiency
        };
        
        let mut capture_engine = CaptureEngine::new(capture_config)
            .await
            .context("Failed to initialize capture engine")?;
            
        let capture_caps = capture_engine.get_capabilities();
        info!("Capture initialized: {} backend", capture_caps.backend_name);
        
        // Initialize hardware encoder
        let hardware_config = HardwareConfig::auto_detect(config.codec, config.dri_device.clone())?;
        
        // Create initial quality profile
        let initial_profile = QualityProfile {
            width: 1920, // Will be updated from capture
            height: 1080,
            bitrate_kbps: 4500,
            fps: config.target_fps,
        };
        
        let encoder = HardwareEncoder::new(
            hardware_config,
            initial_profile.clone(),
            config.codec,
        ).await.context("Failed to initialize hardware encoder")?;
        
        info!("Hardware encoder initialized: {}", config.codec.hw_encoder_name());
        
        // Initialize MoQ publisher
        let network_config = NetworkConfig::from_streaming_config(&config);
        let mut publisher = MoqPublisher::new(network_config)
            .await
            .context("Failed to initialize MoQ publisher")?;
            
        publisher.connect()
            .await
            .context("Failed to connect to MoQ relay")?;
            
        info!("MoQ publisher connected");
        
        // Generate quality ladder for adaptive streaming
        let quality_ladder = if config.adaptive_quality {
            QualityProfile::generate_ladder(
                initial_profile.width,
                initial_profile.height,
                initial_profile.fps,
            )
        } else {
            vec![initial_profile.clone()]
        };
        
        info!("Quality ladder: {} profiles available", quality_ladder.len());
        for (i, profile) in quality_ladder.iter().enumerate() {
            debug!("  Profile {}: {}x{}@{}fps {}kbps", 
                   i, profile.width, profile.height, profile.fps, profile.bitrate_kbps);
        }
        
        // Calculate frame timing
        let frame_interval = Duration::from_nanos(1_000_000_000 / config.target_fps as u64);
        
        Ok(Self {
            capture_engine,
            encoder,
            publisher,
            config,
            current_quality: initial_profile,
            quality_ladder,
            metrics: StreamingMetrics::new(),
            network_monitor: NetworkQualityMonitor::new(),
            performance_profiler: PerformanceProfiler::new(),
            last_quality_change: Instant::now(),
            quality_change_cooldown: Duration::from_secs(5), // Prevent rapid changes
            frame_interval,
            last_frame_time: None,
            consecutive_errors: 0,
            max_consecutive_errors: 10,
        })
    }
    
    /// Run the main streaming loop
    pub async fn run(&mut self) -> Result<()> {
        info!("Starting streaming pipeline");
        
        // Start capture
        self.capture_engine.start_capture().await
            .context("Failed to start capture")?;
            
        // Create frame rate limiter
        let mut frame_timer = interval(self.frame_interval);
        frame_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        
        // Create metrics reporting timer
        let mut metrics_timer = interval(Duration::from_secs(10));
        
        // Create adaptive quality timer
        let mut quality_timer = interval(Duration::from_secs(2));
        
        // Main streaming loop
        loop {
            tokio::select! {
                // Frame capture and processing
                _ = frame_timer.tick() => {
                    if let Err(e) = self.process_frame().await {
                        error!("Frame processing error: {:#}", e);
                        self.handle_pipeline_error(e).await?;
                    }
                }
                
                // Metrics reporting
                _ = metrics_timer.tick() => {
                    self.report_metrics();
                }
                
                // Adaptive quality adjustment
                _ = quality_timer.tick() => {
                    if self.config.adaptive_quality {
                        self.adjust_quality().await;
                    }
                }
            }
        }
    }
    
    /// Process a single frame through the pipeline
    async fn process_frame(&mut self) -> Result<()> {
        self.performance_profiler.start();
        let frame_start = Instant::now();
        
        // Capture frame with timeout
        let captured_frame = timeout(Duration::from_millis(100), 
            self.capture_engine.next_frame()
        ).await
        .context("Frame capture timeout")?
        .context("Frame capture failed")?;
        
        self.metrics.record_frame_captured();
        self.performance_profiler.checkpoint("capture");
        
        debug!("Processing frame {}x{} format={:?}", 
               captured_frame.width, captured_frame.height, captured_frame.format);
        
        // Check if we should skip this frame for frame rate limiting
        if let Some(last_time) = self.last_frame_time {
            let elapsed = frame_start.duration_since(last_time);
            if elapsed < self.frame_interval {
                self.metrics.record_frame_dropped();
                return Ok(());
            }
        }
        self.last_frame_time = Some(frame_start);
        
        // Encode frame
        let encoded_frame = self.encoder.encode_frame(captured_frame).await
            .context("Frame encoding failed")?;
            
        let encoding_latency = frame_start.elapsed();
        self.metrics.record_frame_encoded(encoding_latency);
        self.performance_profiler.checkpoint("encode");
        
        // Publish to MoQ
        let publish_start = Instant::now();
        self.publisher.publish_frame(encoded_frame).await
            .context("Frame publishing failed")?;
            
        let publish_latency = publish_start.elapsed();
        self.metrics.record_publish_latency(publish_latency);
        self.performance_profiler.checkpoint("publish");
        
        // Record end-to-end latency
        let total_latency = frame_start.elapsed();
        self.metrics.record_end_to_end_latency(total_latency);
        
        // Log performance profile for occasional frames
        if self.metrics.frames_published % 300 == 0 { // Every 5s at 60fps
            self.performance_profiler.log_profile("frame_pipeline");
        }
        
        // Reset error counter on successful frame
        self.consecutive_errors = 0;
        
        debug!("Frame processed successfully: total_latency={:.1}ms", total_latency.as_millis());
        
        Ok(())
    }
    
    /// Handle pipeline errors with recovery strategies
    async fn handle_pipeline_error(&mut self, error: anyhow::Error) -> Result<()> {
        self.consecutive_errors += 1;
        self.metrics.pipeline_errors += 1;
        
        warn!("Pipeline error ({}/{}): {:#}", 
              self.consecutive_errors, self.max_consecutive_errors, error);
        
        // If too many consecutive errors, try recovery strategies
        if self.consecutive_errors >= self.max_consecutive_errors {
            error!("Too many consecutive errors, attempting recovery");
            
            // Try to reconnect to MoQ relay
            if let Err(e) = self.publisher.handle_error(&error).await {
                error!("Failed to recover MoQ connection: {:#}", e);
                return Err(anyhow::anyhow!("Pipeline recovery failed"));
            }
            
            // Reset error counter after successful recovery
            self.consecutive_errors = 0;
            info!("Pipeline recovery successful");
        }
        
        Ok(())
    }
    
    /// Adjust streaming quality based on performance metrics
    async fn adjust_quality(&mut self) {
        // Don't adjust too frequently
        if self.last_quality_change.elapsed() < self.quality_change_cooldown {
            return;
        }
        
        let quality_metrics = self.metrics.get_quality_metrics();
        let network_quality = self.network_monitor.get_quality_assessment();
        
        debug!("Quality assessment: health={:.2}, drop_rate={:.2}%, latency={:.1}ms, network_score={:.2}",
               quality_metrics.health_score, 
               quality_metrics.drop_rate * 100.0,
               quality_metrics.avg_latency.as_millis(),
               network_quality.score);
        
        // Determine quality change direction
        let current_index = self.quality_ladder.iter()
            .position(|p| p.bitrate_kbps == self.current_quality.bitrate_kbps)
            .unwrap_or(0);
        
        let new_index = if quality_metrics.should_decrease_quality() || network_quality.score < 0.5 {
            // Decrease quality
            if current_index < self.quality_ladder.len() - 1 {
                Some(current_index + 1)
            } else {
                None
            }
        } else if quality_metrics.can_increase_quality() && network_quality.score > 0.8 {
            // Increase quality
            if current_index > 0 {
                Some(current_index - 1)
            } else {
                None
            }
        } else {
            None
        };
        
        if let Some(new_index) = new_index {
            let new_profile = self.quality_ladder[new_index].clone();
            
            info!("Changing quality: {}x{}@{}fps {}kbps -> {}x{}@{}fps {}kbps",
                  self.current_quality.width, self.current_quality.height,
                  self.current_quality.fps, self.current_quality.bitrate_kbps,
                  new_profile.width, new_profile.height,
                  new_profile.fps, new_profile.bitrate_kbps);
            
            // Update encoder quality
            if let Err(e) = self.encoder.update_quality(new_profile.clone()).await {
                warn!("Failed to update encoder quality: {:#}", e);
                return;
            }
            
            self.current_quality = new_profile;
            self.last_quality_change = Instant::now();
        }
    }
    
    /// Report current metrics
    fn report_metrics(&mut self) {
        if !self.publisher.is_connected() {
            warn!("Publisher disconnected");
            self.metrics.record_connection_drop();
        }
        
        let fps = self.metrics.get_fps();
        let health = self.metrics.get_health_score();
        let bitrate = self.metrics.get_bitrate_kbps();
        
        info!("Streaming: {:.1} fps, {:.1} kbps, health={:.2}/1.0, quality={}x{}@{}fps",
              fps, bitrate, health,
              self.current_quality.width, self.current_quality.height, self.current_quality.fps);
        
        // Detailed metrics every minute
        if self.metrics.frames_published > 0 && self.metrics.frames_published % 600 == 0 {
            self.metrics.log_summary();
        }
    }
    
    /// Gracefully shutdown the pipeline
    pub async fn shutdown(mut self) -> Result<()> {
        info!("Shutting down streaming pipeline");
        
        // Final metrics report
        self.metrics.log_summary();
        
        // Flush encoder
        if let Ok(remaining_frames) = self.encoder.flush().await {
            info!("Flushed {} remaining frames", remaining_frames.len());
            
            // Publish remaining frames
            for frame in remaining_frames {
                if let Err(e) = self.publisher.publish_frame(frame).await {
                    warn!("Failed to publish remaining frame: {:#}", e);
                }
            }
        }
        
        // Close publisher
        if let Err(e) = self.publisher.close().await {
            warn!("Error closing publisher: {:#}", e);
        }
        
        info!("Pipeline shutdown complete");
        Ok(())
    }
    
    /// Get current streaming statistics
    pub fn get_statistics(&self) -> PipelineStatistics {
        PipelineStatistics {
            session_duration: self.metrics.session_start.elapsed(),
            frames_processed: self.metrics.frames_published,
            current_fps: self.metrics.get_fps(),
            current_bitrate_kbps: self.metrics.get_bitrate_kbps(),
            current_quality: self.current_quality.clone(),
            health_score: self.metrics.get_health_score(),
            connection_status: self.publisher.is_connected(),
            total_errors: self.metrics.pipeline_errors,
        }
    }
}

/// Current pipeline statistics
#[derive(Debug, Clone)]
pub struct PipelineStatistics {
    pub session_duration: Duration,
    pub frames_processed: u64,
    pub current_fps: f64,
    pub current_bitrate_kbps: f64,
    pub current_quality: QualityProfile,
    pub health_score: f64,
    pub connection_status: bool,
    pub total_errors: u64,
}