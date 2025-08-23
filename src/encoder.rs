// Hardware-accelerated video encoder adapted from wl-screenrec patterns
// Supports VAAPI and experimental Vulkan acceleration

use anyhow::{anyhow, Context, Result};
use ffmpeg_next::{
    codec, encoder,
    ffi::{
        av_buffer_ref, av_buffer_unref, av_hwdevice_ctx_create, av_hwframe_ctx_alloc,
        av_hwframe_ctx_init, av_hwframe_get_buffer, AVHWFramesContext,
    },
    format::Pixel,
    frame::{self, video::Video},
    Dictionary, Rational,
};
use std::{ffi::CString, path::Path, ptr::null_mut};
use tracing::{debug, info, warn};

use crate::{
    capture::{CapturedFrame, DrmModifier},
    config::{HardwareConfig, QualityProfile, VideoCodec},
};

/// Hardware-accelerated video encoder
pub struct HardwareEncoder {
    hw_device_ctx: AvHwDeviceContext,
    hw_frame_ctx: AvHwFrameContext,
    encoder: encoder::Video,
    current_profile: QualityProfile,
    frame_count: u64,
    pts_timebase: Rational,
}

impl HardwareEncoder {
    /// Create new hardware encoder with specified configuration
    pub async fn new(
        hardware_config: HardwareConfig,
        initial_profile: QualityProfile,
        codec: VideoCodec,
    ) -> Result<Self> {
        info!(
            "Initializing hardware encoder: {} with {}",
            codec.hw_encoder_name(),
            hardware_config.dri_device.display()
        );

        // Initialize FFmpeg
        ffmpeg_next::init().context("Failed to initialize FFmpeg")?;

        // Create hardware device context
        let hw_device_ctx = if hardware_config.use_vulkan {
            AvHwDeviceContext::new_vulkan(&hardware_config.dri_device, false)?
        } else {
            AvHwDeviceContext::new_vaapi(&hardware_config.dri_device)?
        };

        // Create hardware frame context for the initial profile
        let sw_format = Self::determine_sw_format(codec)?;
        let hw_frame_ctx = hw_device_ctx.create_frame_context(
            sw_format,
            initial_profile.width as i32,
            initial_profile.height as i32,
            &[DrmModifier::LINEAR], // Conservative default
        )?;

        // Create encoder
        let encoder = Self::create_encoder(codec, &initial_profile, &hw_device_ctx)?;

        Ok(Self {
            hw_device_ctx,
            hw_frame_ctx,
            encoder,
            current_profile: initial_profile,
            frame_count: 0,
            pts_timebase: Rational::new(1, 90000), // 90kHz timebase for video
        })
    }

    /// Create FFmpeg encoder with hardware acceleration
    fn create_encoder(
        codec: VideoCodec,
        profile: &QualityProfile,
        hw_device_ctx: &AvHwDeviceContext,
    ) -> Result<encoder::Video> {
        // Find hardware encoder
        let encoder_name = codec.hw_encoder_name();
        let codec_impl = encoder::find_by_name(encoder_name)
            .ok_or_else(|| anyhow!("Hardware encoder '{}' not available", encoder_name))?;

        debug!("Creating encoder: {}", encoder_name);

        // Create encoder context
        let context = codec::Context::new();
        let mut encoder = context.encoder().video()?;

        // Set basic parameters
        encoder.set_width(profile.width);
        encoder.set_height(profile.height);
        encoder.set_format(hw_device_ctx.pixel_format());
        encoder.set_time_base(Rational::new(1, profile.fps as i32));
        encoder.set_frame_rate(Some(Rational::new(profile.fps as i32, 1)));

        // Set bitrate and rate control
        encoder.set_bit_rate(profile.bitrate_kbps as usize * 1000);
        encoder.set_max_bit_rate(profile.bitrate_kbps as usize * 1200); // +20% headroom

        // Set hardware device context
        unsafe {
            (*encoder.as_mut_ptr()).hw_device_ctx = av_buffer_ref(hw_device_ctx.as_ptr());
        }

        // Codec-specific settings
        let mut opts = Dictionary::new();
        match codec {
            VideoCodec::H264 => {
                opts.set("profile", "high");
                opts.set("level", "4.1");
                opts.set("preset", "fast"); // Balance quality/speed
                opts.set("tune", "zerolatency"); // Low latency streaming
                opts.set("rc_mode", "CBR"); // Constant bitrate for streaming
            }
            VideoCodec::H265 => {
                opts.set("profile", "main");
                opts.set("level", "4.1");
                opts.set("preset", "fast");
                opts.set("tune", "zerolatency");
                opts.set("rc_mode", "CBR");
            }
            VideoCodec::AV1 => {
                opts.set("profile", "main");
                opts.set("preset", "5"); // Balanced preset
                opts.set("rc_mode", "CBR");
            }
        }

        // Open encoder
        let encoder = encoder.open_with(opts)?;
        info!(
            "Hardware encoder initialized: {}x{} @ {}fps, {}kbps",
            profile.width, profile.height, profile.fps, profile.bitrate_kbps
        );

        Ok(encoder)
    }

    /// Determine appropriate software pixel format for codec
    fn determine_sw_format(codec: VideoCodec) -> Result<Pixel> {
        match codec {
            VideoCodec::H264 | VideoCodec::H265 => Ok(Pixel::NV12), // Most efficient for hardware
            VideoCodec::AV1 => Ok(Pixel::YUV420P), // AV1 standard
        }
    }

    /// Encode a captured frame to compressed data
    pub async fn encode_frame(&mut self, frame: CapturedFrame) -> Result<EncodedFrame> {
        debug!("Encoding frame {} ({}x{})", self.frame_count, frame.width, frame.height);

        // Save frame properties before moving
        let timestamp = frame.timestamp;
        let width = frame.width;
        let height = frame.height;

        // Convert captured frame to hardware frame
        let mut hw_frame = self.convert_to_hw_frame(frame).await?;

        // Set presentation timestamp
        let pts = self.frame_count as i64;
        hw_frame.set_pts(Some(pts));
        self.frame_count += 1;

        // Send frame to encoder
        self.encoder.send_frame(&hw_frame)?;

        // Receive encoded packets
        let mut packets = Vec::new();
        loop {
            let mut packet = ffmpeg_next::Packet::empty();
            match self.encoder.receive_packet(&mut packet) {
                Ok(()) => {
                    debug!(
                        "Encoded packet: {} bytes, pts={:?}, dts={:?}, keyframe={}",
                        packet.size(),
                        packet.pts(),
                        packet.dts(),
                        packet.is_key()
                    );
                    packets.push(packet);
                }
                Err(ffmpeg_next::Error::Other { errno: ffmpeg_sys_next::EAGAIN }) => {
                    // No more packets available right now
                    break;
                }
                Err(e) => return Err(e.into()),
            }
        }

        if packets.is_empty() {
            return Err(anyhow!("No packets produced by encoder"));
        }

        // Convert to our encoded frame format
        let is_keyframe = packets.iter().any(|p| p.is_key());
        Ok(EncodedFrame {
            packets,
            timestamp,
            width,
            height,
            is_keyframe,
            pts,
        })
    }

    /// Convert captured Wayland frame to hardware-accelerated frame
    async fn convert_to_hw_frame(&mut self, captured: CapturedFrame) -> Result<Video> {
        // This is a simplified conversion - in a full implementation,
        // we would need to handle DMA-buf imports properly
        
        // For now, allocate a new hardware frame from our pool
        let mut hw_frame = self.hw_frame_ctx.allocate_frame()?;
        
        // Set frame properties
        hw_frame.set_width(captured.width);
        hw_frame.set_height(captured.height);
        hw_frame.set_format(self.hw_device_ctx.pixel_format());
        
        // TODO: Import DMA-buf data into hardware frame
        // This requires mapping the Wayland buffer to our hardware context
        warn!("DMA-buf import not yet implemented - using placeholder frame");
        
        Ok(hw_frame)
    }

    /// Flush encoder and get remaining frames
    pub async fn flush(&mut self) -> Result<Vec<EncodedFrame>> {
        info!("Flushing encoder");
        
        // Send flush signal
        self.encoder.send_eof()?;
        
        // Collect remaining packets
        let mut frames = Vec::new();
        loop {
            let mut packet = ffmpeg_next::Packet::empty();
            match self.encoder.receive_packet(&mut packet) {
                Ok(()) => {
                    frames.push(EncodedFrame {
                        packets: vec![packet],
                        timestamp: (0, 0, 0), // Placeholder
                        width: self.current_profile.width,
                        height: self.current_profile.height,
                        is_keyframe: false,
                        pts: self.frame_count as i64,
                    });
                }
                Err(ffmpeg_next::Error::Eof) => break,
                Err(e) => return Err(e.into()),
            }
        }
        
        Ok(frames)
    }

    /// Update encoder for new quality profile (adaptive streaming)
    pub async fn update_quality(&mut self, new_profile: QualityProfile) -> Result<()> {
        if new_profile.width == self.current_profile.width
            && new_profile.height == self.current_profile.height
            && new_profile.fps == self.current_profile.fps
            && new_profile.bitrate_kbps == self.current_profile.bitrate_kbps
        {
            return Ok(()); // No change needed
        }

        info!(
            "Updating encoder quality: {}x{}@{}fps {}kbps -> {}x{}@{}fps {}kbps",
            self.current_profile.width,
            self.current_profile.height,
            self.current_profile.fps,
            self.current_profile.bitrate_kbps,
            new_profile.width,
            new_profile.height,
            new_profile.fps,
            new_profile.bitrate_kbps
        );

        // For resolution changes, we need to recreate the encoder
        if new_profile.width != self.current_profile.width
            || new_profile.height != self.current_profile.height
        {
            warn!("Resolution changes require encoder recreation - not yet implemented");
            // TODO: Implement encoder recreation for resolution changes
        } else {
            // For bitrate-only changes, we can update dynamically
            self.encoder.set_bit_rate(new_profile.bitrate_kbps as usize * 1000);
        }

        self.current_profile = new_profile;
        Ok(())
    }
}

/// Hardware device context wrapper
struct AvHwDeviceContext {
    ptr: *mut ffmpeg_sys_next::AVBufferRef,
    pixel_format: Pixel,
}

impl AvHwDeviceContext {
    /// Create VAAPI hardware device context
    fn new_vaapi(dri_device: &Path) -> Result<Self> {
        unsafe {
            let mut hw_device_ctx = null_mut();

            let mut opts = Dictionary::new();
            opts.set("connection_type", "drm");

            let dev_cstr = CString::new(dri_device.to_str().unwrap())?;
            let result = av_hwdevice_ctx_create(
                &mut hw_device_ctx,
                ffmpeg_sys_next::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI,
                dev_cstr.as_ptr(),
                opts.as_mut_ptr(),
                0,
            );

            if result != 0 {
                Err(ffmpeg_next::Error::from(result).into())
            } else {
                Ok(Self {
                    ptr: hw_device_ctx,
                    pixel_format: Pixel::VAAPI,
                })
            }
        }
    }

    /// Create Vulkan hardware device context (experimental)
    fn new_vulkan(dri_device: &Path, validation: bool) -> Result<Self> {
        unsafe {
            let mut hw_device_ctx_drm = null_mut();
            let mut hw_device_ctx = null_mut();

            let dev_cstr = CString::new(dri_device.to_str().unwrap())?;

            let mut opts = Dictionary::new();
            if validation {
                opts.set("debug", "validate");
            }

            // Create DRM device first
            let result = av_hwdevice_ctx_create(
                &mut hw_device_ctx_drm,
                ffmpeg_sys_next::AVHWDeviceType::AV_HWDEVICE_TYPE_DRM,
                dev_cstr.as_ptr(),
                null_mut(),
                0,
            );
            if result != 0 {
                return Err(ffmpeg_next::Error::from(result).into());
            }

            // Create derived Vulkan device
            let result = ffmpeg_sys_next::av_hwdevice_ctx_create_derived_opts(
                &mut hw_device_ctx,
                ffmpeg_sys_next::AVHWDeviceType::AV_HWDEVICE_TYPE_VULKAN,
                hw_device_ctx_drm,
                opts.as_mut_ptr(),
                0,
            );

            av_buffer_unref(&mut hw_device_ctx_drm);

            if result != 0 {
                Err(ffmpeg_next::Error::from(result).into())
            } else {
                Ok(Self {
                    ptr: hw_device_ctx,
                    pixel_format: Pixel::VULKAN,
                })
            }
        }
    }

    fn create_frame_context(
        &self,
        sw_format: Pixel,
        width: i32,
        height: i32,
        _modifiers: &[DrmModifier],
    ) -> Result<AvHwFrameContext> {
        unsafe {
            let hwframe = av_hwframe_ctx_alloc(self.ptr);
            let hwframe_ctx = &mut *((*hwframe).data as *mut AVHWFramesContext);

            hwframe_ctx.format = self.pixel_format.into();
            hwframe_ctx.sw_format = sw_format.into();
            hwframe_ctx.width = width;
            hwframe_ctx.height = height;
            hwframe_ctx.initial_pool_size = 8; // Pool size

            let result = av_hwframe_ctx_init(hwframe);
            if result != 0 {
                return Err(ffmpeg_next::Error::from(result).into());
            }

            Ok(AvHwFrameContext {
                ptr: av_buffer_ref(hwframe),
            })
        }
    }

    fn pixel_format(&self) -> Pixel {
        self.pixel_format
    }

    fn as_ptr(&self) -> *mut ffmpeg_sys_next::AVBufferRef {
        self.ptr
    }
}

impl Drop for AvHwDeviceContext {
    fn drop(&mut self) {
        unsafe {
            av_buffer_unref(&mut self.ptr);
        }
    }
}

/// Hardware frame context wrapper
struct AvHwFrameContext {
    ptr: *mut ffmpeg_sys_next::AVBufferRef,
}

impl AvHwFrameContext {
    fn allocate_frame(&mut self) -> Result<Video> {
        let mut frame = Video::empty();
        let result = unsafe { av_hwframe_get_buffer(self.ptr, frame.as_mut_ptr(), 0) };
        
        if result == 0 {
            Ok(frame)
        } else {
            Err(ffmpeg_next::Error::from(result).into())
        }
    }
}

impl Drop for AvHwFrameContext {
    fn drop(&mut self) {
        unsafe {
            av_buffer_unref(&mut self.ptr);
        }
    }
}

/// Encoded video frame ready for streaming
pub struct EncodedFrame {
    pub packets: Vec<ffmpeg_next::Packet>,
    pub timestamp: (u32, u32, u32), // Wayland timestamp
    pub width: u32,
    pub height: u32,
    pub is_keyframe: bool,
    pub pts: i64,
}