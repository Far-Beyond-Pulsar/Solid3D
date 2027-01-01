//! USDC (USD binary Crate) decoder.
//!
//! Reads crate versions 0.4 and later into a [`UsdDoc`]. The file is untrusted:
//! every offset, index and count is checked, and decompressed data is bounded.
//!
//! ## Format overview
//!
//! ```text
//! Offset 0  │ Bootstrap (88 bytes): magic + version + tocOffset
//! ...        │ Sections at their respective file offsets
//! tocOffset  │ TOC: uint64 count + count × Section{name[16], start, size}
//! ```
//!
//! Sections: TOKENS · STRINGS · FIELDS · FIELDSETS · PATHS · SPECS

use solid_rs::SolidError;
use std::cell::Cell;
use std::collections::HashMap;

use crate::document::{
    Attribute, ListOp, Prim, Reference, Relationship, Specifier, UsdDoc, UsdValue,
};

// ── Magic / bootstrap ─────────────────────────────────────────────────────────

const MAGIC: &[u8; 8] = b"PXR-USDC";
const BOOTSTRAP_SIZE: usize = 88;

// ── Limits ────────────────────────────────────────────────────────────────────

/// Decompressed bytes one file may expand to, over all of its sections, arrays
/// and copies of its strings.
const MAX_DECODED_BYTES: u64 = 4 << 30;
/// Deepest prim nesting.
const MAX_PRIM_DEPTH: usize = 128;
/// Longest scene path.
const MAX_PATH_BYTES: usize = 8192;
/// LZ4 cannot expand a block by more than this.
const MAX_LZ4_RATIO: u64 = 255;
/// Arrays shorter than this are stored uncompressed even when flagged.
const MIN_COMPRESSED_ARRAY: usize = 16;

// ── ValueRep bit layout ───────────────────────────────────────────────────────

const VR_IS_ARRAY: u64 = 1 << 63;
const VR_IS_INLINED: u64 = 1 << 62;
const VR_IS_COMPRESSED: u64 = 1 << 61;
const VR_TYPE_SHIFT: u32 = 48;
const VR_PAYLOAD_MASK: u64 = (1u64 << 48) - 1;

// ── Value type codes ──────────────────────────────────────────────────────────

const TY_BOOL: u8 = 1;
const TY_UCHAR: u8 = 2;
const TY_INT: u8 = 3;
const TY_UINT: u8 = 4;
const TY_INT64: u8 = 5;
const TY_UINT64: u8 = 6;
const TY_HALF: u8 = 7;
const TY_FLOAT: u8 = 8;
const TY_DOUBLE: u8 = 9;
const TY_STRING: u8 = 10;
const TY_TOKEN: u8 = 11;
const TY_ASSET: u8 = 12;
const TY_MATRIX4D: u8 = 15;
const TY_TOKEN_LIST_OP: u8 = 32;
const TY_PATH_LIST_OP: u8 = 34;
const TY_REFERENCE_LIST_OP: u8 = 35;
const TY_PATH_VECTOR: u8 = 40;
const TY_TOKEN_VECTOR: u8 = 41;
const TY_TIME_SAMPLES: u8 = 46;
const TY_PAYLOAD: u8 = 47;
const TY_DOUBLE_VECTOR: u8 = 48;
const TY_STRING_VECTOR: u8 = 50;
const TY_VALUE_BLOCK: u8 = 51;
const TY_PAYLOAD_LIST_OP: u8 = 55;

// ── Spec types ────────────────────────────────────────────────────────────────

const SPEC_ATTRIBUTE: u32 = 1;
const SPEC_PRIM: u32 = 6;
const SPEC_PSEUDO_ROOT: u32 = 7;
const SPEC_RELATIONSHIP: u32 = 8;

fn err(msg: impl std::fmt::Display) -> SolidError {
    SolidError::parse(format!("USDC: {msg}"))
}

// ── Cursor ────────────────────────────────────────────────────────────────────

struct Cur<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cur<'a> {
    fn new(data: &'a [u8], pos: usize) -> Self {
        Self { data, pos }
    }

    fn bytes(&mut self, n: usize) -> Result<&'a [u8], SolidError> {
        let s = self
            .pos
            .checked_add(n)
            .and_then(|end| self.data.get(self.pos..end))
            .ok_or_else(|| err(format!("unexpected end of file at {} + {n}", self.pos)))?;
        self.pos += n;
        Ok(s)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], SolidError> {
        let mut out = [0; N];
        out.copy_from_slice(self.bytes(N)?);
        Ok(out)
    }

    fn u8(&mut self) -> Result<u8, SolidError> {
        Ok(self.array::<1>()?[0])
    }

    fn u32(&mut self) -> Result<u32, SolidError> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    fn u64(&mut self) -> Result<u64, SolidError> {
        Ok(u64::from_le_bytes(self.array()?))
    }

    fn i64(&mut self) -> Result<i64, SolidError> {
        Ok(i64::from_le_bytes(self.array()?))
    }

    /// A count of items each at least `item` bytes long in the rest of the file.
    fn count(&mut self, item: usize) -> Result<usize, SolidError> {
        let n = self.u64()?;
        let left = self.data.len().saturating_sub(self.pos) as u64;
        if n > left / item.max(1) as u64 {
            return Err(err(format!("count {n} exceeds the file")));
        }
        Ok(n as usize)
    }

    /// A `uint64` size followed by that many bytes.
    fn sized(&mut self) -> Result<&'a [u8], SolidError> {
        let n = self.count(1)?;
        self.bytes(n)
    }
}

// ── Compression ───────────────────────────────────────────────────────────────

/// TfFastCompression: a chunk-count byte; 0 means one LZ4 block follows,
/// otherwise that many chunks follow, each an `i32` size and an LZ4 block.
/// Returns at most `max` bytes.
pub(crate) fn tf_fast_decompress(src: &[u8], max: usize) -> Result<Vec<u8>, SolidError> {
    // Refuse a claim no input of this size could produce, before allocating.
    can_expand_to(src, max)?;
    decompress_blocks(src, max)
}

fn can_expand_to(src: &[u8], size: usize) -> Result<(), SolidError> {
    if size as u64 > (src.len() as u64).saturating_mul(MAX_LZ4_RATIO) + 64 {
        return Err(err(format!(
            "{} bytes cannot decompress to {size}",
            src.len()
        )));
    }
    Ok(())
}

fn decompress_blocks(src: &[u8], max: usize) -> Result<Vec<u8>, SolidError> {
    let mut cur = Cur::new(src, 0);
    let chunks = cur.u8()?;
    let lz4 = |block: &[u8], room: usize| {
        lz4_flex::block::decompress(block, room).map_err(|e| err(format!("lz4: {e}")))
    };
    if chunks == 0 {
        return lz4(&src[1..], max);
    }
    let mut out = Vec::new();
    for _ in 0..chunks {
        let size = cur.u32()? as usize;
        let block = cur.bytes(size)?;
        let part = lz4(block, max - out.len())?;
        out.extend_from_slice(&part);
    }
    Ok(out)
}

/// Usd_IntegerCompression: each value is a delta from the one before, coded as
/// "the common delta" or as 1/4, 1/2 or all of the value's width.
fn decompress_ints(src: &[u8], count: usize, wide: bool) -> Result<Vec<i64>, SolidError> {
    if count == 0 {
        return Ok(Vec::new());
    }
    let width = if wide { 8 } else { 4 };
    let codes_len = count.div_ceil(4);
    let max = width + codes_len + count * width;
    // The codes are always there; the deltas may all be the common one, so
    // `max` can be far more than the input expands to.
    can_expand_to(src, codes_len)?;
    let buf = decompress_blocks(src, max)?;
    let mut cur = Cur::new(&buf, 0);
    let common = if wide {
        cur.i64()?
    } else {
        i64::from(cur.u32()? as i32)
    };
    let codes = cur.bytes(codes_len)?;
    let small = width / 4;
    let mut prev = 0i64;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let code = (codes[i / 4] >> ((i % 4) * 2)) & 3;
        let delta = if code == 0 {
            common
        } else {
            let n = small << (code - 1);
            let bytes = cur.bytes(n)?;
            // Sign-extend the little-endian delta.
            let mut le = [if bytes[n - 1] & 0x80 != 0 { 0xff } else { 0 }; 8];
            le[..n].copy_from_slice(bytes);
            i64::from_le_bytes(le)
        };
        prev = prev.wrapping_add(delta);
        if !wide {
            prev = i64::from(prev as i32);
        }
        out.push(prev);
    }
    Ok(out)
}

// ── Vector types ──────────────────────────────────────────────────────────────

/// Components and bytes per component of the fixed-size numeric types.
fn shape(ty: u8) -> Option<(usize, usize)> {
    Some(match ty {
        TY_HALF => (1, 2),
        TY_FLOAT => (1, 4),
        TY_DOUBLE => (1, 8),
        16 => (4, 8), // quatd
        17 => (4, 4), // quatf
        18 => (4, 2), // quath
        19 => (2, 8),
        20 => (2, 4),
        21 => (2, 2),
        23 => (3, 8),
        24 => (3, 4),
        25 => (3, 2),
        27 => (4, 8),
        28 => (4, 4),
        29 => (4, 2),
        _ => return None,
    })
}

fn half_to_f64(h: u16) -> f64 {
    let exp = i32::from((h >> 10) & 0x1F);
    let mant = f64::from(h & 0x3FF);
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    match exp {
        0 => sign * mant * 2f64.powi(-24),
        31 if mant == 0.0 => sign * f64::INFINITY,
        31 => f64::NAN,
        _ => sign * (1.0 + mant / 1024.0) * 2f64.powi(exp - 15),
    }
}

fn read_float(cur: &mut Cur, bytes: usize) -> Result<f64, SolidError> {
    Ok(match bytes {
        2 => half_to_f64(u16::from_le_bytes(cur.array()?)),
        4 => f64::from(f32::from_le_bytes(cur.array()?)),
        _ => f64::from_le_bytes(cur.array()?),
    })
}

fn vector_value(width: usize, c: [f64; 4]) -> UsdValue {
    match width {
        2 => UsdValue::Vec2f([c[0], c[1]]),
        3 => UsdValue::Vec3f([c[0], c[1], c[2]]),
        _ => UsdValue::Vec4f(c),
    }
}

// ── The crate ─────────────────────────────────────────────────────────────────

/// What a value representation holds.
enum Decoded {
    Value(UsdValue),
    Specifier(Specifier),
    References(ListOp<Reference>),
    Paths(ListOp<String>),
    Tokens(Vec<String>),
    /// A type the loader has no use for.
    Other,
}

struct Crate<'a> {
    data: &'a [u8],
    version: (u8, u8),
    tokens: Vec<String>,
    strings: Vec<u32>,
    paths: Vec<String>,
    budget: Cell<u64>,
}

impl<'a> Crate<'a> {
    fn charge(&self, bytes: u64) -> Result<(), SolidError> {
        let left = self.budget.get().checked_sub(bytes).ok_or_else(|| {
            err(format!(
                "the file expands past the {} GiB limit",
                MAX_DECODED_BYTES >> 30
            ))
        })?;
        self.budget.set(left);
        Ok(())
    }

    /// A copy of a string of the file, charged: one may be named many times.
    fn copy(&self, s: &str) -> Result<String, SolidError> {
        self.charge(s.len() as u64)?;
        Ok(s.to_string())
    }

    fn token(&self, i: u64) -> Result<String, SolidError> {
        let token = self
            .tokens
            .get(i as usize)
            .ok_or_else(|| err(format!("token index {i} out of range")))?;
        self.copy(token)
    }

    fn string(&self, i: u32) -> Result<String, SolidError> {
        let token = self
            .strings
            .get(i as usize)
            .ok_or_else(|| err(format!("string index {i} out of range")))?;
        self.token(u64::from(*token))
    }

    fn path(&self, i: u32) -> Result<String, SolidError> {
        let path = self
            .paths
            .get(i as usize)
            .ok_or_else(|| err(format!("path index {i} out of range")))?;
        self.copy(path)
    }

    /// A count-prefixed compressed integer array, as the sections use it.
    fn section_ints(&mut self, cur: &mut Cur, count: usize) -> Result<Vec<i64>, SolidError> {
        self.charge(count as u64 * 8)?;
        let src = cur.sized()?;
        decompress_ints(src, count, false)
    }

    // ── Sections ──────────────────────────────────────────────────────────

    fn read_tokens(&mut self, start: usize) -> Result<(), SolidError> {
        let mut cur = Cur::new(self.data, start);
        let count = cur.u64()? as usize;
        let size = cur.u64()?;
        self.charge(size)?;
        let raw = tf_fast_decompress(cur.sized()?, size as usize)?;
        if count > raw.len() {
            return Err(err("token count exceeds the token data"));
        }
        self.tokens = raw
            .split(|&b| b == 0)
            .take(count)
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect();
        Ok(())
    }

    fn read_strings(&mut self, start: usize) -> Result<(), SolidError> {
        let mut cur = Cur::new(self.data, start);
        let count = cur.count(4)?;
        self.strings = (0..count).map(|_| cur.u32()).collect::<Result<_, _>>()?;
        Ok(())
    }

    fn read_fields(&mut self, start: usize) -> Result<Vec<(u32, u64)>, SolidError> {
        let mut cur = Cur::new(self.data, start);
        let count = cur.u64()? as usize;
        // Checked against the budget before `count` sizes anything.
        self.charge((count as u64).saturating_mul(16))?;
        let names = self.section_ints(&mut cur, count)?;
        let reps = tf_fast_decompress(cur.sized()?, count * 8)?;
        if reps.len() != count * 8 {
            return Err(err("field values are truncated"));
        }
        Ok(names
            .into_iter()
            .zip(reps.chunks_exact(8))
            .map(|(name, rep)| {
                let mut le = [0; 8];
                le.copy_from_slice(rep);
                (name as u32, u64::from_le_bytes(le))
            })
            .collect())
    }

    fn read_fieldsets(&mut self, start: usize) -> Result<Vec<u32>, SolidError> {
        let mut cur = Cur::new(self.data, start);
        let count = cur.u64()? as usize;
        self.charge((count as u64).saturating_mul(4))?;
        let ints = self.section_ints(&mut cur, count)?;
        Ok(ints.into_iter().map(|v| v as u32).collect())
    }

    fn read_paths(&mut self, start: usize) -> Result<(), SolidError> {
        let mut cur = Cur::new(self.data, start);
        let total = cur.u64()? as usize;
        let encoded = cur.u64()? as usize;
        // Every path costs at least two bits of compressed data.
        if total > self.data.len().saturating_mul(1024) || encoded > total {
            return Err(err("path count exceeds the file"));
        }
        self.charge((total as u64).saturating_mul(64))?;
        let path_indexes = self.section_ints(&mut cur, encoded)?;
        let elements = self.section_ints(&mut cur, encoded)?;
        let jumps = self.section_ints(&mut cur, encoded)?;

        self.paths = vec![String::new(); total];
        let mut seen = vec![false; encoded];
        // (first index of a sibling run, its parent path)
        let mut pending: Vec<(usize, String)> = vec![(0, String::new())];
        while let Some((mut i, mut parent)) = pending.pop() {
            while i < encoded {
                if std::mem::replace(&mut seen[i], true) {
                    return Err(err("path tree loops"));
                }
                let this = i;
                i += 1;
                let path = if parent.is_empty() {
                    "/".to_string()
                } else {
                    let element = elements[this];
                    let name = self.token(element.unsigned_abs())?;
                    if element < 0 {
                        format!("{parent}.{name}")
                    } else if name.starts_with('{') {
                        format!("{parent}{name}")
                    } else if parent == "/" {
                        format!("/{name}")
                    } else {
                        format!("{parent}/{name}")
                    }
                };
                if path.len() > MAX_PATH_BYTES {
                    return Err(err("path is too long"));
                }
                self.charge(path.len() as u64)?;
                let slot = usize::try_from(path_indexes[this])
                    .ok()
                    .filter(|&s| s < total)
                    .ok_or_else(|| err("path index out of range"))?;
                self.paths[slot].clone_from(&path);
                let jump = jumps[this];
                if jump > 0 || jump == -1 {
                    // Has a child; a positive jump also has a later sibling.
                    if jump > 0 {
                        let sibling = this.saturating_add(jump as usize);
                        pending.push((sibling, parent.clone()));
                    }
                    parent = path;
                } else if jump != 0 {
                    break;
                }
            }
        }
        Ok(())
    }

    // ── Values ────────────────────────────────────────────────────────────

    fn decode(&mut self, rep: u64) -> Result<Decoded, SolidError> {
        let ty = ((rep >> VR_TYPE_SHIFT) & 0xFF) as u8;
        let inline = rep & VR_IS_INLINED != 0;
        let payload = rep & VR_PAYLOAD_MASK;
        if rep & VR_IS_ARRAY != 0 {
            return self.decode_array(ty, payload as usize, rep & VR_IS_COMPRESSED != 0);
        }
        let mut cur = Cur::new(self.data, payload as usize);
        let value = match ty {
            TY_BOOL => UsdValue::Bool(payload & 1 != 0),
            TY_UCHAR | TY_UINT => UsdValue::Int(i64::from(payload as u32)),
            TY_INT => UsdValue::Int(i64::from(payload as u32 as i32)),
            TY_INT64 | TY_UINT64 => UsdValue::Int(if inline {
                i64::from(payload as u32 as i32)
            } else {
                cur.i64()?
            }),
            TY_HALF => UsdValue::Float(half_to_f64(payload as u16)),
            TY_FLOAT => UsdValue::Float(f64::from(f32::from_bits(payload as u32))),
            TY_DOUBLE => UsdValue::Float(if inline {
                f64::from(f32::from_bits(payload as u32))
            } else {
                f64::from_bits(cur.u64()?)
            }),
            TY_STRING => UsdValue::String(self.string(payload as u32)?),
            TY_TOKEN => UsdValue::Token(self.token(payload)?),
            TY_ASSET => UsdValue::Asset(self.token(payload)?),
            TY_MATRIX4D => {
                let mut m = [[0.0; 4]; 4];
                for (r, row) in m.iter_mut().enumerate() {
                    for (c, v) in row.iter_mut().enumerate() {
                        // Inlined matrices are diagonal, one int8 per element.
                        *v = if !inline {
                            read_float(&mut cur, 8)?
                        } else if r == c {
                            f64::from((payload >> (8 * r)) as u8 as i8)
                        } else {
                            0.0
                        };
                    }
                }
                UsdValue::Matrix4d(m)
            }
            TY_TOKEN_LIST_OP => {
                let list = self.list_op(&mut cur, |c, cur| {
                    let i = cur.u32()?;
                    c.token(u64::from(i))
                })?;
                return Ok(Decoded::Tokens(list.explicit.unwrap_or(list.prepended)));
            }
            TY_PATH_LIST_OP => {
                let list = self.list_op(&mut cur, |c, cur| {
                    let i = cur.u32()?;
                    c.path(i)
                })?;
                return Ok(Decoded::Paths(list));
            }
            TY_REFERENCE_LIST_OP => {
                let list = self.list_op(&mut cur, |c, cur| {
                    let reference = c.reference(cur)?;
                    // Layer offset (two doubles), then custom data.
                    cur.bytes(16)?;
                    skip_dictionary(cur)?;
                    Ok(reference)
                })?;
                return Ok(Decoded::References(list));
            }
            TY_PAYLOAD_LIST_OP => {
                let offsets = self.version >= (0, 8);
                let list = self.list_op(&mut cur, |c, cur| {
                    let reference = c.reference(cur)?;
                    if offsets {
                        cur.bytes(16)?;
                    }
                    Ok(reference)
                })?;
                return Ok(Decoded::References(list));
            }
            TY_PAYLOAD => {
                let reference = self.reference(&mut cur)?;
                let explicit = if reference == Reference::default() {
                    Vec::new()
                } else {
                    vec![reference]
                };
                return Ok(Decoded::References(ListOp {
                    explicit: Some(explicit),
                    ..ListOp::default()
                }));
            }
            TY_PATH_VECTOR => {
                let n = cur.count(4)?;
                let paths = (0..n)
                    .map(|_| {
                        let i = cur.u32()?;
                        self.path(i)
                    })
                    .collect::<Result<_, _>>()?;
                return Ok(Decoded::Tokens(paths));
            }
            TY_TOKEN_VECTOR | TY_STRING_VECTOR => {
                let n = cur.count(4)?;
                self.charge(n as u64 * 32)?;
                let items = (0..n)
                    .map(|_| {
                        let i = cur.u32()?;
                        if ty == TY_STRING_VECTOR {
                            self.string(i)
                        } else {
                            self.token(u64::from(i))
                        }
                    })
                    .collect::<Result<_, _>>()?;
                return Ok(Decoded::Tokens(items));
            }
            42 => {
                return Ok(Decoded::Specifier(match payload {
                    1 => Specifier::Over,
                    2 => Specifier::Class,
                    _ => Specifier::Def,
                }))
            }
            44 => UsdValue::Int(payload as i64), // variability
            TY_VALUE_BLOCK => UsdValue::Blocked,
            _ => match shape(ty) {
                Some((width, bytes)) => {
                    let mut c = [0.0; 4];
                    for (i, v) in c.iter_mut().take(width).enumerate() {
                        // Small integral vectors are inlined as int8s.
                        *v = if inline {
                            f64::from((payload >> (8 * i)) as u8 as i8)
                        } else {
                            read_float(&mut cur, bytes)?
                        };
                    }
                    vector_value(width, c)
                }
                None => return Ok(Decoded::Other),
            },
        };
        Ok(Decoded::Value(value))
    }

    fn reference(&self, cur: &mut Cur) -> Result<Reference, SolidError> {
        let asset = self.string(cur.u32()?)?;
        let mut prim_path = self.path(cur.u32()?)?;
        if prim_path == "/" {
            prim_path.clear();
        }
        Ok(Reference { asset, prim_path })
    }

    fn list_op<T>(
        &mut self,
        cur: &mut Cur<'a>,
        mut item: impl FnMut(&Self, &mut Cur<'a>) -> Result<T, SolidError>,
    ) -> Result<ListOp<T>, SolidError> {
        let header = cur.u8()?;
        let mut list = ListOp {
            explicit: (header & 1 != 0).then(Vec::new),
            prepended: Vec::new(),
            appended: Vec::new(),
            deleted: Vec::new(),
        };
        // Stored in this order: explicit, added, prepended, appended, deleted,
        // ordered.
        for bit in [2u8, 4, 32, 64, 8, 16] {
            if header & bit == 0 {
                continue;
            }
            let n = cur.count(4)?;
            self.charge(n as u64 * 64)?;
            let items = (0..n)
                .map(|_| item(self, cur))
                .collect::<Result<Vec<_>, _>>()?;
            match bit {
                2 => list.explicit = Some(items),
                4 | 64 => list.appended.extend(items),
                32 => list.prepended = items,
                8 => list.deleted = items,
                _ => {}
            }
        }
        Ok(list)
    }

    fn decode_array(
        &mut self,
        ty: u8,
        offset: usize,
        compressed: bool,
    ) -> Result<Decoded, SolidError> {
        let mut cur = Cur::new(self.data, offset);
        // Offset 0 is the empty array.
        let count = if offset == 0 {
            0
        } else if self.version < (0, 7) {
            if self.version < (0, 5) {
                cur.u32()?; // array rank, always 1
            }
            u64::from(cur.u32()?)
        } else {
            cur.u64()?
        };
        // Each element costs at least two bits of the file, even compressed.
        if count > (self.data.len() as u64).saturating_mul(4 * MAX_LZ4_RATIO) {
            return Err(err(format!("array of {count} exceeds the file")));
        }
        let count = count as usize;
        let element = match ty {
            TY_MATRIX4D => 128,
            TY_BOOL | TY_UCHAR => 1,
            TY_INT | TY_UINT => 8,
            TY_INT64 | TY_UINT64 => 8,
            TY_STRING | TY_TOKEN | TY_ASSET => 64,
            _ => match shape(ty) {
                Some((width, _)) => width * 8,
                None => return Ok(Decoded::Other),
            },
        };
        self.charge((count as u64).saturating_mul(element as u64))?;
        let compressed = compressed && count >= MIN_COMPRESSED_ARRAY;
        // An uncompressed array has to fit in the file.
        let fits = |cur: &Cur, item: usize| {
            if count > (cur.data.len() - cur.pos.min(cur.data.len())) / item {
                Err(err(format!("array of {count} exceeds the file")))
            } else {
                Ok(())
            }
        };
        let value = match ty {
            TY_MATRIX4D => {
                fits(&cur, 128)?;
                let matrices = (0..count).map(|_| {
                    let mut m = [[0.0; 4]; 4];
                    for v in m.iter_mut().flatten() {
                        *v = read_float(&mut cur, 8)?;
                    }
                    Ok(m)
                });
                UsdValue::Matrix4dArray(matrices.collect::<Result<_, SolidError>>()?)
            }
            TY_BOOL | TY_UCHAR => {
                fits(&cur, 1)?;
                UsdValue::IntArray(cur.bytes(count)?.iter().map(|&b| i64::from(b)).collect())
            }
            TY_INT | TY_UINT | TY_INT64 | TY_UINT64 => {
                let wide = matches!(ty, TY_INT64 | TY_UINT64);
                UsdValue::IntArray(if compressed {
                    decompress_ints(cur.sized()?, count, wide)?
                } else {
                    fits(&cur, if wide { 8 } else { 4 })?;
                    (0..count)
                        .map(|_| {
                            Ok(if wide {
                                cur.i64()?
                            } else {
                                i64::from(cur.u32()? as i32)
                            })
                        })
                        .collect::<Result<_, SolidError>>()?
                })
            }
            TY_STRING | TY_TOKEN | TY_ASSET => {
                fits(&cur, 4)?;
                let items = (0..count)
                    .map(|_| {
                        let i = cur.u32()?;
                        if ty == TY_STRING {
                            self.string(i)
                        } else {
                            self.token(u64::from(i))
                        }
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                if ty == TY_STRING {
                    UsdValue::StringArray(items)
                } else {
                    UsdValue::TokenArray(items)
                }
            }
            _ => {
                let Some((width, bytes)) = shape(ty) else {
                    return Ok(Decoded::Other);
                };
                if compressed {
                    if width != 1 {
                        return Err(err("compressed vector array"));
                    }
                    UsdValue::FloatArray(self.compressed_floats(&mut cur, count, bytes)?)
                } else {
                    fits(&cur, width * bytes)?;
                    match width {
                        1 => UsdValue::FloatArray(
                            (0..count)
                                .map(|_| read_float(&mut cur, bytes))
                                .collect::<Result<_, _>>()?,
                        ),
                        2 => UsdValue::Vec2fArray(read_tuples(&mut cur, count, bytes)?),
                        3 => UsdValue::Vec3fArray(read_tuples(&mut cur, count, bytes)?),
                        _ => UsdValue::Vec4fArray(read_tuples(&mut cur, count, bytes)?),
                    }
                }
            }
        };
        Ok(Decoded::Value(value))
    }

    /// Scalar float arrays are stored as integers, or as indexes into a table.
    fn compressed_floats(
        &mut self,
        cur: &mut Cur<'a>,
        count: usize,
        bytes: usize,
    ) -> Result<Vec<f64>, SolidError> {
        match cur.u8()? {
            b'i' => Ok(decompress_ints(cur.sized()?, count, false)?
                .into_iter()
                .map(|v| v as f64)
                .collect()),
            b't' => {
                let n = cur.u32()? as usize;
                if n > (self.data.len() - cur.pos) / bytes {
                    return Err(err("lookup table exceeds the file"));
                }
                let table = (0..n)
                    .map(|_| read_float(cur, bytes))
                    .collect::<Result<Vec<_>, _>>()?;
                decompress_ints(cur.sized()?, count, false)?
                    .into_iter()
                    .map(|i| {
                        table
                            .get(i as usize)
                            .copied()
                            .ok_or_else(|| err("lookup index out of range"))
                    })
                    .collect()
            }
            code => Err(err(format!("unknown float compression {code}"))),
        }
    }

    /// The time codes of a `timeSamples` value: a double vector or array.
    fn sample_times(&mut self, rep: u64) -> Result<Vec<f64>, SolidError> {
        if (rep >> VR_TYPE_SHIFT) & 0xFF == u64::from(TY_DOUBLE_VECTOR) {
            let mut cur = Cur::new(self.data, (rep & VR_PAYLOAD_MASK) as usize);
            let count = cur.count(8)?;
            self.charge(count as u64 * 8)?;
            return (0..count).map(|_| read_float(&mut cur, 8)).collect();
        }
        match self.decode(rep)? {
            Decoded::Value(UsdValue::FloatArray(times)) => Ok(times),
            _ => Err(err("time samples without times")),
        }
    }

    /// Every sample of a `timeSamples` value.
    fn all_samples(&mut self, rep: u64) -> Result<Vec<(f64, UsdValue)>, SolidError> {
        if (rep >> VR_TYPE_SHIFT) & 0xFF != u64::from(TY_TIME_SAMPLES) {
            return Ok(Vec::new());
        }
        let start = (rep & VR_PAYLOAD_MASK) as usize;
        let relative = |at: usize| -> Result<usize, SolidError> {
            let offset = Cur::new(self.data, at).i64()?;
            (at as i64)
                .checked_add(offset)
                .and_then(|p| usize::try_from(p).ok())
                .ok_or_else(|| err("bad time sample offset"))
        };
        let times_at = relative(start)?;
        let values_at = relative(times_at.saturating_add(8))?;
        let times_rep = Cur::new(self.data, times_at).u64()?;
        let mut cur = Cur::new(self.data, values_at);
        let count = cur.count(8)?;
        let times = self.sample_times(times_rep)?;
        if times.len() != count {
            return Err(err("time samples and times differ in number"));
        }
        let mut samples = Vec::with_capacity(count);
        for time in times {
            let rep = cur.u64()?;
            // A sample cannot itself be time-sampled.
            if let Decoded::Value(value) = self.decode(rep)? {
                samples.push((time, value));
            }
        }
        samples.sort_by(|a, b| a.0.total_cmp(&b.0));
        Ok(samples)
    }

    /// The first sample of a `timeSamples` value.
    fn first_sample(&mut self, rep: u64) -> Result<Option<UsdValue>, SolidError> {
        if (rep >> VR_TYPE_SHIFT) & 0xFF != u64::from(TY_TIME_SAMPLES) {
            return Ok(None);
        }
        // Two relative offsets lead to the times, then to the values.
        let start = (rep & VR_PAYLOAD_MASK) as usize;
        let relative = |at: usize| -> Result<usize, SolidError> {
            let offset = Cur::new(self.data, at).i64()?;
            (at as i64)
                .checked_add(offset)
                .and_then(|p| usize::try_from(p).ok())
                .ok_or_else(|| err("bad time sample offset"))
        };
        let times = relative(start)?;
        let second = times.saturating_add(8);
        let values = relative(second)?;
        let mut cur = Cur::new(self.data, values);
        if cur.u64()? == 0 {
            return Ok(None);
        }
        let first = cur.u64()?;
        // A sample cannot itself be time-sampled.
        Ok(match self.decode(first)? {
            Decoded::Value(v) => Some(v),
            _ => None,
        })
    }
}

fn read_tuples<const N: usize>(
    cur: &mut Cur,
    count: usize,
    bytes: usize,
) -> Result<Vec<[f64; N]>, SolidError> {
    (0..count)
        .map(|_| {
            let mut out = [0.0; N];
            for v in &mut out {
                *v = read_float(cur, bytes)?;
            }
            Ok(out)
        })
        .collect()
}

/// Skips a `VtDictionary`: pairs of a string index and a value written as a
/// relative offset to its representation.
fn skip_dictionary(cur: &mut Cur) -> Result<(), SolidError> {
    let n = cur.count(12)?;
    for _ in 0..n {
        cur.u32()?;
        let at = cur.pos;
        let offset = cur.i64()?;
        let next = usize::try_from((at as i64).saturating_add(offset).saturating_add(8))
            .ok()
            .filter(|&p| p > at && p <= cur.data.len())
            .ok_or_else(|| err("bad dictionary offset"))?;
        cur.pos = next;
    }
    Ok(())
}

// ── Document ──────────────────────────────────────────────────────────────────

/// A prim and the order its children are listed in.
struct Built {
    prim: Prim,
    children: Vec<String>,
    order: Vec<String>,
}

/// Parse a USDC binary buffer and return a [`UsdDoc`].
pub fn read(data: &[u8]) -> Result<UsdDoc, SolidError> {
    if data.len() < BOOTSTRAP_SIZE {
        return Err(err("file too short for bootstrap"));
    }
    if &data[..8] != MAGIC {
        return Err(err("invalid magic"));
    }
    let version = (data[9], data[10]);
    if data[8] != 0 || version.0 < 4 {
        return Err(SolidError::unsupported(format!(
            "USDC crate version {}.{}.{}",
            data[8], data[9], data[10]
        )));
    }
    let version = (data[8], version.0);

    let toc = Cur::new(data, 16).u64()?;
    let mut cur = Cur::new(
        data,
        usize::try_from(toc).map_err(|_| err("bad TOC offset"))?,
    );
    let count = cur.count(32)?;
    let mut sections = HashMap::new();
    for _ in 0..count {
        let name = cur.bytes(16)?;
        let name = name.split(|&b| b == 0).next().unwrap_or_default();
        let start = cur.u64()? as usize;
        let size = cur.u64()? as usize;
        if start.checked_add(size).is_none_or(|end| end > data.len()) {
            return Err(err("section out of bounds"));
        }
        sections.insert(String::from_utf8_lossy(name).into_owned(), start);
    }
    let section = |name: &str| {
        sections
            .get(name)
            .copied()
            .ok_or_else(|| err(format!("missing section {name}")))
    };

    let mut file = Crate {
        data,
        version,
        tokens: Vec::new(),
        strings: Vec::new(),
        paths: Vec::new(),
        budget: Cell::new(MAX_DECODED_BYTES),
    };
    file.read_tokens(section("TOKENS")?)?;
    file.read_strings(section("STRINGS")?)?;
    let fields = file.read_fields(section("FIELDS")?)?;
    let fieldsets = file.read_fieldsets(section("FIELDSETS")?)?;
    file.read_paths(section("PATHS")?)?;

    let mut cur = Cur::new(data, section("SPECS")?);
    let count = cur.u64()? as usize;
    file.charge((count as u64).saturating_mul(24))?;
    let spec_paths = file.section_ints(&mut cur, count)?;
    let spec_sets = file.section_ints(&mut cur, count)?;
    let spec_types = file.section_ints(&mut cur, count)?;

    build_doc(
        &mut file,
        &fields,
        &fieldsets,
        &spec_paths,
        &spec_sets,
        &spec_types,
    )
}

fn build_doc(
    file: &mut Crate,
    fields: &[(u32, u64)],
    fieldsets: &[u32],
    spec_paths: &[i64],
    spec_sets: &[i64],
    spec_types: &[i64],
) -> Result<UsdDoc, SolidError> {
    let mut doc = UsdDoc::new();
    let mut prims: HashMap<String, Built> = HashMap::new();
    let mut root_children: Vec<String> = Vec::new();
    let mut root_order: Vec<String> = Vec::new();
    // Properties are attached once every prim exists.
    let mut attributes: Vec<(String, Attribute)> = Vec::new();
    let mut relationships: Vec<(String, Relationship)> = Vec::new();

    for ((&path, &set), &spec_type) in spec_paths.iter().zip(spec_sets).zip(spec_types) {
        let path = file.path(path as u32)?;
        let spec_type = spec_type as u32;
        // The fields of the set, up to its terminator.
        let mut spec: Vec<(String, u64)> = Vec::new();
        for &field in fieldsets.iter().skip(set as u32 as usize) {
            if field == u32::MAX {
                break;
            }
            let &(name, rep) = fields
                .get(field as usize)
                .ok_or_else(|| err("field index out of range"))?;
            spec.push((file.token(u64::from(name))?, rep));
        }
        file.charge(spec.len() as u64 * 64)?;

        match spec_type {
            SPEC_PSEUDO_ROOT => {
                for (key, rep) in spec {
                    match (key.as_str(), file.decode(rep)?) {
                        ("upAxis", Decoded::Value(UsdValue::Token(v))) => {
                            doc.meta.up_axis = Some(v)
                        }
                        ("defaultPrim", Decoded::Value(UsdValue::Token(v))) => {
                            doc.meta.default_prim = Some(v)
                        }
                        ("documentation", Decoded::Value(UsdValue::String(v))) => {
                            doc.meta.doc = Some(v)
                        }
                        ("metersPerUnit", Decoded::Value(UsdValue::Float(v))) => {
                            doc.meta.meters_per_unit = Some(v)
                        }
                        ("timeCodesPerSecond", Decoded::Value(UsdValue::Float(v))) => {
                            doc.meta.time_codes_per_second = Some(v)
                        }
                        ("framesPerSecond", Decoded::Value(UsdValue::Float(v))) => {
                            doc.meta.time_codes_per_second =
                                doc.meta.time_codes_per_second.or(Some(v))
                        }
                        ("subLayers", Decoded::Tokens(v)) => doc.meta.sub_layers = v,
                        ("primChildren", Decoded::Tokens(v)) => root_order = v,
                        _ => {}
                    }
                }
            }
            SPEC_PRIM => {
                let Some((parent, name)) = path.rsplit_once('/') else {
                    continue;
                };
                // Prims inside variants are not composed.
                if path.contains('{') {
                    continue;
                }
                if path.matches('/').count() > MAX_PRIM_DEPTH {
                    return Err(err(format!(
                        "prims nest deeper than {MAX_PRIM_DEPTH} levels"
                    )));
                }
                let mut built = Built {
                    prim: Prim::new(Specifier::Over, "", name),
                    children: Vec::new(),
                    order: Vec::new(),
                };
                for (key, rep) in spec {
                    let meta = &mut built.prim.composition;
                    match key.as_str() {
                        "specifier" => {
                            if let Decoded::Specifier(s) = file.decode(rep)? {
                                built.prim.specifier = s;
                            }
                        }
                        "typeName" => {
                            if let Decoded::Value(UsdValue::Token(t)) = file.decode(rep)? {
                                built.prim.type_name = t;
                            }
                        }
                        "references" => {
                            if let Decoded::References(list) = file.decode(rep)? {
                                meta.references = list;
                            }
                        }
                        "payload" => {
                            if let Decoded::References(list) = file.decode(rep)? {
                                meta.payloads = list;
                            }
                        }
                        "inheritPaths" => {
                            if let Decoded::Paths(list) = file.decode(rep)? {
                                meta.inherits = list;
                            }
                        }
                        "active" => {
                            if let Decoded::Value(UsdValue::Bool(v)) = file.decode(rep)? {
                                meta.active = Some(v);
                            }
                        }
                        "instanceable" => {
                            if let Decoded::Value(UsdValue::Bool(v)) = file.decode(rep)? {
                                meta.instanceable = Some(v);
                            }
                        }
                        "variantSetNames" => meta.unsupported.push("variantSets".into()),
                        "specializes" => meta.unsupported.push("specializes".into()),
                        "primChildren" => {
                            if let Decoded::Tokens(v) = file.decode(rep)? {
                                built.order = v;
                            }
                        }
                        _ => {}
                    }
                }
                let parent = if parent.is_empty() {
                    &mut root_children
                } else {
                    // Paths are stored parents first.
                    match prims.get_mut(parent) {
                        Some(p) => &mut p.children,
                        None => continue,
                    }
                };
                parent.push(path.clone());
                prims.insert(path, built);
            }
            SPEC_ATTRIBUTE => {
                let Some((prim, name)) = path.rsplit_once('.') else {
                    continue;
                };
                let mut attr = Attribute {
                    name: name.to_string(),
                    type_name: String::new(),
                    value: None,
                    uniform: false,
                    samples: Vec::new(),
                };
                let mut samples = None;
                let mut connections = Vec::new();
                for (key, rep) in spec {
                    match key.as_str() {
                        "typeName" => {
                            if let Decoded::Value(UsdValue::Token(t)) = file.decode(rep)? {
                                attr.type_name = t;
                            }
                        }
                        "variability" => attr.uniform = rep & VR_PAYLOAD_MASK == 1,
                        "interpolation" => {
                            if let Decoded::Value(v) = file.decode(rep)? {
                                attributes.push((
                                    prim.to_string(),
                                    Attribute::new(format!("{name}:interpolation"), "token", v),
                                ));
                            }
                        }
                        "default" => {
                            if let Decoded::Value(v) = file.decode(rep)? {
                                attr.value = Some(v);
                            }
                        }
                        "timeSamples" => samples = Some(rep),
                        "elementSize" => {
                            if let Decoded::Value(v) = file.decode(rep)? {
                                attributes.push((
                                    prim.to_string(),
                                    Attribute::new(format!("{name}:elementSize"), "int", v),
                                ));
                            }
                        }
                        "connectionPaths" => {
                            if let Decoded::Paths(list) = file.decode(rep)? {
                                connections = list_items(list);
                            }
                        }
                        _ => {}
                    }
                }
                if let Some(rep) = samples.filter(|_| crate::document::is_sampled(name)) {
                    attr.samples = file.all_samples(rep)?;
                }
                if attr.value.is_none() {
                    if let Some(rep) = samples {
                        attr.value = file.first_sample(rep)?;
                    }
                }
                if !connections.is_empty() {
                    relationships.push((
                        prim.to_string(),
                        Relationship::new(format!("{name}.connect"), connections),
                    ));
                }
                attributes.push((prim.to_string(), attr));
            }
            SPEC_RELATIONSHIP => {
                let Some((prim, name)) = path.rsplit_once('.') else {
                    continue;
                };
                let mut targets = Vec::new();
                for (key, rep) in spec {
                    if key == "targetPaths" {
                        if let Decoded::Paths(list) = file.decode(rep)? {
                            targets = list_items(list);
                        }
                    }
                }
                relationships.push((prim.to_string(), Relationship::new(name, targets)));
            }
            _ => {}
        }
    }

    for (path, attr) in attributes {
        if let Some(built) = prims.get_mut(&path) {
            built.prim.attributes.push(attr);
        }
    }
    for (path, rel) in relationships {
        if let Some(built) = prims.get_mut(&path) {
            built.prim.relationships.push(rel);
        }
    }

    doc.root_prims = assemble(&mut prims, root_children, &root_order);
    Ok(doc)
}

fn list_items(list: ListOp<String>) -> Vec<String> {
    match list.explicit {
        Some(items) => items,
        None => list.prepended.into_iter().chain(list.appended).collect(),
    }
}

/// Builds the prim tree below `paths`, in `order` (the source's child order).
/// Depth is bounded by [`MAX_PRIM_DEPTH`].
fn assemble(prims: &mut HashMap<String, Built>, paths: Vec<String>, order: &[String]) -> Vec<Prim> {
    let mut children: Vec<Prim> = paths
        .into_iter()
        .filter_map(|path| {
            let mut built = prims.remove(&path)?;
            built.prim.children = assemble(prims, built.children, &built.order);
            Some(built.prim)
        })
        .collect();
    let rank: HashMap<&str, usize> = order
        .iter()
        .enumerate()
        .map(|(i, n)| (n.as_str(), i))
        .collect();
    children.sort_by_key(|p| rank.get(p.name.as_str()).copied().unwrap_or(usize::MAX));
    children
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_and_chunked_blocks_decode() {
        let data: Vec<u8> = (0..10_000u32)
            .flat_map(|i| (i * 7 % 251).to_le_bytes())
            .collect();
        let mut single = vec![0u8];
        single.extend_from_slice(&lz4_flex::block::compress(&data));
        assert_eq!(tf_fast_decompress(&single, data.len()).unwrap(), data);

        let (a, b) = data.split_at(17_000);
        let mut chunked = vec![2u8];
        for part in [a, b] {
            let block = lz4_flex::block::compress(part);
            chunked.extend_from_slice(&(block.len() as u32).to_le_bytes());
            chunked.extend_from_slice(&block);
        }
        assert_eq!(tf_fast_decompress(&chunked, data.len()).unwrap(), data);
        // More output than allowed is an error, not a truncation.
        assert!(tf_fast_decompress(&chunked, data.len() - 1).is_err());
        assert!(tf_fast_decompress(&[0, 1, 2], usize::MAX / 2).is_err());
    }

    /// Integers coded by hand: common delta 1, then each width.
    #[test]
    fn integer_compression_decodes_every_width() {
        for wide in [false, true] {
            let deltas: [i64; 5] = [1, 1, -3, 1000, 100_000];
            let codes: [u8; 5] = [0, 0, 1, 2, 3];
            let width = if wide { 8 } else { 4 };
            let mut raw = 1i64.to_le_bytes()[..width].to_vec();
            raw.extend([
                codes[0] | codes[1] << 2 | codes[2] << 4 | codes[3] << 6,
                codes[4],
            ]);
            for (d, c) in deltas.iter().zip(codes) {
                if c != 0 {
                    raw.extend_from_slice(&d.to_le_bytes()[..(width / 4) << (c - 1)]);
                }
            }
            let mut src = vec![0u8];
            src.extend_from_slice(&lz4_flex::block::compress(&raw));
            let values = decompress_ints(&src, 5, wide).unwrap();
            // Both widths accumulate the same deltas.
            assert_eq!(values, [1, 2, -1, 999, 100_999], "wide {wide}");
        }
    }

    fn block(data: &[u8]) -> Vec<u8> {
        let mut out = vec![0u8];
        out.extend_from_slice(&lz4_flex::block::compress(data));
        let mut sized = (out.len() as u64).to_le_bytes().to_vec();
        sized.extend(out);
        sized
    }

    /// Integer compression with every delta written in full.
    fn ints(values: &[i32]) -> Vec<u8> {
        let mut raw = 0i32.to_le_bytes().to_vec();
        raw.extend(std::iter::repeat_n(0xff, values.len().div_ceil(4)));
        let mut prev = 0;
        for &v in values {
            raw.extend((v - prev).to_le_bytes());
            prev = v;
        }
        block(&raw)
    }

    /// A crate holding `/T`, a mesh of six triangles over one quad.
    fn one_mesh_crate() -> Vec<u8> {
        let tokens = [
            "",
            "T",
            "points",
            "faceVertexCounts",
            "faceVertexIndices",
            "specifier",
            "typeName",
            "Mesh",
            "default",
            "defaultPrim",
        ];
        let token = |name: &str| tokens.iter().position(|t| *t == name).unwrap() as i32;
        let mut file = vec![0u8; BOOTSTRAP_SIZE];
        file[..8].copy_from_slice(MAGIC);
        file[9] = 9;

        // Array values.
        let points = file.len() as u64;
        file.extend(4u64.to_le_bytes());
        for v in [0.0f32, 0., 0., 1., 0., 0., 1., 1., 0., 0., 1., 0.] {
            file.extend(v.to_le_bytes());
        }
        let counts = file.len() as u64;
        file.extend(6u64.to_le_bytes());
        for _ in 0..6 {
            file.extend(3i32.to_le_bytes());
        }
        let indices = file.len() as u64;
        let corners: Vec<i32> = [0, 1, 2, 0, 2, 3].repeat(3);
        file.extend((corners.len() as u64).to_le_bytes());
        file.extend(ints(&corners));

        let rep = |ty: u8, flags: u64, payload: u64| flags | u64::from(ty) << 48 | payload;
        let inline = |ty: u8, name: &str| rep(ty, VR_IS_INLINED, token(name) as u64);
        let fields: [(&str, u64); 6] = [
            ("defaultPrim", inline(TY_TOKEN, "T")),
            ("specifier", rep(42, VR_IS_INLINED, 0)),
            ("typeName", inline(TY_TOKEN, "Mesh")),
            ("default", rep(24, VR_IS_ARRAY, points)),
            ("default", rep(TY_INT, VR_IS_ARRAY, counts)),
            (
                "default",
                rep(TY_INT, VR_IS_ARRAY | VR_IS_COMPRESSED, indices),
            ),
        ];
        let fieldsets = [0, -1, 1, 2, -1, 3, -1, 4, -1, 5, -1];

        let mut sections: Vec<(&str, u64, u64)> = Vec::new();
        let mut section = |file: &mut Vec<u8>, name: &'static str, data: Vec<u8>| {
            sections.push((name, file.len() as u64, data.len() as u64));
            file.extend(data);
        };

        let raw: Vec<u8> = tokens.iter().flat_map(|t| t.bytes().chain([0])).collect();
        let mut data = (tokens.len() as u64).to_le_bytes().to_vec();
        data.extend((raw.len() as u64).to_le_bytes());
        data.extend(block(&raw));
        section(&mut file, "TOKENS", data);
        section(&mut file, "STRINGS", 0u64.to_le_bytes().to_vec());

        let mut data = (fields.len() as u64).to_le_bytes().to_vec();
        data.extend(ints(&fields.map(|f| token(f.0))));
        let reps: Vec<u8> = fields.iter().flat_map(|f| f.1.to_le_bytes()).collect();
        data.extend(block(&reps));
        section(&mut file, "FIELDS", data);

        let mut data = (fieldsets.len() as u64).to_le_bytes().to_vec();
        data.extend(ints(&fieldsets));
        section(&mut file, "FIELDSETS", data);

        // `/`, `/T` and three properties of `/T`.
        let mut data = 5u64.to_le_bytes().to_vec();
        data.extend(5u64.to_le_bytes());
        data.extend(ints(&[0, 1, 2, 3, 4]));
        data.extend(ints(&[
            0,
            token("T"),
            -token("points"),
            -token("faceVertexCounts"),
            -token("faceVertexIndices"),
        ]));
        data.extend(ints(&[-1, -1, 0, 0, -2]));
        section(&mut file, "PATHS", data);

        let mut data = 5u64.to_le_bytes().to_vec();
        data.extend(ints(&[0, 1, 2, 3, 4]));
        data.extend(ints(&[0, 2, 5, 7, 9]));
        data.extend(ints(&[7, 6, 1, 1, 1]));
        section(&mut file, "SPECS", data);

        let toc = file.len() as u64;
        file[16..24].copy_from_slice(&toc.to_le_bytes());
        file.extend((sections.len() as u64).to_le_bytes());
        for (name, start, size) in sections {
            let mut fixed = [0u8; 16];
            fixed[..name.len()].copy_from_slice(name.as_bytes());
            file.extend(fixed);
            file.extend(start.to_le_bytes());
            file.extend(size.to_le_bytes());
        }
        file
    }

    #[test]
    fn a_small_crate_reads_and_every_truncation_is_an_error() {
        let file = one_mesh_crate();
        let doc = read(&file).unwrap();
        assert_eq!(doc.meta.default_prim.as_deref(), Some("T"));
        let mesh = doc.root_prim("T").unwrap();
        assert_eq!(mesh.type_name, "Mesh");
        assert_eq!(mesh.specifier, Specifier::Def);
        let value = |name: &str| mesh.attr(name).unwrap().value.clone().unwrap();
        assert!(matches!(value("points"), UsdValue::Vec3fArray(p) if p[2] == [1.0, 1.0, 0.0]));
        assert_eq!(
            value("faceVertexIndices"),
            UsdValue::IntArray([0, 1, 2, 0, 2, 3].repeat(3))
        );
        for end in 0..file.len() {
            assert!(read(&file[..end]).is_err(), "cut at {end}");
        }
        // Flipping any byte must not panic.
        for at in 0..file.len() {
            for bit in [1u8, 0x80, 0xff] {
                let mut damaged = file.clone();
                damaged[at] ^= bit;
                let _ = read(&damaged);
            }
        }
    }

    #[test]
    fn damaged_files_are_errors_not_panics() {
        let mut file = b"PXR-USDC\0\x09\0".to_vec();
        file.resize(BOOTSTRAP_SIZE, 0);
        for toc in [0u64, 88, u64::MAX] {
            file[16..24].copy_from_slice(&toc.to_le_bytes());
            assert!(read(&file).is_err());
        }
        assert!(read(b"PXR-USDC").is_err());
    }
}
