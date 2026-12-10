//! Which Vulkan drivers get loaded.
//!
//! The Vulkan loader loads every installed driver when the first instance
//! is made, whatever adapter wgpu then picks. With Mesa's software driver,
//! lavapipe, installed next to a GPU's, that costs a process tens of
//! megabytes (lavapipe sets itself up and pulls in LLVM) for a driver that
//! never draws. Only environment variables change what the loader loads.

use std::path::Path;

/// The loader's variables choosing drivers: when one is set, the user has
/// chosen and nothing is changed.
const CHOSEN: [&str; 5] = ["VK_DRIVER_FILES", "VK_ICD_FILENAMES", "VK_ADD_DRIVER_FILES", "VK_LOADER_DRIVERS_SELECT", "VK_LOADER_DRIVERS_DISABLE"];

/// Whether a GPU render node exists (`/dev/dri/renderD*`).
fn has_gpu(dri: &Path) -> bool {
    std::fs::read_dir(dri).is_ok_and(|entries| entries.flatten().any(|e| e.file_name().to_string_lossy().starts_with("renderD")))
}

/// What to set, if anything: lavapipe off when a GPU is there and no
/// driver variable is set.
fn wanted(is_set: impl Fn(&str) -> bool, gpu: bool) -> Option<(&'static str, &'static str)> {
    (gpu && !CHOSEN.iter().any(|v| is_set(v))).then_some(("VK_LOADER_DRIVERS_DISABLE", "*lvp*"))
}

/// Keeps the Vulkan loader from loading the software driver (lavapipe)
/// when the machine has a GPU, which saves tens of megabytes. Without a
/// GPU, or when a driver variable (`VK_DRIVER_FILES`,
/// `VK_LOADER_DRIVERS_SELECT`, …) is already set, it changes nothing.
///
/// It sets an environment variable, so call it first thing in `main`,
/// before any other thread starts and before the first window:
///
/// ```no_run
/// // the first line of `main`
/// raclettui::prefer_hardware_vulkan();
/// ```
pub fn prefer_hardware_vulkan() {
    if let Some((name, value)) = wanted(|v| std::env::var_os(v).is_some(), has_gpu(Path::new("/dev/dri"))) {
        // SAFETY: documented to be called at the start of `main`, while the
        // process has a single thread, so nothing reads the environment
        // at the same time
        unsafe { std::env::set_var(name, value) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lavapipe_goes_only_with_a_gpu_and_no_choice() {
        assert_eq!(wanted(|_| false, true), Some(("VK_LOADER_DRIVERS_DISABLE", "*lvp*")));
        assert_eq!(wanted(|_| false, false), None, "without a GPU lavapipe is all there is");
        assert_eq!(wanted(|v| v == "VK_DRIVER_FILES", true), None, "the user's choice wins");
        assert_eq!(wanted(|v| v == "VK_LOADER_DRIVERS_DISABLE", true), None);
        assert!(!has_gpu(Path::new("/no/such/dir")));
    }
}
