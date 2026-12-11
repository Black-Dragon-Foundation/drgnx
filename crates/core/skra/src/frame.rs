//! Framing: a log file is a sequence of records, each framed as
//! `len: u32 LE | crc32(payload): u32 LE | payload (len bytes) | len: u32 LE`.
//! The trailing length lets a reader walk the log backwards from its end. A record whose frame is short, whose two
//! lengths differ or whose CRC fails ends the log: it is a torn tail.

/// Frame overhead: two lengths and the CRC.
pub const FRAME: usize = 12;

/// A whole framed record around `payload`, appended to `out`.
pub fn frame(payload: &[u8], out: &mut Vec<u8>) {
    let len = (payload.len() as u32).to_le_bytes();
    out.extend_from_slice(&len);
    out.extend_from_slice(&crc32fast::hash(payload).to_le_bytes());
    out.extend_from_slice(payload);
    out.extend_from_slice(&len);
}

/// Reads one framed record at the start of `b`: its payload and the whole frame's length, or `None` for a torn or
/// corrupt frame.
pub fn unframe(b: &[u8]) -> Option<(&[u8], usize)> {
    let len = u32::from_le_bytes(b.get(0..4)?.try_into().ok()?) as usize;
    let crc = u32::from_le_bytes(b.get(4..8)?.try_into().ok()?);
    let end = 8usize.checked_add(len)?;
    let payload = b.get(8..end)?;
    let tail = u32::from_le_bytes(b.get(end..end.checked_add(4)?)?.try_into().ok()?) as usize;
    (tail == len && crc32fast::hash(payload) == crc).then_some((payload, len + FRAME))
}
