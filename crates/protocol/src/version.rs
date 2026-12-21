//! Protocol versioning and feature capability negotiation.
//!
//! Every control message should include a [`ProtocolHeader`] to enable
//! forward/backward compatibility. Feature flags allow clients with
//! different capabilities to interoperate gracefully.

use serde::{Deserialize, Serialize};

/// Current protocol version. Bump on breaking changes.
pub const CURRENT_VERSION: u32 = 2;

/// Minimum protocol version we can interoperate with.
pub const MIN_COMPATIBLE_VERSION: u32 = 1;

/// Feature flags advertised during capability negotiation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Feature {
    /// End-to-end encryption with X25519 + AES-GCM.
    E2ee,
    /// Acoustic Echo Cancellation in the audio pipeline.
    Aec,
    /// Noise suppression.
    NoiseSuppression,
    /// Automatic Gain Control.
    Agc,
    /// Opus codec support (always present, but flagged for negotiation).
    OpusCodec,
    /// Voice Activity Detection with top-K speaker forwarding.
    VadTopK,
    /// ICE restart support for network change recovery.
    IceRestart,
    /// Crash recovery / session rejoin.
    SessionRecovery,
}

/// Set of features supported by a client.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FeatureSet {
    features: Vec<Feature>,
}

impl FeatureSet {
    pub fn new() -> Self {
        Self::default()
    }

    /// Build the default feature set for the current client version.
    pub fn current() -> Self {
        Self {
            features: vec![
                Feature::E2ee,
                Feature::Aec,
                Feature::NoiseSuppression,
                Feature::Agc,
                Feature::OpusCodec,
                Feature::VadTopK,
                Feature::IceRestart,
                Feature::SessionRecovery,
            ],
        }
    }

    pub fn has(&self, feature: Feature) -> bool {
        self.features.contains(&feature)
    }

    pub fn add(&mut self, feature: Feature) {
        if !self.has(feature) {
            self.features.push(feature);
        }
    }

    /// Compute the intersection of two feature sets.
    pub fn intersect(&self, other: &FeatureSet) -> FeatureSet {
        FeatureSet {
            features: self
                .features
                .iter()
                .filter(|f| other.has(**f))
                .copied()
                .collect(),
        }
    }

    pub fn features(&self) -> &[Feature] {
        &self.features
    }
}

/// Header included in control messages for version negotiation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProtocolHeader {
    /// Protocol version of the sender.
    pub version: u32,
    /// Features supported by the sender.
    pub features: FeatureSet,
}

impl ProtocolHeader {
    /// Build a header for the current client.
    pub fn current() -> Self {
        Self {
            version: CURRENT_VERSION,
            features: FeatureSet::current(),
        }
    }
}

/// Check whether a peer's protocol version is compatible.
pub fn is_compatible(peer_version: u32) -> bool {
    (MIN_COMPATIBLE_VERSION..=CURRENT_VERSION + 1).contains(&peer_version)
}

/// Negotiate a common feature set between local and remote.
pub fn negotiate(local: &ProtocolHeader, remote: &ProtocolHeader) -> FeatureSet {
    local.features.intersect(&remote.features)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_header() {
        let h = ProtocolHeader::current();
        assert_eq!(h.version, CURRENT_VERSION);
        assert!(h.features.has(Feature::E2ee));
        assert!(h.features.has(Feature::OpusCodec));
    }

    #[test]
    fn compatibility_check() {
        assert!(is_compatible(1));
        assert!(is_compatible(2));
        assert!(is_compatible(3)); // one version ahead is OK
        assert!(!is_compatible(0));
        assert!(!is_compatible(99));
    }

    #[test]
    fn feature_negotiation() {
        let mut local = FeatureSet::new();
        local.add(Feature::E2ee);
        local.add(Feature::Aec);
        local.add(Feature::IceRestart);

        let mut remote = FeatureSet::new();
        remote.add(Feature::E2ee);
        remote.add(Feature::OpusCodec);
        remote.add(Feature::IceRestart);

        let common = local.intersect(&remote);
        assert!(common.has(Feature::E2ee));
        assert!(common.has(Feature::IceRestart));
        assert!(!common.has(Feature::Aec));
        assert!(!common.has(Feature::OpusCodec));
    }
}
