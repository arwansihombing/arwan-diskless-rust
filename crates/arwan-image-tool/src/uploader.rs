//! Streaming chunked LAN image uploader with:
//! - Optional adaptive fast gzip (ONLY during network transfer — saved image on server is 100% raw & identical!)
//! - Per-chunk `raw_len` exact integrity verification on server
//! - Automatic fallback retry uncompressed if a compressed chunk ever fails

use arwan_shared::http_client::{http_post_json, http_put_bytes_with_encoding};
use arwan_shared::{
    UploadChunkResponse, UploadCompleteResponse, UploadInitRequest, UploadInitResponse,
};
use flate2::write::GzEncoder;
use flate2::Compression;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::Instant;

const CHUNK_SIZE_BYTES: usize = 4 * 1024 * 1024; // 4 MiB chunks

pub fn upload_image_to_server<F>(
    server_addr: &str,
    token: &str,
    image_id: &str,
    image_name: &str,
    file_path: &str,
    use_compression: bool,
    mut on_progress: F,
) -> Result<String, String>
where
    F: FnMut(u64, u64, f64),
{
    let path = Path::new(file_path);
    if !path.is_file() {
        return Err(format!("File image tidak ditemukan: {}", file_path));
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_else(|| "raw".to_string());

    let mut file = File::open(path).map_err(|e| format!("Gagal membuka file image: {}", e))?;
    let total_bytes = file
        .metadata()
        .map_err(|e| format!("Gagal membaca ukuran file: {}", e))?
        .len();

    let init_req = UploadInitRequest {
        image_id: image_id.to_string(),
        name: image_name.to_string(),
        file_ext: ext,
        total_bytes,
    };
    let init_json = serde_json::to_string(&init_req).map_err(|e| e.to_string())?;
    let init_resp = http_post_json(server_addr, "/api/upload/init", token, &init_json)?;
    if init_resp.status != 200 {
        return Err(format!(
            "Upload init gagal (HTTP {}): {}",
            init_resp.status, init_resp.body
        ));
    }
    let init_data: UploadInitResponse = serde_json::from_str(&init_resp.body)
        .map_err(|e| format!("Respons init tidak valid: {}", e))?;

    let mut offset = init_data.offset.min(total_bytes);
    if offset > 0 {
        file.seek(SeekFrom::Start(offset))
            .map_err(|e| format!("Gagal seek resume offset: {}", e))?;
    }

    let mut buf = vec![0u8; CHUNK_SIZE_BYTES];
    let started = Instant::now();
    let mut raw_sent = 0u64;
    let mut wire_sent = 0u64;
    let mut fallbacks = 0u64;

    while offset < total_bytes {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("Gagal membaca file image: {}", e))?;
        if n == 0 {
            break;
        }
        let raw_slice = &buf[..n];
        let chunk_path = format!(
            "/api/upload/chunk/{}?offset={}&raw_len={}",
            init_data.upload_id, offset, n
        );

        let gz_bytes = if use_compression {
            let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
            if enc.write_all(raw_slice).is_ok() {
                enc.finish().ok()
            } else {
                None
            }
        } else {
            None
        };

        let (payload, encoding): (&[u8], Option<&str>) = match gz_bytes.as_ref() {
            Some(gz) if gz.len() + 64 < raw_slice.len() => (gz.as_slice(), Some("gzip")),
            _ => (raw_slice, None),
        };

        // First attempt (possibly gzip-compressed)
        let mut resp = http_put_bytes_with_encoding(server_addr, &chunk_path, token, payload, encoding)?;
        let mut actual_wire = payload.len() as u64;

        // Safe fallback: if gzip chunk fails, immediately retry raw uncompressed!
        if resp.status != 200 && encoding.is_some() {
            fallbacks += 1;
            resp = http_put_bytes_with_encoding(server_addr, &chunk_path, token, raw_slice, None)?;
            actual_wire = raw_slice.len() as u64;
        }

        if resp.status != 200 {
            return Err(format!(
                "Upload chunk offset={} gagal (HTTP {}): {}",
                offset, resp.status, resp.body
            ));
        }

        let parsed: UploadChunkResponse = serde_json::from_str(&resp.body)
            .map_err(|e| format!("Respons chunk tidak valid: {}", e))?;
        let expected_next = offset + (n as u64);
        if parsed.received_offset != expected_next {
            return Err(format!(
                "Integrity error: offset server ({}) != diharapkan ({})",
                parsed.received_offset, expected_next
            ));
        }
        offset = parsed.received_offset;
        raw_sent += n as u64;
        wire_sent += actual_wire;

        let elapsed = started.elapsed().as_secs_f64().max(0.001);
        let speed_mbps = (raw_sent as f64 / (1024.0 * 1024.0)) / elapsed;
        on_progress(offset, total_bytes, speed_mbps);
    }

    let comp_path = format!("/api/upload/complete/{}", init_data.upload_id);
    let comp_resp = http_post_json(server_addr, &comp_path, token, "{}")?;
    if comp_resp.status != 200 {
        return Err(format!(
            "Upload complete gagal (HTTP {}): {}",
            comp_resp.status, comp_resp.body
        ));
    }
    let done: UploadCompleteResponse = serde_json::from_str(&comp_resp.body)
        .map_err(|e| format!("Respons complete tidak valid: {}", e))?;

    let saved_pct = if raw_sent > 0 {
        (1.0 - (wire_sent as f64 / raw_sent as f64)) * 100.0
    } else {
        0.0
    };

    Ok(format!(
        "UPLOAD SUKSES & TERVERIFIKASI (raw_len per-chunk OK)!\nImage ID    : {}\nPath        : {}\nUkuran Asli : {} bytes\nTrafik Wire : {} bytes (hemat {:.1}%, fallback raw={})\nCatatan     : File di server tersimpan 100% utuh TANPA kompresi agar boot client aman & cepat.",
        done.image_id,
        done.final_path,
        done.size_bytes,
        wire_sent,
        saved_pct.max(0.0),
        fallbacks
    ))
}
