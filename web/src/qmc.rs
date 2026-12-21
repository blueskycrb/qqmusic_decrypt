//! 纯算法实现的 QMC2（mflac / mgg）解密，不依赖 QQ 音乐客户端。
//!
//! 文件格式与算法参考公开资料：
//! - MIT 许可的 Almbki/qmc2（QMC2-crypto：KeyDec / StreamCencrypt / QMCDetection）
//! - unlock-music 社区整理的 QTag / V1 / musicex 尾部格式
//!
//! 支持三种尾部：
//! - V1：文件末尾 4 字节（小端 u32）为 ekey 文本长度，ekey 位于其前
//! - QTag：文件末尾为 `payload_size(be32) + "QTag"`，payload 以 `ekey,song_id,...` 开头
//! - musicex：新版尾部，ekey 未内嵌，需要用户额外提供 ekey

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

const FIRST_SEGMENT_SIZE: u64 = 0x80;
const SEGMENT_SIZE: u64 = 0x1400;
const MAP_OFFSET_MOD: u64 = 0x7FFF;
const MAP_KEY_LIMIT: usize = 300;

/// 读取分块大小取 5120 的整数倍，便于 RC4 分段处理。
const STREAM_CHUNK_SIZE: usize = 0x1400 * 200;

const QMC2_ENCV2_PREFIX: &[u8] = b"QQMusic EncV2,Key:";
const ENCV2_STAGE1_KEY: &[u8; 16] = b"386ZJY!@#*$%^&)(";
const ENCV2_STAGE2_KEY: &[u8; 16] = b"**#!(#$%&^a1cZ,T";

const TEA_DELTA: u32 = 0x9E37_79B9;
const TEA_ROUNDS: usize = 16;

/// 根据上传文件名返回解密后的扩展名。
pub fn output_extension(file_name: &str) -> Option<&'static str> {
    let pos = file_name.rfind('.')?;
    let ext = file_name[pos + 1..].to_ascii_lowercase();
    match ext.as_str() {
        "mflac" | "mflac0" | "mflac1" | "mflach" => Some("flac"),
        "mgg" | "mgg0" | "mgg1" | "mggl" => Some("ogg"),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TailKind {
    /// 文件末尾 4 字节为密钥长度（小端），ekey 文本位于其前
    V1,
    /// 文件末尾为 "QTag" 标记，payload 中带有 ekey 与歌曲信息
    QTag,
    /// 新版 musicex 尾部，ekey 未内嵌
    Musicex,
}

#[derive(Debug, Clone)]
pub struct TailInfo {
    pub kind: TailKind,
    /// 加密音频数据长度（不含尾部）
    pub audio_len: u64,
    pub ekey: Option<String>,
}

/// 识别加密文件尾部并提取 ekey。
pub fn detect_tail(file: &mut File) -> Result<TailInfo> {
    let file_len = file.metadata().context("无法读取文件信息")?.len();
    if file_len < 16 {
        bail!("文件过小（{file_len} 字节），不是有效的加密音频");
    }

    let probe_len = file_len.min(64) as usize;
    let mut probe = vec![0u8; probe_len];
    file.seek(SeekFrom::End(-(probe_len as i64)))?;
    file.read_exact(&mut probe)?;

    let end8 = &probe[probe_len - 8..];

    // musicex：末尾 8 字节为 "musicex\0"，footer_size 位于 len-16，version 位于 len-12
    if end8 == b"musicex\0" {
        if probe_len < 16 {
            bail!("musicex 尾部过短");
        }
        let meta_start = probe_len - 16;
        let footer_size =
            u32::from_le_bytes(probe[meta_start..meta_start + 4].try_into().unwrap()) as u64;
        let version = u32::from_le_bytes(probe[meta_start + 4..meta_start + 8].try_into().unwrap());
        if version != 1 || footer_size < 16 || footer_size > file_len {
            bail!("musicex 尾部信息损坏（version={version}, footer_size={footer_size}）");
        }
        return Ok(TailInfo {
            kind: TailKind::Musicex,
            audio_len: file_len - footer_size,
            ekey: None,
        });
    }

    let magic = &probe[probe_len - 4..];
    if magic == b"QTag" {
        let payload_size =
            u32::from_be_bytes(probe[probe_len - 8..probe_len - 4].try_into().unwrap()) as u64;
        if payload_size == 0 || payload_size + 8 > file_len {
            bail!("QTag 尾部长度异常（payload_size={payload_size}）");
        }
        let ekey_pos = file_len - 8 - payload_size;
        let read_len = payload_size.min(8192) as usize;
        let mut payload = vec![0u8; read_len];
        file.seek(SeekFrom::Start(ekey_pos))?;
        file.read_exact(&mut payload)?;
        let comma = payload
            .iter()
            .position(|&b| b == b',')
            .ok_or_else(|| anyhow!("QTag 尾部中找不到 ekey 结束标记"))?;
        let ekey = String::from_utf8_lossy(&payload[..comma])
            .trim_matches('\0')
            .trim()
            .to_string();
        if ekey.is_empty() {
            bail!("QTag 尾部中的 ekey 为空");
        }
        return Ok(TailInfo {
            kind: TailKind::QTag,
            audio_len: ekey_pos,
            ekey: Some(ekey),
        });
    }
    if magic == b"STag" {
        bail!("该文件为 STag 尾部（Android 端），不包含解密密钥，无法解密");
    }

    // V1：末尾 4 字节为密钥长度（小端 u32），已知最大约 0x3f1
    let key_len = u32::from_le_bytes(probe[probe_len - 4..].try_into().unwrap()) as u64;
    if key_len == 0 {
        bail!("文件末尾 4 字节为 0，无法识别加密尾部（可能不是有效的 mflac / mgg 文件）");
    }
    if key_len < 0x400 && key_len + 4 <= file_len {
        let ekey_pos = file_len - 4 - key_len;
        let mut buf = vec![0u8; key_len as usize];
        file.seek(SeekFrom::Start(ekey_pos))?;
        file.read_exact(&mut buf)?;
        let ekey = String::from_utf8_lossy(&buf)
            .trim_matches('\0')
            .trim()
            .to_string();
        if ekey.is_empty() {
            bail!("V1 尾部中的 ekey 为空");
        }
        return Ok(TailInfo {
            kind: TailKind::V1,
            audio_len: ekey_pos,
            ekey: Some(ekey),
        });
    }

    bail!(
        "无法识别的文件尾部（最后 8 字节: {:02x?}），可能不是 QQ 音乐加密文件",
        end8
    );
}

// ============================================================================
// 腾讯 TEA（TC_Tea，16 轮 TEA + 自定义 CBC 链接模式）
// ============================================================================

fn tea_decrypt_block(block: &[u8; 8], key: &[u8; 16]) -> [u8; 8] {
    let mut y = u32::from_be_bytes(block[0..4].try_into().unwrap());
    let mut z = u32::from_be_bytes(block[4..8].try_into().unwrap());
    let k: [u32; 4] = std::array::from_fn(|i| {
        u32::from_be_bytes(key[i * 4..i * 4 + 4].try_into().unwrap())
    });

    let mut sum = TEA_DELTA.wrapping_shl(4);
    for _ in 0..TEA_ROUNDS {
        z = z.wrapping_sub(
            (y.wrapping_shl(4).wrapping_add(k[2]))
                ^ (y.wrapping_add(sum))
                ^ (y.wrapping_shr(5).wrapping_add(k[3])),
        );
        y = y.wrapping_sub(
            (z.wrapping_shl(4).wrapping_add(k[0]))
                ^ (z.wrapping_add(sum))
                ^ (z.wrapping_shr(5).wrapping_add(k[1])),
        );
        sum = sum.wrapping_sub(TEA_DELTA);
    }

    let mut out = [0u8; 8];
    out[0..4].copy_from_slice(&y.to_be_bytes());
    out[4..8].copy_from_slice(&z.to_be_bytes());
    out
}

#[cfg(test)]
fn tea_encrypt_block(block: &[u8; 8], key: &[u8; 16]) -> [u8; 8] {
    let mut y = u32::from_be_bytes(block[0..4].try_into().unwrap());
    let mut z = u32::from_be_bytes(block[4..8].try_into().unwrap());
    let k: [u32; 4] = std::array::from_fn(|i| {
        u32::from_be_bytes(key[i * 4..i * 4 + 4].try_into().unwrap())
    });

    let mut sum = 0u32;
    for _ in 0..TEA_ROUNDS {
        sum = sum.wrapping_add(TEA_DELTA);
        y = y.wrapping_add(
            (z.wrapping_shl(4).wrapping_add(k[0]))
                ^ (z.wrapping_add(sum))
                ^ (z.wrapping_shr(5).wrapping_add(k[1])),
        );
        z = z.wrapping_add(
            (y.wrapping_shl(4).wrapping_add(k[2]))
                ^ (y.wrapping_add(sum))
                ^ (y.wrapping_shr(5).wrapping_add(k[3])),
        );
    }

    let mut out = [0u8; 8];
    out[0..4].copy_from_slice(&y.to_be_bytes());
    out[4..8].copy_from_slice(&z.to_be_bytes());
    out
}

/// TC_Tea::decrypt。失败（长度非法、填充结构错误、尾部零校验失败）返回 None。
pub fn tc_tea_decrypt(key: &[u8; 16], input: &[u8]) -> Option<Vec<u8>> {
    if input.len() < 16 || input.len() % 8 != 0 {
        return None;
    }
    let blocks = input.len() / 8;
    let mut x_prev = [0u8; 8];
    let mut c_prev = [0u8; 8];
    let mut plain = Vec::with_capacity(input.len());

    for i in 0..blocks {
        let c: [u8; 8] = input[i * 8..i * 8 + 8].try_into().ok()?;
        let mut t = [0u8; 8];
        for j in 0..8 {
            t[j] = x_prev[j] ^ c[j];
        }
        let x = tea_decrypt_block(&t, key);
        for j in 0..8 {
            plain.push(x[j] ^ c_prev[j]);
        }
        x_prev = x;
        c_prev = c;
    }

    // 明文结构: PadLen(1) + Padding(pad_len) + Salt(2) + Body + Zero(7)
    let pad_len = (plain[0] & 0x07) as usize;
    let body_start = 1 + pad_len + 2;
    if plain.len() < body_start + 7 {
        return None;
    }
    let body_end = plain.len() - 7;
    if body_start > body_end {
        return None;
    }
    if plain[body_end..].iter().any(|&b| b != 0) {
        return None;
    }
    Some(plain[body_start..body_end].to_vec())
}

#[cfg(test)]
fn tc_tea_encrypt(key: &[u8; 16], body: &[u8]) -> Vec<u8> {
    let pad_len = (8 - ((body.len() + 1 + 2 + 7) % 8)) % 8;
    let mut flat = Vec::with_capacity(body.len() + 1 + pad_len + 2 + 7);
    flat.push(pad_len as u8);
    flat.resize(flat.len() + pad_len, 0);
    flat.extend_from_slice(&[0u8, 0u8]);
    flat.extend_from_slice(body);
    flat.resize(flat.len() + 7, 0);
    debug_assert_eq!(flat.len() % 8, 0);

    let mut out = Vec::with_capacity(flat.len());
    let mut x_prev = [0u8; 8];
    let mut c_prev = [0u8; 8];
    for chunk in flat.chunks_exact(8) {
        let p: [u8; 8] = chunk.try_into().unwrap();
        let mut x = [0u8; 8];
        for j in 0..8 {
            x[j] = p[j] ^ c_prev[j];
        }
        let e = tea_encrypt_block(&x, key);
        let mut c = [0u8; 8];
        for j in 0..8 {
            c[j] = e[j] ^ x_prev[j];
        }
        out.extend_from_slice(&c);
        x_prev = x;
        c_prev = c;
    }
    out
}

// ============================================================================
// ekey 解析
// ============================================================================

fn simple_make_key(seed: u8, len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| (((seed as f64) + (i as f64) * 0.1).tan().abs() * 100.0) as u8)
        .collect()
}

fn derive_tea_key(header: &[u8; 8]) -> [u8; 16] {
    let simple = simple_make_key(106, 8);
    let mut key = [0u8; 16];
    for i in 0..8 {
        key[2 * i] = simple[i];
        key[2 * i + 1] = header[i];
    }
    key
}

fn decode_base64(text: &str) -> Result<Vec<u8>> {
    let cleaned: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    if cleaned.is_empty() {
        bail!("Base64 内容为空");
    }
    STANDARD
        .decode(cleaned.as_bytes())
        .or_else(|_| STANDARD_NO_PAD.decode(cleaned.trim_end_matches('=').as_bytes()))
        .map_err(|e| anyhow!("Base64 解码失败: {e}"))
}

/// 解析 ekey 文本，返回真正用于音频解密的原始密钥。
pub fn parse_ekey(ekey: &str) -> Result<Vec<u8>> {
    let trimmed = ekey.trim().trim_matches('\0').trim();
    if trimmed.is_empty() {
        bail!("ekey 为空");
    }

    let mut decoded = decode_base64(trimmed)?;

    // EncV2：`QQMusic EncV2,Key:` + 两层 TEA 加密 + 内层 Base64
    if decoded.starts_with(QMC2_ENCV2_PREFIX) {
        let blob = &decoded[QMC2_ENCV2_PREFIX.len()..];
        let stage1 = tc_tea_decrypt(ENCV2_STAGE1_KEY, blob)
            .ok_or_else(|| anyhow!("EncV2 第一阶段 TEA 解密失败"))?;
        let stage2 = tc_tea_decrypt(ENCV2_STAGE2_KEY, &stage1)
            .ok_or_else(|| anyhow!("EncV2 第二阶段 TEA 解密失败"))?;
        decoded = decode_base64(&String::from_utf8_lossy(&stage2))?;
    }

    if decoded.len() < 8 {
        bail!("ekey 解码后长度不足 8 字节");
    }
    let header: [u8; 8] = decoded[..8].try_into().unwrap();
    let body = &decoded[8..];
    if body.is_empty() {
        return Ok(header.to_vec());
    }

    let tea_key = derive_tea_key(&header);
    if let Some(plain) = tc_tea_decrypt(&tea_key, body) {
        let mut key = Vec::with_capacity(8 + plain.len());
        key.extend_from_slice(&header);
        key.extend_from_slice(&plain);
        return Ok(key);
    }

    // 部分 API 返回的 ekey 没有经过 TEA 加密，直接作为原始密钥使用
    Ok(decoded)
}

// ============================================================================
// QMC2 流密码：短密钥 Map / 长密钥 RC4
// ============================================================================

pub struct Qmc2Cipher {
    inner: CipherInner,
}

enum CipherInner {
    Map(Vec<u8>),
    Rc4(Rc4Cipher),
}

impl Qmc2Cipher {
    pub fn new(key: Vec<u8>) -> Result<Self> {
        if key.is_empty() {
            bail!("解密密钥为空");
        }
        if key.len() > MAP_KEY_LIMIT {
            Ok(Self {
                inner: CipherInner::Rc4(Rc4Cipher::new(key)),
            })
        } else {
            Ok(Self {
                inner: CipherInner::Map(key),
            })
        }
    }

    /// 原地解密 `buf`（对应文件偏移 `offset`）。加密与解密使用同一 XOR 流程。
    pub fn decrypt(&self, offset: u64, buf: &mut [u8]) {
        match &self.inner {
            CipherInner::Map(key) => {
                for (i, byte) in buf.iter_mut().enumerate() {
                    *byte ^= map_mask(key, offset + i as u64);
                }
            }
            CipherInner::Rc4(rc4) => rc4.decrypt(offset, buf),
        }
    }
}

fn map_mask(key: &[u8], offset: u64) -> u8 {
    let mut off = offset;
    if off > MAP_OFFSET_MOD {
        off %= MAP_OFFSET_MOD;
    }
    let index = ((off * off + 71214) % key.len() as u64) as usize;
    let value = key[index];
    let rotation = ((index + 4) & 7) as u32;
    value.wrapping_shl(rotation) | value.wrapping_shr(rotation)
}

struct Rc4Cipher {
    key: Vec<u8>,
    s: Vec<u8>,
    hash: u32,
}

impl Rc4Cipher {
    fn new(key: Vec<u8>) -> Self {
        let n = key.len();
        let mut s = vec![0u8; n];
        for (i, byte) in s.iter_mut().enumerate() {
            *byte = (i & 0xFF) as u8;
        }
        let mut j = 0usize;
        for i in 0..n {
            j = (j + s[i] as usize + key[i] as usize) % n;
            s.swap(i, j);
        }
        let hash = Self::calc_hash(&key);
        Self { key, s, hash }
    }

    fn calc_hash(key: &[u8]) -> u32 {
        let mut hash: u32 = 1;
        for &byte in key {
            if byte == 0 {
                continue;
            }
            let next = hash.wrapping_mul(byte as u32);
            if next == 0 || next <= hash {
                break;
            }
            hash = next;
        }
        hash
    }

    fn segment_key(&self, id: u64, seed: u8) -> u64 {
        let denominator = ((id + 1) * seed as u64) as f64;
        ((self.hash as f64) / denominator * 100.0) as u64
    }

    fn first_segment(&self, mut offset: u64, buf: &mut [u8]) {
        let n = self.key.len() as u64;
        for byte in buf.iter_mut() {
            let key1 = self.key[(offset % n) as usize];
            let index = (self.segment_key(offset, key1) % n) as usize;
            *byte ^= self.key[index];
            offset += 1;
        }
    }

    fn other_segment(&self, offset: u64, buf: &mut [u8]) {
        let n = self.key.len();
        let segment_id = offset / SEGMENT_SIZE;
        let segment_small = (segment_id & 0x1FF) as usize;
        let mut skip = (self.segment_key(segment_id, self.key[segment_small]) & 0x1FF) as usize;
        skip += (offset % SEGMENT_SIZE) as usize;

        let mut s = self.s.clone();
        let mut j = 0usize;
        let mut k = 0usize;
        for _ in 0..skip {
            j = (j + 1) % n;
            k = (s[j] as usize + k) % n;
            s.swap(j, k);
        }
        for byte in buf.iter_mut() {
            j = (j + 1) % n;
            k = (s[j] as usize + k) % n;
            s.swap(j, k);
            *byte ^= s[(s[j] as usize + s[k] as usize) % n];
        }
    }

    fn decrypt(&self, mut offset: u64, buf: &mut [u8]) {
        let mut index = 0usize;
        let mut remaining = buf.len();
        if remaining == 0 {
            return;
        }

        // 前 0x80 字节使用单独的派生规则
        if offset < FIRST_SEGMENT_SIZE {
            let len = (remaining as u64).min(FIRST_SEGMENT_SIZE - offset) as usize;
            self.first_segment(offset, &mut buf[..len]);
            index += len;
            remaining -= len;
            offset += len as u64;
            if remaining == 0 {
                return;
            }
        }

        // 对齐到 0x1400 分段边界
        let rem = offset % SEGMENT_SIZE;
        if rem != 0 {
            let len = (remaining as u64).min(SEGMENT_SIZE - rem) as usize;
            self.other_segment(offset, &mut buf[index..index + len]);
            index += len;
            remaining -= len;
            offset += len as u64;
            if remaining == 0 {
                return;
            }
        }

        while remaining >= SEGMENT_SIZE as usize {
            let len = SEGMENT_SIZE as usize;
            self.other_segment(offset, &mut buf[index..index + len]);
            index += len;
            remaining -= len;
            offset += len as u64;
        }

        if remaining > 0 {
            self.other_segment(offset, &mut buf[index..index + remaining]);
        }
    }
}

// ============================================================================
// 文件解密入口
// ============================================================================

#[derive(Debug, Clone)]
pub struct DecryptOutcome {
    pub bytes: u64,
    pub tail: TailKind,
    pub used_override_ekey: bool,
}

/// 解密单个文件到 `output`。`ekey_override` 仅用于 musicex 等未内嵌密钥的文件。
pub fn decrypt_file(
    input: &Path,
    output: &Path,
    original_name: &str,
    ekey_override: Option<&str>,
) -> Result<DecryptOutcome> {
    let output_ext = output_extension(original_name)
        .ok_or_else(|| anyhow!("不支持的文件类型: {original_name}"))?;

    let mut file = File::open(input).with_context(|| format!("无法打开上传文件: {}", input.display()))?;
    let tail = detect_tail(&mut file)?;

    let override_clean = ekey_override.map(str::trim).filter(|s| !s.is_empty());
    let (ekey, used_override) = match tail.kind {
        TailKind::Musicex => {
            let ekey = override_clean.ok_or_else(|| {
                anyhow!(
                    "该文件使用新版 musicex 尾部，密钥未内嵌在文件中；请在“高级选项”中填写对应的 ekey 后重试"
                )
            })?;
            (ekey.to_string(), true)
        }
        _ => match tail.ekey.as_deref() {
            Some(embedded) => (embedded.to_string(), false),
            None => match override_clean {
                Some(ekey) => (ekey.to_string(), true),
                None => bail!("未能从文件中提取 ekey"),
            },
        },
    };

    let key = parse_ekey(&ekey).context("解析 ekey 失败")?;
    let cipher = Qmc2Cipher::new(key)?;

    let audio_len = tail.audio_len;
    if audio_len == 0 {
        bail!("音频数据长度为 0");
    }

    file.seek(SeekFrom::Start(0))?;
    let mut reader = BufReader::with_capacity(STREAM_CHUNK_SIZE, file);
    let out_file =
        File::create(output).with_context(|| format!("无法创建输出文件: {}", output.display()))?;
    let mut writer = BufWriter::with_capacity(STREAM_CHUNK_SIZE, out_file);
    let mut buf = vec![0u8; STREAM_CHUNK_SIZE];

    let expected_magic: &[u8; 4] = if output_ext == "flac" {
        b"fLaC"
    } else {
        b"OggS"
    };

    let mut offset: u64 = 0;
    let mut magic_checked = false;
    while offset < audio_len {
        let want = (audio_len - offset).min(buf.len() as u64) as usize;
        reader
            .read_exact(&mut buf[..want])
            .with_context(|| "读取源文件失败（文件可能在上传后被截断）")?;
        cipher.decrypt(offset, &mut buf[..want]);
        if !magic_checked {
            if want < 4 || &buf[..4] != expected_magic {
                bail!("解密结果校验失败（ekey 不匹配或文件已损坏）");
            }
            magic_checked = true;
        }
        writer.write_all(&buf[..want])?;
        offset += want as u64;
    }
    writer.flush()?;

    Ok(DecryptOutcome {
        bytes: offset,
        tail: tail.kind,
        used_override_ekey: used_override,
    })
}

// ============================================================================
// 测试
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    const TEST_EKEY: &str = "VGhpcyBpcyBHFWEh4cjZ1Vi7rJ56XeoPlqGM1sxBGPg7mt89umKclFBr9iqfmFdS";
    const TEST_KEY: &[u8] = b"This is a test key for test purpose :D";

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "qqmusic_web_test_{tag}_{}_{}",
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 由原始密钥构造一个 V1/QTag 格式的 ekey 文本（header + TEA 加密 body）。
    fn make_ekey(key: &[u8]) -> String {
        assert!(key.len() > 8);
        let header: [u8; 8] = key[..8].try_into().unwrap();
        let tea_key = derive_tea_key(&header);
        let encrypted = tc_tea_encrypt(&tea_key, &key[8..]);
        let mut blob = Vec::with_capacity(8 + encrypted.len());
        blob.extend_from_slice(&header);
        blob.extend_from_slice(&encrypted);
        STANDARD.encode(blob)
    }

    fn encrypt_audio(key: &[u8], plain: &[u8]) -> Vec<u8> {
        let cipher = Qmc2Cipher::new(key.to_vec()).unwrap();
        let mut data = plain.to_vec();
        let mut offset = 0u64;
        for chunk in data.chunks_mut(STREAM_CHUNK_SIZE) {
            cipher.decrypt(offset, chunk);
            offset += chunk.len() as u64;
        }
        data
    }

    fn pseudo_random_bytes(seed: u64, len: usize) -> Vec<u8> {
        let mut state = seed ^ 0x9E37_79B9_7F4A_7C15;
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            out.push((state & 0xFF) as u8);
        }
        out
    }

    fn flac_plain(len: usize) -> Vec<u8> {
        let mut data = b"fLaC".to_vec();
        data.extend_from_slice(&pseudo_random_bytes(42, len - 4));
        data
    }

    #[test]
    fn simple_make_key_matches_reference() {
        assert_eq!(
            simple_make_key(106, 8),
            vec![0x69, 0x56, 0x46, 0x38, 0x2b, 0x20, 0x15, 0x0b]
        );
    }

    #[test]
    fn parses_reference_ekey() {
        let key = parse_ekey(TEST_EKEY).unwrap();
        assert_eq!(key, TEST_KEY);
    }

    #[test]
    fn tea_roundtrip_various_lengths() {
        let key = derive_tea_key(b"12345678");
        for len in [0usize, 1, 7, 8, 9, 15, 16, 31, 64, 100] {
            let body = pseudo_random_bytes(len as u64 + 1, len);
            let enc = tc_tea_encrypt(&key, &body);
            assert_eq!(enc.len() % 8, 0);
            let dec = tc_tea_decrypt(&key, &enc).expect("decrypt should succeed");
            assert_eq!(dec, body);
        }
    }

    #[test]
    fn tea_rejects_corrupted_input() {
        let key = derive_tea_key(b"12345678");
        let enc = tc_tea_encrypt(&key, b"hello world");
        assert!(tc_tea_decrypt(&key, &enc[..enc.len() - 1]).is_none());
        let mut bad = enc.clone();
        let last = bad.len() - 1;
        bad[last] ^= 0xFF;
        assert!(tc_tea_decrypt(&key, &bad).is_none());
    }

    #[test]
    fn map_cipher_matches_reference_vectors() {
        let key: Vec<u8> = (0x41u8..=0x50).collect();
        let cipher = Qmc2Cipher::new(key).unwrap();
        let mut data = [0u8; 16];
        cipher.decrypt(0, &mut data);
        assert_eq!(
            data,
            [
                0x3F, 0x8A, 0xC1, 0x49, 0x3F, 0x49, 0xC1, 0x8A, 0x3F, 0x8A, 0xC1, 0x49, 0x3F,
                0x49, 0xC1, 0x8A
            ]
        );

        let mut data = [0u8; 16];
        cipher.decrypt(0x7FFF - 8, &mut data);
        assert_eq!(
            data,
            [
                0x8A, 0x3F, 0x8A, 0xC1, 0x49, 0x3F, 0x49, 0xC1, 0x8A, 0x8A, 0xC1, 0x49, 0x3F,
                0x49, 0xC1, 0x8A
            ]
        );
    }

    #[test]
    fn rc4_hash_base_matches_reference() {
        assert_eq!(Rc4Cipher::calc_hash(&[1u8, 99]), 1);
        assert_eq!(Rc4Cipher::calc_hash(&[0xffu8; 16]), 0xfc05_fc01);
    }

    #[test]
    fn rc4_first_segment_matches_reference() {
        let key: Vec<u8> = (0..255u8).collect();
        let rc4 = Rc4Cipher::new(key);
        let mut data = [0u8; 16];
        rc4.decrypt(0, &mut data);
        assert_eq!(data, [0, 50, 16, 8, 5, 3, 2, 1, 1, 1, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn decrypts_v1_embedded_key_file() {
        let dir = temp_dir("v1");
        let plain = flac_plain(30_000);
        let ekey = make_ekey(TEST_KEY);
        let mut file_data = encrypt_audio(TEST_KEY, &plain);
        file_data.extend_from_slice(ekey.as_bytes());
        file_data.extend_from_slice(&(ekey.len() as u32).to_le_bytes());

        let input = dir.join("song.mflac");
        let output = dir.join("song.flac");
        fs::write(&input, &file_data).unwrap();

        let outcome = decrypt_file(&input, &output, "song.mflac", None).unwrap();
        assert_eq!(outcome.tail, TailKind::V1);
        assert_eq!(outcome.bytes, plain.len() as u64);
        assert_eq!(fs::read(&output).unwrap(), plain);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn decrypts_qtag_embedded_key_file() {
        let dir = temp_dir("qtag");
        let plain = {
            let mut data = b"OggS".to_vec();
            data.extend_from_slice(&pseudo_random_bytes(7, 25_000));
            data
        };
        let ekey = make_ekey(TEST_KEY);
        let payload = format!("{ekey},1234567890,extra");
        let mut file_data = encrypt_audio(TEST_KEY, &plain);
        file_data.extend_from_slice(payload.as_bytes());
        file_data.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        file_data.extend_from_slice(b"QTag");

        let input = dir.join("song.mgg");
        let output = dir.join("song.ogg");
        fs::write(&input, &file_data).unwrap();

        let outcome = decrypt_file(&input, &output, "song.mgg", None).unwrap();
        assert_eq!(outcome.tail, TailKind::QTag);
        assert_eq!(outcome.bytes, plain.len() as u64);
        assert_eq!(fs::read(&output).unwrap(), plain);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn decrypts_musicex_file_with_user_ekey() {
        let dir = temp_dir("musicex");
        let plain = flac_plain(9_000);
        let ekey = make_ekey(TEST_KEY);
        let mut audio = encrypt_audio(TEST_KEY, &plain);
        // 构造 musicex 尾部：meta + footer_size(LE) + version(LE=1) + "musicex\0"
        let meta = vec![0xABu8; 96];
        let footer_size = (meta.len() + 16) as u32;
        audio.extend_from_slice(&meta);
        audio.extend_from_slice(&footer_size.to_le_bytes());
        audio.extend_from_slice(&1u32.to_le_bytes());
        audio.extend_from_slice(b"musicex\0");

        let input = dir.join("new.mflac");
        let output = dir.join("new.flac");
        fs::write(&input, &audio).unwrap();

        // 不提供 ekey 应给出明确提示
        let err = decrypt_file(&input, &output, "new.mflac", None).unwrap_err();
        assert!(err.to_string().contains("musicex"), "unexpected error: {err}");

        // 提供正确 ekey 可以解密
        let outcome = decrypt_file(&input, &output, "new.mflac", Some(&ekey)).unwrap();
        assert_eq!(outcome.tail, TailKind::Musicex);
        assert!(outcome.used_override_ekey);
        assert_eq!(fs::read(&output).unwrap(), plain);

        // 提供错误 ekey 时魔法校验失败
        let wrong = make_ekey(b"another totally different key for testing!");
        let err = decrypt_file(&input, &output, "new.mflac", Some(&wrong)).unwrap_err();
        assert!(err.to_string().contains("校验失败"), "unexpected error: {err}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn decrypts_long_key_rc4_file_across_segments() {
        let dir = temp_dir("rc4");
        // 400 字节长密钥（> 300 走 RC4），避免全 0 字节
        let key: Vec<u8> = (0..400u32)
            .map(|i| ((i * 37 + 11) % 255 + 1) as u8)
            .collect();
        let plain = flac_plain(SEGMENT_SIZE as usize * 3 + 12_345);
        let ekey = make_ekey(&key);
        let mut file_data = encrypt_audio(&key, &plain);
        file_data.extend_from_slice(ekey.as_bytes());
        file_data.extend_from_slice(&(ekey.len() as u32).to_le_bytes());

        let input = dir.join("long.mflac");
        let output = dir.join("long.flac");
        fs::write(&input, &file_data).unwrap();

        let outcome = decrypt_file(&input, &output, "long.mflac", None).unwrap();
        assert_eq!(outcome.tail, TailKind::V1);
        assert_eq!(outcome.bytes, plain.len() as u64);
        assert_eq!(fs::read(&output).unwrap(), plain);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn decrypts_file_larger_than_stream_chunk() {
        let dir = temp_dir("large");
        let plain = flac_plain(STREAM_CHUNK_SIZE + 12_345);
        let ekey = make_ekey(TEST_KEY);
        let mut file_data = encrypt_audio(TEST_KEY, &plain);
        file_data.extend_from_slice(ekey.as_bytes());
        file_data.extend_from_slice(&(ekey.len() as u32).to_le_bytes());

        let input = dir.join("big.mflac");
        let output = dir.join("big.flac");
        fs::write(&input, &file_data).unwrap();

        let outcome = decrypt_file(&input, &output, "big.mflac", None).unwrap();
        assert_eq!(outcome.bytes, plain.len() as u64);
        assert_eq!(fs::read(&output).unwrap(), plain);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_non_encrypted_and_unsupported_files() {
        let dir = temp_dir("invalid");
        let input = dir.join("plain.flac");
        let output = dir.join("out.flac");
        fs::write(&input, b"fLaC not really encrypted but long enough").unwrap();
        assert!(decrypt_file(&input, &output, "plain.flac", None).is_err());
        assert!(decrypt_file(&input, &output, "plain.mp3", None).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn generate_e2e_samples() {
        let Ok(dir) = std::env::var("GEN_SAMPLES_DIR") else {
            return;
        };
        let dir = PathBuf::from(dir);
        fs::create_dir_all(&dir).unwrap();

        // 1) V1 尾部 mflac
        let plain = flac_plain(40_000);
        let ekey = make_ekey(TEST_KEY);
        let mut data = encrypt_audio(TEST_KEY, &plain);
        data.extend_from_slice(ekey.as_bytes());
        data.extend_from_slice(&(ekey.len() as u32).to_le_bytes());
        fs::write(dir.join("v1_sample.mflac"), &data).unwrap();
        fs::write(dir.join("v1_sample.expected"), &plain).unwrap();

        // 2) QTag 尾部 mgg
        let mut plain = b"OggS".to_vec();
        plain.extend_from_slice(&pseudo_random_bytes(99, 33_000));
        let mut data = encrypt_audio(TEST_KEY, &plain);
        let payload = format!("{ekey},987654321,song");
        data.extend_from_slice(payload.as_bytes());
        data.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        data.extend_from_slice(b"QTag");
        fs::write(dir.join("qtag_sample.mgg"), &data).unwrap();
        fs::write(dir.join("qtag_sample.expected"), &plain).unwrap();

        // 3) musicex 尾部 mflac（需要 ekey）
        let plain = flac_plain(20_000);
        let mut data = encrypt_audio(TEST_KEY, &plain);
        let meta = vec![0x11u8; 80];
        let footer_size = (meta.len() + 16) as u32;
        data.extend_from_slice(&meta);
        data.extend_from_slice(&footer_size.to_le_bytes());
        data.extend_from_slice(&1u32.to_le_bytes());
        data.extend_from_slice(b"musicex\0");
        fs::write(dir.join("musicex_sample.mflac"), &data).unwrap();
        fs::write(dir.join("musicex_sample.expected"), &plain).unwrap();
        fs::write(dir.join("ekey.txt"), ekey.as_bytes()).unwrap();
    }

    #[test]
    fn maps_output_extensions() {
        assert_eq!(output_extension("a.mflac"), Some("flac"));
        assert_eq!(output_extension("a.MGG"), Some("ogg"));
        assert_eq!(output_extension("a.mgg1"), Some("ogg"));
        assert_eq!(output_extension("a.mp3"), None);
        assert_eq!(output_extension("noext"), None);
    }
}
