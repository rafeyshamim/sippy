//! Six-digit codes as authenticator apps make them (RFC 6238), and random tokens.

use anyhow::{Result, anyhow};
use ring::{digest, hmac, rand::SecureRandom};

pub const STEP: u64 = 30;

/// The code of one 30-second step.
pub fn code(secret: &[u8], step: u64) -> String {
    // SHA-1 because authenticator apps expect it. That is fine inside an HMAC.
    let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, secret);
    let tag = hmac::sign(&key, &step.to_be_bytes());
    let t = tag.as_ref();
    let at = usize::from(t[t.len() - 1] & 15);
    let n = u32::from_be_bytes([t[at] & 0x7f, t[at + 1], t[at + 2], t[at + 3]]);
    format!("{:06}", n % 1_000_000)
}

/// The step a code belongs to. Each code works once: steps up to `last` are used up. One
/// step before and after counts too, because clocks differ.
pub fn check(secret: &[u8], given: &str, now: u64, last: u64) -> Option<u64> {
    let given: String = given.chars().filter(|c| !c.is_whitespace()).collect();
    let step = now / STEP;
    (step.saturating_sub(1)..=step + 1).find(|s| *s > last && same(&code(secret, *s), &given))
}

/// Takes the same time wherever the first difference is.
pub fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}

pub fn random<const N: usize>() -> Result<[u8; N]> {
    let mut b = [0; N];
    let done = ring::rand::SystemRandom::new().fill(&mut b);
    done.map_err(|_| anyhow!("the system gives no random numbers"))?;
    Ok(b)
}

pub fn token() -> Result<String> {
    Ok(hex(&random::<32>()?))
}

/// Tokens are only stored in this form, so the file alone opens nothing.
pub fn hash(token: &str) -> String {
    hex(digest::digest(&digest::SHA256, token.as_bytes()).as_ref())
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

/// How authenticator apps want the secret.
pub fn base32(b: &[u8]) -> String {
    let mut out = String::new();
    for chunk in b.chunks(5) {
        let mut n = [0; 8];
        n[3..3 + chunk.len()].copy_from_slice(chunk);
        let n = u64::from_be_bytes(n);
        for i in 0..(chunk.len() * 8).div_ceil(5) {
            out.push(char::from(
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567"[(n >> (35 - 5 * i)) as usize & 31],
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_answers() {
        // RFC 6238, appendix B, last six digits.
        let secret = b"12345678901234567890";
        for (time, want) in [
            (59, "287082"),
            (1_111_111_109, "081804"),
            (1_234_567_890, "005924"),
            (20_000_000_000, "353130"),
        ] {
            assert_eq!(code(secret, time / STEP), want);
        }
        // RFC 4648 without padding.
        for (text, want) in [("f", "MY"), ("foo", "MZXW6"), ("foobar", "MZXW6YTBOI")] {
            assert_eq!(base32(text.as_bytes()), want);
        }
        assert!(hash("abc").starts_with("ba7816bf"));
    }

    #[test]
    fn a_code_works_once_and_not_for_long() {
        let (s, now) = (b"12345678901234567890", 1_234_567_890);
        let step = check(s, "005 924", now, 0).unwrap();
        assert_eq!(check(s, "005924", now, step), None);
        assert!(check(s, "005924", now + 30, 0).is_some());
        assert!(check(s, "005924", now + 61, 0).is_none());
        assert!(check(s, "005925", now, 0).is_none() && check(s, "", now, 0).is_none());
        assert_ne!(token().unwrap(), token().unwrap());
    }
}
