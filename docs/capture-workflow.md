# Master Image Capture Workflow (SSD → Flat `.raw` with Custom Size)

Use this workflow to capture an installed **Windows 11 Pro** SSD into a flat `.raw` master image whose size **you choose** (for example, shrinking a 256 GB SSD down to a 60 GB `.raw` image for faster iSCSI booting and lower storage overhead).

> [!IMPORTANT]
> **Safety guarantees:**
> - `arwan-image-tool capture` opens the source disk **strictly read-only**. If capture fails for any reason, your source SSD is completely untouched.
> - **Do NOT capture the currently-running OS disk.** Boot the source PC from WinPE/USB or attach its SSD to the server (or another workstation) before running capture.
> - **Shrinking is manual.** The tool never auto-shrinks partitions.

## Recommended Minimum Size Floor

- **Do NOT shrink Windows 11 below ~40 GB** (WinSxS, Windows Update cache, drivers, and pagefile/temp headroom need breathing room).
- **Recommended floor for a game center master image: `60G` (60 GiB).**

## Step 1 — Prepare the Source Windows 11 PC

1. Open `arwan-image-tool.exe` on the source PC:
   - Tab **0. Cek Siap Upload**: audit readiness, set `MSiSCSI = Automatic`, disable hibernation (`hiberfil.sys`), bundle `arwan-client-agent.exe`, install RustDesk service (official service only).
   - Tab **0b. Tweaker Gaming**: apply safe tweaks (disable `SysMain`, `WSearch`, Telemetry, GameDVR; **never** touch Secure Boot, TPM 2.0, HVCI, or Riot Vanguard).
2. Close all running apps. If the source disk is an HDD, run defragmentation first.
3. Verify `vanguard-checklist.md` policy requirements are intact.

## Step 2 — Shrink `C:` Partition Manually (Before Capture)

On the Windows 11 PC (while booted into Windows):

### Option A — Disk Management (GUI)
1. Press `Win + X` → **Disk Management**.
2. Right-click **`C:`** → **Shrink Volume...**.
3. Shrink until the total partition size equals your desired target (for example, ~`60000 MB` for a `60G` target RAW).

### Option B — `diskpart` (CLI, Run as Administrator)
```powershell
diskpart
select volume c
shrink querymax
shrink desired=60000
exit
```
*(Adjust `desired` to shrink down to your chosen final partition size; leave ≥ 10% free margin above used space.)*

4. **Reboot once** and verify Windows 11 still boots cleanly to the desktop.

## Step 3 — Enumerate Physical Disks

Shut down the source PC, attach the SSD to your server/capture workstation (or boot from WinPE/USB), and run:

```powershell
C:\ArwanBuild\output\arwan-image-tool.exe capture --list
```

Note the exact device path of the Windows 11 SSD (for example, `\\.\PhysicalDrive2`). Confirm it is **NOT** marked as the running OS disk.

## Step 4 — Capture to Flat `.raw` (with `--target-size` & `--sparse`)

First preview with `--dry-run` (reads nothing, writes nothing):

```powershell
C:\ArwanBuild\output\arwan-image-tool.exe capture `
  --source \\.\PhysicalDrive2 `
  --output G:\images\win11-master.raw `
  --target-size 60G `
  --sparse `
  --dry-run
```

Then run the real capture (takes ~10–40 min depending on SSD speed & used space):

```powershell
C:\ArwanBuild\output\arwan-image-tool.exe capture `
  --source \\.\PhysicalDrive2 `
  --output G:\images\win11-master.raw `
  --target-size 60G `
  --sparse
```

Notes:
- `--sparse` sets NTFS `FSCTL_SET_SPARSE` and skips writing all-zero 4 MiB chunks via `FSCTL_SET_ZERO_DATA` — typically saves ~40–60% physical disk space on NTFS.
- Target size rules enforced by the tool:
  - `target < used_space + 10%` → **refused** (shrink/clean further or choose larger target).
  - `target > source_disk_size` → **refused** (cannot pad beyond source disk).
  - `target == source_disk_size` → captures 1:1.
  - `target < source_disk_size` → captures the first `target` bytes (requires Step 2 shrink first).

## Step 5 — Verify & Set Active in Console

1. Confirm output prints `[OK] Captured ...` and file size matches `--target-size`.
2. Ensure the image entry is registered in **Console → Images & Upload** (or upload via LAN if captured on another PC).
3. Click **Set Active** next to the image so the badge reads **`[Active]`**.
4. Restart `ArwanDisklessService` so iSCSI LUN 0 serves the active `.raw` image:
   ```powershell
   Restart-Service ArwanDisklessService
   ```

## Recovery If Capture Fails

- Your **source SSD is untouched** (opened read-only).
- Delete any partial `.raw` file on the destination drive, fix the reported cause (disk space, wrong `--target-size`, USB disconnect), and re-run Step 4.
