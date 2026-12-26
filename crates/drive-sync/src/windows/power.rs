//! Detects the power states that can pause background syncing.
//!
//! On-demand downloads do not go through here: opening a file by hand always works.

use crate::settings::Settings;

use windows::{
    Networking::Connectivity::{NetworkCostType, NetworkInformation},
    Win32::System::{
        Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS},
        WinRT::{RoInitialize, RO_INIT_MULTITHREADED},
    },
};

/// Why syncing should pause now, if a setting asks for it.
pub fn pause_reason(settings: &Settings) -> Option<&'static str> {
    if settings.pause_on_metered_connections && metered() {
        return Some("Paused: metered connection");
    }
    if settings.pause_on_battery_saver && battery_saver() {
        return Some("Paused: battery saver");
    }
    None
}

/// Whether Windows says the internet connection is metered. Unknown or absent connections do
/// not count, so an offline computer keeps trying like it did before.
pub fn metered() -> bool {
    // WinRT calls need the thread initialized; S_FALSE (already initialized) is fine too.
    let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
    let Ok(profile) = NetworkInformation::GetInternetConnectionProfile() else {
        return false;
    };
    let Ok(cost) = profile.GetConnectionCost() else {
        return false;
    };
    let Ok(kind) = cost.NetworkCostType() else {
        return false;
    };
    kind != NetworkCostType::Unrestricted && kind != NetworkCostType::Unknown
}

/// Whether Battery Saver is active.
pub fn battery_saver() -> bool {
    let mut status = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut status) }.is_ok() && status.SystemStatusFlag == 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reason_follows_the_settings() {
        let settings = Settings::default();
        assert_eq!(settings.auto_pause(true, false), Some("Paused: metered connection"));
        assert_eq!(settings.auto_pause(false, true), Some("Paused: battery saver"));
    }
}
