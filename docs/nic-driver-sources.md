# Official NIC Driver Sources & Extraction Guide

This document lists where to obtain official vendor NIC driver packages (`*.inf`, `*.sys`, `*.cat`) for `drivers/nic/manifest.json` so administrators can re-source and update drivers cleanly.

> [!IMPORTANT]
> **Realtek and Qualcomm/Atheros note:** Neither Realtek nor Qualcomm consistently publishes raw standalone INF bundles for consumer onboard chips on their main websites. **Motherboard vendor support pages** (ASUS, MSI, Gigabyte, ASRock) are the de facto official source for those adapters.

## Recommended Acquisition Order

1. **Intel Ethernet Adapter Complete Driver Pack** first (single download covers all Tier 1 + Tier 2 Intel chips: I210, I211, I219, I225, I226).
2. **Realtek** from one popular motherboard vendor page per chip (one INF per chip is sufficient; no need to download per board model).
3. **Killer** — extract **only the NIC driver folder** from the Intel Killer Performance Suite (do **not** bundle the full suite; see [docs/security-policy.md](security-policy.md)).
4. **Tier 3 (legacy)** — defer until a client motherboard actually requires it.

## Tier 1 — Required (2017–2020 Common)

| Vendor / Model | Official Source | Extraction Notes |
|----------------|-----------------|------------------|
| **Realtek RTL8111/8168** (GbE) | Motherboard vendor LAN driver page (example board: **ASUS PRIME H310M-E / H310M-K** — `Realtek PCIe GbE Family Controller`; Realtek.com does not reliably publish raw INFs for this chip) | Download `.zip`, extract the `Win10`/`Win11` x64 folder containing `rt640x64.inf`, `*.sys`, `*.cat` into `drivers/nic/tier1/realtek-rtl8168/`. |
| **Intel I219-V / I219-LM** | [Intel Ethernet Adapter Complete Driver Pack](https://www.intel.com/content/www/us/en/download/15084/intel-ethernet-adapter-complete-driver-pack.html) | Extract archive (7-Zip or self-extractor) and copy `e1d68x64.inf` + matching `*.sys`/`*.cat` (`PRO1000\Winx64\NDIS68` or Win11 equivalent) into `drivers/nic/tier1/intel-i219/`. |
| **Intel I211** | [Intel Ethernet Adapter Complete Driver Pack](https://www.intel.com/content/www/us/en/download/15084/intel-ethernet-adapter-complete-driver-pack.html) (same package as I219) | Copy `e1r68x64.inf` + matching `*.sys`/`*.cat` into `drivers/nic/tier1/intel-i211/`. |

## Tier 2 — Recommended (2021–Present Common)

| Vendor / Model | Official Source | Extraction Notes |
|----------------|-----------------|------------------|
| **Realtek RTL8125 / RTL8125B** (2.5GbE) | Motherboard vendor LAN driver page (example board: **ASUS PRIME B660M-A D4** — `Realtek Gaming 2.5GbE Family Controller`; Realtek.com does not reliably publish raw INFs) | Extract the `Win10`/`Win11` x64 folder containing `rt25cx21x64.inf`, `*.sys`, `*.cat` into `drivers/nic/tier2/realtek-rtl8125/`. |
| **Intel I225-V** (2.5GbE) | [Intel Ethernet Adapter Complete Driver Pack](https://www.intel.com/content/www/us/en/download/15084/intel-ethernet-adapter-complete-driver-pack.html) | Copy `e2f68.inf` (or newer Win11 INF) + matching `*.sys`/`*.cat` (`PRO2500\Winx64`) into `drivers/nic/tier2/intel-i225/`. |
| **Intel I226-V** (2.5GbE) | [Intel Ethernet Adapter Complete Driver Pack](https://www.intel.com/content/www/us/en/download/15084/intel-ethernet-adapter-complete-driver-pack.html) | Copy `e2fn.inf` + matching `*.sys`/`*.cat` (`PRO2500\Winx64`) into `drivers/nic/tier2/intel-i226/`. |
| **Intel/Rivet Killer E2400 / E2500 / E2600** | [Intel Killer Performance Suite](https://www.intel.com/content/www/us/en/download/19779/intel-killer-performance-suite.html) | Extract the installer temp/payload folder (look for `e1kexpress` / `e2fexpress` / `e2xw10x64.inf`). **Take ONLY `*.inf`, `*.sys`, `*.cat` — never bundle the full suite (bloatware risk).** Place into `drivers/nic/tier2/killer-e2400-e2600/`. |
| **Qualcomm Atheros AR8161** (legacy Win10) | Motherboard vendor support pages (typically 2012–2015 boards, e.g. older Gigabyte/ASUS/MSI B85/H81 series) or Microsoft Update Catalog | Qualcomm does not publish public standalone downloads. Extract `L1C63x64.inf`, `*.sys`, `*.cat` into `drivers/nic/tier2/atheros-ar8161/`. Marked `win10_ok: true, win11_ok: false`. |

## Tier 3 — Optional / Legacy (Pre-2017 / Rare)

> Not bundled by default in the single Windows 11 WinPE profile; inject explicitly only when needed.

| Vendor / Model | Official Source | Extraction Notes |
|----------------|-----------------|------------------|
| **Realtek RTL810x / RTL8139** | Motherboard vendor support pages (legacy Fast Ethernet boards) | Place `rt640x64.inf` + `*.sys`/`*.cat` into `drivers/nic/tier3/realtek-legacy/`. |
| **Broadcom NetLink** | Motherboard vendor support pages / Microsoft Update Catalog | Place `b57nd60a.inf` + `*.sys`/`*.cat` into `drivers/nic/tier3/broadcom-netlink/`. |
| **Marvell Yukon** | Motherboard vendor support pages / Microsoft Update Catalog | Place `yk63x64.inf` + `*.sys`/`*.cat` into `drivers/nic/tier3/marvell-yukon/`. Marked `win10_ok: true, win11_ok: false`. |
| **Intel I210 / I217** | [Intel Ethernet Adapter Complete Driver Pack](https://www.intel.com/content/www/us/en/download/15084/intel-ethernet-adapter-complete-driver-pack.html) | Place `e1r68x64.inf` + `*.sys`/`*.cat` into `drivers/nic/tier3/intel-i210-i217/`. |

## Computing SHA-256 Hashes After Extraction

After placing official vendor files under `drivers/nic/tier*/`:

```powershell
Get-ChildItem -Recurse drivers\nic\ -Include *.inf,*.sys,*.cat |
    Get-FileHash -Algorithm SHA256 |
    Format-Table Path, Hash -AutoSize
```

Update each entry's `sha256` field in `drivers/nic/manifest.json` (lowercase hex) with the hash of its primary `.inf` file, then verify with:

```powershell
powershell -ExecutionPolicy Bypass -File .\scripts\validate-manifest.ps1
```

See [docs/nic-driver-management.md](nic-driver-management.md) for full injection and validation gate details.
