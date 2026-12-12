//! Binary property lists (bplist00), which the iPhone's requests and the
//! receiver's answers carry: the types CarPlay uses, read and written.
//!
//! The format: "bplist00", the objects one after another, a table of their
//! offsets, and a 32-byte trailer giving the sizes of offsets and of object
//! references, the number of objects, the top object and the table's offset.
//! Each object starts with a marker byte: its type in the high four bits,
//! its length (or, for numbers, the log2 of its size) in the low four, a
//! length of 15 or more following as an integer object.

use std::fmt;

const MAGIC: &[u8] = b"bplist00";
const TRAILER: usize = 32;
/// Arrays and dictionaries nested deeper are refused, as a loop would be.
const MAX_DEPTH: usize = 32;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Bool(bool),
    /// Signed or unsigned 64-bit values alike.
    Integer(i128),
    /// Dates too, as seconds from 2001.
    Real(f64),
    String(String),
    Data(Vec<u8>),
    /// Sets too.
    Array(Vec<Value>),
    /// In the order written.
    Dict(Vec<(String, Value)>),
}

impl Value {
    /// A dictionary's value for `key`.
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Dict(entries) => entries
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value),
            _ => None,
        }
    }

    pub fn integer(&self) -> Option<i128> {
        match self {
            Value::Integer(n) => Some(*n),
            _ => None,
        }
    }

    /// An integer or a real, as a real.
    pub fn number(&self) -> Option<f64> {
        match self {
            Value::Integer(n) => Some(*n as f64),
            Value::Real(x) => Some(*x),
            _ => None,
        }
    }

    pub fn text(&self) -> Option<&str> {
        match self {
            Value::String(text) => Some(text),
            _ => None,
        }
    }

    pub fn array(&self) -> Option<&[Value]> {
        match self {
            Value::Array(items) => Some(items),
            _ => None,
        }
    }
}

/// A dictionary of `entries`, in their order.
pub fn dict<'a>(entries: impl IntoIterator<Item = (&'a str, Value)>) -> Value {
    Value::Dict(
        entries
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect(),
    )
}

macro_rules! integers {
    ($($kind:ty),*) => {$(
        impl From<$kind> for Value {
            fn from(n: $kind) -> Self {
                Value::Integer(n.into())
            }
        }
    )*};
}
integers!(i32, i64, u16, u32, u64, i128);

impl From<bool> for Value {
    fn from(b: bool) -> Self {
        Value::Bool(b)
    }
}

impl From<&str> for Value {
    fn from(text: &str) -> Self {
        Value::String(text.into())
    }
}

impl From<String> for Value {
    fn from(text: String) -> Self {
        Value::String(text)
    }
}

impl From<Vec<Value>> for Value {
    fn from(items: Vec<Value>) -> Self {
        Value::Array(items)
    }
}

/// As the log shows it: JSON's shape, with data in hex, cut after 64 bytes.
impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Bool(b) => write!(f, "{b}"),
            Value::Integer(n) => write!(f, "{n}"),
            Value::Real(x) => write!(f, "{x}"),
            Value::String(text) => write!(f, "{text:?}"),
            Value::Data(bytes) => {
                write!(f, "<")?;
                for byte in bytes.iter().take(64) {
                    write!(f, "{byte:02x}")?;
                }
                if bytes.len() > 64 {
                    write!(f, "... {} bytes", bytes.len())?;
                }
                write!(f, ">")
            }
            Value::Array(items) => {
                write!(f, "[")?;
                for (at, item) in items.iter().enumerate() {
                    if at > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{item}")?;
                }
                write!(f, "]")
            }
            Value::Dict(entries) => {
                write!(f, "{{")?;
                for (at, (key, value)) in entries.iter().enumerate() {
                    if at > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{key:?}: {value}")?;
                }
                write!(f, "}}")
            }
        }
    }
}

/// A big-endian number of up to eight bytes.
fn be(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0, |n, byte| n << 8 | u64::from(*byte))
}

pub fn decode(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() < MAGIC.len() + TRAILER || !bytes.starts_with(MAGIC) {
        return Err("not a binary property list".into());
    }
    let trailer = &bytes[bytes.len() - TRAILER..];
    let reader = Reader {
        bytes,
        offset_size: usize::from(trailer[6]),
        reference_size: usize::from(trailer[7]),
        count: be(&trailer[8..16]),
        table: usize::try_from(be(&trailer[24..32])).map_err(|e| e.to_string())?,
    };
    if !(1..=8).contains(&reader.offset_size) || !(1..=8).contains(&reader.reference_size) {
        return Err("a property list's trailer out of range".into());
    }
    reader.object(be(&trailer[16..24]), 0)
}

struct Reader<'a> {
    bytes: &'a [u8],
    offset_size: usize,
    reference_size: usize,
    count: u64,
    table: usize,
}

impl Reader<'_> {
    fn slice(&self, at: usize, length: usize) -> Result<&[u8], String> {
        at.checked_add(length)
            .and_then(|end| self.bytes.get(at..end))
            .ok_or_else(|| "a property list cut short".into())
    }

    /// Where object `index` starts.
    fn offset(&self, index: u64) -> Result<usize, String> {
        if index >= self.count {
            return Err(format!("object {index} of {}", self.count));
        }
        let at = usize::try_from(index)
            .ok()
            .and_then(|index| index.checked_mul(self.offset_size))
            .and_then(|from| from.checked_add(self.table))
            .ok_or("an object's offset out of range")?;
        usize::try_from(be(self.slice(at, self.offset_size)?)).map_err(|e| e.to_string())
    }

    /// An object's length, from its marker's low four bits, and where its
    /// contents start.
    fn length(&self, at: usize, low: u8) -> Result<(usize, usize), String> {
        if low != 0x0F {
            return Ok((usize::from(low), at + 1));
        }
        let marker = *self.bytes.get(at + 1).ok_or("a property list cut short")?;
        let size = 1usize << (marker & 0x0F);
        if marker >> 4 != 1 || size > 8 {
            return Err(format!("a length marked 0x{marker:02x}"));
        }
        let length = usize::try_from(be(self.slice(at + 2, size)?)).map_err(|e| e.to_string())?;
        Ok((length, at + 2 + size))
    }

    /// The `count` object references at `at`.
    fn references(&self, at: usize, count: usize) -> Result<Vec<u64>, String> {
        let size = count
            .checked_mul(self.reference_size)
            .ok_or("too many references")?;
        Ok(self
            .slice(at, size)?
            .chunks(self.reference_size)
            .map(be)
            .collect())
    }

    fn object(&self, index: u64, depth: usize) -> Result<Value, String> {
        if depth > MAX_DEPTH {
            return Err("a property list nested too deep".into());
        }
        let at = self.offset(index)?;
        let marker = *self.bytes.get(at).ok_or("a property list cut short")?;
        let low = marker & 0x0F;
        match marker >> 4 {
            0x0 if marker == 0x08 => Ok(Value::Bool(false)),
            0x0 if marker == 0x09 => Ok(Value::Bool(true)),
            0x1 if low <= 4 => {
                let data = self.slice(at + 1, 1 << low)?;
                Ok(Value::Integer(match data.len() {
                    // Eight bytes are signed; fewer are not.
                    8 => i64::from_be_bytes(data.try_into().unwrap()).into(),
                    16 => i128::from_be_bytes(data.try_into().unwrap()),
                    _ => be(data).into(),
                }))
            }
            0x2 if low == 2 => {
                let data = self.slice(at + 1, 4)?;
                Ok(Value::Real(
                    f32::from_be_bytes(data.try_into().unwrap()).into(),
                ))
            }
            0x2 if low == 3 => {
                let data = self.slice(at + 1, 8)?;
                Ok(Value::Real(f64::from_be_bytes(data.try_into().unwrap())))
            }
            // A date.
            0x3 if marker == 0x33 => {
                let data = self.slice(at + 1, 8)?;
                Ok(Value::Real(f64::from_be_bytes(data.try_into().unwrap())))
            }
            0x4 => {
                let (length, start) = self.length(at, low)?;
                Ok(Value::Data(self.slice(start, length)?.to_vec()))
            }
            0x5 => {
                let (length, start) = self.length(at, low)?;
                let text = self.slice(start, length)?;
                Ok(Value::String(String::from_utf8_lossy(text).into_owned()))
            }
            0x6 => {
                let (length, start) = self.length(at, low)?;
                let size = length.checked_mul(2).ok_or("a string too long")?;
                let units: Vec<u16> = self
                    .slice(start, size)?
                    .chunks(2)
                    .map(|unit| u16::from_be_bytes([unit[0], unit[1]]))
                    .collect();
                Ok(Value::String(String::from_utf16_lossy(&units)))
            }
            // A UID.
            0x8 if low < 8 => Ok(Value::Integer(
                be(self.slice(at + 1, usize::from(low) + 1)?).into(),
            )),
            0xA | 0xC => {
                let (length, start) = self.length(at, low)?;
                let items = self
                    .references(start, length)?
                    .into_iter()
                    .map(|item| self.object(item, depth + 1))
                    .collect::<Result<_, _>>()?;
                Ok(Value::Array(items))
            }
            0xD => {
                let (length, start) = self.length(at, low)?;
                let keys = self.references(start, length)?;
                let after = length
                    .checked_mul(self.reference_size)
                    .and_then(|size| start.checked_add(size))
                    .ok_or("a dictionary too long")?;
                let values = self.references(after, length)?;
                let mut entries = Vec::with_capacity(length);
                for (key, value) in keys.into_iter().zip(values) {
                    let Value::String(key) = self.object(key, depth + 1)? else {
                        return Err("a dictionary key that is not a string".into());
                    };
                    entries.push((key, self.object(value, depth + 1)?));
                }
                Ok(Value::Dict(entries))
            }
            _ => Err(format!("an object marked 0x{marker:02x}")),
        }
    }
}

/// An object to write: a value, a dictionary's key, or an array's or a
/// dictionary's references to the objects it holds.
enum Object<'a> {
    Leaf(&'a Value),
    Key(&'a str),
    Array(Vec<usize>),
    Dict(Vec<usize>, Vec<usize>),
}

/// Lists `value` and all it holds, each once; returns its index.
fn flatten<'a>(value: &'a Value, objects: &mut Vec<Object<'a>>) -> usize {
    let index = objects.len();
    match value {
        Value::Array(items) => {
            objects.push(Object::Array(Vec::new()));
            let items = items.iter().map(|item| flatten(item, objects)).collect();
            objects[index] = Object::Array(items);
        }
        Value::Dict(entries) => {
            objects.push(Object::Dict(Vec::new(), Vec::new()));
            let keys = entries
                .iter()
                .map(|(key, _)| {
                    objects.push(Object::Key(key));
                    objects.len() - 1
                })
                .collect();
            let values = entries
                .iter()
                .map(|(_, value)| flatten(value, objects))
                .collect();
            objects[index] = Object::Dict(keys, values);
        }
        leaf => objects.push(Object::Leaf(leaf)),
    }
    index
}

/// The bytes needed for numbers up to `n`.
fn size_for(n: u64) -> usize {
    match n {
        0..=0xFF => 1,
        0x100..=0xFFFF => 2,
        0x1_0000..=0xFFFF_FFFF => 4,
        _ => 8,
    }
}

fn write_integer(bytes: &mut Vec<u8>, n: i128) {
    match n {
        0..=0xFF => bytes.extend([0x10, n as u8]),
        0x100..=0xFFFF => {
            bytes.push(0x11);
            bytes.extend((n as u16).to_be_bytes());
        }
        0x1_0000..=0xFFFF_FFFF => {
            bytes.push(0x12);
            bytes.extend((n as u32).to_be_bytes());
        }
        _ if i64::try_from(n).is_ok() => {
            bytes.push(0x13);
            bytes.extend((n as i64).to_be_bytes());
        }
        // Unsigned 64-bit values past i64's: sixteen bytes.
        _ => {
            bytes.push(0x14);
            bytes.extend(n.to_be_bytes());
        }
    }
}

fn write_marker(bytes: &mut Vec<u8>, kind: u8, length: usize) {
    if length < 0x0F {
        bytes.push(kind << 4 | length as u8);
    } else {
        bytes.push(kind << 4 | 0x0F);
        write_integer(bytes, length as i128);
    }
}

fn write_string(bytes: &mut Vec<u8>, text: &str) {
    if text.is_ascii() {
        write_marker(bytes, 0x5, text.len());
        bytes.extend_from_slice(text.as_bytes());
    } else {
        let units: Vec<u16> = text.encode_utf16().collect();
        write_marker(bytes, 0x6, units.len());
        for unit in units {
            bytes.extend(unit.to_be_bytes());
        }
    }
}

pub fn encode(value: &Value) -> Vec<u8> {
    let mut objects = Vec::new();
    flatten(value, &mut objects);
    let reference_size = size_for(objects.len() as u64 - 1);
    let mut bytes = MAGIC.to_vec();
    let mut offsets = Vec::with_capacity(objects.len());
    let reference = |bytes: &mut Vec<u8>, index: &usize| {
        bytes.extend_from_slice(&(*index as u64).to_be_bytes()[8 - reference_size..]);
    };
    for object in &objects {
        offsets.push(bytes.len() as u64);
        match object {
            Object::Leaf(Value::Bool(b)) => bytes.push(0x08 | u8::from(*b)),
            Object::Leaf(Value::Integer(n)) => write_integer(&mut bytes, *n),
            Object::Leaf(Value::Real(x)) => {
                bytes.push(0x23);
                bytes.extend(x.to_be_bytes());
            }
            Object::Leaf(Value::String(text)) => write_string(&mut bytes, text),
            Object::Key(text) => write_string(&mut bytes, text),
            Object::Leaf(Value::Data(data)) => {
                write_marker(&mut bytes, 0x4, data.len());
                bytes.extend_from_slice(data);
            }
            Object::Array(items) => {
                write_marker(&mut bytes, 0xA, items.len());
                items.iter().for_each(|item| reference(&mut bytes, item));
            }
            Object::Dict(keys, values) => {
                write_marker(&mut bytes, 0xD, keys.len());
                keys.iter().for_each(|key| reference(&mut bytes, key));
                values.iter().for_each(|value| reference(&mut bytes, value));
            }
            Object::Leaf(Value::Array(_) | Value::Dict(_)) => unreachable!("flattened"),
        }
    }
    let table = bytes.len() as u64;
    let offset_size = size_for(table);
    for offset in offsets {
        bytes.extend_from_slice(&offset.to_be_bytes()[8 - offset_size..]);
    }
    bytes.extend([0; 6]);
    bytes.extend([offset_size as u8, reference_size as u8]);
    bytes.extend((objects.len() as u64).to_be_bytes());
    // The top object is the first.
    bytes.extend(0u64.to_be_bytes());
    bytes.extend(table.to_be_bytes());
    bytes
}
