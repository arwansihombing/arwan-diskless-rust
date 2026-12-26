//! DISM CLI wrapper and WinPE iSCSI startup script injector (`arwan-image-tool`).
//!
//! Uses native `C:\Windows\System32\Dism.exe` via `std::process::Command` —
//! no unstable driver injection crates.

use arwan_shared::nic_manifest::{
    build_injection_plan, load_nic_manifest, NicBundleMode, NicInjectionPlan,
};
use std::fs;
use std::path::Path;
use std::process::Command;

pub const DISM_EXE: &str = r"C:\Windows\System32\Dism.exe";

pub fn check_dism_available() -> bool {
    Path::new(DISM_EXE).is_file()
}

pub fn run_dism(args: &[String]) -> Result<String, String> {
    if !check_dism_available() {
        return Err(format!("DISM tidak ditemukan di {}", DISM_EXE));
    }

    let output = Command::new(DISM_EXE)
        .args(args)
        .output()
        .map_err(|e| format!("Gagal menjalankan DISM: {}", e))?;

    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let combined = if stderr.trim().is_empty() {
        stdout
    } else {
        format!("{}\n--- STDERR ---\n{}", stdout, stderr)
    };

    if output.status.success() {
        Ok(combined)
    } else {
        Err(format!(
            "DISM gagal (exit {:?}):\n{}",
            output.status.code(),
            combined
        ))
    }
}

pub fn get_image_info(image_path: &str) -> Result<String, String> {
    run_dism(&[
        "/Get-ImageInfo".to_string(),
        format!("/ImageFile:{}", image_path),
    ])
}

pub fn mount_image(image_path: &str, index: u32, mount_dir: &str) -> Result<String, String> {
    fs::create_dir_all(mount_dir)
        .map_err(|e| format!("Gagal membuat mount dir {}: {}", mount_dir, e))?;
    run_dism(&[
        "/Mount-Image".to_string(),
        format!("/ImageFile:{}", image_path),
        format!("/Index:{}", index),
        format!("/MountDir:{}", mount_dir),
    ])
}

pub fn unmount_image(mount_dir: &str, commit: bool) -> Result<String, String> {
    let flag = if commit { "/Commit" } else { "/Discard" };
    run_dism(&[
        "/Unmount-Image".to_string(),
        format!("/MountDir:{}", mount_dir),
        flag.to_string(),
    ])
}

pub fn add_driver_recursive(mount_dir: &str, driver_dir: &str) -> Result<String, String> {
    if !Path::new(driver_dir).exists() {
        return Err(format!("Folder driver lokal tidak ditemukan: {}", driver_dir));
    }
    run_dism(&[
        format!("/Image:{}", mount_dir),
        "/Add-Driver".to_string(),
        format!("/Driver:{}", driver_dir),
        "/Recurse".to_string(),
    ])
}

/// Builds the exact DISM `/Add-Driver` command string WITHOUT executing `dism.exe`.
/// Safe to use on development workstations and dry-run validation.
pub fn dry_run_add_driver(mount_dir: &str, driver_inf_path: &str) -> String {
    format!(
        "{} /Image:\"{}\" /Add-Driver /Driver:\"{}\"",
        DISM_EXE, mount_dir, driver_inf_path
    )
}

/// Plans WinPE NIC driver injection from `drivers/nic/manifest.json` in dry-run mode.
/// Never executes `dism.exe`. Returns the structured plan and a human-readable report.
pub fn dry_run_nic_winpe_plan(
    manifest_path: &Path,
    mount_dir: &str,
    mode: NicBundleMode,
    client_pci_ids: &[String],
) -> Result<(NicInjectionPlan, String), String> {
    let manifest = load_nic_manifest(manifest_path)?;
    let plan = build_injection_plan(&manifest, mode, client_pci_ids);

    let mut report = String::new();
    report.push_str("=== WinPE NIC Driver Injection Plan (DRY-RUN) ===\n");
    report.push_str(&format!(
        "Manifest       : {}\n",
        manifest_path.display()
    ));
    report.push_str(&format!(
        "Bundle mode    : {}\n",
        match mode {
            NicBundleMode::Minimal => "Minimal (Tier 1 + matching Tier 2)",
            NicBundleMode::Full => "Full (Tier 1-3)",
        }
    ));
    report.push_str(&format!(
        "Estimated size : {:.1} MB ({} driver package(s))\n",
        plan.estimated_size_mb,
        plan.selected_drivers.len()
    ));
    report.push_str(&format!(
        "Boot status    : {}\n\n",
        if plan.can_proceed_boot {
            "READY (all requested PCI IDs covered)"
        } else {
            "BLOCKED (missing PCI ID — fail-safe stop)"
        }
    ));

    if !plan.per_pci_results.is_empty() {
        report.push_str("Per-PCI-ID results:\n");
        for item in &plan.per_pci_results {
            report.push_str(&format!(
                "  [{}] {} — {}\n",
                item.status.to_ascii_uppercase(),
                item.pci_id,
                item.message
            ));
        }
        report.push('\n');
    }

    report.push_str("Planned DISM commands (NOT executed — dry-run only):\n");
    for drv in &plan.selected_drivers {
        report.push_str(&format!(
            "  {}\n",
            dry_run_add_driver(mount_dir, &drv.relative_path)
        ));
    }

    if !plan.can_proceed_boot {
        report.push_str(
            "\nFAIL-SAFE: Do NOT proceed with PXE/iSCSI boot until every missing PCI ID is added to drivers/nic/manifest.json with official vendor INF/SYS/CAT files.\n\
             Guide: docs/nic-driver-management.md\n",
        );
    }

    Ok((plan, report))
}

pub fn get_installed_drivers(mount_dir: &str) -> Result<String, String> {
    run_dism(&[
        format!("/Image:{}", mount_dir),
        "/Get-Drivers".to_string(),
    ])
}

pub fn capture_image(source_dir: &str, out_wim: &str, name: &str) -> Result<String, String> {
    run_dism(&[
        "/Capture-Image".to_string(),
        format!("/ImageFile:{}", out_wim),
        format!("/CaptureDir:{}", source_dir),
        format!("/Name:{}", name),
        "/Compress:fast".to_string(),
    ])
}

/// Generates WinPE `startnet.cmd` that initializes network, starts MSiSCSI,
/// and logs into the Arwan Diskless iSCSI target (LUN 0 Master, LUN 1 Write-back, LUN 2+ Games).
pub fn generate_startnet_cmd(server_ip: &str, iscsi_port: u16, target_iqn: &str) -> String {
    format!(
        "@echo off\r\n\
         echo ============================================\r\n\
         echo   Arwan Diskless WinPE iSCSI Boot Startup\r\n\
         echo ============================================\r\n\
         echo [1/4] Inisialisasi jaringan WinPE (wpeinit)...\r\n\
         wpeinit\r\n\
         timeout /t 3 /nobreak >nul\r\n\
         echo [2/4] Memeriksa koneksi ke server {server_ip}...\r\n\
         ipconfig\r\n\
         ping -n 2 {server_ip}\r\n\
         echo [3/4] Menjalankan Microsoft iSCSI Initiator...\r\n\
         net start msiscsi\r\n\
         iscsicli QAddTargetPortal {server_ip} {iscsi_port}\r\n\
         iscsicli QLoginTarget {target_iqn}\r\n\
         echo [4/4] Daftar sesi dan LUN iSCSI:\r\n\
         iscsicli SessionList\r\n\
         echo list disk | diskpart\r\n\
         echo.\r\n\
         echo Selesai. Pastikan LUN 0 (Master), LUN 1 (Write-back), dan LUN 2+ (Game Disk) terlihat.\r\n"
    )
}

/// Generates a minimal `unattend.xml` referencing WinPE iSCSI startup hook.
pub fn generate_unattend_xml(server_ip: &str, iscsi_port: u16, target_iqn: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\r\n\
         <unattend xmlns=\"urn:schemas-microsoft-com:unattend\">\r\n\
           <settings pass=\"windowsPE\">\r\n\
             <component name=\"Microsoft-Windows-Setup\" processorArchitecture=\"amd64\" publicKeyToken=\"31bf3856ad364e35\" language=\"neutral\" versionScope=\"nonSxS\">\r\n\
               <RunSynchronous>\r\n\
                 <RunSynchronousCommand wcm:action=\"add\" xmlns:wcm=\"http://schemas.microsoft.com/WMIConfig/2002/State\">\r\n\
                   <Order>1</Order>\r\n\
                   <Path>cmd /c net start msiscsi &amp;&amp; iscsicli QAddTargetPortal {server_ip} {iscsi_port} &amp;&amp; iscsicli QLoginTarget {target_iqn}</Path>\r\n\
                   <Description>Arwan Diskless iSCSI Target Login</Description>\r\n\
                 </RunSynchronousCommand>\r\n\
               </RunSynchronous>\r\n\
             </component>\r\n\
           </settings>\r\n\
         </unattend>\r\n"
    )
}

/// Injects `Windows\System32\startnet.cmd` and `unattend.xml` into a mounted WinPE image.
pub fn inject_winpe_iscsi_startup(
    mount_dir: &str,
    server_ip: &str,
    iscsi_port: u16,
    target_iqn: &str,
) -> Result<String, String> {
    let sys32 = Path::new(mount_dir).join("Windows").join("System32");
    if !sys32.is_dir() {
        return Err(format!(
            "Folder {} tidak ditemukan. Pastikan boot.wim sudah di-mount terlebih dahulu.",
            sys32.display()
        ));
    }

    let startnet_path = sys32.join("startnet.cmd");
    let startnet_body = generate_startnet_cmd(server_ip, iscsi_port, target_iqn);
    fs::write(&startnet_path, &startnet_body)
        .map_err(|e| format!("Gagal menulis {}: {}", startnet_path.display(), e))?;

    let unattend_path = Path::new(mount_dir).join("unattend.xml");
    let unattend_body = generate_unattend_xml(server_ip, iscsi_port, target_iqn);
    fs::write(&unattend_path, &unattend_body)
        .map_err(|e| format!("Gagal menulis {}: {}", unattend_path.display(), e))?;

    Ok(format!(
        "Injeksi berhasil:\n- {}\n- {}\nServer iSCSI: {}:{} ({})",
        startnet_path.display(),
        unattend_path.display(),
        server_ip,
        iscsi_port,
        target_iqn
    ))
}

/// Validates mounted WinPE image readiness for iSCSI SAN boot.
pub fn validate_mounted_image(mount_dir: &str) -> Result<String, String> {
    let root = Path::new(mount_dir);
    let checks = [
        ("startnet.cmd", root.join("Windows").join("System32").join("startnet.cmd")),
        ("iscsicli.exe", root.join("Windows").join("System32").join("iscsicli.exe")),
        ("msiscsi.dll", root.join("Windows").join("System32").join("msiscsi.dll")),
        ("unattend.xml", root.join("unattend.xml")),
    ];

    let mut report = String::from("=== Hasil Validasi Image WinPE ===\n");
    let mut missing = 0usize;
    for (label, path) in &checks {
        let ok = path.is_file();
        if !ok {
            missing += 1;
        }
        report.push_str(&format!(
            "[{}] {:<16} -> {}\n",
            if ok { "OK" } else { "MISSING" },
            label,
            path.display()
        ));
    }

    if let Ok(drv_list) = get_installed_drivers(mount_dir) {
        report.push_str("\n=== Driver Terpasang (DISM /Get-Drivers) ===\n");
        report.push_str(&drv_list);
    }

    if missing > 0 {
        report.push_str(&format!(
            "\nPERINGATAN: {} komponen iSCSI/startup belum ada. Untuk boot iSCSI WinPE wajib paket WinPE-OptionalComponent (NetFx/iSCSI) atau salin iscsicli/msiscsi dari Windows ADK.",
            missing
        ));
    }

    Ok(report)
}

/// Publishes a validated file (e.g. `boot.wim` or master RAW/VHDX) into a target server directory.
pub fn publish_file(src_path: &str, dest_dir: &str) -> Result<String, String> {
    let src = Path::new(src_path);
    if !src.is_file() {
        return Err(format!("File sumber tidak ditemukan: {}", src_path));
    }
    let file_name = src
        .file_name()
        .ok_or_else(|| "Nama file sumber tidak valid".to_string())?;
    let dst_dir = Path::new(dest_dir);
    fs::create_dir_all(dst_dir)
        .map_err(|e| format!("Gagal membuat folder tujuan {}: {}", dest_dir, e))?;
    let dst = dst_dir.join(file_name);
    let copied = fs::copy(src, &dst)
        .map_err(|e| format!("Gagal menyalin ke {}: {}", dst.display(), e))?;
    Ok(format!(
        "Publish sukses: {} -> {} ({} bytes)",
        src.display(),
        dst.display(),
        copied
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startnet_and_unattend_contain_target_details() {
        let s = generate_startnet_cmd("192.168.8.17", 3260, "iqn.2026-12.local.arwan:target-main");
        assert!(s.contains("net start msiscsi"));
        assert!(s.contains("iscsicli QAddTargetPortal 192.168.8.17 3260"));
        assert!(s.contains("iscsicli QLoginTarget iqn.2026-12.local.arwan:target-main"));

        let u = generate_unattend_xml("192.168.8.17", 3260, "iqn.2026-12.local.arwan:target-main");
        assert!(u.contains("<unattend"));
        assert!(u.contains("QLoginTarget iqn.2026-12.local.arwan:target-main"));
    }

    #[test]
    fn inject_and_validate_temp_mount_dir() {
        let tmp = std::env::temp_dir().join(format!("arwan-imgtool-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("Windows").join("System32")).unwrap();

        let msg = inject_winpe_iscsi_startup(
            tmp.to_str().unwrap(),
            "192.168.8.17",
            3260,
            "iqn.2026-12.local.arwan:target-main",
        )
        .unwrap();
        assert!(msg.contains("startnet.cmd"));
        assert!(tmp.join("Windows").join("System32").join("startnet.cmd").is_file());
        assert!(tmp.join("unattend.xml").is_file());

        let rep = validate_mounted_image(tmp.to_str().unwrap()).unwrap();
        assert!(rep.contains("[OK] startnet.cmd"));
        assert!(rep.contains("[OK] unattend.xml"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn dism_dry_run_tier1_realtek_and_intel() {
        let manifest_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("drivers")
            .join("nic")
            .join("manifest.json");

        let (plan, report) = dry_run_nic_winpe_plan(
            &manifest_path,
            r"C:\ArwanBuild\mount",
            NicBundleMode::Minimal,
            &[
                "PCI\\VEN_10EC&DEV_8168".to_string(),
                "PCI\\VEN_8086&DEV_15B8".to_string(),
            ],
        )
        .expect("dry-run plan must succeed");

        assert!(plan.can_proceed_boot);
        assert!(report.contains("rt640x64.inf"));
        assert!(report.contains("e1d68x64.inf"));
        assert!(report.contains("/Add-Driver /Driver:"));
        assert!(report.contains("NOT executed"));
        assert_eq!(plan.per_pci_results.len(), 2);
        assert!(plan.per_pci_results.iter().all(|r| r.status == "injected"));

        // Verify fail-safe blocks unknown PCI ID
        let (blocked_plan, blocked_report) = dry_run_nic_winpe_plan(
            &manifest_path,
            r"C:\ArwanBuild\mount",
            NicBundleMode::Minimal,
            &["PCI\\VEN_DEAD&DEV_BEEF".to_string()],
        )
        .expect("blocked plan should still return report");
        assert!(!blocked_plan.can_proceed_boot);
        assert!(blocked_report.contains("FAIL-SAFE"));
        assert!(blocked_report.contains("docs/nic-driver-management.md"));
    }

    #[test]
    fn dism_dry_run_tier2_fixture_injected_and_missing() {
        let tmp = std::env::temp_dir().join(format!("arwan-tier2-fixture-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let tier2_cases = [
            ("Realtek", "RTL8125/8125B", "PCI\\VEN_10EC&DEV_8125", "rt25cx21x64.inf", "realtek-rtl8125"),
            ("Intel", "I225-V", "PCI\\VEN_8086&DEV_15F3", "e2f68.inf", "intel-i225"),
            ("Intel", "I226-V", "PCI\\VEN_8086&DEV_125C", "e2fn.inf", "intel-i226"),
            ("Intel/Rivet", "Killer E2500", "PCI\\VEN_1969&DEV_E0B1", "e2xw10x64.inf", "killer-e2500"),
        ];

        // Case 1: All 4 Tier 2 entries present with fixture INF files -> INJECTED
        let mut drivers_json = Vec::new();
        let mut pci_ids = Vec::new();
        for (vendor, model, pci, inf, folder) in &tier2_cases {
            let dir = tmp.join("drivers").join("nic").join("tier2").join(folder);
            fs::create_dir_all(&dir).unwrap();
            let inf_path = dir.join(inf);
            fs::write(&inf_path, "[Version]\nSignature=\"$WINDOWS NT$\"\n").unwrap();
            drivers_json.push(format!(
                r#"{{"vendor":"{vendor}","model":"{model}","pci_id":["{}"],"driver_name":"{inf}","version":"1.0","tier":2,"relative_path":"drivers/nic/tier2/{folder}/{inf}","source_url":"https://example.invalid","sha256":"fixture","win10_ok":true,"win11_ok":true,"approx_size_mb":5.0}}"#,
                pci.replace('\\', "\\\\")
            ));
            pci_ids.push((*pci).to_string());
        }

        let present_manifest = tmp.join("manifest-present.json");
        fs::write(
            &present_manifest,
            format!(
                r#"{{"schema_version":1,"updated_at":"2026-12-27","notes":"fixture","drivers":[{}]}}"#,
                drivers_json.join(",")
            ),
        )
        .unwrap();

        let (plan_ok, report_ok) = dry_run_nic_winpe_plan(
            &present_manifest,
            r"C:\ArwanBuild\mount",
            NicBundleMode::Minimal,
            &pci_ids,
        )
        .expect("tier2 fixture dry-run plan must succeed");

        assert!(plan_ok.can_proceed_boot, "all 4 Tier 2 fixture PCI IDs should pass");
        assert_eq!(plan_ok.per_pci_results.len(), 4);
        assert!(plan_ok.per_pci_results.iter().all(|r| r.status == "injected"));
        for (_, _, _, inf, _) in &tier2_cases {
            assert!(report_ok.contains(inf), "report must list planned DISM command for {inf}");
        }

        // Case 2: Empty manifest -> all 4 Tier 2 PCI IDs must report MISSING (fail-safe)
        let absent_manifest = tmp.join("manifest-empty.json");
        fs::write(
            &absent_manifest,
            r#"{"schema_version":1,"updated_at":"2026-12-27","notes":"empty","drivers":[]}"#,
        )
        .unwrap();

        let (plan_missing, report_missing) = dry_run_nic_winpe_plan(
            &absent_manifest,
            r"C:\ArwanBuild\mount",
            NicBundleMode::Minimal,
            &pci_ids,
        )
        .expect("empty manifest dry-run should still return fail-safe report");

        assert!(!plan_missing.can_proceed_boot, "missing Tier 2 NICs must block boot");
        assert_eq!(plan_missing.per_pci_results.len(), 4);
        assert!(plan_missing.per_pci_results.iter().all(|r| r.status == "missing"));
        assert!(report_missing.contains("FAIL-SAFE"));

        // Also verify real workspace manifest covers all 4 Tier 2 PCI IDs
        let real_manifest = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("drivers")
            .join("nic")
            .join("manifest.json");
        let (real_plan, _) = dry_run_nic_winpe_plan(
            &real_manifest,
            r"C:\ArwanBuild\mount",
            NicBundleMode::Minimal,
            &pci_ids,
        )
        .expect("workspace manifest must cover all 4 Tier 2 PCI IDs");
        assert!(real_plan.can_proceed_boot);
        assert!(real_plan.per_pci_results.iter().all(|r| r.status == "injected"));

        let _ = fs::remove_dir_all(&tmp);
    }
}
