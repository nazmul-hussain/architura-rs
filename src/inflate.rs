//! Unpacks gzip, which log tools and OpenTelemetry use to send less.

struct Bits<'a> {
    data: &'a [u8],
    at: usize,
    hold: u32,
    count: u32,
}
impl Bits<'_> {
    fn take(&mut self, n: u32) -> Option<u32> {
        while self.count < n {
            self.hold |= u32::from(*self.data.get(self.at)?) << self.count;
            self.at += 1;
            self.count += 8;
        }
        let out = self.hold & ((1u32 << n) - 1);
        self.hold >>= n;
        self.count -= n;
        Some(out)
    }
}

/// A Huffman code: how many codes have each length, and their symbols in order.
struct Code {
    counts: [u16; 16],
    symbols: Vec<u16>,
}
impl Code {
    fn new(lengths: &[u8]) -> Option<Code> {
        let mut counts = [0u16; 16];
        for l in lengths {
            counts[*l as usize] += 1;
        }
        counts[0] = 0;
        let mut left = 1i32;
        for c in &counts[1..] {
            left = left * 2 - i32::from(*c);
            if left < 0 {
                return None;
            }
        }
        let mut symbols: Vec<u16> = (0..lengths.len() as u16).filter(|s| lengths[*s as usize] > 0).collect();
        symbols.sort_by_key(|s| lengths[*s as usize]);
        Some(Code { counts, symbols })
    }
    fn read(&self, bits: &mut Bits) -> Option<u16> {
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for count in &self.counts[1..] {
            code |= bits.take(1)? as i32;
            let count = i32::from(*count);
            if code - count < first {
                return self.symbols.get((index + code - first) as usize).copied();
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        None
    }
}

const LENGTH: [u16; 29] = [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];
const DISTANCE: [u16; 30] = [1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577];
const ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];

fn inflate(data: &[u8], max: usize) -> Option<Vec<u8>> {
    let mut bits = Bits { data, at: 0, hold: 0, count: 0 };
    let mut out = Vec::new();
    loop {
        let last = bits.take(1)? == 1;
        let (lengths, distances) = match bits.take(2)? {
            0 => {
                (bits.hold, bits.count) = (0, 0);
                let n = u16::from_le_bytes([*data.get(bits.at)?, *data.get(bits.at + 1)?]) as usize;
                let part = data.get(bits.at + 4..bits.at + 4 + n)?;
                if out.len() + n > max {
                    return None;
                }
                out.extend_from_slice(part);
                bits.at += 4 + n;
                if last {
                    return Some(out);
                }
                continue;
            }
            1 => {
                let mut l = [8u8; 288];
                l[144..256].fill(9);
                l[256..280].fill(7);
                (Code::new(&l)?, Code::new(&[5; 30])?)
            }
            2 => {
                let (n, d, c) = (bits.take(5)? as usize + 257, bits.take(5)? as usize + 1, bits.take(4)? as usize + 4);
                let mut l = [0u8; 19];
                for i in &ORDER[..c] {
                    l[*i] = bits.take(3)? as u8;
                }
                let code = Code::new(&l)?;
                let mut all: Vec<u8> = Vec::new();
                while all.len() < n + d {
                    let (value, times) = match code.read(&mut bits)? {
                        s @ 0..=15 => (s as u8, 1),
                        16 => (*all.last()?, 3 + bits.take(2)?),
                        17 => (0, 3 + bits.take(3)?),
                        _ => (0, 11 + bits.take(7)?),
                    };
                    all.extend((0..times).map(|_| value));
                }
                if all.len() > n + d {
                    return None;
                }
                (Code::new(&all[..n])?, Code::new(&all[n..])?)
            }
            _ => return None,
        };
        loop {
            match lengths.read(&mut bits)? as usize {
                s @ 0..=255 => out.push(s as u8),
                256 => break,
                s => {
                    let i = s - 257;
                    let extra = if (8..28).contains(&i) { (i as u32 - 4) / 4 } else { 0 };
                    let n = *LENGTH.get(i)? as usize + bits.take(extra)? as usize;
                    let i = distances.read(&mut bits)? as usize;
                    let extra = if i >= 4 { (i as u32 - 2) / 2 } else { 0 };
                    let back = *DISTANCE.get(i)? as usize + bits.take(extra)? as usize;
                    let from = out.len().checked_sub(back)?;
                    if out.len() + n > max {
                        return None;
                    }
                    for k in from..from + n {
                        out.push(out[k]);
                    }
                }
            }
            if out.len() > max {
                return None;
            }
        }
        if last {
            return Some(out);
        }
    }
}

/// The content of a gzip file, if it is one and holds at most `max` bytes.
pub fn gunzip(data: &[u8], max: usize) -> Option<Vec<u8>> {
    if data.get(..3)? != [0x1f, 0x8b, 8] {
        return None;
    }
    let (flags, mut at) = (*data.get(3)?, 10);
    if flags & 4 != 0 {
        at += 2 + u16::from_le_bytes([*data.get(at)?, *data.get(at + 1)?]) as usize;
    }
    for flag in [8, 16] {
        if flags & flag != 0 {
            at += data.get(at..)?.iter().position(|b| *b == 0)? + 1;
        }
    }
    if flags & 2 != 0 {
        at += 2;
    }
    inflate(data.get(at..)?, max)
}

#[cfg(test)]
mod tests {
    use super::gunzip;

    #[test]
    fn unpacks() {
        // printf 'hello hello hello hello\n' | gzip -n
        let packed = [0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3, 0xcb, 0x48, 0xcd, 0xc9, 0xc9, 0x57, 0xc8, 0x40, 0x27, 0xb9, 0, 0x00, 0x88, 0x59, 0x0b, 0x18, 0, 0, 0];
        assert_eq!(gunzip(&packed, 100).as_deref(), Some(&b"hello hello hello hello\n"[..]));
        assert_eq!(gunzip(&packed, 10), None); // too big
        assert_eq!(gunzip(&packed[..14], 100), None); // cut off
        assert_eq!(gunzip(b"plain", 100), None);
    }
}
