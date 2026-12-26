# Arwan Diskless — Deployment Runbook (Clean Windows → 1 Client Trial)

Goal: take a fresh Windows host to **1 client booting diskless** in under 2 hours.

---

## 1. Server Prerequisites Checklist

- **Server OS:** **Windows 11 Pro (recommended primary)** — matching server OS and client OS keeps game-related runtime updates consistent and avoids client game compatibility mismatches. *Windows Server* is supported as a secondary fallback, but often lags on game-related runtime updates (pass `-AllowServerOS` to `pre-flight-check.ps1` if using Windows Server).
- **Firmware:** UEFI + Secure Boot **ON**, TPM 2.0 ready, VT-x / AMD-V enabled.
- **Network:** Static IP on the LAN NIC, DNS configured, DHCP scope ready for PXE clients (use `proxy` mode if a router already hands out IPs; use `full` mode only on an isolated LAN).
- **Disk Layout** (configured via Console → **Disk Management** / `config\disks.json`, 1 disk = 1 role):
  - **Master Image:** dedicated SSD (LUN 0, read-only)
  - **Write-back:** dedicated SSD/NVMe (LUN 1, volatile scratch — separate from Master Image!)
  - **Game Disk(s):** dedicated SSD/NVMe (LUN 2, 3, ...)
  - **Shared Folder:** optional dedicated disk
- **RAM:** ≥ 16 GB.
- **NIC drivers:** official vendor bundles present in `drivers\nic\tier*\` and passing `scripts\validate-manifest.ps1`.
- **Privileges:** Local Administrator required.

---

## 2. Installation Steps

1. **Clone & build** (use `-SkipManifestValidation` only during dev staging before driver binaries are placed):
   ```powershell
   git clone https://github.com/arwansihombing/arwan-diskless-rust.git
   cd arwan-diskless-rust
   # Dev staging (before manifest hashes filled):
   powershell -ExecutionPolicy Bypass -File .\build-release.ps1 -SkipManifestValidation
   # Production build (once manifest is complete):
   powershell -ExecutionPolicy Bypass -File .\build-release.ps1
   ```
2. **Install Windows Service** (dry-run first, then real):
   ```powershell
   powershell -ExecutionPolicy Bypass -File .\install-service.ps1 -DryRun
   powershell -ExecutionPolicy Bypass -File .\install-service.ps1
   ```
3. **Configure `config\disks.json`** via Console UI (`Settings → Disk Management`):
   - Assign Master Image, Write-back, and Game Disk(s) to **separate physical disks**.
   - Click **Apply (Save config/disks.json Only)**.
4. **Place NIC driver binaries & validate manifest:**
   - Download/extract per `docs\nic-driver-sources.md`.
   - Run validator (must exit `0` before production trial):
     ```powershell
     powershell -ExecutionPolicy Bypass -File .\scripts\validate-manifest.ps1
     ```
5. **Place boot files** (from official Windows 11 ISO / Windows ADK WinPE):
   - `C:\ProgramData\ArwanDiskless\tftpboot\bootmgfw.efi` (from `\efi\microsoft\boot\bootmgfw.efi`, used by PXEClient TFTP)
   - `C:\ProgramData\ArwanDiskless\httpboot\efi\bootmgfw.efi` (copy of the same file, used by UEFI HTTPClient)
   - `C:\ProgramData\ArwanDiskless\httpboot\wim\boot.wim` (Windows 11 WinPE image with iSCSI optional component + injected NIC driver)
6. **Capture & activate Master Image (`.raw`)** — see [capture-workflow.md](capture-workflow.md) and **Master Image Format** below.
7. **Inject NIC drivers into WinPE** via `arwan-image-tool.exe` → Driver Injection → **Inject NIC Drivers into WinPE** (confirm every client PCI ID shows `INJECTED`).
8. **Start service & verify IPC:**
   ```powershell
   Start-Service ArwanDisklessService
   Get-Service ArwanDisklessService
   ```
   Open `C:\ArwanBuild\output\arwan-diskless-console.exe` → verify **Disk Management** and **Images & Upload** load cleanly and the active master image displays **`[Active]`**.

---

## Master Image Format (`.raw` Required for iSCSI LUN 0)

`arwan-diskless-service` exports **LUN 0** as a raw block device over iSCSI (RFC 7143). File containers (`.wim`, `.vhdx`) **cannot** be served directly as an iSCSI block LUN — the service refuses to start LUN 0 with `.wim` or `.vhdx`.

### Preferred Method — Capture Directly to Flat `.raw`
Follow [docs/capture-workflow.md](capture-workflow.md) using `arwan-image-tool.exe capture --target-size 60G --sparse`.

### Manual Conversion from `.wim`
1. Create and mount a Fixed-size VHDX (e.g. 60 GB) in Disk Management or `diskpart`.
2. Apply the WIM image to the mounted drive letter (example `M:`):
   ```powershell
   dism /Apply-Image /ImageFile:master.wim /Index:1 /ApplyDir:M:\
   ```
3. Detach the VHDX, then convert to flat raw bytes:
   ```powershell
   Convert-VHD -Path master.vhdx -DestinationPath master.raw -VHDType Fixed
   ```

### Manual Conversion from `.vhdx`
```powershell
Convert-VHD -Path master.vhdx -DestinationPath master.raw -VHDType Fixed
```

### Enable NTFS Sparse Flag (Saves ~50% Space for Typical Win11 Install)
```powershell
fsutil sparse setflag G:\images\win11-master.raw
fsutil sparse setrange G:\images\win11-master.raw 0 0
```

> [!WARNING]
> **Time budget:** Capturing or converting a full Windows 11 image takes **20–60 minutes**. Complete this **BEFORE** trial day.

---

## 3. First Client Boot Procedure

1. **Server DHCP/PXE settings** (`config.json` / Console → Settings):
   - **Option 66 (Next-Server / TFTP Server):** server LAN static IP (auto-detected or set `bind_ip`).
   - **Option 67 (Bootfile):**
     - UEFI `PXEClient`: `bootmgfw.efi` (served via TFTP UDP 69 from `tftpboot\`)
     - UEFI `HTTPClient`: `http://<server_ip>:8080/efi/bootmgfw.efi` (served via HTTP TCP 8080)
     - Legacy BIOS fallback: `undionly.kpxe`
   - **Ports required:** `UDP 67` (DHCP), `UDP 69` (TFTP), `TCP 8080` (HTTP), `TCP 3260` (iSCSI).
2. **Client BIOS settings:**
   - Boot Mode: **UEFI**
   - Secure Boot: **Enabled (ON)**
   - TPM 2.0 / fTPM / PTT: **Enabled**
   - Boot Order: **Network / PXE IPv4 first**
   - SATA Mode: **AHCI**
3. **Expected success:** Client pulls bootloader, connects to iSCSI LUN 0 + LUN 1, reaches Windows 11 login within ~3 min (active in Console / logs within 60 s of agent connect), and write-back directory shows active scratch writes.
4. **Quick rollback / triage (if client fails):**
   1. Run `.\scripts\pre-flight-check.ps1` and check the first `FAIL` line.
   2. Verify `bootmgfw.efi` exists in both `tftpboot\` and `httpboot\efi\`.
   3. Verify `C:\ProgramData\ArwanDiskless\service.log` for DHCP/TFTP/HTTP/iSCSI errors.
   4. Confirm client PCI ID is `INJECTED` in WinPE NIC check.
   5. Confirm active image is `.raw`, exists on disk, and shows `[Active]` in Console.

---

## 4. Common Failures & Fixes

| # | Symptom | Cause | Fix |
|---|---------|-------|-----|
| 1 | Client stuck at `"Start PXE over IPv4"` | DHCP/PXE misconfigured or blocked | Verify Option 66/67, `dhcp_mode` (`proxy` vs `full`), UDP 67/69 firewall rules, and TFTP server running. |
| 2 | Boots past WinPE, hangs at Windows logo | Write-back volume unavailable or iSCSI unreachable | Confirm LUN 1 write-back SSD exists, TCP 3260 is open, and `service.log` shows `[INFO] iSCSI LUN 0 serving: ...`. |
| 3 | Boots WinPE but **no network** | Client NIC driver missing from `boot.wim` | Match client PCI ID in `arwan-image-tool.exe` (`INJECTED` vs `MISSING`); add official driver to `manifest.json` and re-inject. |
| 4 | Boots Windows OK, **game crashes / anti-cheat error** | Security/HVCI conflict or third-party bloatware | Check `allowlist.rs`, `security-policy.md`, verify Secure Boot/TPM/HVCI ON, confirm full Killer suite was **not** bundled. |
| 5 | Client **reboot loop** | Corrupt master image or write-back reset error | Verify master `.raw` integrity & size; confirm LUN 1 write-back SSD has free space and no I/O errors. |
| 6 | Service **crashes at start** | No active master image, bad path, or missing Admin | Read `service.log`: if `[CRITICAL] No active master image`, set one in Console → Images → **Set Active** (or `ARWAN_DEV_MODE=1` for dev only). |
| 7 | **Windows Server game-runtime mismatch** | Server OS lags behind client Windows 11 game runtimes | Recommended fix: run **Windows 11 Pro** on the server to match clients; otherwise document/patch missing runtimes on the server. |
| 8 | **Very slow boot (> 5 min)** | Network congestion, MTU mismatch, or disk contention | Ensure Master Image and Write-back are on **separate SSDs**, verify gigabit/10G link speed and matching MTU, enable RAM cache. |
| 9 | `Active image must be flat .raw` error | `.wim` or `.vhdx` set as active LUN 0 | Convert to flat fixed `.raw` using the **Master Image Format** section above and re-set active. |

---

## 5. Trial Abort Criteria

- **Stop and escalate** if **3 consecutive client boot attempts fail** at the same stage (e.g., Step 9 PXE/iSCSI boot).
- Collect:
  - `logs\pre-flight-*.log`
  - `C:\ProgramData\ArwanDiskless\service.log`
  - `config\disks.json` and `C:\ProgramData\ArwanDiskless\images.json`
  - Client motherboard model, BIOS version, and NIC PCI ID
- Keep the source Windows 11 SSD untouched as a known-good fallback until the trial succeeds.
