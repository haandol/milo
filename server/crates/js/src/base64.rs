/// Decodes as Node.js's `Buffer.from(text, 'base64')`: the URL-safe alphabet is accepted, characters outside the
/// alphabet are skipped, decoding stops at the first `=`, and a trailing partial group is dropped.
pub fn decode_base64(text: impl AsRef<[u8]>) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.as_ref().len() / 4 * 3);
    let (mut group, mut bits) = (0u32, 0);
    for byte in text.as_ref() {
        let digit = match byte {
            b'=' => break,
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => continue,
        };
        group = group << 6 | u32::from(digit);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((group >> bits) as u8);
        }
    }
    out
}
