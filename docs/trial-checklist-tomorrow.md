# Arwan Diskless — Tomorrow's 10-Step Trial Checklist (Printable)

Bring this single page to the server (printed or open on your phone). Do **not** rush past a failed check.

| # | Step | Command / Action | Expected | If FAIL |
|---|------|------------------|----------|---------|
| 1 | Pre-flight | `.\scripts\pre-flight-check.ps1` | All PASS, exit `0` | See `logs\pre-flight-*.log` |
| 2 | Manifest validate | `.\scripts\validate-manifest.ps1` | Exit `0` | Fill driver binaries per `docs\nic-driver-sources.md` |
| 3 | Capture master image | `arwan-image-tool.exe capture --source \\.\PhysicalDriveN --output ...\win11.raw --target-size 60G --sparse` (after shrinking `C:`) | `[OK] Captured`, RAW size = target | See `docs\capture-workflow.md`; source disk untouched on failure |
| 4 | Upload + Set Active | Console → **Images & Upload** → **Set Active** | Badge shows **`[Active]`** | Re-upload or verify `.raw` path in `images.json` |
| 5 | Boot files placed | Verify `boot.wim` (`httpboot\wim\`), `bootmgfw.efi` (`tftpboot\` & `httpboot\efi\`) | Files exist & readable | Re-copy from Win11 ISO `\sources\` & `\efi\microsoft\boot\` |
| 6 | NIC driver inject | Console / Image Tool → **Inject NIC Drivers into WinPE** | Per-PCI-ID shows **`INJECTED`** | Add missing driver to `manifest.json`, re-run |
| 7 | Start service | `Start-Service ArwanDisklessService` | `Running` / `Automatic` | Check `C:\ProgramData\ArwanDiskless\service.log` |
| 8 | Verify IPC | Console → **Disk Management** | Volumes listed, no shared-disk warning | Fix `config\disks.json` |
| 9 | Power on client | Client BIOS: **UEFI + Secure Boot ON + PXE first** | Windows login within 3 min | Check PXE/DHCP Opt 66/67, NIC driver, firewall |
| 10 | Smoke test | `.\scripts\trial-smoke-test.ps1` | PASS per step | Follow printed triage suggestions |

---

**Abort / Escalation Criteria:**
- If **Step 9 fails 3× consecutively** → collect logs (`logs\*.log` and `C:\ProgramData\ArwanDiskless\service.log`), stop trial, and escalate to dev.
- If **Step 10 fails** → check per-step triage output (write-back / stability / log error), not a boot issue.
- If a game/anti-cheat check fails after boot → game-specific issue (check `allowlist.rs`, `security-policy.md`, HVCI state); continue trial with another game.
