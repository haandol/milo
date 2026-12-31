//! Fresh identities.

use base::Result;

/// A version 4 UUID in the lowercase 8-4-4-4-12 form. Its bytes come from the kernel at each call: a runtime can restore
/// a process's memory from a snapshot, and a generator kept in it would then repeat itself.
pub fn random_uuid() -> Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes)?;
    bytes[6] = bytes[6] & 0x0f | 0x40;
    bytes[8] = bytes[8] & 0x3f | 0x80;
    let text = hex::encode(bytes);
    Ok(format!("{}-{}-{}-{}-{}", &text[..8], &text[8..12], &text[12..16], &text[16..20], &text[20..]))
}
