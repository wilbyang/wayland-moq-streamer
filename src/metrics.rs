// Performance metrics and monitoring for the streaming pipeline

use std::time::{Duration, Instant};
use tracing::{debug, info};

/// Comprehensive streaming metrics
#[derive(Debug, Clone)]
pub struct StreamingMetrics {
    // Frame capture metrics
    pub frames_captured: u64,
    pub frames_dropped: u64,
    pub capture_latency: MovingAverage,
    
    // Encoding metrics  
    pub frames_encoded: u64,
    pub encoding_latency: MovingAverage,
    pub encoding_errors: u64,
    
    // Publishing metrics
    pub frames_published: u64,
    pub publish_latency: MovingAverage,
    pub publish_errors: u64,
    
    // Network metrics
    pub bytes_transmitted: u64,
    pub network_errors: u64,
    pub connection_drops: u64,
    
    // Overall pipeline metrics
    pub end_to_end_latency: MovingAverage,
    pub pipeline_errors: u64,
    
    // Timing
    pub session_start: Instant,
    pub last_frame_time: Option<Instant>,
}

impl StreamingMetrics {
    /// Create new metrics tracker
    pub fn new() -> Self {
        Self {
            frames_captured: 0,
            frames_dropped: 0,
            capture_latency: MovingAverage::new(100),
            
            frames_encoded: 0,
            encoding_latency: MovingAverage::new(100),
            encoding_errors: 0,
            
            frames_published: 0,
            publish_latency: MovingAverage::new(100),
            publish_errors: 0,
            
            bytes_transmitted: 0,
            network_errors: 0,
            connection_drops: 0,
            
            end_to_end_latency: MovingAverage::new(100),
            pipeline_errors: 0,
            
            session_start: Instant::now(),
            last_frame_time: None,
        }
    }
    
    /// Record frame capture
    pub fn record_frame_captured(&mut self) {
        self.frames_captured += 1;
        self.last_frame_time = Some(Instant::now());
        
        if self.frames_captured % 60 == 0 {
            debug!("Captured {} frames", self.frames_captured);
        }
    }
    
    /// Record frame capture latency
    pub fn record_capture_latency(&mut self, latency: Duration) {
        self.capture_latency.add_sample(latency);
    }
    
    /// Record dropped frame
    pub fn record_frame_dropped(&mut self) {
        self.frames_dropped += 1;
        debug!("Frame dropped (total: {})", self.frames_dropped);
    }
    
    /// Record frame encoding completion
    pub fn record_frame_encoded(&mut self, latency: Duration) {
        self.frames_encoded += 1;
        self.encoding_latency.add_sample(latency);
        
        if self.frames_encoded % 60 == 0 {
            debug!(
                "Encoded {} frames, avg latency: {:.2}ms",
                self.frames_encoded,
                self.encoding_latency.average().as_millis()
            );
        }
    }
    
    /// Record encoding error
    pub fn record_encoding_error(&mut self) {
        self.encoding_errors += 1;
        self.pipeline_errors += 1;
        debug!("Encoding error (total: {})", self.encoding_errors);
    }
    
    /// Record frame publishing completion
    pub fn record_frame_published(&mut self) {
        self.frames_published += 1;
        
        if self.frames_published % 60 == 0 {
            debug!("Published {} frames", self.frames_published);
        }
    }
    
    /// Record publishing latency
    pub fn record_publish_latency(&mut self, latency: Duration) {
        self.publish_latency.add_sample(latency);
    }
    
    /// Record publishing error
    pub fn record_publish_error(&mut self) {
        self.publish_errors += 1;
        self.pipeline_errors += 1;
        debug!("Publishing error (total: {})", self.publish_errors);
    }
    
    /// Record network data transmission
    pub fn record_bytes_transmitted(&mut self, bytes: u64) {
        self.bytes_transmitted += bytes;
    }
    
    /// Record network error
    pub fn record_network_error(&mut self) {
        self.network_errors += 1;
        self.pipeline_errors += 1;
        debug!("Network error (total: {})", self.network_errors);
    }
    
    /// Record connection drop
    pub fn record_connection_drop(&mut self) {
        self.connection_drops += 1;
        self.pipeline_errors += 1;
        info!("Connection dropped (total: {})", self.connection_drops);
    }
    
    /// Record end-to-end frame latency
    pub fn record_end_to_end_latency(&mut self, latency: Duration) {
        self.end_to_end_latency.add_sample(latency);
    }
    
    /// Get current frames per second
    pub fn get_fps(&self) -> f64 {
        let elapsed = self.session_start.elapsed();
        if elapsed.as_secs() == 0 {
            return 0.0;
        }
        
        self.frames_published as f64 / elapsed.as_secs_f64()
    }
    
    /// Get frame drop rate
    pub fn get_drop_rate(&self) -> f64 {
        let total_frames = self.frames_captured + self.frames_dropped;
        if total_frames == 0 {
            return 0.0;
        }
        
        self.frames_dropped as f64 / total_frames as f64
    }
    
    /// Get average bitrate in kbps
    pub fn get_bitrate_kbps(&self) -> f64 {
        let elapsed = self.session_start.elapsed();
        if elapsed.as_secs() == 0 {
            return 0.0;
        }
        
        (self.bytes_transmitted as f64 * 8.0) / (elapsed.as_secs_f64() * 1000.0)
    }
    
    /// Get pipeline health score (0.0 = poor, 1.0 = excellent)
    pub fn get_health_score(&self) -> f64 {
        let total_operations = self.frames_captured.max(1);
        let error_rate = self.pipeline_errors as f64 / total_operations as f64;
        let drop_rate = self.get_drop_rate();
        let latency_score = self.get_latency_score();
        
        // Combine factors into overall health score
        let error_score = (1.0 - error_rate).max(0.0);
        let drop_score = (1.0 - drop_rate).max(0.0);
        
        (error_score * 0.4 + drop_score * 0.3 + latency_score * 0.3).min(1.0)
    }
    
    /// Get latency performance score
    fn get_latency_score(&self) -> f64 {
        let avg_latency = self.end_to_end_latency.average();
        
        // Score based on latency thresholds
        if avg_latency <= Duration::from_millis(50) {
            1.0 // Excellent
        } else if avg_latency <= Duration::from_millis(100) {
            0.8 // Good
        } else if avg_latency <= Duration::from_millis(200) {
            0.6 // Fair
        } else if avg_latency <= Duration::from_millis(500) {
            0.4 // Poor
        } else {
            0.2 // Very poor
        }
    }
    
    /// Log comprehensive metrics summary
    pub fn log_summary(&self) {
        info!("=== Streaming Metrics Summary ===");
        info!("Session duration: {:.1}s", self.session_start.elapsed().as_secs_f64());
        info!("Frames: captured={}, encoded={}, published={}, dropped={}", 
              self.frames_captured, self.frames_encoded, self.frames_published, self.frames_dropped);
        info!("FPS: {:.1}", self.get_fps());
        info!("Drop rate: {:.2}%", self.get_drop_rate() * 100.0);
        info!("Bitrate: {:.1} kbps", self.get_bitrate_kbps());
        info!("Latencies (avg): capture={:.1}ms, encoding={:.1}ms, publish={:.1}ms, e2e={:.1}ms",
              self.capture_latency.average().as_millis(),
              self.encoding_latency.average().as_millis(), 
              self.publish_latency.average().as_millis(),
              self.end_to_end_latency.average().as_millis());
        info!("Errors: encoding={}, publish={}, network={}, connections_dropped={}",
              self.encoding_errors, self.publish_errors, self.network_errors, self.connection_drops);
        info!("Health score: {:.2}/1.0", self.get_health_score());
        info!("Total data transmitted: {:.2} MB", self.bytes_transmitted as f64 / 1_048_576.0);
    }
    
    /// Get metrics suitable for adaptive quality decisions
    pub fn get_quality_metrics(&self) -> QualityMetrics {
        QualityMetrics {
            avg_fps: self.get_fps(),
            drop_rate: self.get_drop_rate(),
            avg_bitrate_kbps: self.get_bitrate_kbps(),
            avg_latency: self.end_to_end_latency.average(),
            health_score: self.get_health_score(),
            encoding_load: self.encoding_latency.average(),
        }
    }
}

impl Default for StreamingMetrics {
    fn default() -> Self {
        Self::new()
    }
}

/// Metrics specifically for quality adaptation decisions
#[derive(Debug, Clone)]
pub struct QualityMetrics {
    pub avg_fps: f64,
    pub drop_rate: f64,
    pub avg_bitrate_kbps: f64,
    pub avg_latency: Duration,
    pub health_score: f64,
    pub encoding_load: Duration,
}

impl QualityMetrics {
    /// Determine if quality should be decreased
    pub fn should_decrease_quality(&self) -> bool {
        self.drop_rate > 0.05  // >5% drop rate
            || self.health_score < 0.7  // Poor health
            || self.avg_latency > Duration::from_millis(200)  // High latency
            || self.encoding_load > Duration::from_millis(25)  // Encoding overload
    }
    
    /// Determine if quality can be increased
    pub fn can_increase_quality(&self) -> bool {
        self.drop_rate < 0.01  // <1% drop rate
            && self.health_score > 0.9  // Excellent health
            && self.avg_latency < Duration::from_millis(50)  // Low latency
            && self.encoding_load < Duration::from_millis(10)  // Light encoding load
    }
}

/// Moving average calculator for metrics
#[derive(Debug, Clone)]
pub struct MovingAverage {
    samples: Vec<Duration>,
    max_samples: usize,
    sum: Duration,
}

impl MovingAverage {
    pub fn new(max_samples: usize) -> Self {
        Self {
            samples: Vec::new(),
            max_samples,
            sum: Duration::ZERO,
        }
    }
    
    pub fn add_sample(&mut self, sample: Duration) {
        if self.samples.len() >= self.max_samples {
            // Remove oldest sample
            let oldest = self.samples.remove(0);
            self.sum -= oldest;
        }
        
        self.samples.push(sample);
        self.sum += sample;
    }
    
    pub fn average(&self) -> Duration {
        if self.samples.is_empty() {
            Duration::ZERO
        } else {
            self.sum / self.samples.len() as u32
        }
    }
    
    pub fn count(&self) -> usize {
        self.samples.len()
    }
}

/// Performance profiler for detailed timing analysis
pub struct PerformanceProfiler {
    start_time: Option<Instant>,
    measurements: Vec<(String, Duration)>,
}

impl PerformanceProfiler {
    pub fn new() -> Self {
        Self {
            start_time: None,
            measurements: Vec::new(),
        }
    }
    
    pub fn start(&mut self) {
        self.start_time = Some(Instant::now());
        self.measurements.clear();
    }
    
    pub fn checkpoint(&mut self, name: &str) {
        if let Some(start) = self.start_time {
            let elapsed = start.elapsed();
            self.measurements.push((name.to_string(), elapsed));
        }
    }
    
    pub fn finish(&mut self) -> Vec<(String, Duration)> {
        std::mem::take(&mut self.measurements)
    }
    
    pub fn log_profile(&self, context: &str) {
        if self.measurements.is_empty() {
            return;
        }
        
        debug!("Performance profile for {}: ", context);
        let mut last_time = Duration::ZERO;
        
        for (name, total_time) in &self.measurements {
            let delta = *total_time - last_time;
            debug!("  {}: +{:.2}ms (total: {:.2}ms)", name, delta.as_millis(), total_time.as_millis());
            last_time = *total_time;
        }
    }
}

impl Default for PerformanceProfiler {
    fn default() -> Self {
        Self::new()
    }
}