// Configuration structures and types for the streaming pipeline

use std::path::PathBuf;
use clap::ValueEnum;
use url::Url;

/// Main configuration for the streaming pipeline
#[derive(Debug, Clone)]
pub struct StreamingConfig {
    /// MoQ relay server URL
    pub relay_url: Url,
    
    /// Name of the broadcast stream
    pub broadcast_name: String,
    
    /// Specific Wayland output to capture (None = primary)
    pub output_name: Option<String>,
    
    /// Target framerate
    pub target_fps: u32,
    
    /// Video codec to use
    pub codec: VideoCodec,
    
    /// Enable hardware acceleration
    pub hardware_acceleration: bool,
    
    /// Capture cursor
    pub capture_cursor: bool,
    
    /// Enable adaptive quality
    pub adaptive_quality: bool,
    
    /// DRI device path for hardware acceleration
    pub dri_device: Option<String>,
}

/// Supported video codecs
#[derive(Debug, Clone, Copy, ValueEnum, PartialEq, Eq)]
pub enum VideoCodec {
    /// H.264/AVC - Universal compatibility
    H264,
    /// H.265/HEVC - Better compression
    H265,
    /// AV1 - Next-gen codec
    AV1,
}

impl VideoCodec {
    /// Get FFmpeg encoder name for hardware acceleration
    pub fn hw_encoder_name(&self) -> &'static str {
        match self {
            VideoCodec::H264 => "h264_vaapi",
            VideoCodec::H265 => "hevc_vaapi", 
            VideoCodec::AV1 => "av1_vaapi",
        }
    }
    
    /// Get FFmpeg encoder name for software encoding
    pub fn sw_encoder_name(&self) -> &'static str {
        match self {
            VideoCodec::H264 => "libx264",
            VideoCodec::H265 => "libx265",
            VideoCodec::AV1 => "libaom-av1",
        }
    }
    
    /// Get codec string for CMAF/MP4
    pub fn cmaf_codec_string(&self) -> &'static str {
        match self {
            VideoCodec::H264 => "avc1",
            VideoCodec::H265 => "hev1", 
            VideoCodec::AV1 => "av01",
        }
    }
}

/// Quality profile for adaptive streaming
#[derive(Debug, Clone)]
pub struct QualityProfile {
    pub width: u32,
    pub height: u32,
    pub bitrate_kbps: u32,
    pub fps: u32,
}

impl QualityProfile {
    /// Generate quality ladder for adaptive streaming
    pub fn generate_ladder(base_width: u32, base_height: u32, base_fps: u32) -> Vec<Self> {
        vec![
            // 4K60 - Ultra quality
            QualityProfile {
                width: base_width.min(3840),
                height: base_height.min(2160), 
                bitrate_kbps: 15000,
                fps: base_fps,
            },
            // 1440p60 - High quality
            QualityProfile {
                width: base_width.min(2560),
                height: base_height.min(1440),
                bitrate_kbps: 8000,
                fps: base_fps,
            },
            // 1080p60 - Standard quality
            QualityProfile {
                width: base_width.min(1920),
                height: base_height.min(1080),
                bitrate_kbps: 4500,
                fps: base_fps,
            },
            // 1080p30 - Reduced framerate
            QualityProfile {
                width: base_width.min(1920),
                height: base_height.min(1080),
                bitrate_kbps: 2500,
                fps: (base_fps / 2).max(15),
            },
            // 720p30 - Low quality
            QualityProfile {
                width: base_width.min(1280),
                height: base_height.min(720),
                bitrate_kbps: 1200,
                fps: (base_fps / 2).max(15),
            },
            // 480p30 - Minimum quality
            QualityProfile {
                width: base_width.min(854),
                height: base_height.min(480),
                bitrate_kbps: 600,
                fps: (base_fps / 2).max(15),
            },
        ]
    }
}

/// Configuration for hardware acceleration
#[derive(Debug, Clone)]
pub struct HardwareConfig {
    /// DRI device path (e.g., /dev/dri/renderD128)
    pub dri_device: PathBuf,
    
    /// Whether to use Vulkan (experimental)
    pub use_vulkan: bool,
    
    /// Hardware encoder to use
    pub encoder_name: String,
    
    /// Buffer pool size
    pub buffer_pool_size: usize,
}

impl HardwareConfig {
    /// Auto-detect hardware configuration
    pub fn auto_detect(codec: VideoCodec, dri_device: Option<String>) -> anyhow::Result<Self> {
        use std::fs;
        use anyhow::{anyhow, Context};

        // Determine DRI device
        let dri_device = if let Some(device) = dri_device {
            PathBuf::from(device)
        } else {
            // Auto-detect primary render device
            let render_devices: Vec<_> = fs::read_dir("/dev/dri")?
                .filter_map(|entry| {
                    let entry = entry.ok()?;
                    let name = entry.file_name();
                    let name_str = name.to_str()?;
                    if name_str.starts_with("renderD") {
                        Some(entry.path())
                    } else {
                        None
                    }
                })
                .collect();
                
            render_devices.first()
                .ok_or_else(|| anyhow!("No render devices found in /dev/dri"))?
                .clone()
        };

        // Verify device exists and is accessible
        if !dri_device.exists() {
            return Err(anyhow!("DRI device {:?} does not exist", dri_device));
        }

        Ok(HardwareConfig {
            dri_device,
            use_vulkan: false, // Conservative default
            encoder_name: codec.hw_encoder_name().to_string(),
            buffer_pool_size: 8, // Reasonable default
        })
    }
}

/// Network configuration for MoQ publishing
#[derive(Debug, Clone)]
pub struct NetworkConfig {
    /// MoQ relay URL
    pub relay_url: Url,
    
    /// Broadcast name
    pub broadcast_name: String,
    
    /// Connection timeout
    pub connect_timeout: std::time::Duration,
    
    /// Retry attempts
    pub max_retries: u32,
}

impl NetworkConfig {
    pub fn from_streaming_config(config: &StreamingConfig) -> Self {
        Self {
            relay_url: config.relay_url.clone(),
            broadcast_name: config.broadcast_name.clone(),
            connect_timeout: std::time::Duration::from_secs(10),
            max_retries: 3,
        }
    }
}