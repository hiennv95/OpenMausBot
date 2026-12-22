//! The few tar (POSIX ustar, with a PAX `path` for long names) entries a backup holds: directories and regular files.
use std::io::{self, Read, Write};

const BLOCK: usize = 512;

fn octal(field: &mut [u8], value: u64) {
    let text = format!("{value:0width$o}", width = field.len() - 1);
    field[..text.len()].copy_from_slice(text.as_bytes());
}

fn header(name: &str, kind: u8, size: u64, mode: u32) -> io::Result<[u8; BLOCK]> {
    let mut block = [0u8; BLOCK];
    let bytes = name.as_bytes();
    let (prefix, base) = if bytes.len() <= 100 {
        (&bytes[..0], bytes)
    } else {
        let split = bytes
            .iter()
            .enumerate()
            .filter(|(at, byte)| **byte == b'/' && *at <= 155 && bytes.len() - at - 1 <= 100)
            .map(|(at, _)| at)
            .next_back()
            .ok_or_else(|| io::Error::other("tar name needs a PAX header"))?;
        (&bytes[..split], &bytes[split + 1..])
    };
    block[..base.len()].copy_from_slice(base);
    octal(&mut block[100..108], u64::from(mode));
    octal(&mut block[108..116], 0);
    octal(&mut block[116..124], 0);
    if size >= 1 << 33 {
        block[124] = 0x80;
        block[128..136].copy_from_slice(&size.to_be_bytes());
    } else {
        octal(&mut block[124..136], size);
    }
    octal(&mut block[136..148], 0);
    block[148..156].fill(b' ');
    block[156] = kind;
    block[257..263].copy_from_slice(b"ustar\0");
    block[263..265].copy_from_slice(b"00");
    block[345..345 + prefix.len()].copy_from_slice(prefix);
    let sum: u32 = block.iter().map(|byte| u32::from(*byte)).sum();
    let text = format!("{sum:06o}\0 ");
    block[148..156].copy_from_slice(text.as_bytes());
    Ok(block)
}

pub struct Writer<W: Write> {
    out: W,
}

impl<W: Write> Writer<W> {
    pub fn new(out: W) -> Self {
        Self { out }
    }

    fn pad(&mut self, size: u64) -> io::Result<()> {
        let rest = (size % BLOCK as u64) as usize;
        if rest > 0 {
            self.out.write_all(&[0u8; BLOCK][..BLOCK - rest])?;
        }
        Ok(())
    }

    fn start(&mut self, name: &str, kind: u8, size: u64, mode: u32) -> io::Result<()> {
        match header(name, kind, size, mode) {
            Ok(block) => self.out.write_all(&block),
            Err(_) => {
                let record = format!("path={name}\n");
                let mut length = record.len() + 2;
                while length.to_string().len() + 1 + record.len() != length {
                    length = length.to_string().len() + 1 + record.len();
                }
                let body = format!("{length} {record}");
                self.out
                    .write_all(&header("PaxHeader", b'x', body.len() as u64, 0o644)?)?;
                self.out.write_all(body.as_bytes())?;
                self.pad(body.len() as u64)?;
                let short: String = name.chars().take(50).collect();
                self.out.write_all(&header(&short, kind, size, mode)?)
            }
        }
    }

    pub fn directory(&mut self, name: &str, mode: u32) -> io::Result<()> {
        self.start(&format!("{name}/"), b'5', 0, mode)
    }

    pub fn file(
        &mut self,
        name: &str,
        mode: u32,
        size: u64,
        mut body: impl Read,
    ) -> io::Result<()> {
        self.start(name, b'0', size, mode)?;
        let copied = io::copy(&mut body.by_ref().take(size), &mut self.out)?;
        if copied != size {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "a file shrank while archived",
            ));
        }
        self.pad(size)
    }

    pub fn finish(mut self) -> io::Result<W> {
        self.out.write_all(&[0u8; 2 * BLOCK])?;
        Ok(self.out)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    File,
    Directory,
    /// A link, device, FIFO or any type a backup never holds.
    Other,
}

#[derive(Clone)]
pub struct Entry {
    pub name: String,
    pub kind: Kind,
    pub size: u64,
    pub offset: u64,
}

fn invalid(text: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, text.to_owned())
}

fn field_number(field: &[u8]) -> io::Result<u64> {
    if field[0] & 0x80 != 0 {
        let mut value = u64::from(field[0] & 0x7f);
        for byte in &field[1..] {
            value = value.checked_mul(256).ok_or_else(|| invalid("size"))? + u64::from(*byte);
        }
        return Ok(value);
    }
    let text: String = field
        .iter()
        .take_while(|b| **b != 0)
        .map(|b| *b as char)
        .collect();
    u64::from_str_radix(text.trim(), 8).map_err(|_| invalid("number"))
}

fn text_field(field: &[u8]) -> String {
    String::from_utf8_lossy(&field[..field.iter().position(|b| *b == 0).unwrap_or(field.len())])
        .into_owned()
}

fn pax_path(body: &[u8]) -> (Option<String>, Option<u64>) {
    let (mut path, mut size) = (None, None);
    let mut rest = body;
    while let Some(space) = rest.iter().position(|b| *b == b' ') {
        let Ok(length) = std::str::from_utf8(&rest[..space])
            .unwrap_or("")
            .parse::<usize>()
        else {
            break;
        };
        if length <= space + 1 || length > rest.len() {
            break;
        }
        let record = String::from_utf8_lossy(&rest[space + 1..length - 1]).into_owned();
        match record.split_once('=') {
            Some(("path", value)) => path = Some(value.to_owned()),
            Some(("size", value)) => size = value.parse().ok(),
            _ => {}
        }
        rest = &rest[length..];
    }
    (path, size)
}

/// Every entry of an uncompressed tar, with where its data starts. Reads headers and skips data, so memory stays small.
/// A header that is not valid, or a tar cut short, is an `InvalidData` error. It stops at the first entry past `most`.
pub fn read_entries(path: &std::path::Path, most: usize) -> io::Result<Vec<Entry>> {
    use std::io::{Seek, SeekFrom};
    let mut file = std::fs::File::open(path)?;
    let length = file.metadata()?.len();
    let mut entries = Vec::new();
    let (mut long_name, mut pax_name, mut pax_size): (Option<String>, Option<String>, Option<u64>) =
        (None, None, None);
    let mut at = 0u64;
    loop {
        let mut block = [0u8; BLOCK];
        if at + BLOCK as u64 > length {
            return Ok(entries);
        }
        file.read_exact(&mut block)?;
        at += BLOCK as u64;
        if block.iter().all(|b| *b == 0) {
            return Ok(entries);
        }
        let stored = field_number(&block[148..156])?;
        let sum: u64 = block
            .iter()
            .enumerate()
            .map(|(i, b)| u64::from(if (148..156).contains(&i) { b' ' } else { *b }))
            .sum();
        if stored != sum {
            return Err(invalid("checksum"));
        }
        let size = pax_size
            .take()
            .map_or_else(|| field_number(&block[124..136]), Ok)?;
        let kind = block[156];
        let end = size
            .checked_next_multiple_of(BLOCK as u64)
            .and_then(|padded| at.checked_add(padded))
            .ok_or_else(|| invalid("size"))?;
        if end > length {
            return Err(invalid("cut short"));
        }
        let mut body = Vec::new();
        if matches!(kind, b'x' | b'g' | b'L' | b'K') {
            if size > 1 << 20 {
                return Err(invalid("header too large"));
            }
            body = vec![0u8; size as usize];
            file.read_exact(&mut body)?;
        }
        match kind {
            b'x' => {
                let (name, extended) = pax_path(&body);
                pax_name = name;
                pax_size = extended;
            }
            b'L' => long_name = Some(text_field(&body)),
            b'g' | b'K' => {}
            _ => {
                let mut name = text_field(&block[..100]);
                if &block[257..262] == b"ustar" && block[345] != 0 {
                    name = format!("{}/{}", text_field(&block[345..500]), name);
                }
                let name = pax_name.take().or_else(|| long_name.take()).unwrap_or(name);
                long_name = None;
                let kind = match kind {
                    b'0' | 0 => Kind::File,
                    b'5' => Kind::Directory,
                    _ => Kind::Other,
                };
                entries.push(Entry {
                    name,
                    kind,
                    size,
                    offset: at,
                });
                if entries.len() > most {
                    return Ok(entries);
                }
            }
        }
        at = end;
        file.seek(SeekFrom::Start(at))?;
    }
}
