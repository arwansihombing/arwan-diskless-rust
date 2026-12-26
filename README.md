# Arwan Diskless

Sistem diskless Windows native 100% Rust untuk lingkungan warnet/game center (target 60 client).
Lisensi: **Apache-2.0**.

## Output EXE (tanpa MSI / installer)

1. `arwan-diskless-service.exe` — Windows Service (jaringan: DHCP, TFTP, HTTP, iSCSI, write-back volatil)
2. `arwan-diskless-console.exe` — Desktop management UI (`egui`/`eframe`)
3. `arwan-image-tool.exe` — Master Image Upload & Driver Injection Tool (`egui`/`eframe`)

## Build & Install Service

```powershell
# Build ketiga EXE ke C:\ArwanBuild\output\
.\build-release.ps1

# Install & jalankan Windows Service (Run as Administrator)
.\install-service.ps1

# Buka Console UI
C:\ArwanBuild\output\arwan-diskless-console.exe

# Hapus service (Run as Administrator)
.\uninstall-service.ps1
```

## Status Saat Ini

- **Tahap 1 — Workspace Skeleton**: Selesai & terverifikasi
- **Tahap 2 — Windows Service & Named Pipe IPC**:
  - `arwan-diskless-service.exe` menggunakan crate `windows-service` (`AutoStart`, recovery restart otomatis)
  - Logging ke `C:\ProgramData\ArwanDiskless\service.log`
  - IPC lokal via Named Pipe `\\.\pipe\arwan-diskless` dengan autentikasi token (`C:\ProgramData\ArwanDiskless\ipc.token`)
  - `arwan-diskless-console.exe` menampilkan status service, komponen jaringan, dan log service secara live
