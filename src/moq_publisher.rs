// MoQ publisher for streaming encoded video frames
// Adapted from hang-cli patterns for direct integration

use anyhow::{Context, Result};
use hang::{cmaf, moq_lite};
use std::io::Cursor;
use tokio::io::{AsyncRead, AsyncWrite};
use tracing::{debug, info, warn};
use url::Url;

use crate::{
    config::NetworkConfig,
    encoder::EncodedFrame,
    metrics::StreamingMetrics,
};

/// MoQ publisher that streams encoded frames
pub struct MoqPublisher {
    broadcast_producer: moq_lite::BroadcastProducer,
    session: Option<moq_lite::Session>,
    cmaf_writer: CmafStreamWriter,
    config: NetworkConfig,
    metrics: StreamingMetrics,
    connected: bool,
}

impl MoqPublisher {
    /// Create new MoQ publisher
    pub async fn new(config: NetworkConfig) -> Result<Self> {
        info!(
            "Initializing MoQ publisher for broadcast '{}'",
            config.broadcast_name
        );

        // Create broadcast for publishing
        let broadcast = moq_lite::Broadcast::produce();
        let cmaf_writer = CmafStreamWriter::new();
        let metrics = StreamingMetrics::new();

        Ok(Self {
            broadcast_producer: broadcast.producer,
            session: None,
            cmaf_writer,
            config,
            metrics,
            connected: false,
        })
    }

    /// Connect to MoQ relay server
    pub async fn connect(&mut self) -> Result<()> {
        info!("Connecting to MoQ relay: {}", self.config.relay_url);

        // Initialize MoQ client configuration
        let client_config = moq_native::ClientConfig::default();
        let client = client_config.init()?;

        // Connect to relay server
        let session = client
            .connect(self.config.relay_url.clone())
            .await
            .context("Failed to connect to MoQ relay")?;

        info!("Connected to MoQ relay, establishing session");

        // Create origin to publish broadcasts
        let origin = moq_lite::Origin::produce();
        origin.producer.publish_broadcast(
            &self.config.broadcast_name,
            self.broadcast_producer.consume(),
        );

        // Establish MoQ session
        let session = moq_lite::Session::connect(session, origin.consumer, None)
            .await
            .context("Failed to establish MoQ session")?;

        self.session = Some(session);
        self.connected = true;

        info!(
            "MoQ session established for broadcast '{}'",
            self.config.broadcast_name
        );

        Ok(())
    }

    /// Publish encoded frame to MoQ stream
    pub async fn publish_frame(&mut self, frame: EncodedFrame) -> Result<()> {
        if !self.connected {
            return Err(anyhow::anyhow!("Not connected to MoQ relay"));
        }

        debug!(
            "Publishing frame: pts={}, size={} packets, keyframe={}",
            frame.pts,
            frame.packets.len(),
            frame.is_keyframe
        );

        // Convert encoded frame to CMAF fragments
        let cmaf_data = self.cmaf_writer.write_frame(frame).await?;

        // Publish CMAF data to MoQ broadcast
        self.publish_cmaf_data(cmaf_data).await?;

        // Update metrics
        self.metrics.record_frame_published();

        Ok(())
    }

    /// Publish raw CMAF data to MoQ stream
    async fn publish_cmaf_data(&mut self, cmaf_data: Vec<u8>) -> Result<()> {
        // Create a reader from the CMAF data
        let mut cursor = Cursor::new(cmaf_data);

        // Use hang's CMAF import to convert to MoQ format
        let mut import = cmaf::Import::new(self.broadcast_producer.clone());

        // Initialize from CMAF data (this would normally be done once)
        // For streaming, we need to handle initialization differently
        if !self.cmaf_writer.is_initialized() {
            import
                .init_from(&mut cursor)
                .await
                .context("Failed to initialize CMAF import")?;
            self.cmaf_writer.set_initialized(true);
            cursor.set_position(0); // Reset for frame data
        }

        // Import frame data
        import
            .read_from(&mut cursor)
            .await
            .context("Failed to import CMAF frame data")?;

        Ok(())
    }

    /// Check if publisher is connected and healthy
    pub fn is_connected(&self) -> bool {
        self.connected && self.session.is_some()
    }

    /// Get streaming metrics
    pub fn get_metrics(&self) -> &StreamingMetrics {
        &self.metrics
    }

    /// Gracefully close the publisher
    pub async fn close(mut self) -> Result<()> {
        info!("Closing MoQ publisher");

        if let Some(session) = self.session.take() {
            // Close session gracefully
            session.close(moq_lite::Error::Cancel);

            // Give time for graceful shutdown
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }

        self.connected = false;
        info!("MoQ publisher closed");

        Ok(())
    }

    /// Handle connection errors and attempt reconnection
    pub async fn handle_error(&mut self, error: &anyhow::Error) -> Result<()> {
        warn!("MoQ publisher error: {:#}", error);

        // Mark as disconnected
        self.connected = false;
        self.session = None;

        // Attempt reconnection with exponential backoff
        let mut retry_count = 0;
        let max_retries = self.config.max_retries;

        while retry_count < max_retries {
            let backoff_duration = std::time::Duration::from_millis(
                (2_u64.pow(retry_count)).min(10) * 1000
            );

            warn!(
                "Attempting reconnection in {}ms (attempt {}/{})",
                backoff_duration.as_millis(),
                retry_count + 1,
                max_retries
            );

            tokio::time::sleep(backoff_duration).await;

            match self.connect().await {
                Ok(()) => {
                    info!("Reconnection successful");
                    return Ok(());
                }
                Err(e) => {
                    warn!("Reconnection failed: {:#}", e);
                    retry_count += 1;
                }
            }
        }

        Err(anyhow::anyhow!(
            "Failed to reconnect after {} attempts",
            max_retries
        ))
    }
}

/// CMAF stream writer for converting encoded frames
struct CmafStreamWriter {
    initialized: bool,
    sequence_number: u64,
}

impl CmafStreamWriter {
    fn new() -> Self {
        Self {
            initialized: false,
            sequence_number: 0,
        }
    }

    /// Convert encoded frame to CMAF fragment
    async fn write_frame(&mut self, frame: EncodedFrame) -> Result<Vec<u8>> {
        debug!(
            "Converting frame to CMAF: pts={}, keyframe={}",
            frame.pts, frame.is_keyframe
        );

        // This is a simplified implementation
        // A full implementation would properly construct CMAF fragments
        let mut cmaf_data = Vec::new();

        // Write CMAF fragment header
        self.write_fragment_header(&mut cmaf_data, &frame)?;

        // Write packet data
        for packet in &frame.packets {
            // Convert FFmpeg packet to CMAF format
            self.write_packet_data(&mut cmaf_data, packet)?;
        }

        self.sequence_number += 1;

        Ok(cmaf_data)
    }

    /// Write CMAF fragment header
    fn write_fragment_header(&self, buffer: &mut Vec<u8>, frame: &EncodedFrame) -> Result<()> {
        use std::io::Write;

        // Placeholder CMAF fragment header
        // In a real implementation, this would write proper MP4 boxes:
        // - moof (movie fragment)
        // - mfhd (movie fragment header)
        // - traf (track fragment)
        // - tfhd (track fragment header)
        // - tfdt (track fragment decode time)
        // - trun (track fragment run)

        let header = format!(
            "CMAF-FRAGMENT: seq={}, pts={}, keyframe={}\n",
            self.sequence_number, frame.pts, frame.is_keyframe
        );

        buffer.write_all(header.as_bytes())?;

        Ok(())
    }

    /// Write packet data in CMAF format
    fn write_packet_data(&self, buffer: &mut Vec<u8>, packet: &ffmpeg_next::Packet) -> Result<()> {
        // Write mdat box with packet data
        buffer.extend_from_slice(b"mdat");
        buffer.extend_from_slice(&(packet.size() as u32).to_be_bytes());
        buffer.extend_from_slice(packet.data().unwrap_or(&[]));

        Ok(())
    }

    fn is_initialized(&self) -> bool {
        self.initialized
    }

    fn set_initialized(&mut self, initialized: bool) {
        self.initialized = initialized;
    }
}

/// Network quality monitor for adaptive streaming
pub struct NetworkQualityMonitor {
    rtt_samples: Vec<std::time::Duration>,
    bandwidth_samples: Vec<u64>, // bytes per second
    packet_loss_rate: f32,
    max_samples: usize,
}

impl NetworkQualityMonitor {
    pub fn new() -> Self {
        Self {
            rtt_samples: Vec::new(),
            bandwidth_samples: Vec::new(),
            packet_loss_rate: 0.0,
            max_samples: 10,
        }
    }

    /// Record network round-trip time
    pub fn record_rtt(&mut self, rtt: std::time::Duration) {
        self.rtt_samples.push(rtt);
        if self.rtt_samples.len() > self.max_samples {
            self.rtt_samples.remove(0);
        }
    }

    /// Record bandwidth measurement
    pub fn record_bandwidth(&mut self, bytes_per_second: u64) {
        self.bandwidth_samples.push(bytes_per_second);
        if self.bandwidth_samples.len() > self.max_samples {
            self.bandwidth_samples.remove(0);
        }
    }

    /// Get current network quality assessment
    pub fn get_quality_assessment(&self) -> NetworkQuality {
        let avg_rtt = if self.rtt_samples.is_empty() {
            std::time::Duration::from_millis(50) // Default assumption
        } else {
            self.rtt_samples.iter().sum::<std::time::Duration>() / self.rtt_samples.len() as u32
        };

        let avg_bandwidth = if self.bandwidth_samples.is_empty() {
            5_000_000 // Default: 5 Mbps
        } else {
            self.bandwidth_samples.iter().sum::<u64>() / self.bandwidth_samples.len() as u64
        };

        NetworkQuality {
            rtt: avg_rtt,
            bandwidth_bps: avg_bandwidth,
            packet_loss_rate: self.packet_loss_rate,
            score: self.calculate_quality_score(avg_rtt, avg_bandwidth),
        }
    }

    /// Calculate overall quality score (0.0 = poor, 1.0 = excellent)
    fn calculate_quality_score(&self, rtt: std::time::Duration, bandwidth: u64) -> f32 {
        // RTT score: 0-50ms = 1.0, 50-200ms = 0.5, >200ms = 0.1
        let rtt_score = if rtt.as_millis() <= 50 {
            1.0
        } else if rtt.as_millis() <= 200 {
            1.0 - (rtt.as_millis() as f32 - 50.0) / 150.0 * 0.5
        } else {
            0.1
        };

        // Bandwidth score: >10Mbps = 1.0, 1-10Mbps = 0.5-1.0, <1Mbps = 0.1-0.5
        let bandwidth_mbps = bandwidth as f32 / 1_000_000.0;
        let bandwidth_score = if bandwidth_mbps >= 10.0 {
            1.0
        } else if bandwidth_mbps >= 1.0 {
            0.5 + (bandwidth_mbps - 1.0) / 9.0 * 0.5
        } else {
            0.1 + bandwidth_mbps * 0.4
        };

        // Loss score
        let loss_score = 1.0 - self.packet_loss_rate;

        // Weighted average
        rtt_score * 0.4 + bandwidth_score * 0.4 + loss_score * 0.2
    }
}

/// Network quality assessment
#[derive(Debug, Clone)]
pub struct NetworkQuality {
    pub rtt: std::time::Duration,
    pub bandwidth_bps: u64,
    pub packet_loss_rate: f32,
    pub score: f32, // 0.0-1.0
}

impl NetworkQuality {
    /// Suggest appropriate quality profile based on network conditions
    pub fn suggest_quality_profile<'a>(&self, available_profiles: &'a [crate::config::QualityProfile]) -> Option<&'a crate::config::QualityProfile> {
        // Select profile based on available bandwidth and quality score
        let target_bitrate = (self.bandwidth_bps as f32 * 0.8) as u32 / 1000; // 80% of available bandwidth in kbps
        
        available_profiles
            .iter()
            .filter(|profile| profile.bitrate_kbps <= target_bitrate)
            .max_by_key(|profile| profile.bitrate_kbps)
    }
}