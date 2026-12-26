# NIC Driver Management (Tiered WinPE Bundle)

This document explains how **Arwan Diskless** manages boot-critical network adapter (NIC) drivers for motherboards from 2017 to present using the tiered manifest at `drivers/nic/manifest.json`.

## Core Rules

1. **NIC = Boot-Critical.** If a client's NIC driver is missing from `boot.wim` (WinPE), the client cannot establish the iSCSI session to LUN 0/LUN 1 and PXE/SAN boot fails.
2. **Official vendor packages only.** Never add third-party driver repacks or unsigned drivers. Use official INF/SYS/CAT bundles from Realtek, Intel, Qualcomm/Atheros, Broadcom, Marvell, or the Microsoft Update Catalog.
3. **Local repository only.** Arwan Diskless never downloads drivers automatically during client boot. Every driver must be placed locally, hashed, and registered in `drivers/nic/manifest.json`.

## Tiering Strategy

| Tier | Priority | Target Era / Adapters | Default Inclusion |
|------|----------|------------------------|-------------------|
| **Tier 1** | Required | 2017–2020 common: Realtek RTL8111/8168 (GbE), Intel I219-V/LM, Intel I211 | Always included in `Minimal` & `Full` |
| **Tier 2** | Recommended | 2021–present common: Realtek RTL8125/8125B (2.5GbE), Intel I225-V, Intel I226-V, Killer E2400/E2500/E2600, Qualcomm/Atheros AR8161 | Auto-added in `Minimal` when client PCI ID matches; always included in `Full` |
| **Tier 3** | Optional / Legacy | Realtek RTL810x/8139, Broadcom NetLink, Marvell Yukon, older Intel I210/I217 | Included in `Full` mode or when explicitly matched |

- **Minimal Mode (default):** Tier 1 + auto-promoted Tier 2/3 drivers matching the detected client PCI IDs. Keeps `boot.wim` small and fast.
- **Full Mode:** Tier 1–3 for mixed fleets with older or varied motherboards.

> [!IMPORTANT]
> **Tier 3 legacy NIC drivers are NOT bundled by default** in the single Windows 11 WinPE profile. If a legacy client requires a Tier 3 driver (e.g. Realtek RTL810x/8139, Broadcom NetLink, Marvell Yukon, older Intel I210/I217), inject it explicitly into the mounted Windows 11 WinPE image using DISM on the production packaging host:
> ```powershell
> Dism.exe /Image:"C:\ArwanBuild\mount" /Add-Driver /Driver:"drivers\nic\tier3\marvell-yukon\yk63x64.inf"
> ```
> See [docs/nic-driver-sources.md](nic-driver-sources.md) for official vendor download URLs and extraction guidance.

> [!NOTE]
> `drivers/nic/manifest.json` currently uses placeholder `sha256` values (`REPLACE_WITH_OFFICIAL_VENDOR_SHA256`) until the administrator copies the official vendor driver files into the listed `relative_path` folders on the production server.

## Fail-Safe Behavior

When clicking **Inject NIC Drivers into WinPE** in `arwan-image-tool.exe`:

1. Every target client PCI ID is normalized to `PCI\VEN_XXXX&DEV_XXXX` and looked up in `drivers/nic/manifest.json`.
2. Each PCI ID is reported individually as `INJECTED` (matched) or `MISSING` (not covered).
3. If **any** PCI ID is missing, the planner marks `can_proceed_boot = false` and displays a **FAIL-SAFE BLOCKED** message directing the admin to add the official driver before proceeding with boot.
4. On development workstations, planning runs in **DISM dry-run mode** and prints the exact `Dism.exe /Image:"..." /Add-Driver /Driver:"..."` commands without executing them.

## How to Add a New NIC Driver

1. **Identify the client PCI ID** (on the client or in Device Manager → Details → Hardware Ids):
   ```powershell
   Get-PnpDevice -Class Net -PresentOnly | Select-Object FriendlyName, InstanceId
   ```
   Copy the `PCI\VEN_XXXX&DEV_YYYY` portion (ignore `&SUBSYS_...` and `&REV_...`).

2. **Download the official vendor driver package** (x64 Windows 10/11 INF + SYS + CAT) from the vendor website or Microsoft Update Catalog.

3. **Place the extracted files** under the appropriate tier folder:
   ```text
   drivers/nic/tier<1|2|3>/<vendor-model>/
   ├── <driver>.inf
   ├── <driver>.sys
   └── <driver>.cat
   ```

4. **Compute the SHA-256 hash** of the primary `.inf` (or package archive):
   ```powershell
   Get-FileHash .\drivers\nic\tier2\example\example.inf -Algorithm SHA256
   ```

5. **Add an entry to `drivers/nic/manifest.json`**:
   ```json
   {
     "vendor": "Intel",
     "model": "Example 2.5GbE Adapter",
     "pci_id": ["PCI\\VEN_8086&DEV_XXXX"],
     "driver_name": "example.inf",
     "version": "1.2.3.4",
     "tier": 2,
     "relative_path": "drivers/nic/tier2/example/example.inf",
     "source_url": "https://www.intel.com/...",
     "sha256": "<PASTE_LOWERCASE_SHA256_HERE>",
     "win10_ok": true,
     "win11_ok": true,
     "approx_size_mb": 5.0
   }
   ```

6. **Verify via unit test and dry-run UI**:
   ```powershell
   cargo test --workspace
   ```
   Then re-run **Inject NIC Drivers into WinPE** in `arwan-image-tool.exe` to confirm the PCI ID shows `INJECTED` and `READY`.

## Manifest Validation Gate

Production builds enforce a pre-packaging gate via [`scripts/validate-manifest.ps1`](../scripts/validate-manifest.ps1), wired directly into `build-release.ps1`.

```powershell
# Standalone check (exits non-zero if incomplete or mismatched)
powershell -ExecutionPolicy Bypass -File .\scripts\validate-manifest.ps1

# Development builds only (bypass gate while official vendor binaries are pending)
powershell -ExecutionPolicy Bypass -File .\build-release.ps1 -SkipManifestValidation
```

The validator:
- Reads `drivers/nic/manifest.json` and verifies each declared `relative_path` file exists.
- Computes SHA-256 for every referenced file and compares it against the manifest `sha256`.
- **Fails (exit non-zero)** if any entry still contains `REPLACE_WITH_OFFICIAL_VENDOR_SHA256`.
- **Fails** if any declared PCI ID has no matching driver file on disk.
- **Warns (non-fatal)** if a Tier 1 entry does not declare `win11_ok: true`.

## OS Notes for Legacy NICs

Two entries in the initial manifest are marked `win10_ok: true, win11_ok: false` because official vendor support targets Windows 10 and earlier:
- Qualcomm Atheros **AR8161** (`PCI\VEN_1969&DEV_1091`)
- Marvell **Yukon** (`PCI\VEN_11AB&DEV_4364`)

Use Windows 10 client images for motherboards using those adapters, or install a modern PCIe GbE/2.5GbE NIC for Windows 11.
