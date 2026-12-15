//! GGUF 头部元数据的最小读取器：只解析 header 里的 KV 元数据段，
//! 不读 tensor info 与权重字节（12GB 的模型也只会有几 KB 的读取量）。
//! 用途：按真实层数 / KV 头数 / 头维计算 KV 缓存形状，以及模型训练窗口上限，
//! 避免旧估算（漏乘 kv_heads）把 262K 窗口的 KV 低估一个数量级，
//! 导致加载期统一内存换页风暴、等几分钟都加载不完。

use std::collections::HashMap;
use std::io::{self, BufReader, Read};

#[derive(Debug, Clone, PartialEq)]
pub enum MetaValue {
    Uint(u64),
    Int(i64),
    Float(f64),
    Bool(bool),
    Str(String),
    Array(Vec<MetaValue>),
}

/// 解析 GGUF v2/v3 的元数据 KV 段。任何越界/畸形内容都返回 Err，调用方按「无元数据」降级。
pub fn read_metadata(path: &str) -> io::Result<HashMap<String, MetaValue>> {
    let file = std::fs::File::open(path)?;
    let mut reader = BufReader::with_capacity(256 * 1024, file);
    let mut magic = [0u8; 4];
    reader.read_exact(&mut magic)?;
    if &magic != b"GGUF" {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "不是 GGUF 文件"));
    }
    let version = read_u32(&mut reader)?;
    if version < 2 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "GGUF v1 不支持"));
    }
    let _n_tensors = read_u64(&mut reader)?;
    let n_kv = read_u64(&mut reader)?;
    // 正常模型元数据 < 1 万条；超限视为损坏，避免被畸形头骗去死循环。
    if n_kv > 100_000 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "元数据条数异常"));
    }
    let mut out = HashMap::new();
    for _ in 0..n_kv {
        let key = read_string(&mut reader)?;
        let value = read_value(&mut reader, 0)?;
        out.insert(key, value);
    }
    Ok(out)
}

/// 真实 KV 形状：q8_0 口径（llama_perf_args 固定 K/V 都量化为 q8_0，每元素 1 字节）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KvShape {
    /// 每 token 的 KV 缓存字节数（K+V 两份）。
    pub kv_bytes_per_token: u64,
    /// 模型训练窗口（context_length），0 = 未知。
    pub train_ctx: u64,
}

pub fn kv_shape(path: &str) -> Option<KvShape> {
    let meta = read_metadata(path).ok()?;
    let arch = match meta.get("general.architecture")? {
        MetaValue::Str(value) => value.clone(),
        _ => return None,
    };
    let uint = |key: &str| -> Option<u64> {
        match meta.get(key)? {
            MetaValue::Uint(value) => Some(*value),
            MetaValue::Int(value) if *value > 0 => Some(*value as u64),
            _ => None,
        }
    };
    let layers = uint(&format!("{arch}.block_count")).filter(|v| *v > 0)?;
    // GQA 模型的 KV 头远少于 Q 头；读不到 head_count_kv 时保守用 Q 头数。
    let kv_heads = uint(&format!("{arch}.attention.head_count_kv"))
        .or_else(|| uint(&format!("{arch}.attention.head_count")))
        .filter(|v| *v > 0)?;
    let head_dim = uint(&format!("{arch}.attention.key_length"))
        .or_else(|| uint(&format!("{arch}.attention.head_length")))
        .or_else(|| {
            let hidden = uint(&format!("{arch}.embedding_length"))?;
            let heads = uint(&format!("{arch}.attention.head_count"))?;
            (heads > 0).then(|| hidden / heads)
        })
        .filter(|v| *v > 0)?;
    let per_token = layers.checked_mul(kv_heads)?.checked_mul(head_dim)?.checked_mul(2)?;
    let train_ctx = uint(&format!("{arch}.context_length")).unwrap_or(0);
    Some(KvShape { kv_bytes_per_token: per_token, train_ctx })
}

fn read_u32<R: Read>(reader: &mut R) -> io::Result<u32> {
    let mut buf = [0u8; 4];
    reader.read_exact(&mut buf)?;
    Ok(u32::from_le_bytes(buf))
}

fn read_u64<R: Read>(reader: &mut R) -> io::Result<u64> {
    let mut buf = [0u8; 8];
    reader.read_exact(&mut buf)?;
    Ok(u64::from_le_bytes(buf))
}

fn read_string<R: Read>(reader: &mut R) -> io::Result<String> {
    let len = read_u64(reader)?;
    // 元数据字符串正常 < 1MB；超限或明显越界直接判损坏。
    if len > 4 * 1024 * 1024 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "字符串长度异常"));
    }
    let mut buf = vec![0u8; len as usize];
    reader.read_exact(&mut buf)?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn read_value<R: Read>(reader: &mut R, depth: u32) -> io::Result<MetaValue> {
    let kind = read_u32(reader)?;
    Ok(match kind {
        0 => MetaValue::Uint(read_u8(reader)? as u64),
        1 => MetaValue::Int(read_i8(reader)? as i64),
        2 => MetaValue::Uint(read_u16(reader)? as u64),
        3 => MetaValue::Int(read_i16(reader)? as i64),
        4 => MetaValue::Uint(read_u32(reader)? as u64),
        5 => MetaValue::Int(read_i32(reader)? as i64),
        6 => MetaValue::Float(read_f32(reader)? as f64),
        7 => MetaValue::Bool(read_u8(reader)? != 0),
        8 => MetaValue::Str(read_string(reader)?),
        9 => {
            if depth > 2 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "数组嵌套过深"));
            }
            let elem_kind = read_u32(reader)?;
            let count = read_u64(reader)?;
            if count > 1_000_000 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "数组长度异常"));
            }
            let mut items = Vec::with_capacity(count.min(1024) as usize);
            for _ in 0..count {
                items.push(read_typed_value(reader, elem_kind)?);
            }
            MetaValue::Array(items)
        }
        10 => MetaValue::Uint(read_u64(reader)?),
        11 => MetaValue::Int(read_i64(reader)?),
        12 => MetaValue::Float(read_f64(reader)?),
        _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "未知元数据类型")),
    })
}

fn read_typed_value<R: Read>(reader: &mut R, kind: u32) -> io::Result<MetaValue> {
    Ok(match kind {
        0 => MetaValue::Uint(read_u8(reader)? as u64),
        1 => MetaValue::Int(read_i8(reader)? as i64),
        2 => MetaValue::Uint(read_u16(reader)? as u64),
        3 => MetaValue::Int(read_i16(reader)? as i64),
        4 => MetaValue::Uint(read_u32(reader)? as u64),
        5 => MetaValue::Int(read_i32(reader)? as i64),
        6 => MetaValue::Float(read_f32(reader)? as f64),
        7 => MetaValue::Bool(read_u8(reader)? != 0),
        8 => MetaValue::Str(read_string(reader)?),
        10 => MetaValue::Uint(read_u64(reader)?),
        11 => MetaValue::Int(read_i64(reader)?),
        12 => MetaValue::Float(read_f64(reader)?),
        _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "未知数组元素类型")),
    })
}

fn read_u8<R: Read>(reader: &mut R) -> io::Result<u8> {
    let mut buf = [0u8; 1];
    reader.read_exact(&mut buf)?;
    Ok(buf[0])
}

fn read_i8<R: Read>(reader: &mut R) -> io::Result<i8> {
    Ok(read_u8(reader)? as i8)
}

fn read_u16<R: Read>(reader: &mut R) -> io::Result<u16> {
    let mut buf = [0u8; 2];
    reader.read_exact(&mut buf)?;
    Ok(u16::from_le_bytes(buf))
}

fn read_i16<R: Read>(reader: &mut R) -> io::Result<i16> {
    Ok(read_u16(reader)? as i16)
}

fn read_i32<R: Read>(reader: &mut R) -> io::Result<i32> {
    Ok(read_u32(reader)? as i32)
}

fn read_f32<R: Read>(reader: &mut R) -> io::Result<f32> {
    let mut buf = [0u8; 4];
    reader.read_exact(&mut buf)?;
    Ok(f32::from_le_bytes(buf))
}

fn read_i64<R: Read>(reader: &mut R) -> io::Result<i64> {
    let mut buf = [0u8; 8];
    reader.read_exact(&mut buf)?;
    Ok(i64::from_le_bytes(buf))
}

fn read_f64<R: Read>(reader: &mut R) -> io::Result<f64> {
    let mut buf = [0u8; 8];
    reader.read_exact(&mut buf)?;
    Ok(f64::from_le_bytes(buf))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put_u32(buf: &mut Vec<u8>, value: u32) {
        buf.extend(value.to_le_bytes());
    }
    fn put_u64(buf: &mut Vec<u8>, value: u64) {
        buf.extend(value.to_le_bytes());
    }
    fn put_str(buf: &mut Vec<u8>, value: &str) {
        put_u64(buf, value.len() as u64);
        buf.extend(value.as_bytes());
    }

    fn synthetic_gguf() -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend(b"GGUF");
        put_u32(&mut buf, 3); // version
        put_u64(&mut buf, 0); // n_tensors
        put_u64(&mut buf, 5); // n_kv
        // general.architecture = "qwen35"
        put_str(&mut buf, "general.architecture");
        put_u32(&mut buf, 8);
        put_str(&mut buf, "qwen35");
        // block_count = 48
        put_str(&mut buf, "qwen35.block_count");
        put_u32(&mut buf, 4);
        put_u32(&mut buf, 48);
        // attention.head_count_kv = 8
        put_str(&mut buf, "qwen35.attention.head_count_kv");
        put_u32(&mut buf, 4);
        put_u32(&mut buf, 8);
        // attention.key_length = 128
        put_str(&mut buf, "qwen35.attention.key_length");
        put_u32(&mut buf, 4);
        put_u32(&mut buf, 128);
        // context_length = 262144
        put_str(&mut buf, "qwen35.context_length");
        put_u32(&mut buf, 4);
        put_u32(&mut buf, 262144);
        buf
    }

    #[test]
    fn parses_kv_shape_from_synthetic_gguf() {
        let dir = std::env::temp_dir().join(format!("foru-gguf-meta-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("model.gguf");
        std::fs::write(&file, synthetic_gguf()).unwrap();
        let shape = kv_shape(file.to_str().unwrap()).expect("shape");
        // 48 层 × 8 KV 头 × 128 维 × 2（K+V）× 1 字节（q8_0）
        assert_eq!(shape.kv_bytes_per_token, 48 * 8 * 128 * 2);
        assert_eq!(shape.train_ctx, 262144);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn rejects_non_gguf_bytes() {
        let dir = std::env::temp_dir().join(format!("foru-gguf-bad-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("x.gguf");
        std::fs::write(&file, b"not a gguf file at all").unwrap();
        assert!(kv_shape(file.to_str().unwrap()).is_none());
        std::fs::remove_dir_all(&dir).ok();
    }
}
