//! `open-sc` — Standalone open-sc game executable.
//!
//! - **Wave:** 12 | **Tier:** S (~1.2k LOC)
//! - **Replaces:** SimCity/SimCity
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

fn main() {
    println!("open-sc Wave 12 standalone binary skeleton (target: {} / {})",
        sc_city_app::CRATE_NAME,
        sc_platform::CRATE_NAME);
}
