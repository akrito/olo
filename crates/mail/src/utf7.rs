//! Mailbox names as IMAP writes them: modified UTF-7 (RFC 3501 5.1.3).
//! A name's ASCII stays as it is, `&` is written `&-`, and anything else
//! is UTF-16 in a base64 of its own (`,` for `/`, no padding) between `&`
//! and `-`. A German server's drafts, "Entwürfe", come as `Entw&APw-rfe`.
//! Names are read into what a person reads ([`decode`]) and written back
//! the server's way ([`encode`]) in every command that names one.

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+,";

/// `name` as the server writes it.
pub fn encode(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut wide: Vec<u16> = Vec::new();
    let flush = |wide: &mut Vec<u16>, out: &mut String| {
        if wide.is_empty() {
            return;
        }
        out.push('&');
        let bytes: Vec<u8> = wide.iter().flat_map(|u| u.to_be_bytes()).collect();
        for chunk in bytes.chunks(3) {
            let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
            let chars = chunk.len() + 1;
            for i in 0..chars {
                out.push(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize] as char);
            }
        }
        out.push('-');
        wide.clear();
    };
    for c in name.chars() {
        if (' '..='~').contains(&c) {
            flush(&mut wide, &mut out);
            if c == '&' {
                out.push_str("&-");
            } else {
                out.push(c);
            }
        } else {
            let mut units = [0u16; 2];
            wide.extend_from_slice(c.encode_utf16(&mut units));
        }
    }
    flush(&mut wide, &mut out);
    out
}

/// A name as the server wrote it, as a person reads it. A name that
/// isn't modified UTF-7 (a server that sends UTF-8, a stray `&`) is
/// kept as it came, so it still opens.
pub fn decode(raw: &str) -> String {
    if !raw.is_ascii() || !raw.contains('&') {
        return raw.to_owned();
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let Some(end) = after.find('-') else { return raw.to_owned() };
        let run = &after[..end];
        if run.is_empty() {
            out.push('&');
        } else {
            let Some(text) = wide(run) else { return raw.to_owned() };
            out.push_str(&text);
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

/// One run between `&` and `-`, read: None where it isn't UTF-16 in
/// modified base64.
fn wide(run: &str) -> Option<String> {
    let mut bits = 0u32;
    let mut held = 0u32;
    let mut bytes = Vec::with_capacity(run.len());
    for b in run.bytes() {
        let v = ALPHABET.iter().position(|a| *a == b)? as u32;
        bits = (bits << 6) | v;
        held += 6;
        if held >= 8 {
            held -= 8;
            bytes.push((bits >> held) as u8);
            bits &= (1 << held) - 1;
        }
    }
    if bytes.len() % 2 != 0 || bits != 0 {
        return None;
    }
    let units: Vec<u16> = bytes.chunks(2).map(|p| u16::from_be_bytes([p[0], p[1]])).collect();
    String::from_utf16(&units).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Names in other languages read as they're written, and written back
    /// as the server wrote them (RFC 3501's own example among them); an
    /// ASCII name and a broken one stay as they came.
    #[test]
    fn names_both_ways() {
        for (raw, shown) in [
            ("Entw&APw-rfe", "Entwürfe"),
            ("Gel&APY-schte Elemente", "Gelöschte Elemente"),
            ("Envoy&AOk-s", "Envoyés"),
            ("~peter/mail/&U,BTFw-/&ZeVnLIqe-", "~peter/mail/台北/日本語"),
            ("Tom &- Jerry", "Tom & Jerry"),
            ("&2D3eAA-", "😀"),
            ("INBOX.Sent", "INBOX.Sent"),
        ] {
            assert_eq!(decode(raw), shown, "{raw}");
            assert_eq!(encode(shown), raw, "{shown}");
        }
        assert_eq!(decode("Broken&!!-"), "Broken&!!-");
        assert_eq!(decode("Half&APw"), "Half&APw");
    }
}
