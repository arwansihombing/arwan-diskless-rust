//! Read-only physical disk (or fixture file) to flat `.raw` image capture tool
//! with custom `--target-size` validation and NTFS sparse zero-block optimization.
//!
//! Safety guarantees:
//! - Source is ALWAYS opened strictly read-only (`read(true)`, never `write(true)`).
//! - Refuses to capture the currently-running OS physical disk.
//! - Never auto-shrinks partitions; admin shrinks manually before capture (see `docs/capture-workflow.md`).

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::process::Command;

const CHUNK_BYTES: usize = 4 * 1024 * 1024; // 4 MiB buffered reads
const PROGRESS_STEP_BYTES: u64 = 1024 * 1024 * 1024; // report every 1 GiB

pub fn parse_size_bytes(raw: &str) -> Result<u64, String> {
    let s = raw.trim().to_ascii_uppercase();
    if s.is_empty() {
        return Err("Target size cannot be empty".to_string());
    }
    let (num_str, mult): (&str, u64) = if let Some(v) = s.strip_suffix("GIB").or_else(|| s.strip_suffix("GB")).or_else(|| s.strip_suffix('G')) {
        (v, 1024 * 1024 * 1024)
    } else if let Some(v) = s.strip_suffix("MIB").or_else(|| s.strip_suffix("MB")).or_else(|| s.strip_suffix('M')) {
        (v, 1024 * 1024)
    } else if let Some(v) = s.strip_suffix("KIB").or_else(|| s.strip_suffix("KB")).or_else(|| s.strip_suffix('K')) {
        (v, 1024)
    } else if let Some(v) = s.strip_suffix("TIB").or_else(|| s.strip_suffix("TB")).or_else(|| s.strip_suffix('T')) {
        (v, 1024u64 * 1024 * 1024 * 1024)
    } else if let Some(v) = s.strip_suffix('B') {
        (v, 1)
    } else {
        (s.as_str(), 1)
    };

    let num: u64 = num_str
        .trim()
        .parse()
        .map_err(|_| format!("Invalid --target-size value '{}'. Examples: 60G, 80GB, 512M.", raw))?;
    num.checked_mul(mult)
        .filter(|v| *v > 0)
        .ok_or_else(|| format!("--target-size '{}' is out of range.", raw))
}

pub fn format_bytes_human(bytes: u64) -> String {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    if bytes as f64 >= GIB {
        format!("{:.2} GiB ({} bytes)", bytes as f64 / GIB, bytes)
    } else {
        format!("{:.2} MiB ({} bytes)", bytes as f64 / MIB, bytes)
    }
}

/// Validates target size and OS-disk safety before touching any file.
pub fn validate_capture_plan(
    target_bytes: u64,
    source_size_bytes: u64,
    source_used_bytes: u64,
    is_running_os_disk: bool,
) -> Result<(), String> {
    if is_running_os_disk {
        return Err(
            "Cannot capture the currently-running OS disk. Run this tool from a different machine or boot the Win11 PC from WinPE/USB and run capture from there."
                .to_string(),
        );
    }

    // Require target >= source_used_bytes + 10% safety margin
    let used_with_margin = source_used_bytes.saturating_add(source_used_bytes / 10);
    if target_bytes < used_with_margin {
        return Err(format!(
            "[ERROR] Target size ({}) smaller than used space ({}). Shrink the partition first (see capture-workflow.md), or pick a larger target.",
            format_bytes_human(target_bytes),
            format_bytes_human(used_with_margin)
        ));
    }

    if target_bytes > source_size_bytes {
        return Err(format!(
            "[ERROR] Target size ({}) larger than source disk ({}). Tool cannot pad beyond source.",
            format_bytes_human(target_bytes),
            format_bytes_human(source_size_bytes)
        ));
    }

    Ok(())
}

#[cfg(windows)]
mod win32 {
    use std::ffi::c_void;
    use std::fs::File;
    use std::os::windows::io::AsRawHandle;

    const FSCTL_SET_SPARSE: u32 = 0x0009_00C4;
    const FSCTL_SET_ZERO_DATA: u32 = 0x0009_80C8;

    #[repr(C)]
    struct FileZeroDataInformation {
        file_offset: i64,
        beyond_final_zero: i64,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn DeviceIoControl(
            h_device: *mut c_void,
            dw_io_control_code: u32,
            lp_in_buffer: *const c_void,
            n_in_buffer_size: u32,
            lp_out_buffer: *mut c_void,
            n_out_buffer_size: u32,
            lp_bytes_returned: *mut u32,
            lp_overlapped: *mut c_void,
        ) -> i32;

        fn GetSystemDirectoryW(lp_buffer: *mut u16, u_size: u32) -> u32;
    }

    pub fn system_drive_letter() -> Option<char> {
        let mut buf = [0u16; 260];
        let len = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) };
        if len >= 2 && buf[1] == b':' as u16 {
            char::from_u32(buf[0] as u32).map(|c| c.to_ascii_uppercase())
        } else {
            None
        }
    }

    pub fn set_sparse(file: &File) -> Result<(), String> {
        let mut returned: u32 = 0;
        let ok = unsafe {
            DeviceIoControl(
                file.as_raw_handle() as *mut c_void,
                FSCTL_SET_SPARSE,
                std::ptr::null(),
                0,
                std::ptr::null_mut(),
                0,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            Err(format!(
                "FSCTL_SET_SPARSE failed: {}",
                std::io::Error::last_os_error()
            ))
        } else {
            Ok(())
        }
    }

    pub fn set_zero_data(file: &File, offset: u64, len: u64) -> Result<(), String> {
        if len == 0 {
            return Ok(());
        }
        let info = FileZeroDataInformation {
            file_offset: offset as i64,
            beyond_final_zero: offset.saturating_add(len) as i64,
        };
        let mut returned: u32 = 0;
        let ok = unsafe {
            DeviceIoControl(
                file.as_raw_handle() as *mut c_void,
                FSCTL_SET_ZERO_DATA,
                &info as *const _ as *const c_void,
                std::mem::size_of::<FileZeroDataInformation>() as u32,
                std::ptr::null_mut(),
                0,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            Err(format!(
                "FSCTL_SET_ZERO_DATA failed: {}",
                std::io::Error::last_os_error()
            ))
        } else {
            Ok(())
        }
    }
}

#[cfg(not(windows))]
mod win32 {
    use std::fs::File;
    pub fn system_drive_letter() -> Option<char> {
        None
    }
    pub fn set_sparse(_file: &File) -> Result<(), String> {
        Ok(())
    }
    pub fn set_zero_data(_file: &File, _offset: u64, _len: u64) -> Result<(), String> {
        Ok(())
    }
}

pub fn set_file_sparse(file: &File) -> Result<(), String> {
    win32::set_sparse(file)
}

fn is_all_zero(buf: &[u8]) -> bool {
    buf.iter().all(|&b| b == 0)
}

fn extract_disk_number(source_path: &str) -> Option<u32> {
    let lower = source_path.trim().to_ascii_lowercase();
    lower
        .strip_prefix(r"\\.\physicaldrive")
        .and_then(|rest| rest.trim().parse::<u32>().ok())
}

pub fn detect_running_os_disk_number() -> Option<u32> {
    let letter = win32::system_drive_letter()?;
    let script = format!(
        "(Get-Partition -DriveLetter '{}' -ErrorAction SilentlyContinue).DiskNumber",
        letter
    );
    let out = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<u32>()
        .ok()
}

pub fn list_physical_disks() -> Result<String, String> {
    let os_disk = detect_running_os_physical_disk_label();
    let script = r#"
$disks = Get-Disk | Sort-Object Number
$rows = foreach ($d in $disks) {
    $parts = Get-Partition -DiskNumber $d.Number -ErrorAction SilentlyContinue
    $partDesc = @()
    $fsDesc = @()
    foreach ($p in $parts) {
        if ($p.DriveLetter) {
            $v = Get-Volume -DriveLetter $p.DriveLetter -ErrorAction SilentlyContinue
            $partDesc += ("{0}: ({1:N1} GB)" -f $p.DriveLetter, ($p.Size / 1GB))
            if ($v -and $v.FileSystem) { $fsDesc += $v.FileSystem }
        } else {
            $partDesc += ("Part{0} ({1:N1} GB)" -f $p.PartitionNumber, ($p.Size / 1GB))
        }
    }
    [PSCustomObject]@{
        Device     = "\\.\PhysicalDrive$($d.Number)"
        Model      = $d.FriendlyName
        SizeGB     = [math]::Round($d.Size / 1GB, 1)
        Style      = $d.PartitionStyle
        Partitions = ($partDesc -join ', ')
        FileSystem = (($fsDesc | Select-Object -Unique) -join ',')
    }
}
$rows | Format-Table -AutoSize | Out-String
"#;
    let out = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .output()
        .map_err(|e| format!("Failed to enumerate physical disks: {}", e))?;
    if !out.status.success() {
        return Err(format!(
            "Get-Disk failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(format!(
        "=== Physical Disks (Running OS disk: {}) ===\n{}",
        os_disk,
        String::from_utf8_lossy(&out.stdout).trim_end()
    ))
}

fn detect_running_os_physical_disk_label() -> String {
    match detect_running_os_disk_number() {
        Some(n) => format!(r"\\.\PhysicalDrive{}", n),
        None => "unknown".to_string(),
    }
}

pub fn query_disk_size_and_used(disk_number: u32) -> Result<(u64, u64), String> {
    let script = format!(
        r#"
$d = Get-Disk -Number {n} -ErrorAction Stop
$used = 0
$parts = Get-Partition -DiskNumber {n} -ErrorAction SilentlyContinue
foreach ($p in $parts) {{
    if ($p.DriveLetter) {{
        $v = Get-Volume -DriveLetter $p.DriveLetter -ErrorAction SilentlyContinue
        if ($v) {{ $used += [int64]($v.Size - $v.SizeRemaining) }}
    }}
}}
Write-Output "$($d.Size)|$used"
"#,
        n = disk_number
    );
    let out = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()
        .map_err(|e| format!("Failed to query disk {}: {}", disk_number, e))?;
    if !out.status.success() {
        return Err(format!(
            "Failed to inspect \\\\.\\PhysicalDrive{}: {}",
            disk_number,
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.trim();
    let mut parts = line.split('|');
    let total = parts
        .next()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .ok_or_else(|| format!("Unexpected disk size output: '{}'", line))?;
    let used = parts
        .next()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0);
    Ok((total, used))
}

/// Core buffered capture routine (works for both physical disks and mock fixture files).
/// Source is opened strictly read-only.
pub fn capture_raw_stream(
    source_path: &str,
    output_path: &str,
    target_bytes: u64,
    source_size_bytes: u64,
    source_used_bytes: u64,
    is_running_os_disk: bool,
    sparse: bool,
    dry_run: bool,
) -> Result<String, String> {
    validate_capture_plan(
        target_bytes,
        source_size_bytes,
        source_used_bytes,
        is_running_os_disk,
    )?;

    if dry_run {
        return Ok(format!(
            "[DRY-RUN] Would capture (read-only):\n  Source      : {} (size={}, used={})\n  Output      : {}\n  Target size : {}\n  Sparse NTFS : {}\n  Buffer size : 4 MiB\n  No data was read or written.",
            source_path,
            format_bytes_human(source_size_bytes),
            format_bytes_human(source_used_bytes),
            output_path,
            format_bytes_human(target_bytes),
            sparse
        ));
    }

    let mut src = OpenOptions::new()
        .read(true)
        .open(source_path)
        .map_err(|e| format!("Failed to open source '{}' read-only: {}", source_path, e))?;

    let out_p = Path::new(output_path);
    if let Some(parent) = out_p.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create output directory {}: {}", parent.display(), e))?;
        }
    }

    let mut dst = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(out_p)
        .map_err(|e| format!("Failed to create output RAW '{}': {}", output_path, e))?;

    let mut sparse_active = false;
    if sparse {
        match set_file_sparse(&dst) {
            Ok(()) => {
                sparse_active = true;
            }
            Err(e) => {
                println!("[WARN] Could not enable NTFS sparse flag ({e}); continuing with dense write.");
            }
        }
    }

    let mut buf = vec![0u8; CHUNK_BYTES];
    let mut offset: u64 = 0;
    let mut next_progress: u64 = PROGRESS_STEP_BYTES;
    let mut zero_bytes_skipped: u64 = 0;

    while offset < target_bytes {
        let want = (target_bytes - offset).min(CHUNK_BYTES as u64) as usize;
        let n = src
            .read(&mut buf[..want])
            .map_err(|e| format!("Read error at offset {}: {}", offset, e))?;
        if n == 0 {
            break;
        }
        let chunk = &buf[..n];
        if sparse_active && is_all_zero(chunk) {
            // Advance pointer and mark sparse zero region instead of allocating blocks.
            let _ = win32::set_zero_data(&dst, offset, n as u64);
            dst.seek(SeekFrom::Start(offset + n as u64))
                .map_err(|e| format!("Seek error at offset {}: {}", offset + n as u64, e))?;
            zero_bytes_skipped += n as u64;
        } else {
            dst.write_all(chunk)
                .map_err(|e| format!("Write error at offset {}: {}", offset, e))?;
        }
        offset += n as u64;
        if offset >= next_progress {
            println!(
                "Progress: {} / {} ({:.1}%)",
                format_bytes_human(offset),
                format_bytes_human(target_bytes),
                (offset as f64 / target_bytes as f64) * 100.0
            );
            next_progress += PROGRESS_STEP_BYTES;
        }
    }

    dst.set_len(target_bytes)
        .map_err(|e| format!("Failed to finalize output length {}: {}", target_bytes, e))?;
    dst.flush()
        .map_err(|e| format!("Failed to flush output file: {}", e))?;
    drop(dst);

    let meta = fs::metadata(out_p)
        .map_err(|e| format!("Post-capture verify failed: {}", e))?;
    if meta.len() != target_bytes {
        return Err(format!(
            "Post-capture size mismatch: expected {} bytes, got {} bytes",
            target_bytes,
            meta.len()
        ));
    }

    Ok(format!(
        "[OK] Captured {} ({}). Sparse={} (zero-skipped={}). Enable active in Console -> Images -> Set Active after upload.",
        output_path,
        format_bytes_human(meta.len()),
        sparse_active,
        format_bytes_human(zero_bytes_skipped)
    ))
}

pub fn run_capture_cli(args: &[String]) -> Result<String, String> {
    if args.iter().any(|a| a == "--list") {
        return list_physical_disks();
    }

    let mut source = String::new();
    let mut output = String::new();
    let mut target_size_str = String::new();
    let mut sparse = false;
    let mut dry_run = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--source" => {
                source = args.get(i + 1).cloned().unwrap_or_default();
                i += 2;
            }
            "--output" => {
                output = args.get(i + 1).cloned().unwrap_or_default();
                i += 2;
            }
            "--target-size" => {
                target_size_str = args.get(i + 1).cloned().unwrap_or_default();
                i += 2;
            }
            "--sparse" => {
                sparse = true;
                i += 1;
            }
            "--dry-run" => {
                dry_run = true;
                i += 1;
            }
            other => {
                return Err(format!(
                    "Unknown capture argument '{}'. Usage: arwan-image-tool capture --list | --source <\\\\.\\PhysicalDriveN> --output <file.raw> --target-size <60G> [--sparse] [--dry-run]",
                    other
                ));
            }
        }
    }

    if source.is_empty() || output.is_empty() || target_size_str.is_empty() {
        return Err(
            "Missing required arguments. Usage: arwan-image-tool capture --source <\\\\.\\PhysicalDriveN> --output <file.raw> --target-size <60G> [--sparse] [--dry-run]"
                .to_string(),
        );
    }

    let target_bytes = parse_size_bytes(&target_size_str)?;
    let (source_size, source_used, is_os_disk) = if let Some(disk_num) = extract_disk_number(&source) {
        let os_disk = detect_running_os_disk_number();
        let (total, used) = query_disk_size_and_used(disk_num)?;
        (total, used, os_disk == Some(disk_num))
    } else {
        // Non-PhysicalDrive source (e.g. fixture file for dry-run / testing)
        let meta = fs::metadata(&source)
            .map_err(|e| format!("Cannot inspect source '{}': {}", source, e))?;
        (meta.len(), 0, false)
    };

    capture_raw_stream(
        &source,
        &output,
        target_bytes,
        source_size,
        source_used,
        is_os_disk,
        sparse,
        dry_run,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_validation_and_os_disk_refusal() {
        assert_eq!(parse_size_bytes("60G").unwrap(), 60 * 1024 * 1024 * 1024);
        assert_eq!(parse_size_bytes("512M").unwrap(), 512 * 1024 * 1024);

        // (a) target < used (+10% margin) -> refuse
        let err_small = validate_capture_plan(40_000, 100_000, 38_000, false).unwrap_err();
        assert!(err_small.contains("smaller than used space"));

        // (b) target > source -> refuse
        let err_big = validate_capture_plan(120_000, 100_000, 10_000, false).unwrap_err();
        assert!(err_big.contains("larger than source disk"));

        // (c) target == source -> OK
        assert!(validate_capture_plan(100_000, 100_000, 50_000, false).is_ok());

        // (e) OS disk refusal (mock)
        let err_os = validate_capture_plan(100_000, 100_000, 10_000, true).unwrap_err();
        assert!(err_os.contains("currently-running OS disk"));
    }

    #[test]
    fn mock_capture_with_sparse_flag_and_exact_size() {
        let tmp = std::env::temp_dir().join(format!("arwan-capture-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let src_path = tmp.join("mock-source.bin");
        let out_path = tmp.join("mock-out.raw");

        // 8 MiB mock source: first 4 MiB non-zero pattern, second 4 MiB all zeros
        let mut data = vec![0x5Au8; CHUNK_BYTES];
        data.extend(vec![0u8; CHUNK_BYTES]);
        fs::write(&src_path, &data).unwrap();

        // Dry-run does not create output
        let dry = capture_raw_stream(
            src_path.to_str().unwrap(),
            out_path.to_str().unwrap(),
            data.len() as u64,
            data.len() as u64,
            CHUNK_BYTES as u64,
            false,
            true,
            true,
        )
        .unwrap();
        assert!(dry.contains("[DRY-RUN]"));
        assert!(!out_path.exists());

        // Real capture onto temp fixture file with sparse enabled
        let msg = capture_raw_stream(
            src_path.to_str().unwrap(),
            out_path.to_str().unwrap(),
            data.len() as u64,
            data.len() as u64,
            CHUNK_BYTES as u64,
            false,
            true,
            false,
        )
        .unwrap();
        assert!(msg.contains("[OK] Captured"));
        assert!(msg.contains("Sparse=true"), "NTFS sparse should apply on Windows temp dir: {msg}");

        let out_bytes = fs::read(&out_path).unwrap();
        assert_eq!(out_bytes.len(), data.len());
        assert_eq!(out_bytes, data);

        let _ = fs::remove_dir_all(&tmp);
    }
}
