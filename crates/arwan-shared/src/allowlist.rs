//! Explicit process allow-list for game-safe operation (no blocklists or heuristics).
//!
//! Anti-cheat engines such as Riot Vanguard require zero interference with
//! game launchers, anti-cheat drivers, browsers, and core Windows components.

/// Processes explicitly allowed to run without any intervention or termination.
pub const EXPLICIT_PROCESS_ALLOWLIST: &[(&str, &str)] = &[
    // Anti-cheat
    ("vgc.exe", "Riot Vanguard user-mode service"),
    ("vgtray.exe", "Riot Vanguard tray indicator"),
    // Game launchers & games
    ("VALORANT.exe", "VALORANT launcher"),
    ("VALORANT-Win64-Shipping.exe", "VALORANT game client"),
    ("RiotClientServices.exe", "Riot Client"),
    ("RiotClientUx.exe", "Riot Client UI"),
    ("steam.exe", "Steam launcher"),
    ("steamwebhelper.exe", "Steam UI helper"),
    ("EpicGamesLauncher.exe", "Epic Games Launcher"),
    ("Playnite.DesktopApp.exe", "Playnite Desktop Launcher"),
    ("Playnite.FullscreenApp.exe", "Playnite Fullscreen Launcher"),
    ("Battle.net.exe", "Battle.net Launcher"),
    // Browsers
    ("chrome.exe", "Google Chrome"),
    ("msedge.exe", "Microsoft Edge"),
    ("firefox.exe", "Mozilla Firefox"),
    // Core Arwan & Remote Support
    ("arwan-client-agent.exe", "Arwan Client Agent"),
    ("rustdesk.exe", "RustDesk Remote Support"),
    // Critical Windows OS & iSCSI
    ("msiscsi.exe", "Microsoft iSCSI Initiator"),
    ("explorer.exe", "Windows Shell"),
    ("dwm.exe", "Desktop Window Manager"),
    ("svchost.exe", "Windows Service Host"),
    ("csrss.exe", "Windows Client Server Runtime"),
];

pub fn is_process_allowlisted(image_name: &str) -> bool {
    let trimmed = image_name.trim();
    EXPLICIT_PROCESS_ALLOWLIST
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case(trimmed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_protects_vanguard_launchers_and_browsers() {
        assert!(is_process_allowlisted("vgc.exe"));
        assert!(is_process_allowlisted("VALORANT-Win64-Shipping.exe"));
        assert!(is_process_allowlisted("steam.exe"));
        assert!(is_process_allowlisted("EpicGamesLauncher.exe"));
        assert!(is_process_allowlisted("chrome.exe"));
        assert!(is_process_allowlisted("Playnite.DesktopApp.exe"));
        assert!(is_process_allowlisted("arwan-client-agent.exe"));
    }
}
