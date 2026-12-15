//! Application paths and system information.

use crate::{Error, Result};
use std::path::{Path, PathBuf};

/// Directories and locale used by the application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    /// Read-only game data directory.
    pub data_dir: PathBuf,
    /// Per-user data directory.
    pub user_data_dir: PathBuf,
    /// Saved games directory.
    pub saves_dir: PathBuf,
    /// Temporary directory.
    pub temp_dir: PathBuf,
    /// Locale, e.g. `en_US`.
    pub locale: String,
}

fn valid_locale(s: &str) -> bool {
    let mut parts = s.split('_');
    let lang = parts.next().unwrap_or("");
    if !(2..=3).contains(&lang.len()) || !lang.chars().all(|c| c.is_ascii_lowercase()) {
        return false;
    }
    match parts.next() {
        None => true,
        Some(region) => {
            parts.next().is_none()
                && (2..=3).contains(&region.len())
                && region.chars().all(|c| c.is_ascii_alphanumeric())
        }
    }
}

impl AppPaths {
    /// Builds paths from roots; `saves_dir` is `<user>/Saves`.
    pub fn from_roots(
        data_dir: impl Into<PathBuf>,
        user_data_dir: impl Into<PathBuf>,
        temp_dir: impl Into<PathBuf>,
        locale: &str,
    ) -> Result<Self> {
        if !valid_locale(locale) {
            return Err(Error::InvalidPath(format!("bad locale '{locale}'")));
        }
        let user_data_dir = user_data_dir.into();
        let saves_dir = user_data_dir.join("Saves");
        Ok(Self {
            data_dir: data_dir.into(),
            user_data_dir,
            saves_dir,
            temp_dir: temp_dir.into(),
            locale: locale.to_string(),
        })
    }

    /// Path of a save file by plain file name (no separators or `..`).
    pub fn save_file(&self, name: &str) -> Result<PathBuf> {
        if name.is_empty()
            || name == ".."
            || name == "."
            || name.contains('/')
            || name.contains('\\')
        {
            return Err(Error::InvalidPath(format!("bad file name '{name}'")));
        }
        Ok(self.saves_dir.join(name))
    }

    /// Path of a data asset relative to `data_dir`.
    pub fn data_file(&self, relative: &Path) -> Result<PathBuf> {
        if relative.is_absolute()
            || relative
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(Error::InvalidPath("path escapes data dir".into()));
        }
        Ok(self.data_dir.join(relative))
    }
}

/// GPU identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct GpuId {
    /// PCI vendor id.
    pub vendor_id: u16,
    /// PCI device id.
    pub device_id: u16,
}

/// Basic system information.
#[derive(Debug, Clone, PartialEq)]
pub struct SystemInfo {
    /// Logical CPU count.
    pub cpu_count: u32,
    /// RAM in megabytes.
    pub ram_mb: u64,
    /// GPUs present.
    pub gpu_ids: Vec<GpuId>,
    /// Display DPI.
    pub dpi: f32,
}

impl SystemInfo {
    /// Detects what the standard library can report; RAM falls back to 4096 MB
    /// and DPI to 96.
    pub fn detect() -> Self {
        let cpu_count = std::thread::available_parallelism()
            .map(|n| n.get() as u32)
            .unwrap_or(1);
        Self {
            cpu_count,
            ram_mb: 4096,
            gpu_ids: Vec::new(),
            dpi: 96.0,
        }
    }

    /// Scale factor implied by the DPI (96 dpi = 1.0).
    pub fn scale_factor(&self) -> f32 {
        if self.dpi.is_finite() && self.dpi > 0.0 {
            self.dpi / 96.0
        } else {
            1.0
        }
    }

    /// Whether the system meets minimum requirements.
    pub fn meets_minimum(&self, min_cpus: u32, min_ram_mb: u64) -> bool {
        self.cpu_count >= min_cpus && self.ram_mb >= min_ram_mb
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths() -> AppPaths {
        AppPaths::from_roots("/data", "/home/u", "/tmp", "en_US").unwrap()
    }

    #[test]
    fn saves_under_user() {
        let p = paths();
        assert_eq!(p.saves_dir, PathBuf::from("/home/u").join("Saves"));
        assert_eq!(p.locale, "en_US");
    }

    #[test]
    fn locale_validation() {
        for ok in ["en", "en_US", "fil", "es_419"] {
            assert!(AppPaths::from_roots("a", "b", "c", ok).is_ok(), "{ok}");
        }
        for bad in ["", "e", "EN_us", "en_", "en_US_x", "en-US", "english"] {
            assert!(AppPaths::from_roots("a", "b", "c", bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn save_file_ok() {
        let p = paths();
        assert_eq!(
            p.save_file("city.sc").unwrap(),
            p.saves_dir.join("city.sc")
        );
    }

    #[test]
    fn save_file_rejects_bad() {
        let p = paths();
        for bad in ["", "..", ".", "a/b", "a\\b"] {
            assert!(p.save_file(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn data_file_rules() {
        let p = paths();
        assert_eq!(
            p.data_file(Path::new("a/b.bin")).unwrap(),
            PathBuf::from("/data").join("a/b.bin")
        );
        assert!(p.data_file(Path::new("../x")).is_err());
        assert!(p.data_file(Path::new("a/../../x")).is_err());
        assert!(p.data_file(Path::new("/etc/passwd")).is_err());
    }

    #[test]
    fn detect_sane() {
        let s = SystemInfo::detect();
        assert!(s.cpu_count >= 1);
        assert!(s.ram_mb > 0);
        assert!((s.scale_factor() - 1.0).abs() < 1e-6);
    }

    #[test]
    fn scale_from_dpi() {
        let mut s = SystemInfo::detect();
        s.dpi = 192.0;
        assert!((s.scale_factor() - 2.0).abs() < 1e-6);
        s.dpi = f32::NAN;
        assert!((s.scale_factor() - 1.0).abs() < 1e-6);
        s.dpi = 0.0;
        assert!((s.scale_factor() - 1.0).abs() < 1e-6);
    }

    #[test]
    fn minimum_requirements() {
        let s = SystemInfo {
            cpu_count: 4,
            ram_mb: 8192,
            gpu_ids: vec![GpuId {
                vendor_id: 0x10de,
                device_id: 1,
            }],
            dpi: 96.0,
        };
        assert!(s.meets_minimum(2, 4096));
        assert!(!s.meets_minimum(8, 4096));
        assert!(!s.meets_minimum(2, 16384));
    }

    #[test]
    fn gpu_ordering() {
        let a = GpuId {
            vendor_id: 1,
            device_id: 9,
        };
        let b = GpuId {
            vendor_id: 2,
            device_id: 0,
        };
        assert!(a < b);
    }
}
