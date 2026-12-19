//! `claim_covers` and `patterns_overlap` exactly as in State's `src/model.rs`, in Rattle's Rust
//! dialect and without contracts. A build with proofs shows that they have no undefined behavior.

pub fn claim_covers(pattern: &str, resource: &str) -> bool {
    if let Some(prefix) = pattern.strip_suffix('*') {
        resource.starts_with(prefix)
    } else {
        pattern == resource
    }
}

pub fn patterns_overlap(a: &str, b: &str) -> bool {
    let pa = a.strip_suffix('*');
    let pb = b.strip_suffix('*');
    match (pa, pb) {
        (None, None) => a == b,
        (Some(p), None) => b.starts_with(p),
        (None, Some(p)) => a.starts_with(p),
        (Some(p), Some(q)) => p.starts_with(q) || q.starts_with(p),
    }
}
