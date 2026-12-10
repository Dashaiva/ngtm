//! ngtm-ui — design tokens and GPUI widgets (Phase 2).
//!
//! Empty until chunk 2.1/2.2. Token values live in `docs/design-tokens.md` (clean-room Arke-style).

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_is_set() {
        assert!(!VERSION.is_empty());
    }
}
