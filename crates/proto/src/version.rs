use std::fmt;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Lockstep SemVer string inherited from `[workspace.package].version` at compile time.
pub const PROTOCOL_CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Parsed `MAJOR.MINOR.PATCH` semantic version used during initial client/relay handshakes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl SemVer {
    /// Returns the lockstep SemVer compiled into this binary from `CARGO_PKG_VERSION`.
    pub fn current() -> Self {
        Self::parse(PROTOCOL_CRATE_VERSION)
            .expect("CARGO_PKG_VERSION is always a valid SemVer string")
    }

    /// Parses a SemVer string such as `"1.4.2"`, `"v1.4.2"`, or `"1.4.2-rc.1+build.9"`.
    pub fn parse(raw: &str) -> Result<Self, VersionCompatibilityError> {
        let trimmed = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
        let core = trimmed
            .split(['-', '+'])
            .next()
            .unwrap_or_default();

        let mut parts = core.split('.');
        let major = parts
            .next()
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or_else(|| VersionCompatibilityError::InvalidVersion(raw.to_string()))?;
        let minor = parts
            .next()
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or_else(|| VersionCompatibilityError::InvalidVersion(raw.to_string()))?;
        let patch = parts
            .next()
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or_else(|| VersionCompatibilityError::InvalidVersion(raw.to_string()))?;

        if parts.next().is_some() {
            return Err(VersionCompatibilityError::InvalidVersion(raw.to_string()));
        }

        Ok(Self {
            major,
            minor,
            patch,
        })
    }

    /// Returns `true` when both peers share the same SemVer `MAJOR` version.
    pub const fn is_major_compatible_with(self, other: Self) -> bool {
        self.major == other.major
    }
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// Outcome of validating a remote peer's advertised crate version during handshake.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandshakeVersionStatus {
    ExactMatch(SemVer),
    Compatible { local: SemVer, remote: SemVer },
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum VersionCompatibilityError {
    #[error("malformed peer version string '{0}'")]
    InvalidVersion(String),
    #[error(
        "incompatible protocol MAJOR version: local={local} vs remote={remote} (client and relay must share the same MAJOR version)"
    )]
    IncompatibleMajor { local: SemVer, remote: SemVer },
}

/// Verifies `MAJOR` version compatibility between this binary (`env!("CARGO_PKG_VERSION")`)
/// and a remote peer's version string sent during the initial client/relay handshake.
pub fn check_handshake_version(
    remote_version: &str,
) -> Result<HandshakeVersionStatus, VersionCompatibilityError> {
    check_handshake_version_against(PROTOCOL_CRATE_VERSION, remote_version)
}

/// Explicit variant useful for deterministic unit testing and protocol negotiation.
pub fn check_handshake_version_against(
    local_version: &str,
    remote_version: &str,
) -> Result<HandshakeVersionStatus, VersionCompatibilityError> {
    let local = SemVer::parse(local_version)?;
    let remote = SemVer::parse(remote_version)?;

    if !local.is_major_compatible_with(remote) {
        return Err(VersionCompatibilityError::IncompatibleMajor { local, remote });
    }

    if local == remote {
        Ok(HandshakeVersionStatus::ExactMatch(local))
    } else {
        Ok(HandshakeVersionStatus::Compatible { local, remote })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_exact_match_and_v_prefix() {
        let local = SemVer::current();
        assert_eq!(
            check_handshake_version(PROTOCOL_CRATE_VERSION).unwrap(),
            HandshakeVersionStatus::ExactMatch(local)
        );
        assert_eq!(
            check_handshake_version(&format!("v{PROTOCOL_CRATE_VERSION}")).unwrap(),
            HandshakeVersionStatus::ExactMatch(local)
        );
    }

    #[test]
    fn accepts_minor_and_patch_drift_within_same_major() {
        let res = check_handshake_version_against("1.2.0", "1.5.3-rc.1").unwrap();
        assert_eq!(
            res,
            HandshakeVersionStatus::Compatible {
                local: SemVer {
                    major: 1,
                    minor: 2,
                    patch: 0
                },
                remote: SemVer {
                    major: 1,
                    minor: 5,
                    patch: 3
                },
            }
        );
    }

    #[test]
    fn rejects_major_version_mismatch() {
        let err = check_handshake_version_against("1.4.0", "2.0.0").unwrap_err();
        assert!(matches!(
            err,
            VersionCompatibilityError::IncompatibleMajor { .. }
        ));
    }

    #[test]
    fn rejects_malformed_version_strings() {
        assert!(matches!(
            check_handshake_version_against("1.0.0", "not-a-version"),
            Err(VersionCompatibilityError::InvalidVersion(_))
        ));
        assert!(matches!(
            check_handshake_version_against("1.0.0", "1.2.3.4"),
            Err(VersionCompatibilityError::InvalidVersion(_))
        ));
    }
}
