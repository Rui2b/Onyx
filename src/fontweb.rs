//! Web font container decoding: WOFF 1.0 (zlib-compressed sfnt tables) and
//! WOFF 2.0 (Brotli + transformed glyf/loca reconstructed back to sfnt).
//! The output is always a plain TrueType/OpenType byte stream.

fn be16(d: &[u8], i: usize) -> u16 { ((d.get(i).copied().unwrap_or(0) as u16) << 8) | d.get(i + 1).copied().unwrap_or(0) as u16 }
fn be32(d: &[u8], i: usize) -> u32 {
    ((d.get(i).copied().unwrap_or(0) as u32) << 24)
        | ((d.get(i + 1).copied().unwrap_or(0) as u32) << 16)
        | ((d.get(i + 2).copied().unwrap_or(0) as u32) << 8)
        | d.get(i + 3).copied().unwrap_or(0) as u32
}

/// Convert WOFF 1.0 to a plain sfnt stream.
fn woff1_to_sfnt(data: &[u8]) -> Result<Vec<u8>, String> {
    if data.len() < 44 || &data[0..4] != b"wOFF" {
        return Err("not a WOFF 1.0 font".into());
    }
    let flavor = be32(data, 4);
    let num_tables = be16(data, 12) as usize;
    let total_sfnt_size = be32(data, 16) as usize;
    let mut tables: Vec<([u8; 4], Vec<u8>, u32)> = Vec::with_capacity(num_tables);
    for i in 0..num_tables {
        let rec = 44 + i * 20;
        if rec + 20 > data.len() { return Err("WOFF table directory truncated".into()); }
        let tag = [data[rec], data[rec + 1], data[rec + 2], data[rec + 3]];
        let off = be32(data, rec + 4) as usize;
        let comp_len = be32(data, rec + 8) as usize;
        let orig_len = be32(data, rec + 12) as usize;
        let checksum = be32(data, rec + 16);
        if off.checked_add(comp_len).map_or(true, |e| e > data.len()) {
            return Err("WOFF table data out of bounds".into());
        }
        let raw = &data[off..off + comp_len];
        let owned: Vec<u8>;
        let bytes: &[u8] = if comp_len < orig_len {
            owned = crate::deflate::zlib_decompress(raw).map_err(|e| format!("WOFF zlib: {e}"))?;
            &owned
        } else {
            raw
        };
        if bytes.len() != orig_len {
            return Err(format!("WOFF table {:?} length mismatch", std::str::from_utf8(&tag).unwrap_or("?")));
        }
        tables.push((tag, bytes.to_vec(), checksum));
    }
    let n = tables.len() as u16;
    let mut pow = 1u16;
    let mut entry_selector = 0u16;
    while pow * 2 <= n { pow *= 2; entry_selector += 1; }
    let search_range = pow * 16;
    let range_shift = n * 16 - search_range;
    let mut out = Vec::with_capacity(total_sfnt_size.max(12 + tables.len() * 16));
    out.extend_from_slice(&flavor.to_be_bytes());
    out.extend_from_slice(&n.to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_selector.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());
    let dir_start = out.len();
    out.resize(dir_start + tables.len() * 16, 0);
    for (i, (tag, bytes, checksum)) in tables.iter().enumerate() {
        let pad = (4 - (out.len() % 4)) % 4;
        out.resize(out.len() + pad, 0);
        let off = out.len() as u32;
        out.extend_from_slice(bytes.as_slice());
        let pad2 = (4 - (out.len() % 4)) % 4;
        out.resize(out.len() + pad2, 0);
        let rec = dir_start + i * 16;
        out[rec..rec + 4].copy_from_slice(tag);
        out[rec + 4..rec + 8].copy_from_slice(&checksum.to_be_bytes());
        out[rec + 8..rec + 12].copy_from_slice(&off.to_be_bytes());
        out[rec + 12..rec + 16].copy_from_slice(&(bytes.len() as u32).to_be_bytes());
    }
    Ok(out)
}

/// Normalize any supported font container (.ttf/.otf/.ttc/.woff/.woff2) to sfnt bytes.
pub fn normalize_font(bytes: Vec<u8>) -> Result<Vec<u8>, String> {
    if bytes.len() >= 4 {
        if &bytes[0..4] == b"wOFF" {
            return woff1_to_sfnt(&bytes);
        }
        if &bytes[0..4] == b"wOF2" {
            return wuff::decompress_woff2(&bytes).map_err(|e| format!("WOFF2: {e:?}"));
        }
    }
    Ok(bytes)
}


#[cfg(test)]
mod tests {
    use super::*;

    // 构造一个最小的 WOFF 1.0 容器（2 张表，其中 test 表用 zlib 压缩）
    fn build_woff1() -> (Vec<u8>, Vec<u8>) {
        let t1: &[u8] = b"ABCD";
        let t2_raw = b"hello-woff-world-hello-woff-world".repeat(2);
        let t2 = crate::deflate::zlib_compress(&t2_raw);
        let header_len = 44 + 2 * 20;
        let off1 = header_len;
        let off2 = (off1 + t1.len() + 3) & !3;
        let total = off2 + ((t2.len() + 3) & !3);
        let mut out = vec![0u8; total];
        out[0..4].copy_from_slice(b"wOFF");
        out[4..8].copy_from_slice(&0x00010000u32.to_be_bytes());
        out[8..12].copy_from_slice(&(total as u32).to_be_bytes());
        out[12..14].copy_from_slice(&2u16.to_be_bytes());
        out[16..20].copy_from_slice(&0x00010000u32.to_be_bytes());
        // record 1
        let r = 44;
        out[r..r + 4].copy_from_slice(b"test");
        out[r + 4..r + 8].copy_from_slice(&(off1 as u32).to_be_bytes());
        out[r + 8..r + 12].copy_from_slice(&(t1.len() as u32).to_be_bytes());
        out[r + 12..r + 16].copy_from_slice(&(t1.len() as u32).to_be_bytes());
        // record 2
        let r = 64;
        out[r..r + 4].copy_from_slice(b"name");
        out[r + 4..r + 8].copy_from_slice(&(off2 as u32).to_be_bytes());
        out[r + 8..r + 12].copy_from_slice(&(t2.len() as u32).to_be_bytes());
        out[r + 12..r + 16].copy_from_slice(&(t2_raw.len() as u32).to_be_bytes());
        out[off1..off1 + t1.len()].copy_from_slice(t1);
        out[off2..off2 + t2.len()].copy_from_slice(&t2);
        let mut expected = Vec::new();
        expected.extend_from_slice(&0x00010000u32.to_be_bytes());
        expected.extend_from_slice(&2u16.to_be_bytes());
        expected.resize(12, 0);
        expected.resize(12 + 2 * 16, 0);
        expected.extend_from_slice(t1);
        expected.resize(((expected.len() + 3) & !3), 0);
        expected.extend_from_slice(&t2_raw);
        expected.resize(((expected.len() + 3) & !3), 0);
        (out, expected)
    }

    #[test]
    fn woff1_is_rebuilt_as_sfnt() {
        let (woff, expected) = build_woff1();
        let sfnt = normalize_font(woff).expect("WOFF1 解码失败");
        assert_eq!(sfnt.len(), expected.len());
        assert_eq!(&sfnt[0..4], &0x00010000u32.to_be_bytes());
        assert_eq!(u16::from_be_bytes([sfnt[4], sfnt[5]]), 2);
        // 第二张表（压缩）解压后的内容必须出现在输出里
        assert!(sfnt.windows(11).any(|w| w == b"hello-woff-"));
    }

    #[test]
    fn real_woff2_decodes_to_usable_face() {
        for data in [
            include_bytes!("../tests/data/roboto-subset.woff2").as_slice(),
            include_bytes!("../tests/data/lato-v22-latin-regular.woff2").as_slice(),
        ] {
            let bytes = data.to_vec();
            assert_eq!(&bytes[0..4], b"wOF2");
            let sfnt = normalize_font(bytes).expect("真实 WOFF2 应能解码");
            assert!(sfnt.len() > 1000);
            assert!(&sfnt[0..4] == b"\x00\x01\x00\x00" || &sfnt[0..4] == b"OTTO");
            let face = crate::font::Face::from_bytes(sfnt).expect("解码后的字体应能被 Face 解析");
            let _ = face;
        }
    }

    #[test]
    fn raw_sfnt_passes_through_and_woff2_garbage_errors() {
        let raw = b"\x00\x01\x00\x00plain-sfnt".to_vec();
        assert_eq!(normalize_font(raw.clone()).unwrap(), raw);
        let bad = b"wOFFshort".to_vec();
        assert!(normalize_font(bad).is_err());
        let bad2 = b"wOF2not-a-real-brotli-stream".to_vec();
        assert!(normalize_font(bad2).is_err());
    }
}
