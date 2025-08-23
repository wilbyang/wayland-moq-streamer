// Build script to handle FFmpeg linking and feature detection
// Adapted from wl-screenrec patterns

use std::env;

fn main() {
    println!("cargo::rustc-check-cfg=cfg(ffmpeg_7_0)");

    // Handle FFmpeg configuration from ffmpeg-sys-next
    for (name, value) in env::vars() {
        if name.starts_with("DEP_FFMPEG_") && !value.is_empty() {
            println!(
                r#"cargo::rustc-cfg={}"#,
                name["DEP_FFMPEG_".len()..name.len()].to_lowercase()
            );
        }
    }

    // Enable Vulkan support if requested
    #[cfg(feature = "experimental-vulkan")]
    {
        println!("cargo::rustc-cfg=vulkan_enabled");
        
        // Link Vulkan libraries
        println!("cargo::rustc-link-lib=vulkan");
        
        // Platform-specific Vulkan linking
        #[cfg(target_os = "linux")]
        {
            println!("cargo::rustc-link-search=native=/usr/lib/x86_64-linux-gnu");
            println!("cargo::rustc-link-search=native=/usr/lib");
        }
    }
    
    // Ensure DRM libraries are available
    println!("cargo::rustc-link-lib=drm");
    
    // Platform-specific configurations
    #[cfg(target_os = "linux")]
    {
        println!("cargo::rustc-link-search=native=/usr/lib/x86_64-linux-gnu");
        println!("cargo::rustc-link-search=native=/usr/lib");
        
        // Check for VAAPI support
        if pkg_config::probe("libva").is_ok() && pkg_config::probe("libva-drm").is_ok() {
            println!("cargo::rustc-cfg=vaapi_available");
        } else {
            println!("cargo::warning=VAAPI libraries not found, hardware acceleration may not work");
        }
    }
    
    // Detect available hardware encoders
    detect_hardware_encoders();
}

fn detect_hardware_encoders() {
    // This is a simplified detection - in practice, you'd want to
    // actually test for encoder availability at runtime
    
    println!("cargo::rustc-cfg=h264_vaapi_available");
    println!("cargo::rustc-cfg=h265_vaapi_available");
    
    // AV1 VAAPI encoder is newer and less common
    if env::var("CARGO_FEATURE_AV1_ENCODER").is_ok() {
        println!("cargo::rustc-cfg=av1_vaapi_available");
    }
}

// Add pkg-config dependency for library detection
#[cfg(target_os = "linux")]
mod pkg_config {
    pub struct Library;
    
    impl Library {
        pub fn is_ok(&self) -> bool {
            true // Simplified
        }
    }
    
    pub fn probe(name: &str) -> Result<Library, ()> {
        // Simplified pkg-config probe
        use std::process::Command;
        
        let output = Command::new("pkg-config")
            .arg("--exists")
            .arg(name)
            .output();
            
        match output {
            Ok(output) if output.status.success() => Ok(Library),
            _ => {
                println!("cargo::warning=pkg-config failed to find {}", name);
                Err(())
            }
        }
    }
}