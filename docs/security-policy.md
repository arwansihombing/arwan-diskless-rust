# Security, Anti-Bloatware & Anti-Cheat Compatibility Policy

**Arwan Diskless** is designed to run cleanly alongside strict kernel-level anti-cheat engines such as **Riot Vanguard** without false positives, interference, or security regressions.

## Core Commitments

1. **No third-party AV/EDR bundled.** Arwan Diskless does not install third-party antivirus, EDR, kernel hook tools, or firewall suites.
2. **No full vendor driver suites / bloatware.** When extracting NIC drivers such as Intel/Rivet **Killer E2400/E2500/E2600**, extract **only the NIC driver folder** (`*.inf`, `*.sys`, `*.cat`). Never bundle the full Killer Performance Suite (traffic-shaping/telemetry background services can interfere with game networking and anti-cheat). See [docs/nic-driver-sources.md](nic-driver-sources.md).
3. **No custom kernel driver (`.sys`).** Clients connect to iSCSI LUNs strictly using the native Microsoft iSCSI Initiator (`MSiSCSI`).
3. **No weakening of Windows platform security.** No script, tweak, or service component disables:
   - Secure Boot
   - TPM 2.0
   - HVCI / Memory Integrity (`HypervisorEnforcedCodeIntegrity`)
   - Virtualization-based Security (VBS) / Hyper-V
   - Kernel-mode driver signature enforcement
   - Windows Defender (`DisableAntiSpyware`, `DisableRealtimeMonitoring`)
4. **No tampering with game or boot integrity.** `vgk.sys`, `vgc.exe`, and `winload.efi` are never modified. Branding changes use standard Windows APIs (`SystemParametersInfoW`, lock screen policy, `HKCU` Dark/Light mode) and OEM BIOS splash screens.
5. **Explicit allow-list, never blocklists/heuristics.** Process handling never terminates or blocks unknown processes heuristically.

## Codebase Audit Result

A full grep audit across `crates/**/*.{rs,ps1}` for dangerous tweak patterns (`HypervisorEnforcedCodeIntegrity`, `SecureBoot`, `Tpm`, `DisableAntiSpyware`, `DisableRealtimeMonitoring`, `vgk.sys`, `vgc`) confirmed:

- **Zero active disabling tweaks** in production code or scripts.
- References to Secure Boot and TPM are **read-only status checks** (`Confirm-SecureBootUEFI`, `Get-Tpm`) or policy comments.

## Explicit Process Allow-List

Defined in [`crates/arwan-shared/src/allowlist.rs`](../crates/arwan-shared/src/allowlist.rs) (`EXPLICIT_PROCESS_ALLOWLIST`). The following processes are explicitly protected from any intervention:

| Category | Process Name | Purpose |
|----------|--------------|---------|
| Anti-Cheat | `vgc.exe` | Riot Vanguard user-mode service |
| Anti-Cheat | `vgtray.exe` | Riot Vanguard tray indicator |
| Games / Launchers | `VALORANT.exe` | VALORANT launcher |
| Games / Launchers | `VALORANT-Win64-Shipping.exe` | VALORANT game client |
| Games / Launchers | `RiotClientServices.exe` | Riot Client |
| Games / Launchers | `RiotClientUx.exe` | Riot Client UI |
| Games / Launchers | `steam.exe`, `steamwebhelper.exe` | Steam launcher & UI |
| Games / Launchers | `EpicGamesLauncher.exe` | Epic Games Launcher |
| Games / Launchers | `Playnite.DesktopApp.exe`, `Playnite.FullscreenApp.exe` | Playnite game launcher |
| Games / Launchers | `Battle.net.exe` | Battle.net launcher |
| Browsers | `chrome.exe`, `msedge.exe`, `firefox.exe` | Web browsers |
| Remote / Agent | `arwan-client-agent.exe` | Arwan Client Agent |
| Remote / Agent | `rustdesk.exe` | RustDesk official remote support service |
| Core Windows | `msiscsi.exe`, `explorer.exe`, `dwm.exe`, `svchost.exe`, `csrss.exe` | OS & iSCSI stability |

## Allowed vs. Forbidden Tweaks (`arwan-image-tool` Gaming Tweaker)

### Allowed (Optional, Admin-Controlled)
- Disable Telemetry / `DiagTrack`
- Disable `SysMain` (Superfetch) & Windows Search indexing (`WSearch`) — recommended for diskless LUNs to reduce unnecessary write-back churn
- Disable Print Spooler (`Spooler`) & `MapsBroker`
- Disable background UWP apps, Widgets/News, and Consumer Suggestions
- Disable GameDVR background recording
- Set Power Plan to **High Performance**
- Remove safe bundled consumer bloatware AppX packages (Bing News/Weather, Clipchamp, Solitaire, People, Feedback Hub)
- Optional: disable Xbox Services (unchecked by default so Game Pass / Xbox sign-in stays intact)
- Client policy (opt-in per station): `DisableTaskMgr` (`HKCU`) for billing protection

### Forbidden (Never Implemented)
- Disabling Secure Boot, TPM 2.0, HVCI, VBS, or driver signature enforcement
- Disabling Windows Defender real-time protection or modifying `vgk.sys` / `vgc.exe`
- Using hidden/rootkit remote control (RustDesk runs transparently as an official service)
- Bundling full vendor software suites (e.g., the entire Killer Performance Suite) instead of standalone INF/SYS/CAT NIC drivers
- Modifying `winload.efi` boot logo (breaks Secure Boot signature chain)
- Auto-downloading unverified drivers or running heuristic process killers
- Running `diskpart`, `format`, or `chkdsk` automatically from the UI/service
