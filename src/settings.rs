//! Numbers a person sets in the environment (`STATE_…`).

/// The value of `name`; `default` when it is not set, or not a number.
pub fn number<T: std::str::FromStr>(name: &str, default: T) -> T {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}
