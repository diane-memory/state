//! Identities: which ids only operators may use, and which machine a path in a cloud workspace
//! is on. Proved in Rattle (`verified/guarantees/identities`, guarantees 1 and 5), with these
//! bodies character for character (`access_test.rs` checks it).

/// Identities only operators (people, or a supervisor they run) may use: those whose ASCII
/// letters and digits, read in lowercase, begin with `human`, `supervisor`, `thehuman` or
/// `thesupervisor`. Every other byte is skipped, so no space, punctuation or invisible character,
/// before the word or inside it, makes an operator's name pass for an agent's.
pub fn reserved(id: &str) -> bool {
    let b = id.as_bytes();
    let mut word = String::new();
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_alphanumeric() {
            word.push(b[i].to_ascii_lowercase() as char);
        }
        i += 1;
    }
    word.starts_with("human") || word.starts_with("supervisor") || word.starts_with("thehuman") || word.starts_with("thesupervisor")
}

/// The machine an agent lives on, from its "<edge>:/<path>" working directory: what comes before
/// the first ":/", if that is not empty and holds no '/'.
pub fn edge_of(cwd: &str) -> Option<&str> {
    let b = cwd.as_bytes();
    let mut i = 0;
    while i + 1 < b.len() {
        if b[i] == b'/' {
            return None;
        }
        if b[i] == b':' && b[i + 1] == b'/' {
            if i == 0 {
                return None;
            }
            return Some(cwd.split_at(i).0);
        }
        i += 1;
    }
    None
}

/// Whether `name` can name a machine: it is not empty and holds no '/'.
pub fn is_machine(name: &str) -> bool {
    let b = name.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'/' {
            return false;
        }
        i += 1;
    }
    !b.is_empty()
}

/// Where the paths of the machine `edge` start: "<edge>:/".
pub fn machine(edge: &str) -> String {
    let mut prefix = String::new();
    prefix.push_str(edge);
    prefix.push_str(":/");
    prefix
}
