//! Session families as one string each: the key State compares to tell whether two agents are of
//! one session family (a session and its subagents), for the lock table (guarantee 2) and for who
//! hears of a change (guarantee 3). `verified/guarantees/families` proves in Rattle, from a copy of
//! these bodies, that two keys are equal exactly when the families are one (protocol ID-4): for
//! agents State knows, when their kinds and their top-level sessions are equal; an agent State
//! doesn't know is a family of its own. It also proves `kept`, the part of a kind an agent's id
//! keeps (ID-2). `routing_test.rs` checks that the copy is verbatim.

/// Whether an agent's id keeps the byte `c` of its kind: an ASCII letter or digit, or `_`.
pub fn id_byte(c: u8) -> bool {
    (c >= b'0' && c <= b'9') || (c >= b'A' && c <= b'Z') || (c >= b'a' && c <= b'z') || c == b'_'
}

/// A kind as an agent's id reads it: its ASCII letters, digits and `_`, the first 20 of them.
pub fn kept(kind: &str) -> String {
    let b = kind.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    while i < b.len() && out.len() < 20 {
        if id_byte(b[i]) {
            out.push(b[i] as char);
        }
        i += 1;
    }
    out
}

/// The family key of an agent State knows: a 2 for each byte of its kind, a NUL, its kind and its
/// top-level session. The 2s say where the kind ends, so no two families share a key.
pub fn known(kind: &str, family: &str) -> String {
    let mut key = String::new();
    let mut i = 0;
    while i < kind.len() {
        key.push('\u{2}');
        i += 1;
    }
    key.push('\0');
    key.push_str(kind);
    key.push_str(family);
    key
}

/// The family key of an agent State doesn't know (the human, the supervisor, one not seen yet): a
/// family of its own, whose key no known agent's equals.
pub fn stranger(agent: &str) -> String {
    let mut key = String::new();
    key.push('\u{1}');
    key.push_str(agent);
    key
}
