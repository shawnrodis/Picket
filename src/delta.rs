//! Delta updates (fleet, patched 2026-12-31).
//!
//! A release may carry `delta-manifest.json` (schema 1) plus
//! bsdiff delta assets. When the previously downloaded
//! installer is still in the update cache and its SHA-256
//! matches a manifest `from_sha256`, the updater downloads
//! only the delta, verifies the delta hash, reconstructs
//! the new installer in memory, and verifies its size and
//! full SHA-256 before staging it exactly like a full
//! download. Any failure at any step falls back to the full
//! download; a partial or unverified file is never staged.
//! The caller logs the path taken and the fallback reason.

use std::io::Read;
use std::path::{Path, PathBuf};

/// Hard cap on a reconstructed installer (fleet installers
/// are tens of MB; this only stops a hostile manifest/patch
/// from allocating without bound).
pub const MAX_INSTALLER_BYTES: u64 = 512 * 1024 * 1024;

pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn is_hex64(s: &str) -> bool {
    s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit())
}

fn plain_filename(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('/')
        && !name.contains('\\')
        && name != "."
        && name != ".."
}

#[derive(Clone, Debug)]
pub struct DeltaPlan {
    pub from_path: PathBuf,
    pub from_sha256: String,
    pub delta_asset: String,
    pub delta_sha256: String,
    pub delta_size: u64,
}

/// Decide whether a delta can be used for `asset_name`.
/// `manifest` is the parsed delta-manifest.json; every field
/// that names the target must match what the release check
/// already verified (`full_sha256`/`full_size` from the
/// GitHub asset digest), so a stale or swapped manifest can
/// only cause a full-download fallback, never a wrong file.
/// Cached candidates are files in `cache_dir` whose name
/// starts with `cache_prefix` and whose size matches a
/// manifest `from_size`; at most a handful are hashed.
pub fn plan(
    manifest: &serde_json::Value,
    app: &str,
    version: &str,
    platform: &str,
    asset_name: &str,
    full_sha256: &str,
    full_size: u64,
    cache_dir: &Path,
    cache_prefix: &str,
) -> Result<DeltaPlan, String> {
    if manifest["schema"].as_u64() != Some(1) {
        return Err("manifest schema is not 1".into());
    }
    if manifest["app"].as_str() != Some(app) {
        return Err("manifest app mismatch".into());
    }
    let want_version = version.trim_start_matches('v');
    let got_version = manifest["version"]
        .as_str()
        .unwrap_or("")
        .trim_start_matches('v');
    if got_version != want_version {
        return Err(format!(
            "manifest version {got_version} != {want_version}"
        ));
    }
    if !is_hex64(full_sha256) || full_size == 0 || full_size > MAX_INSTALLER_BYTES {
        return Err("full asset size/digest not usable".into());
    }
    let assets = manifest["assets"]
        .as_array()
        .ok_or("manifest has no assets list")?;
    let entry = assets
        .iter()
        .find(|a| {
            a["platform"].as_str() == Some(platform)
                && a["asset_name"].as_str() == Some(asset_name)
        })
        .ok_or("manifest has no entry for this platform asset")?;
    if entry["full_sha256"].as_str() != Some(full_sha256)
        || entry["full_size"].as_u64() != Some(full_size)
    {
        return Err("manifest full hash/size mismatch".into());
    }
    let deltas = entry["deltas"]
        .as_array()
        .ok_or("manifest entry has no deltas list")?;
    if deltas.is_empty() {
        return Err("manifest lists no deltas".into());
    }
    // Candidate cached installers, newest first, bounded.
    let mut candidates: Vec<(PathBuf, u64)> = Vec::new();
    let rd = std::fs::read_dir(cache_dir)
        .map_err(|e| format!("update cache unreadable: {e}"))?;
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if !name.starts_with(cache_prefix)
            || name.ends_with(".part")
            || name.ends_with(".download")
            || name.ends_with(".delta")
        {
            continue;
        }
        if let Ok(meta) = e.metadata() {
            if meta.is_file() {
                candidates.push((e.path(), meta.len()));
            }
        }
    }
    candidates.sort_by_key(|(p, _)| {
        std::cmp::Reverse(
            std::fs::metadata(p)
                .and_then(|m| m.modified())
                .unwrap_or(std::time::SystemTime::UNIX_EPOCH),
        )
    });
    candidates.truncate(8);
    if candidates.is_empty() {
        return Err("no cached previous installer".into());
    }
    for d in deltas {
        if d["algorithm"].as_str() != Some("bsdiff") {
            continue;
        }
        let from_sha = d["from_sha256"].as_str().unwrap_or("");
        let from_size = d["from_size"].as_u64().unwrap_or(0);
        let delta_asset = d["delta_asset"].as_str().unwrap_or("");
        let delta_sha = d["delta_sha256"].as_str().unwrap_or("");
        let delta_size = d["delta_size"].as_u64().unwrap_or(0);
        if !is_hex64(from_sha)
            || !is_hex64(delta_sha)
            || from_size == 0
            || from_size > MAX_INSTALLER_BYTES
            || delta_size == 0
            || delta_size >= full_size
            || !plain_filename(delta_asset)
        {
            continue;
        }
        for (path, size) in &candidates {
            if *size != from_size {
                continue;
            }
            let bytes = match std::fs::read(path) {
                Ok(b) => b,
                Err(_) => continue,
            };
            if sha256_hex(&bytes) == from_sha {
                return Ok(DeltaPlan {
                    from_path: path.clone(),
                    from_sha256: from_sha.to_string(),
                    delta_asset: delta_asset.to_string(),
                    delta_sha256: delta_sha.to_string(),
                    delta_size,
                });
            }
        }
    }
    Err("cached installer hash matches no manifest delta".into())
}

/// Verify the delta, reconstruct, and verify the result.
/// Returns the full installer bytes only when every check
/// passes; the caller stages them through the same path as
/// a full download.
pub fn reconstruct(
    from_bytes: &[u8],
    delta_bytes: &[u8],
    plan: &DeltaPlan,
    full_sha256: &str,
    full_size: u64,
) -> Result<Vec<u8>, String> {
    if delta_bytes.len() as u64 != plan.delta_size {
        return Err(format!(
            "delta size {} != manifest {}",
            delta_bytes.len(),
            plan.delta_size
        ));
    }
    if sha256_hex(delta_bytes) != plan.delta_sha256 {
        return Err("delta SHA-256 mismatch".into());
    }
    if sha256_hex(from_bytes) != plan.from_sha256 {
        return Err("cached installer changed since planning".into());
    }
    let out = apply_bsdiff40(from_bytes, delta_bytes)?;
    if out.len() as u64 != full_size {
        return Err(format!(
            "reconstructed size {} != full {}",
            out.len(),
            full_size
        ));
    }
    if sha256_hex(&out) != full_sha256 {
        return Err("reconstructed SHA-256 mismatch".into());
    }
    Ok(out)
}

/// bsdiff40 sign-magnitude little-endian integer.
fn offtin(buf: &[u8]) -> i64 {
    let mut y = (buf[7] & 0x7f) as i64;
    for i in (0..7).rev() {
        y = y * 256 + buf[i] as i64;
    }
    if buf[7] & 0x80 != 0 {
        -y
    } else {
        y
    }
}

fn bunzip(data: &[u8], cap: u64) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    bzip2::read::BzDecoder::new(data)
        .take(cap + 1)
        .read_to_end(&mut out)
        .map_err(|e| format!("delta block decompress failed: {e}"))?;
    if out.len() as u64 > cap {
        return Err("delta block decompresses past its cap".into());
    }
    Ok(out)
}

/// Apply a BSDIFF40 patch. Bounds-checked throughout; any
/// inconsistency is an error, never a partial output.
pub fn apply_bsdiff40(old: &[u8], patch: &[u8]) -> Result<Vec<u8>, String> {
    if patch.len() < 32 || &patch[..8] != b"BSDIFF40" {
        return Err("delta is not a BSDIFF40 patch".into());
    }
    let ctrl_len = offtin(&patch[8..16]);
    let diff_len = offtin(&patch[16..24]);
    let new_size = offtin(&patch[24..32]);
    if ctrl_len < 0 || diff_len < 0 || new_size < 0 {
        return Err("delta header has a negative length".into());
    }
    let (ctrl_len, diff_len, new_size) =
        (ctrl_len as u64, diff_len as u64, new_size as u64);
    if new_size > MAX_INSTALLER_BYTES {
        return Err("delta output past the installer cap".into());
    }
    let total = 32u64
        .checked_add(ctrl_len)
        .and_then(|t| t.checked_add(diff_len))
        .ok_or("delta header lengths overflow")?;
    if total > patch.len() as u64 {
        return Err("delta is truncated".into());
    }
    let ctrl = bunzip(
        &patch[32..(32 + ctrl_len) as usize],
        // Control triples: at most one per output byte, plus slack.
        new_size.saturating_mul(24).saturating_add(1024),
    )?;
    let diff = bunzip(
        &patch[(32 + ctrl_len) as usize..total as usize],
        new_size,
    )?;
    let extra = bunzip(&patch[total as usize..], new_size)?;

    let mut out: Vec<u8> = Vec::with_capacity(new_size as usize);
    let (mut ctrl_pos, mut diff_pos, mut extra_pos) = (0usize, 0usize, 0usize);
    let mut old_pos: i64 = 0;
    while (out.len() as u64) < new_size {
        if ctrl_pos + 24 > ctrl.len() {
            return Err("delta control stream ended early".into());
        }
        let x = offtin(&ctrl[ctrl_pos..ctrl_pos + 8]);
        let y = offtin(&ctrl[ctrl_pos + 8..ctrl_pos + 16]);
        let z = offtin(&ctrl[ctrl_pos + 16..ctrl_pos + 24]);
        ctrl_pos += 24;
        if x < 0 || y < 0 {
            return Err("delta control has a negative length".into());
        }
        let (x, y) = (x as usize, y as usize);
        if out.len() + x > new_size as usize || diff_pos + x > diff.len() {
            return Err("delta diff block overruns the output".into());
        }
        for i in 0..x {
            let idx = old_pos + i as i64;
            let base = if idx >= 0 && (idx as usize) < old.len() {
                old[idx as usize]
            } else {
                0
            };
            out.push(base.wrapping_add(diff[diff_pos + i]));
        }
        diff_pos += x;
        old_pos += x as i64;
        if out.len() + y > new_size as usize || extra_pos + y > extra.len() {
            return Err("delta extra block overruns the output".into());
        }
        out.extend_from_slice(&extra[extra_pos..extra_pos + y]);
        extra_pos += y;
        old_pos += z;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Fixture generated with bsdiff4 (the producer tool):
    // old = "MZ" + "A"*5000, new = "MZ" + "A"*2500 + "B"*100
    // + "A"*2400. Embedded so the consumer is tested against
    // the real producer format, not against itself.
    const PATCH_HEX: &str = "42534449464634302d0000000000000034000000000000008a13000000000000425a68393141592653599f422dae000003604040001800001020002121a0cd34d4178bb9229c28484fa116d700425a683931415926535984cf1f12000009c104e000420000080008200030c002a519a543370925a7c8e17724538509084cf1f120425a683917724538509000000000";

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    fn old_new() -> (Vec<u8>, Vec<u8>) {
        let mut old = b"MZ".to_vec();
        old.extend(std::iter::repeat(b'A').take(5000));
        let mut new = b"MZ".to_vec();
        new.extend(std::iter::repeat(b'A').take(2500));
        new.extend(std::iter::repeat(b'B').take(100));
        new.extend(std::iter::repeat(b'A').take(2400));
        (old, new)
    }

    #[test]
    fn applies_producer_patch() {
        let (old, new) = old_new();
        let out = apply_bsdiff40(&old, &unhex(PATCH_HEX)).unwrap();
        assert_eq!(out, new);
    }

    #[test]
    fn rejects_garbage_and_truncation() {
        let (old, _) = old_new();
        assert!(apply_bsdiff40(&old, b"not a patch at all......").is_err());
        let patch = unhex(PATCH_HEX);
        assert!(apply_bsdiff40(&old, &patch[..40]).is_err());
        let mut bad = patch.clone();
        let n = bad.len();
        bad[n - 5] ^= 0xff;
        // Corruption may still decode; reconstruct's hash
        // check is the gate, so only require no panic here.
        let _ = apply_bsdiff40(&old, &bad);
    }

    #[test]
    fn plan_and_reconstruct_round_trip() {
        let (old, new) = old_new();
        let patch = unhex(PATCH_HEX);
        let dir = std::env::temp_dir().join(format!(
            "delta-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("App-Setup-v1.0.0.exe"), &old).unwrap();
        let manifest = serde_json::json!({
            "schema": 1, "app": "app", "version": "1.0.1",
            "assets": [{
                "platform": "windows",
                "asset_name": "App-Setup-v1.0.1.exe",
                "full_sha256": sha256_hex(&new),
                "full_size": new.len(),
                "deltas": [{
                    "from_sha256": sha256_hex(&old),
                    "from_size": old.len(),
                    "delta_asset": "App-Setup-v1.0.1.exe.from-x.delta",
                    "delta_sha256": sha256_hex(&patch),
                    "delta_size": patch.len(),
                    "algorithm": "bsdiff"
                }]
            }]
        });
        let p = plan(
            &manifest, "app", "1.0.1", "windows",
            "App-Setup-v1.0.1.exe", &sha256_hex(&new),
            new.len() as u64, &dir, "App-Setup-",
        )
        .unwrap();
        let out = reconstruct(
            &old, &patch, &p, &sha256_hex(&new), new.len() as u64,
        )
        .unwrap();
        assert_eq!(out, new);
        // Wrong full hash in the manifest: no plan, caller
        // falls back to the full download.
        assert!(plan(
            &manifest, "app", "1.0.1", "windows",
            "App-Setup-v1.0.1.exe", &sha256_hex(b"other"),
            new.len() as u64, &dir, "App-Setup-",
        )
        .is_err());
        // Tampered delta: reconstruct refuses.
        let mut bad = patch.clone();
        bad[40] ^= 0xff;
        assert!(reconstruct(
            &old, &bad, &p, &sha256_hex(&new), new.len() as u64,
        )
        .is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
