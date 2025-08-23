// Wayland capture engine adapted from wl-screenrec patterns
// Supports both wlr-screencopy and ext-image-copy protocols

use anyhow::{anyhow, Context, Result};
use drm::{buffer::DrmFourcc, node::DrmNode};
use libc::dev_t;
use std::path::PathBuf;
use tracing::{debug, info, warn};
use wayland_client::{
    globals::{registry_queue_init, GlobalList, GlobalListContents}, 
    protocol::{wl_buffer::WlBuffer, wl_output::WlOutput, wl_registry::WlRegistry},
    Connection, Dispatch, EventQueue, QueueHandle,
};

// Re-export types we'll need
pub use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1,
    zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
};

/// DRM modifier for memory layout optimization
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DrmModifier(pub u64);

impl DrmModifier {
    pub const LINEAR: Self = Self(0);
}

/// Potential DMA-buf format with supported modifiers
#[derive(Debug, Clone)]
pub struct DmabufPotentialFormat {
    pub fourcc: DrmFourcc,
    pub modifiers: Vec<DrmModifier>,
}

/// Captured frame data with DMA-buf handle
#[derive(Debug, Clone)]
pub struct CapturedFrame {
    pub buffer: WlBuffer,
    pub width: u32,
    pub height: u32,
    pub format: DrmFourcc,
    pub timestamp: (u32, u32, u32), // tv_sec_hi, tv_sec_lo, tv_nsec
}

/// Configuration for capture session
#[derive(Debug, Clone)]
pub struct CaptureConfig {
    pub output_name: Option<String>,
    pub capture_cursor: bool,
    pub damage_tracking: bool,
}

/// Trait for different Wayland capture backends
pub trait CaptureBackend {
    fn initialize(&mut self, globals: &GlobalList, queue_handle: &QueueHandle<CaptureState>) -> Result<()>;
    fn start_capture(&mut self) -> Result<()>;
    fn queue_frame(&self, queue_handle: &QueueHandle<CaptureState>) -> Option<CapturedFrame>;
    fn get_name(&self) -> &'static str;
}

/// Main capture engine that manages different backends
pub struct CaptureEngine {
    connection: Connection,
    event_queue: EventQueue<CaptureState>,
    state: CaptureState,
    backend: Box<dyn CaptureBackend>,
}

/// Wayland event dispatch state
pub struct CaptureState {
    pub config: CaptureConfig,
    pub current_frame: Option<CapturedFrame>,
    pub drm_device: Option<PathBuf>,
    pub supported_formats: Vec<DmabufPotentialFormat>,
    pub selected_output: Option<WlOutput>,
    pub frame_ready: bool,
}

impl CaptureEngine {
    /// Create new capture engine with auto-detected backend
    pub async fn new(config: CaptureConfig) -> Result<Self> {
        info!("Initializing Wayland capture engine");
        
        // Connect to Wayland compositor
        eprintln!("DEBUG: Attempting to connect to Wayland compositor...");
        eprintln!("DEBUG: WAYLAND_DISPLAY = {:?}", std::env::var("WAYLAND_DISPLAY"));
        eprintln!("DEBUG: XDG_RUNTIME_DIR = {:?}", std::env::var("XDG_RUNTIME_DIR"));
        
        let connection = Connection::connect_to_env()
            .context("Failed to connect to Wayland compositor")?;
        
        eprintln!("DEBUG: Successfully connected to Wayland compositor!");
            
        eprintln!("DEBUG: Initializing Wayland registry...");
        let (globals, mut event_queue) = registry_queue_init(&connection)
            .context("Failed to initialize Wayland registry")?;
        eprintln!("DEBUG: Registry initialized successfully!");

        debug!("Connected to Wayland compositor, available globals:");
        for global in globals.contents().clone_list() {
            debug!("  {} v{}", global.interface, global.version);
        }

        // Initialize capture state
        let mut state = CaptureState {
            config: config.clone(),
            current_frame: None,
            drm_device: None,
            supported_formats: Vec::new(),
            selected_output: None,
            frame_ready: false,
        };

        // Auto-select best available capture backend
        eprintln!("DEBUG: Selecting capture backend...");
        let backend = Self::select_backend(&globals)?;
        eprintln!("DEBUG: Selected capture backend: {}", backend.get_name());
        info!("Selected capture backend: {}", backend.get_name());

        // Initialize the backend
        let queue_handle = event_queue.handle();
        let mut capture_engine = Self {
            connection,
            event_queue,
            state,
            backend,
        };

        capture_engine.backend.initialize(&globals, &queue_handle)?;
        
        // Find and select appropriate output
        capture_engine.select_output(&globals)?;
        
        Ok(capture_engine)
    }
    
    /// Select the best available capture backend
    fn select_backend(globals: &GlobalList) -> Result<Box<dyn CaptureBackend>> {
        eprintln!("DEBUG: Available Wayland protocols:");
        for global in globals.contents().clone_list() {
            eprintln!("  - {} v{}", global.interface, global.version);
        }
        
        // Prefer modern ext-image-copy protocol
        eprintln!("DEBUG: Checking for ext-image-copy-capture protocol...");
        if ExtImageCopyBackend::is_available(globals) {
            eprintln!("DEBUG: Found ext-image-copy-capture!");
            info!("Using ext-image-copy-capture protocol");
            return Ok(Box::new(ExtImageCopyBackend::new()));
        }
        
        // Fallback to wlr-screencopy
        eprintln!("DEBUG: Checking for wlr-screencopy protocol...");
        if WlrScreencopyBackend::is_available(globals) {
            eprintln!("DEBUG: Found wlr-screencopy!");
            info!("Using wlr-screencopy protocol");
            return Ok(Box::new(WlrScreencopyBackend::new()));
        }
        
        // Try Weston's capture protocol
        eprintln!("DEBUG: Checking for weston_capture protocol...");
        if WestonCaptureBackend::is_available(globals) {
            eprintln!("DEBUG: Found weston_capture!");
            info!("Using weston_capture protocol");
            return Ok(Box::new(WestonCaptureBackend::new()));
        }
        
        Err(anyhow!(
            "No supported capture protocol available. Compositor must support either:\n\
            - ext-image-copy-capture-v1 (modern)\n\
            - zwlr-screencopy-v1 (wlroots)\n\
            - weston_capture_v1 (Weston)\n\
            See README for supported compositors."
        ))
    }
    
    /// Find and select appropriate Wayland output
    fn select_output(&mut self, globals: &GlobalList) -> Result<()> {
        use wayland_client::protocol::wl_output::WlOutput;
        
        // Get all available outputs by iterating through globals
        let mut outputs = Vec::new();
        for global in globals.contents().clone_list() {
            if global.interface == "wl_output" {
                if let Ok(output) = globals.bind::<WlOutput, _, _>(&self.event_queue.handle(), global.version..=global.version, ()) {
                    outputs.push(output);
                }
            }
        }
        
        if outputs.is_empty() {
            return Err(anyhow!("No Wayland outputs found"));
        }
        
        // Select output based on config
        let selected = if let Some(target_name) = &self.state.config.output_name {
            // Find specific output by name (requires additional protocol support)
            warn!("Output selection by name not yet implemented, using primary output");
            outputs.into_iter().next()
        } else {
            // Use first/primary output
            outputs.into_iter().next()
        };
        
        match selected {
            Some(output) => {
                info!("Selected Wayland output for capture");
                self.state.selected_output = Some(output);
                Ok(())
            }
            None => Err(anyhow!("Failed to select Wayland output")),
        }
    }
    
    /// Start capturing frames
    pub async fn start_capture(&mut self) -> Result<()> {
        info!("Starting frame capture");
        self.backend.start_capture()?;
        Ok(())
    }
    
    /// Wait for and return the next captured frame
    pub async fn next_frame(&mut self) -> Result<CapturedFrame> {
        loop {
            // Dispatch pending Wayland events
            self.event_queue.blocking_dispatch(&mut self.state)
                .context("Failed to dispatch Wayland events")?;
                
            // Check if frame is ready
            if self.state.frame_ready {
                if let Some(frame) = self.state.current_frame.take() {
                    self.state.frame_ready = false;
                    return Ok(frame);
                }
            }
            
            // Queue next capture if needed
            if let Some(_frame_handle) = self.backend.queue_frame(&self.event_queue.handle()) {
                // Frame queued, continue loop to wait for completion
                continue;
            }
            
            // Small yield to prevent busy loop
            tokio::task::yield_now().await;
        }
    }
    
    /// Get capture capabilities and format information
    pub fn get_capabilities(&self) -> CaptureCapabilities {
        CaptureCapabilities {
            backend_name: self.backend.get_name().to_string(),
            drm_device: self.state.drm_device.clone(),
            supported_formats: self.state.supported_formats.clone(),
            damage_tracking: self.state.config.damage_tracking,
            cursor_capture: self.state.config.capture_cursor,
        }
    }
}

/// Information about capture capabilities
#[derive(Debug, Clone)]
pub struct CaptureCapabilities {
    pub backend_name: String,
    pub drm_device: Option<PathBuf>,
    pub supported_formats: Vec<DmabufPotentialFormat>,
    pub damage_tracking: bool,
    pub cursor_capture: bool,
}

// Backend implementations would go here...
// For brevity, I'll create stub implementations that can be filled out

/// ext-image-copy-capture backend (modern protocol)
struct ExtImageCopyBackend {
    // Backend-specific state
}

impl ExtImageCopyBackend {
    fn new() -> Self {
        Self {}
    }
}

impl ExtImageCopyBackend {
    fn is_available(globals: &GlobalList) -> bool {
        use wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1;
        use wayland_client::Proxy;
        // Check if the global exists
        globals.contents().clone_list().iter()
            .any(|global| global.interface == ExtImageCopyCaptureManagerV1::interface().name)
    }
}

impl CaptureBackend for ExtImageCopyBackend {
    fn initialize(&mut self, _globals: &GlobalList, _queue_handle: &QueueHandle<CaptureState>) -> Result<()> {
        // TODO: Initialize ext-image-copy protocol
        info!("Initializing ext-image-copy backend");
        Ok(())
    }
    
    fn start_capture(&mut self) -> Result<()> {
        // TODO: Start ext-image-copy capture session
        Ok(())
    }
    
    fn queue_frame(&self, _queue_handle: &QueueHandle<CaptureState>) -> Option<CapturedFrame> {
        // TODO: Queue capture frame
        None
    }
    
    fn get_name(&self) -> &'static str {
        "ext-image-copy-capture"
    }
}

/// wlr-screencopy backend (legacy protocol)
struct WlrScreencopyBackend {
    // Backend-specific state
}

impl WlrScreencopyBackend {
    fn new() -> Self {
        Self {}
    }
}

impl WlrScreencopyBackend {
    fn is_available(globals: &GlobalList) -> bool {
        use wayland_protocols_wlr::screencopy::v1::client::zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1;
        use wayland_client::Proxy;
        // Check if the global exists
        globals.contents().clone_list().iter()
            .any(|global| global.interface == ZwlrScreencopyManagerV1::interface().name)
    }
}

impl CaptureBackend for WlrScreencopyBackend {
    fn initialize(&mut self, _globals: &GlobalList, _queue_handle: &QueueHandle<CaptureState>) -> Result<()> {
        // TODO: Initialize wlr-screencopy protocol
        info!("Initializing wlr-screencopy backend");
        Ok(())
    }
    
    fn start_capture(&mut self) -> Result<()> {
        // TODO: Start wlr-screencopy capture
        Ok(())
    }
    
    fn queue_frame(&self, _queue_handle: &QueueHandle<CaptureState>) -> Option<CapturedFrame> {
        // TODO: Queue screencopy frame
        None
    }
    
    fn get_name(&self) -> &'static str {
        "wlr-screencopy"
    }
}

/// Weston capture backend (weston_capture_v1 protocol)
struct WestonCaptureBackend {
    // Backend-specific state
}

impl WestonCaptureBackend {
    fn new() -> Self {
        Self {}
    }
    
    fn is_available(globals: &GlobalList) -> bool {
        // Check if weston_capture_v1 global exists
        globals.contents().clone_list().iter()
            .any(|global| global.interface == "weston_capture_v1")
    }
}

impl CaptureBackend for WestonCaptureBackend {
    fn initialize(&mut self, _globals: &GlobalList, _queue_handle: &QueueHandle<CaptureState>) -> Result<()> {
        // TODO: Initialize weston_capture protocol
        info!("Initializing weston_capture backend");
        Ok(())
    }
    
    fn start_capture(&mut self) -> Result<()> {
        // TODO: Start weston_capture capture
        Ok(())
    }
    
    fn queue_frame(&self, _queue_handle: &QueueHandle<CaptureState>) -> Option<CapturedFrame> {
        // TODO: Queue weston capture frame
        None
    }
    
    fn get_name(&self) -> &'static str {
        "weston_capture"
    }
}

// Wayland event dispatch implementations
impl Dispatch<WlRegistry, GlobalListContents> for CaptureState {
    fn event(
        _state: &mut Self,
        _registry: &WlRegistry,
        _event: wayland_client::protocol::wl_registry::Event,
        _data: &GlobalListContents,
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        // Handle registry events if needed
    }
}

impl Dispatch<WlOutput, ()> for CaptureState {
    fn event(
        _state: &mut Self,
        _proxy: &WlOutput,
        _event: wayland_client::protocol::wl_output::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        // Handle output events if needed
    }
}

// Additional dispatch implementations would be added for each protocol...