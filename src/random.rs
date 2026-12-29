use std::hash::{BuildHasher, Hasher};

/// An unpredictable number.
///
/// The standard library seeds its hash maps with random keys from the operating
/// system. Hashing with such a key gives random numbers without a dependency.
pub(crate) fn random() -> u64 {
    std::hash::RandomState::new().build_hasher().finish()
}

#[cfg(test)]
mod tests {
    #[test]
    fn numbers_differ() {
        assert_ne!(super::random(), super::random());
    }
}
