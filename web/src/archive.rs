//! 极简 ZIP 打包器（仅 Store 模式，不压缩）。
//!
//! FLAC / OGG 本身已经是压缩格式，再压缩收益很低；Store 模式可以直接流式拷贝，
//! 不需要引入额外的压缩库。

use anyhow::{Context, Result, bail};
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::Path;

const LOCAL_FILE_HEADER_SIG: u32 = 0x0403_4b50;
const CENTRAL_DIR_SIG: u32 = 0x0201_4b50;
const EOCD_SIG: u32 = 0x0605_4b50;
const FLAG_UTF8: u16 = 0x0800;
const METHOD_STORE: u16 = 0;

// 固定为 2026-12-21 00:00:00 的 DOS 时间/日期，避免依赖本地时区换算。
const DOS_TIME: u16 = 0;
const DOS_DATE: u16 = ((2026 - 1980) << 9) | (12 << 5) | 21;

const fn make_crc_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
}

const CRC_TABLE: [u32; 256] = make_crc_table();

#[allow(dead_code)]
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        let index = ((crc ^ byte as u32) & 0xFF) as usize;
        crc = CRC_TABLE[index] ^ (crc >> 8);
    }
    !crc
}

fn crc32_file(path: &Path) -> Result<(u64, u32)> {
    let file = File::open(path).with_context(|| format!("无法打开文件: {}", path.display()))?;
    let mut reader = BufReader::with_capacity(256 * 1024, file);
    let mut buf = vec![0u8; 256 * 1024];
    let mut crc = 0xFFFF_FFFFu32;
    let mut total: u64 = 0;
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        for &byte in &buf[..n] {
            let index = ((crc ^ byte as u32) & 0xFF) as usize;
            crc = CRC_TABLE[index] ^ (crc >> 8);
        }
    }
    Ok((total, !crc))
}

/// 将 `(zip 内文件名, 本地路径)` 列表打包为 Store 模式的 ZIP 文件。
pub fn write_zip(zip_path: &Path, entries: &[(String, std::path::PathBuf)]) -> Result<()> {
    let file = File::create(zip_path).with_context(|| format!("无法创建 ZIP: {}", zip_path.display()))?;
    let mut writer = BufWriter::with_capacity(256 * 1024, file);
    let mut central: Vec<u8> = Vec::new();
    let mut offset: u64 = 0;

    for (name, path) in entries {
        let (size, crc) = crc32_file(path)?;
        let name_bytes = name.as_bytes();
        if name_bytes.len() > u16::MAX as usize {
            bail!("文件名过长: {name}");
        }
        if size > u32::MAX as u64 || offset + size + 30 + name_bytes.len() as u64 > u32::MAX as u64 {
            bail!("输出文件总大小超过 4GB，无法打包为 ZIP，请逐个下载");
        }
        let local_offset = offset;

        // 本地文件头
        writer.write_all(&LOCAL_FILE_HEADER_SIG.to_le_bytes())?;
        writer.write_all(&20u16.to_le_bytes())?; // version needed to extract (2.0)
        writer.write_all(&FLAG_UTF8.to_le_bytes())?;
        writer.write_all(&METHOD_STORE.to_le_bytes())?;
        writer.write_all(&DOS_TIME.to_le_bytes())?;
        writer.write_all(&DOS_DATE.to_le_bytes())?;
        writer.write_all(&crc.to_le_bytes())?;
        writer.write_all(&(size as u32).to_le_bytes())?;
        writer.write_all(&(size as u32).to_le_bytes())?;
        writer.write_all(&(name_bytes.len() as u16).to_le_bytes())?;
        writer.write_all(&0u16.to_le_bytes())?; // extra length
        writer.write_all(name_bytes)?;
        offset += 30 + name_bytes.len() as u64;

        // 文件内容
        let mut src = BufReader::with_capacity(256 * 1024, File::open(path)?);
        let copied = std::io::copy(&mut src, &mut writer)?;
        if copied != size {
            bail!("文件在打包过程中发生变化: {}", path.display());
        }
        offset += copied;

        // 中央目录项
        central.extend_from_slice(&CENTRAL_DIR_SIG.to_le_bytes());
        central.extend_from_slice(&0x031Eu16.to_le_bytes()); // made by: UNIX, 3.0
        central.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central.extend_from_slice(&FLAG_UTF8.to_le_bytes());
        central.extend_from_slice(&METHOD_STORE.to_le_bytes());
        central.extend_from_slice(&DOS_TIME.to_le_bytes());
        central.extend_from_slice(&DOS_DATE.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&(size as u32).to_le_bytes());
        central.extend_from_slice(&(size as u32).to_le_bytes());
        central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // extra length
        central.extend_from_slice(&0u16.to_le_bytes()); // comment length
        central.extend_from_slice(&0u16.to_le_bytes()); // disk number start
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attributes
        central.extend_from_slice(&0u32.to_le_bytes()); // external attributes
        central.extend_from_slice(&(local_offset as u32).to_le_bytes());
        central.extend_from_slice(name_bytes);
    }

    if entries.len() > u16::MAX as usize {
        bail!("文件数量超过 ZIP 上限");
    }

    let central_offset = offset;
    let central_size = central.len() as u64;
    writer.write_all(&central)?;

    // EOCD
    writer.write_all(&EOCD_SIG.to_le_bytes())?;
    writer.write_all(&0u16.to_le_bytes())?; // disk number
    writer.write_all(&0u16.to_le_bytes())?; // disk with central directory
    writer.write_all(&(entries.len() as u16).to_le_bytes())?;
    writer.write_all(&(entries.len() as u16).to_le_bytes())?;
    writer.write_all(&(central_size as u32).to_le_bytes())?;
    writer.write_all(&(central_offset as u32).to_le_bytes())?;
    writer.write_all(&0u16.to_le_bytes())?; // comment length
    writer.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn crc32_known_vector() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn writes_valid_store_zip() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "qqmusic_web_zip_test_{}_{}",
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.bin");
        let b = dir.join("b.bin");
        fs::write(&a, b"hello world").unwrap();
        fs::write(&b, vec![0xABu8; 10_000]).unwrap();
        let zip_path = dir.join("out.zip");
        write_zip(
            &zip_path,
            &[
                ("歌曲A.flac".to_string(), a.clone()),
                ("song-b.ogg".to_string(), b.clone()),
            ],
        )
        .unwrap();

        let data = fs::read(&zip_path).unwrap();
        // 检查本地文件头签名与 EOCD 签名
        assert_eq!(&data[..4], &LOCAL_FILE_HEADER_SIG.to_le_bytes());
        let eocd_pos = data
            .windows(4)
            .rposition(|w| w == EOCD_SIG.to_le_bytes())
            .expect("EOCD not found");
        assert_eq!(eocd_pos + 22, data.len());
        let total_entries = u16::from_le_bytes(data[eocd_pos + 10..eocd_pos + 12].try_into().unwrap());
        assert_eq!(total_entries, 2);

        let _ = fs::remove_dir_all(&dir);
    }
}
