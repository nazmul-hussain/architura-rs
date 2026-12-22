//! Password hashes: SHA-256 (FIPS 180-4), HMAC (RFC 2104) and PBKDF2 (RFC 8018), and random bytes
//! from the system.

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];
const START: [u32; 8] = [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];

fn block(state: &mut [u32; 8], part: &[u8; 64]) {
    let mut w = [0u32; 64];
    for (i, b) in part.as_chunks::<4>().0.iter().enumerate() {
        w[i] = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
    }
    for i in 16..64 {
        let a = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let b = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16].wrapping_add(a).wrapping_add(w[i - 7]).wrapping_add(b);
    }
    let mut s = *state;
    for i in 0..64 {
        let e = s[4].rotate_right(6) ^ s[4].rotate_right(11) ^ s[4].rotate_right(25);
        let t1 = s[7].wrapping_add(e).wrapping_add((s[4] & s[5]) ^ (!s[4] & s[6])).wrapping_add(K[i]).wrapping_add(w[i]);
        let a = s[0].rotate_right(2) ^ s[0].rotate_right(13) ^ s[0].rotate_right(22);
        let t2 = a.wrapping_add((s[0] & s[1]) ^ (s[0] & s[2]) ^ (s[1] & s[2]));
        s = [t1.wrapping_add(t2), s[0], s[1], s[2], s[3].wrapping_add(t1), s[4], s[5], s[6]];
    }
    for (a, b) in state.iter_mut().zip(s) {
        *a = a.wrapping_add(b);
    }
}

/// Continues from `state`, after `before` bytes that were hashed already.
fn finish(mut state: [u32; 8], data: &[u8], before: usize) -> [u8; 32] {
    let (parts, rest) = data.as_chunks::<64>();
    for p in parts {
        block(&mut state, p);
    }
    let mut last = [0u8; 128];
    last[..rest.len()].copy_from_slice(rest);
    last[rest.len()] = 0x80;
    let end = if rest.len() < 56 { 64 } else { 128 };
    last[end - 8..end].copy_from_slice(&(((before + data.len()) as u64) * 8).to_be_bytes());
    for p in last[..end].as_chunks::<64>().0 {
        block(&mut state, p);
    }
    let mut out = [0; 32];
    for (o, s) in out.as_chunks_mut::<4>().0.iter_mut().zip(state) {
        o.copy_from_slice(&s.to_be_bytes());
    }
    out
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    finish(START, data, 0)
}

struct Hmac {
    inner: [u32; 8],
    outer: [u32; 8],
}
impl Hmac {
    fn new(key: &[u8]) -> Hmac {
        let mut k = [0u8; 64];
        if key.len() > 64 {
            k[..32].copy_from_slice(&sha256(key))
        } else {
            k[..key.len()].copy_from_slice(key)
        }
        let (mut inner, mut outer) = (START, START);
        block(&mut inner, &k.map(|b| b ^ 0x36));
        block(&mut outer, &k.map(|b| b ^ 0x5c));
        Hmac { inner, outer }
    }
    fn of(&self, data: &[u8]) -> [u8; 32] {
        finish(self.outer, &finish(self.inner, data, 64), 64)
    }
}

/// PBKDF2-HMAC-SHA256, 32 bytes.
pub fn stretch(password: &str, salt: &[u8], rounds: u32) -> [u8; 32] {
    let mac = Hmac::new(password.as_bytes());
    let mut u = mac.of(&[salt, &[0, 0, 0, 1]].concat());
    let mut out = u;
    for _ in 1..rounds {
        u = mac.of(&u);
        for (o, b) in out.iter_mut().zip(u) {
            *o ^= b;
        }
    }
    out
}

/// Compares in the same time wherever the difference is.
pub fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && std::hint::black_box(a.iter().zip(b).fold(0, |d, (x, y)| d | (x ^ y))) == 0
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
pub fn unhex(text: &str) -> Option<Vec<u8>> {
    (text.len().is_multiple_of(2) && text.is_ascii()).then(|| (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok()).collect())?
}

/// Random bytes that nobody can guess.
pub fn random() -> std::io::Result<[u8; 32]> {
    #[cfg(unix)]
    {
        use std::io::Read;
        let mut out = [0; 32];
        std::fs::File::open("/dev/urandom")?.read_exact(&mut out)?;
        Ok(out)
    }
    #[cfg(not(unix))]
    {
        // the standard library takes the keys of a new thread's hashers from the system's random source
        use std::hash::{BuildHasher, Hasher, RandomState};
        let mut all = Vec::new();
        for i in 0..4u64 {
            let part = std::thread::spawn(move || {
                let mut h = RandomState::new().build_hasher();
                h.write_u64(i);
                h.finish()
            });
            all.extend(part.join().map_err(|_| std::io::Error::other("no random bytes"))?.to_le_bytes());
        }
        Ok(sha256(&all))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_answers() {
        assert_eq!(hex(&sha256(b"abc")), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(hex(&sha256(b"")), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(hex(&sha256(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq")), "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1");
        // RFC 4231, test 2
        assert_eq!(hex(&Hmac::new(b"Jefe").of(b"what do ya want for nothing?")), "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
        assert_eq!(hex(&stretch("password", b"salt", 1)), "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b");
        assert_eq!(hex(&stretch("password", b"salt", 4096)), "c5e478d59288c841aa530db6845c4c8d962893a001ce4e11a4963873aa98134a");
        assert!(same(b"ab", b"ab") && !same(b"ab", b"ac") && !same(b"a", b"ab"));
        assert_eq!(unhex(&hex(&[0, 255, 7])), Some(vec![0, 255, 7]));
        assert_ne!(random().unwrap(), random().unwrap());
    }
}
