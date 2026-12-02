//! Passive comparison of TLS fingerprints produced by a packet analyzer.

/// JA3 and JA4 observations from one captured TLS ClientHello.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observation {
    pub ja3: String,
    pub ja4: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Comparison {
    pub ja3_matches: bool,
    pub ja4_matches: bool,
}

impl Observation {
    pub fn compare(&self, reference: &Self) -> Comparison {
        Comparison {
            ja3_matches: self.ja3 == reference.ja3,
            ja4_matches: self.ja4 == reference.ja4,
        }
    }
}
