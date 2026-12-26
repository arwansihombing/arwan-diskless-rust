# OS Compatibility Audit & Decision (Windows 10 vs Windows 11)

## Decision

**Selected scope: `(c) Multi-image (Windows 10 + Windows 11, assigned per client group)`.**

### Justification

1. **Real-world game center fleets are mixed.** Older 2017–2020 motherboards (some lacking TPM 2.0 or using legacy NICs such as Atheros AR8161 / Marvell Yukon) may still run Windows 10, while newer gaming stations require Windows 11.
2. **No hard Win11-only lock-in exists in the core server.** DHCP, TFTP, HTTP boot, iSCSI target (RFC 7143), volatile write-back (RAM L1 + SSD L2), and `arwan-client-agent` are all OS-agnostic at the block/network level.
3. **Zero bypass policy.** Rather than forcing unsupported bypasses of TPM 2.0 / Secure Boot on older Windows 10 hardware, admins assign a **Windows 10** master image to legacy client groups and a **Windows 11** master image to UEFI/Secure Boot/TPM 2.0 client groups.
4. **UI reflection.** `ImageInfo` in `arwan-shared` now includes `os_family` (`"Windows 10"` or `"Windows 11"`, auto-detected on upload or defaulted to `"Windows 11"` for existing records), displayed in the Console **Images & Upload** tab alongside per-client / batch group image assignment.

## Codebase Audit Findings

| Area | Current Implementation | Win10 | Win11 | Notes |
|------|------------------------|-------|-------|-------|
| **Boot Mode (UEFI/BIOS)** | DHCP Option 67 defaults to `bootmgfw.efi` (UEFI) and `undionly.kpxe` (BIOS fallback) | UEFI preferred (BIOS possible) | **UEFI required** (Secure Boot) | Keep Microsoft-signed `bootmgfw.efi` for Secure Boot clients. |
| **WIM / Image Format** | DISM `/Mount-Image` + `/Index:<n>` + `/Capture-Image` (supports `.wim`, `.esd`, `.vhdx`, `.raw`) | Supported | Supported | Index is configurable in `arwan-image-tool`. |
| **iSCSI Storage** | Pure-Rust RFC 7143 multi-LUN (`LUN 0` Master RO, `LUN 1` Volatile Write-back, `LUN 2+` Game Disks) via native Windows `MSiSCSI` | Supported | Supported | No custom `.sys` kernel driver required on either OS. |
| **Volatile Write-back** | Server-side per-client RAM L1 + SSD L2 scratch; wiped on disconnect/reboot | Identical | Identical | Completely transparent to guest OS. |
| **Driver Signing / HVCI** | Official WHQL-signed INF/SYS/CAT via DISM only | Standard signing | WHQL / HVCI-compatible required | No signing bypasses anywhere in codebase. |
| **Client Agent & Tweaker** | `arwan-client-agent` (Win32/egui) + `tweaker.rs` safe services/AppX | Supported | Supported | AppX removal list checks existence safely on both OS versions. |
| **Branding Sync** | `SystemParametersInfoW` wallpaper + HKCU Personalize dark/light mode | Supported | Supported | Does NOT modify `winload.efi` boot logo. |

## Compatibility Matrix

| Dimension | Windows 10 (22H2) | Windows 11 (23H2 / 24H2) |
|-----------|-------------------|--------------------------|
| **Recommended Boot Mode** | UEFI (Secure Boot On recommended) | **UEFI + Secure Boot On (Required)** |
| **TPM 2.0** | Optional for OS; recommended for Vanguard | **Required** (OS & Vanguard) |
| **HVCI / Memory Integrity** | Supported (hardware-dependent) | Enabled by default on supported CPUs; **never disabled by Arwan** |
| **Riot Vanguard Support** | Supported on official Win10 22H2 (check Riot announcements for EOL updates); standard security required | Supported; **strictly enforces UEFI + Secure Boot + TPM 2.0** (`VAN9001`/`VAN9003`) |
| **Image Capture Source** | Dedicated clean Win10 SSD/WIM/VHDX | Dedicated clean Win11 SSD/WIM/VHDX |
| **Write-back Behavior** | Volatile per reboot (server-side LUN 1) | Volatile per reboot (server-side LUN 1) |
| **Dedicated Master SSD** | Separate image file on Master Image SSD | Separate image file on Master Image SSD |

## NIC Driver Compatibility Summary (from `drivers/nic/manifest.json`)

| Tier | Vendor / Model | Win10 (`win10_ok`) | Win11 (`win11_ok`) |
|------|----------------|--------------------|--------------------|
| 1 | Realtek RTL8111/8168 (GbE) | ✅ Yes | ✅ Yes |
| 1 | Intel I219-V / I219-LM | ✅ Yes | ✅ Yes |
| 1 | Intel I211 | ✅ Yes | ✅ Yes |
| 2 | Realtek RTL8125/8125B (2.5GbE) | ✅ Yes | ✅ Yes |
| 2 | Intel I225-V (2.5GbE) | ✅ Yes | ✅ Yes |
| 2 | Intel I226-V (2.5GbE) | ✅ Yes | ✅ Yes |
| 2 | Intel/Rivet Killer E2400/E2500/E2600 | ✅ Yes | ✅ Yes |
| 2 | Qualcomm Atheros AR8161 | ✅ Yes | ❌ No (legacy) |
| 3 | Realtek RTL810x/8139 | ✅ Yes | ✅ Yes |
| 3 | Broadcom NetLink | ✅ Yes | ✅ Yes |
| 3 | Marvell Yukon | ✅ Yes | ❌ No (legacy) |
| 3 | Intel I210 / I217 | ✅ Yes | ✅ Yes |

## WinPE Profile Decision

**Selected WinPE profile: single Windows 11 WinPE profile only (`boot.wim` built from Windows 11 ADK).**

### Rationale

1. **Bootstrap only:** WinPE is strictly a bootstrap environment that loads the client NIC driver and chainloads the target OS image (Windows 10 **or** Windows 11) over iSCSI. The WinPE version does not need to match the target guest OS version.
2. **Better Secure Boot compatibility:** Windows 11 WinPE has improved Secure Boot certificate compatibility on modern 2021+ motherboards, whereas older Windows 10 WinPE images can hit certificate-revocation issues.
3. **Legacy NICs handled via DISM injection:** Older adapters (e.g. Atheros AR8161, Marvell Yukon) are handled through explicit Tier 3 DISM driver injection into the Windows 11 WinPE — a separate Windows 10 WinPE image is not required for that.

> See [docs/nic-driver-management.md](nic-driver-management.md) for explicit Tier 3 injection commands.

## TODO: BIOS-Only (Non-UEFI) Fallback

- **TODO:** If a legacy BIOS-only (non-UEFI) client ever joins the fleet, add an optional Windows 10 WinPE fallback profile alongside the default Windows 11 WinPE profile. Until then, keep packaging simple with a single Windows 11 WinPE image.
