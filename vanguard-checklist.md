# Windows 11 + Riot Vanguard Verification Checklist

This checklist tracks honest verification status for **Arwan Diskless**. Items that require a physical PXE-booted client on the production server remain unchecked until tested on real hardware.

## Configuration & Storage Policy (Task F)

- Primary disk role config: `config/disks.json` (human-editable, git-friendly JSON).
- No database/SQLite required for disk role configuration.
- On the development workstation, `dry_run_only: true` is enforced and **no** physical disk (`C:`, `E:`, `F:`, `G:`) is modified, formatted, or partitioned.

## Master Image & Policy Prerequisites (Software / Audit Verified)

- [x] **No third-party AV/EDR bundled** — verified; documented in `docs/security-policy.md`.
- [x] **No custom `.sys` kernel driver** — storage uses native Windows `MSiSCSI` Initiator.
- [x] **No Secure Boot bypass** — `Confirm-SecureBootUEFI` is read-only audit; DHCP Option 67 defaults to Microsoft-signed `bootmgfw.efi`.
- [x] **No TPM 2.0 bypass** — `Get-Tpm` is read-only audit; zero active disabling tweaks found in grep audit across `crates/**/*.{rs,ps1}`.
- [x] **No HVCI / Memory Integrity disable tweak** — zero active `HypervisorEnforcedCodeIntegrity` disabling tweaks found in grep audit.
- [x] **No tampering with `vgk.sys`, `vgc.exe`, or `winload.efi`** — explicitly forbidden; boot logo remains untouched to preserve Secure Boot.
- [x] **Explicit process allow-list** — `vgc.exe`, `vgtray.exe`, `VALORANT.exe`, `VALORANT-Win64-Shipping.exe`, Steam, Epic, Playnite, Battle.net, browsers protected in `crates/arwan-shared/src/allowlist.rs`.
- [x] **Write-back discard logic (mock volume test on dev workstation)** — verified by unit test `writeback::tests::writeback_ram_ssd_spill_and_reset_wipes_everything` (L1 RAM + L2 SSD spill file deleted and reads return zeros after `reset()`).

## Physical Production Server & Client Verification (Pending Real Hardware)

- [ ] Master Windows 11 image built from official Microsoft ISO on dedicated Master Image SSD (`LUN 0`).
- [ ] Official vendor INF/SYS/CAT NIC drivers copied into `drivers/nic/tier*/` with real SHA-256 hashes replacing placeholder values in `drivers/nic/manifest.json`.
- [ ] Real WinPE `boot.wim` created from Windows ADK, injected with NIC drivers & iSCSI startup (`startnet.cmd` / `unattend.xml`).
- [ ] Physical client PXE boots via UEFI with `bootmgfw.efi` → WinPE → iSCSI `LUN 0` (Master) + `LUN 1` (Write-back) + `LUN 2+` (Game Disks).
- [ ] `msinfo32` → **BIOS Mode** = `UEFI`
- [ ] `msinfo32` → **Secure Boot State** = `On`
- [ ] `tpm.msc` → **TPM 2.0** = `Ready for use`
- [ ] `msinfo32` → **Virtualization-based security** = `Running` (HVCI / Memory Integrity active)
- [ ] Device Manager → NIC and GPU active with no yellow warning icons.
- [ ] **End-to-end reboot test file check**:
  1. Create `C:\Users\<user>\Desktop\reset-test.txt` on the booted client.
  2. Reboot the client.
  3. Confirm `reset-test.txt` **disappears** after reboot.
- [ ] **Valorant match test**:
  1. Launch Valorant from dedicated Game Disk SSD (`LUN 2+`).
  2. Verify `vgc` & `vgk` run cleanly without `VAN9001`, `VAN9003`, or `VAN1067`.
  3. Play one full match (≥ 20 minutes) while monitoring iSCSI session stability and server write-back SSD health/thermals.
