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
    octal(&mut block[124..136], size);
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
